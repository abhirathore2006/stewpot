//! `stewpot review`: the changes of a session, and comments on them (REV-1 to REV-5).

use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use stewpot_protocol::{ReviewComment, ReviewResult, ReviewSide, RewindAction};

use crate::copies::left_out;
use crate::tui::clean;
use crate::{run, setup, Common};

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ReviewArgs {
    #[command(subcommand)]
    cmd: Option<ReviewCmd>,
    /// Session ID or name, or `last` for the latest one in this folder.
    #[arg(default_value = "last")]
    session: String,
    /// Only this file. Repeat for more.
    #[arg(long, value_name = "FILE")]
    file: Vec<String>,
}

#[derive(Subcommand)]
enum ReviewCmd {
    /// Comment on a line, or on a file. The agent gets nothing before `stewpot review send`.
    Comment {
        /// Session ID or name, or `last`.
        session: String,
        /// The file, and the line in it as it is now, such as `src/main.rs:42`.
        #[arg(value_name = "FILE[:LINE]")]
        place: String,
        /// What you want to say.
        text: String,
        /// The line is in the file as it was before the change.
        #[arg(long)]
        old: bool,
    },
    /// Remove a comment that was not sent yet.
    Remove {
        /// Session ID or name, or `last`.
        session: String,
        /// Comment ID.
        comment: String,
    },
    /// Give the agent all comments as one message, and show what it does.
    Send {
        /// Session ID or name, or `last`.
        session: String,
        /// Something to say before the comments.
        text: Option<String>,
        #[command(flatten)]
        opts: run::TurnOpts,
    },
}

/// The file and the line, as in `a:1`. A colon can be in the name of a file too.
fn place(p: &str) -> (&str, Option<u32>) {
    match p.rsplit_once(':').and_then(|(f, l)| Some((f, l.parse().ok()?))) {
        Some((f, l)) if !f.is_empty() => (f, Some(l)),
        _ => (p, None),
    }
}

pub async fn review(common: &Common, a: ReviewArgs) -> Result<ExitCode> {
    let session = match a.cmd {
        Some(ReviewCmd::Send { session, text, opts }) => return run::send_review(common, session, text, opts).await,
        Some(ReviewCmd::Comment { ref session, .. } | ReviewCmd::Remove { ref session, .. }) => session.clone(),
        None => a.session,
    };
    let b = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let id = run::find(&b, session).await?;
    let call = |method: &'static str, p: Value| {
        let b = &b;
        async move { b.call(method, p).await.map_err(|e| anyhow!("{}", e.message)) }
    };
    match a.cmd {
        Some(ReviewCmd::Comment { place: p, text, old, .. }) => {
            let (path, line) = place(&p);
            let r: ReviewResult = serde_json::from_value(call("review/get", json!({"session_id": id, "files": [path]})).await?)?;
            let Some(f) = r.files.first() else { bail!("{} is not in this review", clean(path)) };
            let side = if old { ReviewSide::Old } else { ReviewSide::New };
            let c = call("review/comment", json!({"session_id": id, "path": f.path, "side": side, "line": line, "state": f.state, "text": text})).await?;
            show(&serde_json::from_value(c)?);
            println!("Not sent yet. Send all comments with: stewpot review send {id}");
        }
        Some(ReviewCmd::Remove { comment, .. }) => {
            call("review/uncomment", json!({"session_id": id, "comment_id": comment})).await?;
            println!("removed {}", clean(&comment));
        }
        _ => {
            let r: ReviewResult = serde_json::from_value(call("review/get", json!({"session_id": id, "files": a.file})).await?)?;
            if r.files.is_empty() {
                println!("Nothing that can be shown is changed.");
            }
            for f in &r.files {
                let what = match f.action {
                    RewindAction::Create => "new",
                    RewindAction::Replace => "changed",
                    RewindAction::Remove => "removed",
                };
                println!("== {} ({what})", clean(&f.path));
                if let Some(n) = &f.note {
                    println!("Not only this session: {}", clean(n));
                }
                print!("{}", clean(&f.diff));
            }
            left_out(&r.left_out);
            if !r.comments.is_empty() {
                println!("\nComments not sent yet:");
                r.comments.iter().for_each(show);
                println!("Send them with: stewpot review send {id}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn show(c: &ReviewComment) {
    let line = c.line.map(|l| format!(":{l}")).unwrap_or_default();
    let side = if c.side == ReviewSide::Old && c.line.is_some() { " (before the change)" } else { "" };
    println!("{}  {}{line}{side}", c.comment_id, clean(&c.path));
    if let Some(q) = &c.quote {
        println!("    > {}", clean(q));
    }
    if c.outdated {
        println!("    The file changed since, so this line may be somewhere else now, or gone.");
    }
    clean(&c.text).lines().for_each(|l| println!("    {l}"));
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn a_line_comes_after_the_last_colon() {
        assert_eq!(place("src/a.rs:42"), ("src/a.rs", Some(42)));
        assert_eq!(place("a:b:7"), ("a:b", Some(7)));
        assert_eq!((place("a.rs"), place("a:b"), place(":3")), (("a.rs", None), ("a:b", None), (":3", None)));
    }
}
