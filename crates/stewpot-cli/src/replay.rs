//! `stewpot replay`: a recorded session again, with changes (TEL-7).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use serde_json::{json, Value};
use stewpot_protocol::{Budgets, CopyDiffResult, EventKind, EventNotification, Mode, ReplayReport, RunFigures, SessionReplayResult};

use crate::run::parse_mode;
use crate::setup::{Backend, Patience};
use crate::tui::clean;
use crate::Common;

#[derive(Args)]
pub struct ReplayArgs {
    /// Session ID or name, or `last` for the latest one in this folder.
    pub session: String,
    /// Another model.
    #[arg(long)]
    pub model: Option<String>,
    /// Another mode: plan, manual or auto. The policy then decides as if the session were new.
    #[arg(long, value_parser = parse_mode)]
    pub mode: Option<Mode>,
    /// File with text to add to the system prompt.
    #[arg(long, value_name = "FILE")]
    pub instructions: Option<PathBuf>,
    /// Use the instructions, skills and memory of now for the system prompt, not the recorded ones.
    #[arg(long)]
    pub current_prompt: bool,
    /// Another first request.
    #[arg(long, value_name = "TEXT")]
    pub request: Option<String>,
    /// Run nothing: answer every call from the record.
    #[arg(long)]
    pub record_only: bool,
    /// Stop at this cost in US dollars (default 1). Only holds when the price of the model is known.
    #[arg(long, value_name = "USD")]
    pub max_cost: Option<f64>,
    /// Stop at this many tokens (default a million, or three times what the recorded run took).
    #[arg(long, value_name = "TOKENS")]
    pub max_tokens: Option<u64>,
    /// Only say what it would do and may cost.
    #[arg(long)]
    pub preview: bool,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Dollars, or that they are not known.
pub fn dollars(c: Option<f64>) -> String {
    c.map_or("cost unknown".into(), |c| format!("${c:.4}"))
}

fn many(n: u32, what: &str) -> String {
    stewpot_core::plural(n as usize, what)
}

fn row(what: &str, f: &RunFigures) {
    println!(
        "{what:9} {}  {}, {}, {} ({} refused, {} failed), {} tokens, {}, {:.1} s",
        clean(&f.model),
        many(f.turns, "turn"),
        many(f.steps, "step"),
        many(f.calls, "call"),
        f.refused,
        f.failed,
        f.usage.total_tokens(),
        dollars(f.usage.cost_usd),
        f.duration_ms as f64 / 1000.0
    );
}

fn short(text: &str) -> String {
    let t = clean(text).replace('\n', " ");
    match t.char_indices().nth(300) {
        Some((i, _)) => format!("{}…", &t[..i]),
        None => t,
    }
}

fn show(r: &ReplayReport) {
    if r.reason != "finished" {
        println!("It stopped before the end ({}), with {} of the record left.", r.reason, many(r.turns_left, "turn"));
    }
    row("recorded", &r.recorded);
    row("replayed", &r.replayed);
    println!("{} the same in both. {} ran, {} answered from the record.", many(r.same_calls, "call"), r.ran, r.from_record);
    if !r.not_in_record.is_empty() {
        println!("{} not made, because the record has no answer: {}", stewpot_core::plural(r.not_in_record.len(), "call"), clean(&r.not_in_record.join(", ")));
    }
    if r.needed_person > 0 {
        println!("{} refused, because a person had to decide.", many(r.needed_person, "call"));
    }
    if let Some(d) = &r.first_difference {
        let call = |c: &Option<String>| c.as_deref().map_or("no more calls".into(), short);
        println!("They part at call {}:\n  recorded  {}\n  replayed  {}", d.call, call(&d.recorded), call(&d.replayed));
    }
    if r.recorded.answer == r.replayed.answer {
        println!("The last answer is the same.");
    } else {
        println!("Last answer:\n  recorded  {}\n  replayed  {}", short(&r.recorded.answer), short(&r.replayed.answer));
    }
}

pub async fn replay(common: &Common, a: ReplayArgs) -> Result<ExitCode> {
    let (backend, mut rx) = Backend::open(common, Patience::Waiting).await?;
    let id = crate::run::find(&backend, a.session.clone()).await?;
    let instructions = a.instructions.as_ref().map(|p| std::fs::read_to_string(p).with_context(|| p.display().to_string())).transpose()?;
    if a.max_cost.is_some_and(|c| !c.is_finite() || c <= 0.0) {
        bail!("--max-cost must be more than zero");
    }
    let budgets = Budgets { max_cost_usd: a.max_cost, max_tokens: a.max_tokens, ..Default::default() };
    let params = |preview: bool| {
        json!({
            "session_id": id, "model": a.model, "mode": a.mode, "instructions": instructions, "current_prompt": a.current_prompt, "request": a.request,
            "tools": if a.record_only { "record" } else { "copy" }, "budgets": budgets, "preview": preview,
        })
    };
    let ask = |method: &'static str, p: Value| {
        let backend = backend.clone();
        async move { backend.call(method, p).await.map_err(|e| anyhow!("{}", e.message)) }
    };
    let p: SessionReplayResult = serde_json::from_value(ask("session/replay", params(true)).await?)?;
    // Before anything is spent.
    let before = |t: String| if a.json { eprintln!("{t}") } else { println!("{t}") };
    before(format!(
        "{}. The recorded run took {} tokens, {}.\nThis one stops at {} tokens or ${} (if the price of the model is known), apart from a call that has begun.",
        many(p.turns, "turn"),
        p.recorded.usage.total_tokens(),
        dollars(p.recorded.usage.cost_usd),
        p.budgets.max_tokens.unwrap_or_default(),
        p.budgets.max_cost_usd.unwrap_or_default()
    ));
    if a.preview {
        return Ok(ExitCode::SUCCESS);
    }
    let r: SessionReplayResult = serde_json::from_value(ask("session/replay", params(false)).await?)?;
    let new = r.session.session_id.clone();
    for l in &r.left_out {
        eprintln!("not put back to how it was: {} ({})", clean(&l.path), clean(&l.why));
    }
    ask("events/subscribe", json!({"session_id": new, "from_seq": 1})).await?;
    let mut stopped = false;
    let report = loop {
        let n = tokio::select! {
            n = rx.recv() => n.context("the connection ended")?,
            _ = tokio::signal::ctrl_c() => {
                if stopped {
                    bail!("stopped without a report; the session is {}", new.0);
                }
                stopped = true;
                eprintln!("\nstopping; press Ctrl-C again to leave at once");
                ask("turn/interrupt", json!({"session_id": new})).await?;
                continue;
            }
        };
        let Ok(EventNotification { event, .. }) = serde_json::from_value(n.params) else { continue };
        if event.session_id != new {
            continue;
        }
        match event.kind {
            EventKind::ToolRequested { tool, .. } if !a.json => {
                eprint!("\r\x1b[K… {}", clean(&tool));
                let _ = std::io::stderr().flush();
            }
            EventKind::ReplayFinished { report } => break report,
            _ => {}
        }
    };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&json!({"session": r.session, "put_back": r.put_back, "left_out": r.left_out, "report": report}))?);
    } else {
        eprint!("\r\x1b[K");
        show(&report);
        println!("Session {}. See it with: stewpot events {}", new.0, new.0);
        if let Some(c) = &r.session.copy {
            let d: CopyDiffResult = serde_json::from_value(ask("copy/diff", json!({"copy_id": c.copy_id})).await?)?;
            if d.changes.is_empty() {
                println!("Its files are the same as those of the project now.");
            } else {
                let some: Vec<String> = d.changes.iter().take(20).map(|c| clean(&c.path)).collect();
                println!("{} differ{} from the project as it is now: {}", stewpot_core::plural(d.changes.len(), "file"), if d.changes.len() == 1 { "s" } else { "" }, some.join(", "));
                println!("  look:       stewpot copies diff {}", clean(&c.copy_id));
            }
            println!("  throw away: stewpot copies discard --unmerged {}", clean(&c.copy_id));
        }
    }
    backend.shutdown().await;
    Ok(if report.reason == "finished" { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
