//! `stewpot attempts`: one task for several models or external agents, side by side (ATM-1 to ATM-8).

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use stewpot_protocol::{checks_told, AttemptDiffResult, AttemptFile, AttemptInfo, AttemptListResult, AttemptResult, AttemptsInfo, CopyDiffResult, Mode, RewindAction, SessionState};

use crate::attach::Reader;
use crate::copies::{self, go_ahead, left_out, CopiesCmd};
use crate::replay::dollars;
use crate::run::{follow_attempts, parse_mode};
use crate::setup::{Backend, Patience};
use crate::tui::{clean, fit};
use crate::usage::short;
use crate::Common;

/// Names in one call of `attempt/diff`.
const FILES: usize = 200;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct AttemptsArgs {
    #[command(subcommand)]
    cmd: Option<AttemptsCmd>,
    /// The task. Without one, the attempts of this folder are listed.
    task: Vec<String>,
    /// Who makes an attempt: a model as provider/model, or external/NAME for an external agent. Give two
    /// to six; the same one can be there more than once.
    #[arg(long, value_name = "MODEL")]
    model: Vec<String>,
    /// Permission mode of all of them: plan, manual, auto or dangerous (default: from config, or manual).
    #[arg(long, short, value_parser = parse_mode)]
    mode: Option<Mode>,
    /// Workspace folder (default: the current directory).
    #[arg(long, short = 'C')]
    workspace: Option<PathBuf>,
    /// Stop each attempt after this many tokens.
    #[arg(long)]
    max_tokens: Option<u64>,
    /// Stop each attempt after this much spend, in USD.
    #[arg(long)]
    max_cost: Option<f64>,
    /// Send a picture or a PDF along. May be repeated.
    #[arg(long = "file", short = 'f', value_name = "PATH")]
    files: Vec<PathBuf>,
    /// Answer every approval request with "allow once". The deny list still applies.
    #[arg(long)]
    approve_all: bool,
    /// Accept running auto or dangerous mode without a sandbox.
    #[arg(long)]
    acknowledge_no_sandbox: bool,
    /// Start them on the computer that --remote names, and leave.
    #[arg(long)]
    detach: bool,
    /// Print the comparison as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum AttemptsCmd {
    /// List the tasks with several attempts in this folder (the default), or in all folders.
    List {
        /// Those of every folder.
        #[arg(long)]
        all: bool,
    },
    /// Show the attempts at a task side by side.
    Show {
        /// Their ID, or `last` for the latest ones in this folder.
        id: String,
        /// Print the comparison as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show what an attempt changed since the start, or how it differs from another one.
    Diff {
        /// Their ID, or `last`.
        id: String,
        /// Number of the attempt.
        attempt: u32,
        /// Number of another one to compare it with.
        against: Option<u32>,
        /// Only this file. Repeat for more.
        #[arg(long, value_name = "FILE")]
        file: Vec<String>,
    },
    /// Stop attempts that still work.
    Stop {
        /// Their ID, or `last`.
        id: String,
        /// Numbers of the attempts. Without any, all are stopped.
        attempt: Vec<u32>,
    },
    /// Bring the changes of an attempt back into the project. Shows them first, and asks.
    Keep {
        /// Their ID, or `last`.
        id: String,
        /// Number of the attempt.
        attempt: u32,
        /// Only this file. Repeat for more.
        #[arg(long, value_name = "FILE")]
        file: Vec<String>,
        /// Replace this file although it was changed in the project too. Repeat for more.
        #[arg(long, value_name = "FILE")]
        overwrite: Vec<String>,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
    /// Throw the copies of attempts away. Shows what is lost first, and asks.
    Discard {
        /// Their ID, or `last`.
        id: String,
        /// Numbers of the attempts.
        #[arg(required_unless_present = "but")]
        attempt: Vec<u32>,
        /// All but this one.
        #[arg(long, value_name = "ATTEMPT", conflicts_with = "attempt")]
        but: Option<u32>,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
}

async fn call<T: serde::de::DeserializeOwned>(b: &Backend, method: &'static str, p: Value) -> Result<T> {
    Ok(serde_json::from_value(b.call(method, p).await.map_err(|e| anyhow!("{}", clean(&e.message)))?)?)
}

/// The usual folder, if there is one.
fn here(b: &Backend) -> Result<Option<String>> {
    Ok(match b.remote() {
        Some(r) => r.folder().map(str::to_string),
        None => Some(b.folder(None)?),
    })
}

async fn list(b: &Backend, all: bool) -> Result<Vec<AttemptsInfo>> {
    let folder = if all { None } else { here(b)? };
    Ok(call::<AttemptListResult>(b, "attempt/list", json!({"workspace": folder})).await?.tasks)
}

async fn get(b: &Backend, id: &str) -> Result<AttemptsInfo> {
    let id = match id {
        "last" => list(b, false).await?.into_iter().next().map(|t| t.attempts_id).ok_or_else(|| anyhow!("no task in this folder has several attempts yet"))?,
        id => id.to_string(),
    };
    call(b, "attempt/get", json!({"attempts_id": id})).await
}

fn nth(all: &AttemptsInfo, n: u32) -> Result<&AttemptInfo> {
    all.attempts.iter().find(|a| a.nth == n).ok_or_else(|| {
        let there: Vec<_> = all.attempts.iter().map(|a| a.nth.to_string()).collect();
        anyhow!("there is no attempt {n}; there are {}", there.join(", "))
    })
}

fn copy_of(a: &AttemptInfo) -> Result<String> {
    a.session.copy.as_ref().map(|c| c.copy_id.clone()).ok_or_else(|| anyhow!("attempt {} has no copy of the project", a.nth))
}

/// How a turn ended, in words.
pub fn ended(reason: &str) -> String {
    match reason {
        "end_turn" => "is done".into(),
        "interrupted" => "was stopped".into(),
        "budget" => "reached its limit".into(),
        r => format!("ended: {}", clean(r)),
    }
}

fn state(a: &AttemptInfo) -> String {
    match (&a.problem, a.session.state) {
        (Some(p), _) => format!("did not begin: {}", clean(p)),
        (_, SessionState::Running) => "works".into(),
        (_, SessionState::Waiting) => "waits for you".into(),
        _ => a.result.as_ref().and_then(|r| r.ended.as_deref()).map_or("did not begin".into(), ended),
    }
}

fn lines(f: &AttemptFile) -> String {
    f.added.zip(f.removed).map(|(a, r)| format!(" +{a} -{r}")).unwrap_or_default()
}

fn action(f: &AttemptFile) -> &'static str {
    match f.action {
        RewindAction::Create => "new",
        RewindAction::Replace => "changed",
        RewindAction::Remove => "gone",
    }
}

fn result(r: &AttemptResult) {
    let f = &r.figures;
    let more = if r.unpriced > 0 && f.usage.cost_usd.is_some() { format!(" and {} whose cost is not known", stewpot_core::plural(r.unpriced as usize, "call")) } else { String::new() };
    println!("   {:.1} s, {} tokens, {}{more}, {}", f.duration_ms as f64 / 1000.0, short(f.usage.total_tokens()), dollars(f.usage.cost_usd), stewpot_core::plural(f.calls as usize, "call"));
    if !r.checks.is_empty() || r.not_checked.is_some() {
        println!("   {}", clean(&checks_told(&r.checks, r.not_checked.as_deref(), &r.check_definitions)));
    }
    match &r.files_problem {
        Some(p) => println!("   Its changes are not known: {}", clean(p)),
        None => {
            let sum = |n: fn(&AttemptFile) -> Option<u32>| r.files.iter().filter_map(n).sum::<u32>();
            println!("   {} changed, +{} -{}{}", stewpot_core::plural(r.changed as usize, "file"), sum(|f| f.added), sum(|f| f.removed), if r.commits { ", and commits" } else { "" });
            r.files.iter().take(10).for_each(|f| println!("     {:7} {}{}", action(f), clean(&f.path), lines(f)));
            if r.changed > 10 {
                println!("     and {} more", r.changed - 10);
            }
        }
    }
    if r.brought_back > 0 {
        println!("   {} of it brought back into the project", stewpot_core::plural(r.brought_back as usize, "file"));
    }
    if !f.answer.is_empty() {
        println!("   {}", fit(&clean(&f.answer).split_whitespace().collect::<Vec<_>>().join(" "), 300));
    }
}

fn show(all: &AttemptsInfo) {
    println!("{}  {}  {}", all.attempts_id, all.created_at, clean(&all.workspace));
    if let Some(t) = &all.task {
        println!("{}", fit(&clean(t).split_whitespace().collect::<Vec<_>>().join(" "), 300));
    }
    for a in &all.attempts {
        println!("\n{}  {}  {}", a.nth, clean(&a.model), state(a));
        if let Some(r) = &a.result {
            result(r);
        }
        println!("   session {}", a.session.session_id.0);
    }
    let gone = all.count as usize - all.attempts.len().min(all.count as usize);
    if gone > 0 {
        println!("\n{gone} of {} attempts are not here any more.", all.count);
    }
}

fn hints(id: &str) {
    println!("\nLook at one:       stewpot attempts diff {id} 1\nCompare two:       stewpot attempts diff {id} 1 2\nGo on with one:    stewpot resume SESSION\nKeep one:          stewpot attempts keep {id} 1\nThrow others away: stewpot attempts discard {id} --but 1");
}

async fn diff(b: &Backend, all: &AttemptsInfo, attempt: u32, against: Option<u32>, file: Vec<String>) -> Result<()> {
    let id = |n: u32| nth(all, n).map(|a| a.session.session_id.clone());
    let (one, other) = (id(attempt)?, against.map(id).transpose()?);
    let ask = |files: &[String]| call::<AttemptDiffResult>(b, "attempt/diff", json!({"attempts_id": all.attempts_id, "session_id": one, "against": other, "files": files}));
    let mut names = file;
    if names.is_empty() {
        let r = ask(&[]).await?;
        if r.files.is_empty() {
            println!("Nothing differs.");
        }
        if r.more > 0 {
            println!("{} more files differ than are shown.", r.more);
        }
        left_out(&r.left_out);
        names = r.files.into_iter().map(|f| f.path).collect();
    }
    for some in names.chunks(FILES) {
        for f in ask(some).await?.files {
            println!("== {}{}\n{}", clean(&f.path), lines(&f), clean(f.diff.as_deref().unwrap_or_default()));
        }
    }
    Ok(())
}

async fn discard(b: &Backend, all: &AttemptsInfo, which: Vec<u32>, yes: bool) -> Result<()> {
    let look = |copy: String| async move { call::<CopyDiffResult>(b, "copy/diff", json!({"copy_id": copy})).await };
    let mut going = vec![];
    for n in which {
        let a = nth(all, n)?;
        // One that is gone already is no reason to keep the others.
        if a.result.as_ref().is_some_and(|r| r.files_problem.is_some()) {
            println!("{n}  {}  {}", clean(&a.model), clean(a.result.as_ref().and_then(|r| r.files_problem.as_deref()).unwrap_or_default()));
            continue;
        }
        let copy = copy_of(a)?;
        let d = look(copy.clone()).await?;
        println!("{n}  {}  {} changed files not brought back{}", clean(&a.model), d.changes.len(), if d.copy.commits { ", and commits" } else { "" });
        d.changes.iter().take(20).for_each(|c| println!("     {}", clean(&c.path)));
        if d.changes.len() > 20 {
            println!("     and {} more", d.changes.len() - 20);
        }
        left_out(&d.left_out);
        going.push((n, copy, d));
    }
    if going.is_empty() {
        println!("Nothing is left to throw away.");
        return Ok(());
    }
    println!("This work is then gone. The sessions stay.");
    if !go_ahead(yes)? {
        return Ok(());
    }
    for (n, copy, seen) in going {
        // Somebody may have gone on with it while the question was open.
        let now = look(copy.clone()).await?;
        if now.changes != seen.changes || now.copy.commits != seen.copy.commits || now.left_out != seen.left_out {
            bail!("attempt {n} changed meanwhile, so its copy was kept");
        }
        call::<Value>(b, "copy/discard", json!({"copy_id": copy, "unmerged": seen.copy.unmerged})).await?;
        println!("threw away the copy of attempt {n}");
    }
    Ok(())
}

pub async fn attempts(common: &Common, a: AttemptsArgs) -> Result<ExitCode> {
    if a.cmd.is_none() && (!a.task.is_empty() || !a.model.is_empty()) {
        return start(common, a).await;
    }
    let b = Backend::open(common, Patience::Waiting).await?.0;
    match a.cmd.unwrap_or(AttemptsCmd::List { all: false }) {
        AttemptsCmd::List { all } => {
            let l = list(&b, all).await?;
            if l.is_empty() {
                println!("no task {}has several attempts; start some with: stewpot attempts \"the task\" --model a/b --model c/d", if all { "" } else { "in this folder " });
            }
            for t in l {
                println!("{}  {}  {}\n    {}", t.attempts_id, t.created_at, clean(&t.workspace), fit(&clean(t.task.as_deref().unwrap_or_default()), 120));
                t.attempts.iter().for_each(|a| println!("    {}  {}  {}", a.nth, clean(&a.model), format!("{:?}", a.session.state).to_lowercase()));
            }
        }
        AttemptsCmd::Show { id, json } => {
            let all = get(&b, &id).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            } else {
                show(&all);
                hints(&all.attempts_id);
            }
        }
        AttemptsCmd::Diff { id, attempt, against, file } => diff(&b, &get(&b, &id).await?, attempt, against, file).await?,
        AttemptsCmd::Stop { id, attempt } => {
            let all = get(&b, &id).await?;
            let which = if attempt.is_empty() { all.attempts.iter().collect() } else { attempt.iter().map(|n| nth(&all, *n)).collect::<Result<Vec<_>>>()? };
            for a in which {
                if matches!(a.session.state, SessionState::Running | SessionState::Waiting) {
                    call::<Value>(&b, "turn/interrupt", json!({"session_id": a.session.session_id})).await?;
                    println!("stopped attempt {}", a.nth);
                } else {
                    println!("attempt {} does not work now", a.nth);
                }
            }
        }
        AttemptsCmd::Keep { id, attempt, file, overwrite, yes } => {
            let all = get(&b, &id).await?;
            let copy = copy_of(nth(&all, attempt)?)?;
            b.shutdown().await;
            // The same way as for any copy: what would happen, conflicts, and a question.
            let code = copies::copies(common, Some(CopiesCmd::Apply { copy: Some(copy), file, overwrite, preview: false, yes })).await?;
            if all.attempts.len() > 1 {
                println!("Throw the others away with: stewpot attempts discard {} --but {attempt}", all.attempts_id);
            }
            return Ok(code);
        }
        AttemptsCmd::Discard { id, attempt, but, yes } => {
            let all = get(&b, &id).await?;
            let which = match but {
                Some(n) => {
                    nth(&all, n)?;
                    all.attempts.iter().map(|a| a.nth).filter(|m| *m != n).collect()
                }
                None => attempt,
            };
            discard(&b, &all, which, yes).await?;
        }
    }
    b.shutdown().await;
    Ok(ExitCode::SUCCESS)
}

async fn start(common: &Common, a: AttemptsArgs) -> Result<ExitCode> {
    let task = a.task.join(" ");
    if a.model.len() < 2 || task.trim().is_empty() {
        bail!("give a task and at least two models, such as: stewpot attempts \"the task\" --model a/b --model c/d");
    }
    if a.detach && common.remote().is_none() {
        bail!("without --remote the attempts work in this program, so it cannot leave them");
    }
    let (b, rx) = Backend::open(common, Patience::Waiting).await?;
    let workspace = b.folder(a.workspace.as_deref())?;
    let files = Reader::new(common, b.remote().is_none().then_some(workspace.as_str()))?.read_all(&a.files)?;
    let mut session = json!({
        "workspace": workspace, "config_sources": [{"kind": "user"}, {"kind": "project"}], "acknowledge_no_sandbox": a.acknowledge_no_sandbox,
        "budgets": {"max_tokens": a.max_tokens, "max_cost_usd": a.max_cost},
    });
    if let Some(m) = a.mode {
        session["mode"] = json!(m);
    }
    let who: Vec<Value> = a.model.iter().map(|m| json!({"model": m})).collect();
    let mut all: AttemptsInfo = call(&b, "attempt/start", json!({"session": session, "text": task, "attachments": files, "attempts": who})).await?;
    for f in all.attempts.iter().filter(|f| f.problem.is_some()) {
        eprintln!("[{} {}] {}", f.nth, clean(&f.model), state(f));
    }
    eprintln!("{} attempts: {}", all.attempts.len(), all.attempts_id);
    if !a.detach {
        follow_attempts(common, b.clone(), rx, &all, a.approve_all, a.json).await?;
        all = get(&b, &all.attempts_id).await?;
    }
    if a.json {
        println!("{}", serde_json::to_string_pretty(&all)?);
    } else if a.detach {
        println!("They work now. See them with: stewpot attempts show {}", all.attempts_id);
    } else {
        println!();
        show(&all);
        hints(&all.attempts_id);
    }
    b.shutdown().await;
    let one = a.detach || all.attempts.iter().any(|a| a.result.as_ref().is_some_and(|r| r.ended.as_deref() == Some("end_turn")));
    Ok(if one { ExitCode::SUCCESS } else { ExitCode::from(2) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names of files and answers are made by models: they are no lines and no commands of the terminal.
    #[test]
    fn a_change_is_one_line() {
        let f = AttemptFile { path: "a\u{1b}[2Jb".into(), action: RewindAction::Create, added: Some(3), removed: Some(0), diff: None };
        assert_eq!(format!("{} {}{}", action(&f), clean(&f.path).contains('\u{1b}'), lines(&f)), "new false +3 -0");
        assert_eq!((ended("end_turn").as_str(), ended("x\u{1b}[2J").contains('\u{1b}')), ("is done", false));
    }
}
