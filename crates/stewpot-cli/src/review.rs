//! `stewpot review`: the changes of a session, comments on them, commits of them, and where those go
//! (REV-1 to REV-14).

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use stewpot_core::{CheckState, CommitParams, PullState, PushParams};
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
    /// Push the branch of the project. Shows where to and which commits first, and asks. Only at a terminal.
    ///
    /// It goes with your own sign-in for Git. Never by force, and never to the branch that others start from.
    Push {
        /// Session ID or name, or `last`.
        #[arg(default_value = "last")]
        session: String,
    },
    /// Push the branch and open a pull request at GitHub, with its program gh. Shows it first, and asks.
    Pr {
        /// Session ID or name, or `last`.
        #[arg(default_value = "last")]
        session: String,
        /// The title. Without it you are asked for one.
        #[arg(long)]
        title: Option<String>,
        /// The text. Without it, it is what the commits say.
        #[arg(long)]
        text: Option<String>,
        /// The branch it is for. Without it, the one that others start from.
        #[arg(long, value_name = "BRANCH")]
        base: Option<String>,
        /// Open it as a draft.
        #[arg(long)]
        draft: bool,
    },
    /// Show the pull request of the branch and its checks. Only at a terminal.
    Checks {
        /// Session ID or name, or `last`.
        #[arg(default_value = "last")]
        session: String,
        /// Give the agent the checks that failed, with these words of yours, and show what it does.
        #[arg(long, value_name = "WORDS")]
        send: Option<String>,
        #[command(flatten)]
        opts: run::TurnOpts,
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

/// Said where the project is on another computer.
pub const NOT_HERE: &str = "this is done on the computer that has the project, or in its web app";

pub async fn review(common: &Common, a: ReviewArgs) -> Result<ExitCode> {
    // The user's own sign-in is used, so a person has to be there, before anything is asked.
    if matches!(a.cmd, Some(ReviewCmd::Push { .. } | ReviewCmd::Pr { .. } | ReviewCmd::Checks { .. })) {
        if common.remote().is_some() {
            bail!("{NOT_HERE}");
        }
        if !std::io::stdin().is_terminal() {
            bail!("nothing was done; this uses your own sign-in and asks a person, so run it at a terminal");
        }
    }
    let session = match a.cmd {
        Some(ReviewCmd::Send { session, text, opts }) => return run::send_review(common, session, run::Give::Comments(text), opts).await,
        Some(ReviewCmd::Checks { session, send: Some(text), opts }) => return run::send_review(common, session, run::Give::Checks(text), opts).await,
        Some(ReviewCmd::Push { ref session } | ReviewCmd::Pr { ref session, .. } | ReviewCmd::Checks { ref session, .. }) => session.clone(),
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
        Some(ReviewCmd::Push { .. }) => return push(&b, PushParams { session_id: SessionId(id), ..Default::default() }).await,
        Some(ReviewCmd::Pr { title, text, base, draft, .. }) => {
            let p = PushParams { session_id: SessionId(id), pull: true, base, title: title.unwrap_or_default(), text: text.unwrap_or_default(), draft, ..Default::default() };
            return push(&b, p).await;
        }
        Some(ReviewCmd::Checks { opts, .. }) => return checks(&b, id, opts.json).await,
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
    if done.can_push {
        println!("Push it with: stewpot review push{}", if done.can_pull { ", or open a pull request with: stewpot review pr" } else { "" });
    }
    if !done.commands.is_empty() {
        println!("To push it yourself, with your own sign-in and hooks, to {}:", reveal(done.to.as_deref().unwrap_or("origin")));
        done.commands.iter().for_each(|c| println!("  {}", reveal(c)));
    }
    Ok(ExitCode::SUCCESS)
}

/// Show what would go where, and do it after a yes.
async fn push(b: &Backend, mut p: PushParams) -> Result<ExitCode> {
    let Backend::Local(engine, client) = b else { bail!("{NOT_HERE}") };
    let look = |p: &PushParams| {
        let (e, c, q) = (engine.clone(), client.clone(), p.clone());
        async move { tokio::task::spawn_blocking(move || e.push_preview(&c, &q)).await?.map_err(|e| anyhow!("{}", e.message)) }
    };
    eprintln!("Asking the server…");
    let mut seen = look(&p).await?;
    let new = if seen.new { ", which is new there" } else { "" };
    println!("To {} on {} ({})", reveal(&seen.repository), reveal(&seen.server), reveal(&seen.address));
    println!("Branch {}{new}", reveal(&seen.branch));
    match seen.commits.len() {
        0 => println!("Its commits are all there already."),
        n => println!("{n} {} that it does not have:", if n == 1 { "commit" } else { "commits" }),
    }
    seen.commits.iter().for_each(|c| println!("  {}  {}  by {}", c.commit.get(..10).unwrap_or(&c.commit), reveal(&c.subject), reveal(&c.author)));
    println!("With your own sign-in, by {}. Hooks do not run, and nothing is forced.", reveal(&seen.programs.join(" and ")));
    if p.pull {
        let n = seen.in_pull;
        println!("Then a pull request {} for {}, with {n} {}.", if p.draft { "as a draft" } else { "that is ready for review" }, reveal(&seen.base), if n == 1 { "commit" } else { "commits" });
        if p.title.trim().is_empty() {
            p.title = ask(&format!("Title [{}]:", reveal(&seen.title)))?;
        }
        if p.title.is_empty() {
            p.title = seen.title.clone();
        }
        if p.text.trim().is_empty() {
            p.text = seen.text.clone();
        }
        println!("Title: {}\nText:", reveal(&p.title));
        reveal(&p.text).lines().for_each(|l| println!("  {l}"));
        // What title and text hold was not looked at before.
        let again = look(&p).await?;
        if again.state != seen.state {
            bail!("something changed since this was shown; look at it again");
        }
        seen = again;
    }
    seen.warnings.iter().for_each(|w| println!("Warning: {}", reveal(w)));
    let what = if p.pull { "Push and open it" } else { "Push" };
    let question = if seen.warnings.is_empty() { format!("{what}? [y/N]") } else { format!("{what} all the same? [y/N]") };
    if !matches!(ask(&question)?.as_str(), "y" | "Y" | "yes") {
        println!("Nothing was pushed.");
        return Ok(ExitCode::SUCCESS);
    }
    (p.state, p.confirmed) = (seen.state, true);
    let (e, c) = (engine.clone(), client.clone());
    let done = tokio::task::spawn_blocking(move || e.push(&c, &p)).await?.map_err(|e| anyhow!("{}", e.message))?;
    if done.commits > 0 {
        println!("pushed {} to {} on {}", done.commit, reveal(&done.branch), reveal(&done.to));
    }
    if let Some(o) = &done.pull {
        println!("opened pull request {}: {}", o.number, reveal(o.link.as_deref().unwrap_or(&o.title)));
        println!("See its checks with: stewpot review checks");
    } else if let Some(l) = &done.link {
        println!("The server says: {}", reveal(l));
    }
    if let Some(p) = &done.problem {
        eprintln!("{}", reveal(p));
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

async fn checks(b: &Backend, id: String, json: bool) -> Result<ExitCode> {
    let Backend::Local(engine, client) = b else { bail!("{NOT_HERE}") };
    let (e, c, s) = (engine.clone(), client.clone(), SessionId(id));
    let seen = tokio::task::spawn_blocking(move || e.pull_checks(&c, &s)).await?.map_err(|e| anyhow!("{}", e.message))?;
    match json {
        true => println!("{}", serde_json::to_string(&seen)?),
        false => print!("{}", state(&seen)),
    }
    Ok(ExitCode::SUCCESS)
}

/// A pull request and its checks as lines.
fn state(s: &PullState) -> String {
    let link = |l: &Option<String>| l.as_ref().map(|l| format!("  {}", reveal(l))).unwrap_or_default();
    let Some(p) = &s.pull else { return format!("There is no pull request for {} on {}/{}.\n", reveal(&s.branch), reveal(&s.server), reveal(&s.repository)) };
    let mut out = format!("{} {} ({}), {} into {}{}\n", p.number, reveal(&p.title), reveal(&p.state), reveal(&p.branch), reveal(&p.base), link(&p.link));
    if s.other {
        out += "The branch here has another commit than the pull request.\n";
    }
    if s.checks.is_empty() {
        out += "It has no checks yet.\n";
    }
    for c in &s.checks {
        let word = match c.state {
            CheckState::Failed => "failed",
            CheckState::Running => "running",
            CheckState::Cancelled => "cancelled",
            CheckState::Passed => "passed",
            CheckState::Skipped => "skipped",
        };
        out += &format!("  {word:<9}  {}{}\n", reveal(&c.name), link(&c.link));
    }
    if s.more {
        out += "There are more checks than these.\n";
    }
    if s.checks.iter().any(|c| c.state == CheckState::Failed) {
        out += "Give the agent those that failed with: stewpot review checks --send \"Please fix these\"\n";
    }
    out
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
