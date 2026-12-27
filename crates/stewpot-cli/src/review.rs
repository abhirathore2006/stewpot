//! `stewpot review`: the changes of a session, and comments on them and commits of them (REV-1 to REV-8).

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use stewpot_core::CommitParams;
use stewpot_protocol::{ReviewComment, ReviewFile, ReviewResult, ReviewSide, RewindAction, SessionId};

use crate::copies::left_out;
use crate::tui::reveal;
use crate::{run, setup, Common};
use setup::Backend;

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
    /// Commit files as they are now. Shows them first, and asks. Only at a terminal.
    ///
    /// Hooks of the repository do not run, and the commit is not signed. What you have staged stays
    /// staged. Nothing is pushed.
    Commit {
        /// Session ID or name, or `last`.
        session: String,
        /// The files, whole.
        #[arg(required = true, value_name = "FILE")]
        file: Vec<String>,
        /// The message. Without it you are asked for one.
        #[arg(long, short)]
        message: Option<String>,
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
pub fn place(p: &str) -> (&str, Option<u32>) {
    match p.rsplit_once(':').and_then(|(f, l)| Some((f, l.parse().ok()?))) {
        Some((f, l)) if !f.is_empty() => (f, Some(l)),
        _ => (p, None),
    }
}

pub async fn review(common: &Common, a: ReviewArgs) -> Result<ExitCode> {
    let session = match a.cmd {
        Some(ReviewCmd::Send { session, text, opts }) => return run::send_review(common, session, text, opts).await,
        Some(ReviewCmd::Comment { ref session, .. } | ReviewCmd::Remove { ref session, .. } | ReviewCmd::Commit { ref session, .. }) => session.clone(),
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
            let Some(f) = r.files.first() else { bail!("{} is not in this review", reveal(path)) };
            let side = if old { ReviewSide::Old } else { ReviewSide::New };
            let c = call("review/comment", json!({"session_id": id, "path": f.path, "side": side, "line": line, "state": f.state, "text": text})).await?;
            show(&serde_json::from_value(c)?);
            println!("Not sent yet. Send all comments with: stewpot review send {id}");
        }
        Some(ReviewCmd::Remove { comment, .. }) => {
            call("review/uncomment", json!({"session_id": id, "comment_id": comment})).await?;
            println!("removed {}", reveal(&comment));
        }
        Some(ReviewCmd::Commit { file, message, .. }) => return commit(&b, id, file, message).await,
        _ => {
            let r: ReviewResult = serde_json::from_value(call("review/get", json!({"session_id": id, "files": a.file})).await?)?;
            if r.files.is_empty() {
                println!("Nothing that can be shown is changed.");
            }
            for f in &r.files {
                file(f);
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

fn file(f: &ReviewFile) {
    let what = match f.action {
        RewindAction::Create => "new",
        RewindAction::Replace => "changed",
        RewindAction::Remove => "removed",
    };
    println!("== {} ({what})", reveal(&f.path));
    if let Some(n) = &f.note {
        println!("Not only this session: {}", reveal(n));
    }
    print!("{}", lines(&f.diff));
}

/// The lines of a change, with what is hidden in them. A line end of Windows in a line that stays says
/// nothing, and in a file of such lines it would be at each.
pub fn lines(diff: &str) -> String {
    let end = |l: &str| l.strip_suffix("\r\n").filter(|_| l.starts_with(' ')).map(|l| format!("{l}\n"));
    diff.split_inclusive('\n').map(|l| reveal(&end(l).unwrap_or_else(|| l.into()))).collect()
}

/// Ask at the terminal. An empty line is no answer.
fn ask(question: &str) -> Result<String> {
    eprint!("{question} ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

async fn commit(b: &Backend, id: String, files: Vec<String>, message: Option<String>) -> Result<ExitCode> {
    let Backend::Local(engine, client) = b else { bail!("a commit is made on the computer that has the project, or in its web app") };
    let mut p = CommitParams { session_id: SessionId(id), files, message: message.unwrap_or_default(), ..Default::default() };
    let (e, c, q) = (engine.clone(), client.clone(), p.clone());
    let mut seen = tokio::task::spawn_blocking(move || e.commit_preview(&c, &q)).await?.map_err(|e| anyhow!("{}", e.message))?;
    seen.files.iter().for_each(file);
    left_out(&seen.left_out);
    if seen.files.is_empty() {
        bail!("none of these can be committed");
    }
    let first = if seen.first { " This is the first commit of the branch." } else { "" };
    println!("On the branch {}, by {}.{first} Hooks do not run, and the commit is not signed.", reveal(&seen.branch), reveal(&seen.author));
    seen.warnings.iter().for_each(|w| println!("Warning: {}", reveal(w)));
    // No option says yes: a person has to.
    if !std::io::stdin().is_terminal() {
        bail!("nothing was committed; this asks a person, so run it at a terminal");
    }
    if p.message.trim().is_empty() {
        p.message = ask(&format!("Message [{}]:", reveal(&seen.message)))?;
        if p.message.is_empty() {
            p.message = seen.message.clone();
        }
        // What it holds was not looked at before.
        let (e, c, q) = (engine.clone(), client.clone(), p.clone());
        let again = tokio::task::spawn_blocking(move || e.commit_preview(&c, &q)).await?.map_err(|e| anyhow!("{}", e.message))?;
        if again.state != seen.state {
            bail!("something changed since this was shown; look at it again");
        }
        again.warnings.iter().filter(|w| !seen.warnings.contains(w)).for_each(|w| println!("Warning: {}", reveal(w)));
        seen = again;
    }
    let question = if seen.warnings.is_empty() { "Commit? [y/N]" } else { "Commit it all the same? [y/N]" };
    if !matches!(ask(question)?.as_str(), "y" | "Y" | "yes") {
        println!("Nothing was committed.");
        return Ok(ExitCode::SUCCESS);
    }
    (p.state, p.confirmed) = (seen.state, true);
    let (e, c) = (engine.clone(), client.clone());
    let done = tokio::task::spawn_blocking(move || e.commit(&c, &p)).await?.map_err(|e| anyhow!("{}", e.message))?;
    println!("committed {} on {}", done.commit, reveal(&done.branch));
    if let Some(p) = &done.problem {
        println!("{}", reveal(p));
    }
    if let Some(c) = &done.careful {
        println!("{}", reveal(c));
    }
    if !done.commands.is_empty() {
        println!("Stewpot does not push. To do it yourself, with your own sign-in and hooks, to {}:", reveal(done.to.as_deref().unwrap_or("origin")));
        done.commands.iter().for_each(|c| println!("  {}", reveal(c)));
    }
    Ok(ExitCode::SUCCESS)
}

fn show(c: &ReviewComment) {
    let line = c.line.map(|l| format!(":{l}")).unwrap_or_default();
    let side = if c.side == ReviewSide::Old && c.line.is_some() { " (before the change)" } else { "" };
    println!("{}  {}{line}{side}", c.comment_id, reveal(&c.path));
    if let Some(q) = &c.quote {
        println!("    > {}", reveal(q));
    }
    if c.outdated {
        println!("    The file changed since, so this line may be somewhere else now, or gone.");
    }
    reveal(&c.text).lines().for_each(|l| println!("    {l}"));
}

#[cfg(test)]
mod tests {
    use super::{lines, place};

    #[test]
    fn hidden_characters_are_shown_where_something_changes() {
        assert_eq!(lines(" a\r\n-b\n+b\r\n c\rd\r\n"), " a\n-b\n+b<d>\n c<d>d\n");
    }

    #[test]
    fn a_line_comes_after_the_last_colon() {
        assert_eq!(place("src/a.rs:42"), ("src/a.rs", Some(42)));
        assert_eq!(place("a:b:7"), ("a:b", Some(7)));
        assert_eq!((place("a.rs"), place("a:b"), place(":3")), (("a.rs", None), ("a:b", None), (":3", None)));
    }
}
