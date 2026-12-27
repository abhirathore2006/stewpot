//! `stewpot guardrails`: checks of what goes in and out of sessions (GRD-1, GRD-4, GRD-5).

use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_core::guardrails::SETS;
use stewpot_protocol::{GuardAction, GuardInfo, GuardMoment, GuardOutcome, GuardResult, GuardrailsTryResult};

use crate::masking::text_of;
use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum GuardrailsCmd {
    /// Show the guardrails that hold in this folder. This is also what `stewpot guardrails` does.
    Show {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the ready-made sets.
    Sets,
    /// Try the guardrails on a text or on a past session. No model is asked and no program is run.
    Try {
        /// The text; `-` reads it from standard input.
        #[arg(required_unless_present_any = ["file", "session"])]
        text: Option<String>,
        /// Read the text from this file.
        #[arg(long, conflicts_with = "text")]
        file: Option<PathBuf>,
        /// Look through a past session, given by its ID.
        #[arg(long, conflicts_with_all = ["text", "file"])]
        session: Option<String>,
        /// What the text is: request, call, result or answer.
        #[arg(long, default_value = "request", value_parser = ["request", "call", "result", "answer"])]
        at: String,
        /// The tool, for a call or a result, such as core.shell.
        #[arg(long)]
        tool: Option<String>,
        /// Also try this ready-made set. May be repeated.
        #[arg(long = "guardrail", value_name = "SET")]
        guardrail: Vec<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Turn on a ready-made set in your config.toml, for sessions that start from now on.
    Use {
        /// Its name; see `stewpot guardrails sets`.
        set: String,
    },
    /// Take a ready-made set out of your config.toml.
    Drop {
        /// Its name.
        set: String,
    },
}

/// Sets as guardrails for a session.
pub fn sets(names: &[String]) -> Option<Value> {
    (!names.is_empty()).then(|| json!({ "use": names }))
}

fn moment(at: GuardMoment) -> &'static str {
    match at {
        GuardMoment::Request => "request",
        GuardMoment::Call => "call",
        GuardMoment::Result => "result",
        GuardMoment::Answer => "answer",
    }
}

/// What guardrails did, in plain words. `None` when they found nothing.
pub fn told(at: GuardMoment, tool: Option<&str>, results: &[GuardResult]) -> Option<String> {
    let what = match (at, tool) {
        (GuardMoment::Request, _) => "the request".to_string(),
        (GuardMoment::Answer, _) => "the answer".to_string(),
        (GuardMoment::Call, t) => format!("the call{}", t.map(|t| format!(" of {}", clean(t))).unwrap_or_default()),
        (GuardMoment::Result, t) => format!("the result{}", t.map(|t| format!(" of {}", clean(t))).unwrap_or_default()),
    };
    let one = |r: &GuardResult| {
        let did = match r.outcome {
            GuardOutcome::Passed => return None,
            GuardOutcome::Reported => "let it through and reports",
            GuardOutcome::Hidden => "hid a part of it",
            GuardOutcome::Asked => "wants a person to decide",
            GuardOutcome::Refused => "refused it",
            GuardOutcome::Failed => "failed",
            GuardOutcome::NotTried => "was not tried, because it asks a model or runs a program",
        };
        Some(format!("{} {did}{}", clean(&r.name), r.why.as_ref().map(|w| format!(": {}", clean(w))).unwrap_or_default()))
    };
    let all: Vec<String> = results.iter().filter_map(one).collect();
    (!all.is_empty()).then(|| format!("{what}: {}", all.join("; ")))
}

fn table(all: &[GuardInfo]) {
    if all.is_empty() {
        println!("No guardrails. `stewpot guardrails sets` lists ready-made ones.");
        return;
    }
    println!("{:<26} {:<14} {:<16} {:<8} looks for", "name", "from", "at", "then");
    for g in all {
        let r = &g.rule;
        let at = r.at.iter().map(|a| moment(*a)).collect::<Vec<_>>().join(", ");
        let then = match r.then {
            GuardAction::Refuse => "refuse",
            GuardAction::Ask => "ask",
            GuardAction::Hide => "hide",
            GuardAction::Report => "report",
        };
        let check = match r {
            r if r.ask.is_some() => format!("asks a model: {}", r.ask.as_deref().unwrap_or_default()),
            r if r.run.is_some() => format!("runs {}", r.run.as_deref().unwrap_or_default()),
            r if !r.sensitive.is_empty() => r.sensitive.join(", "),
            r if !r.words.is_empty() => format!("words: {}", r.words.join(", ")),
            r if r.longer_than.is_some() => format!("more than {} characters", r.longer_than.unwrap_or_default()),
            _ => "a pattern".into(),
        };
        let short: String = check.chars().take(70).collect();
        let tools = if r.tools.is_empty() { String::new() } else { format!(" (tools: {})", r.tools.join(", ")) };
        println!("{:<26} {:<14} {at:<16} {then:<8} {}{}", clean(&r.name), g.from, clean(&short), clean(&tools));
    }
}

pub async fn main(common: &Common, cmd: GuardrailsCmd) -> Result<()> {
    if let GuardrailsCmd::Sets = cmd {
        for (name, what) in SETS {
            println!("{name:<24} {what}");
        }
        return Ok(());
    }
    if let GuardrailsCmd::Use { set } | GuardrailsCmd::Drop { set } = &cmd {
        if let Some(r) = common.remote() {
            bail!("this writes the config.toml of the computer it runs on, so run it there and not with --remote ({r})");
        }
        let on = matches!(cmd, GuardrailsCmd::Use { .. });
        let dir = setup::engine_config(common)?.data_dir;
        let (path, changed) = stewpot_core::config::use_guardrails(&dir, set, on).context("nothing was changed")?;
        match (changed, on) {
            (true, _) => println!("wrote {}. It counts for sessions that start from now on.", path.display()),
            (false, true) => println!("{set} is already on"),
            (false, false) => println!("{set} was not in your config.toml. A set of the administrator or of a project cannot be taken out here."),
        }
        return Ok(());
    }
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let (p, json) = match cmd {
        GuardrailsCmd::Try { text, file, session, at, tool, guardrail, json } => {
            let mut p = match session {
                // The guardrails are those of the session's own folder.
                Some(s) => json!({"session_id": s}),
                None => json!({"text": text_of(text, file)?, "at": at, "tool": tool, "workspace": backend.folder(None)?}),
            };
            if let Some(g) = sets(&guardrail) {
                p["guardrails"] = g;
            }
            (p, json)
        }
        GuardrailsCmd::Show { json } => {
            let r = backend.call("guardrails/try", json!({"workspace": backend.folder(None)?})).await.map_err(|e| anyhow!(e.message))?;
            let r: GuardrailsTryResult = serde_json::from_value(r)?;
            match json {
                true => println!("{}", serde_json::to_string_pretty(&r.guardrails)?),
                false => table(&r.guardrails),
            }
            return Ok(());
        }
        _ => return Ok(()),
    };
    let r: GuardrailsTryResult = serde_json::from_value(backend.call("guardrails/try", p).await.map_err(|e| anyhow!(e.message))?)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    let mut any = false;
    for t in &r.tried {
        if let Some(told) = told(t.at, t.tool.as_deref(), &t.results) {
            any = true;
            println!("{}{told}", t.seq.map(|s| format!("event {s}, ")).unwrap_or_default());
        }
        if let Some(text) = &t.text {
            println!("{}", clean(text));
        }
    }
    if r.guardrails.is_empty() {
        println!("There are no guardrails here. `stewpot guardrails sets` lists ready-made ones.");
    } else if !any {
        println!("{} guardrails, and none found anything", r.guardrails.len());
    }
    Ok(())
}
