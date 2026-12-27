//! `stewpot rewind`: back to a checkpoint (STB-3).

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::Args;
use serde_json::json;
use stewpot_protocol::{Event, EventKind, LeftOut, RewindAction, SessionInfo, SessionRewindResult};

use crate::tui::clean;
use crate::{run, setup, Common};

#[derive(Args)]
pub struct RewindArgs {
    /// Session ID or name, or `last` for the latest one in this folder.
    #[arg(default_value = "last")]
    session: String,
    /// Checkpoint to go back to. Leave it out to list them.
    checkpoint: Option<String>,
    /// Also restore this file, although someone else changed it after the agent did. Repeat for more.
    #[arg(long, value_name = "FILE")]
    overwrite: Vec<String>,
    /// Only show what would happen.
    #[arg(long)]
    preview: bool,
    /// Do not ask.
    #[arg(long, short)]
    yes: bool,
}

/// What a call changed that no rewind brings back, in one line.
pub fn not_kept(list: &[LeftOut]) -> String {
    let some: Vec<String> = list.iter().take(5).map(|l| format!("{} ({})", l.path, l.why)).collect();
    let more = if list.len() > 5 { format!(" and {} more", list.len() - 5) } else { String::new() };
    format!("Changed, but a rewind cannot bring it back: {}{more}", some.join(", "))
}

pub async fn rewind(common: &Common, a: RewindArgs) -> Result<ExitCode> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let id = run::find(&backend, a.session).await?;
    let call = |method: &'static str, p: serde_json::Value| {
        let backend = &backend;
        async move { backend.call(method, p).await.map_err(|e| anyhow!("{}", e.message)) }
    };
    let Some(checkpoint) = a.checkpoint else {
        let log = call("events/read", json!({"session_id": id})).await?;
        let events = log["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value::<Event>(e.clone()).ok());
        let mut any = false;
        for e in events {
            let EventKind::CheckpointCreated { checkpoint_id, files, more, .. } = e.kind else { continue };
            if checkpoint_id.is_empty() {
                continue;
            }
            any = true;
            let rest = files.len() as u64 + more;
            let names: Vec<String> = files.iter().take(3).map(|f| clean(f)).collect();
            println!("{checkpoint_id}  {}  {}{}", e.ts, names.join(", "), if rest > 3 { format!(" and {} more", rest - 3) } else { String::new() });
        }
        if any {
            println!("\nEach line is a call and the files it changed. Go back to before one with: stewpot rewind {id} <checkpoint>");
        } else {
            println!("session {id} changed no files");
        }
        return Ok(ExitCode::SUCCESS);
    };
    let info: SessionInfo = serde_json::from_value(call("session/resume", json!({"session_id": id})).await?)?;
    let ask = |preview: bool| call("session/rewind", json!({"session_id": id, "checkpoint_id": checkpoint, "preview": preview, "overwrite": a.overwrite}));
    let r: SessionRewindResult = serde_json::from_value(ask(true).await?)?;
    show(&r, &info.workspace, "would be ");
    if a.preview {
        return Ok(ExitCode::SUCCESS);
    }
    if !a.yes {
        if !std::io::stdin().is_terminal() {
            bail!("nothing was changed; add --yes to go ahead without being asked");
        }
        eprint!("Go ahead? [y/N] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            println!("Nothing was changed.");
            return Ok(ExitCode::SUCCESS);
        }
        println!();
    }
    let r: SessionRewindResult = serde_json::from_value(ask(false).await?)?;
    if a.yes {
        println!();
    }
    show(&r, &info.workspace, "");
    println!("The conversation goes on in a new session: stewpot resume {}", r.session.session_id.0);
    if let Some(u) = &r.undo {
        println!("Undo this with: stewpot rewind {id} {u}");
    }
    Ok(ExitCode::SUCCESS)
}

fn show(r: &SessionRewindResult, workspace: &str, would: &str) {
    told(r, workspace, would).iter().for_each(|l| println!("{l}"));
}

/// What a rewind does, or `would` do, line by line.
pub fn told(r: &SessionRewindResult, workspace: &str, would: &str) -> Vec<String> {
    let mut out = vec![];
    let short = |p: &str| clean(p.strip_prefix(workspace).map_or(p, |s| s.trim_start_matches('/')));
    if r.changes.is_empty() {
        out.push(format!("No file {}.", if would.is_empty() { "was changed" } else { "would be changed" }));
    }
    for c in r.changes.iter().filter(|c| c.conflict.is_none()) {
        let what = match c.action {
            RewindAction::Create => "brought back",
            RewindAction::Replace => "restored",
            RewindAction::Remove => "removed",
        };
        out.push(format!("{would}{what}: {}", short(&c.path)));
    }
    for c in &r.changes {
        if let Some(why) = &c.conflict {
            out.push(format!("left as it is: {} ({})", short(&c.path), clean(why)));
        }
    }
    if r.changes.iter().any(|c| c.conflict.is_some()) {
        out.push("To restore such a file all the same, name it with --overwrite.".into());
    }
    if !r.left_out.is_empty() {
        out.push("Not covered, and perhaps changed:".into());
        for l in r.left_out.iter().take(20) {
            out.push(format!("  {} ({})", short(&l.path), clean(&l.why)));
        }
        if r.left_out.len() > 20 {
            out.push(format!("  and {} more", r.left_out.len() - 20));
        }
    }
    out
}
