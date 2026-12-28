//! `stewpot board`: the tasks of a project in columns, and the queue that starts them.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use stewpot_protocol::{BoardInfo, BoardListResult, Mode, SharedTask, TaskColumn};

use crate::setup::{Backend, Patience};
use crate::team::one_line;
use crate::tui::{clean, count};
use crate::{run, Common};

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct BoardArgs {
    /// Project (default: the current directory).
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// Show how many tasks each project has.
    #[arg(long, conflicts_with = "workspace")]
    all: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    cmd: Option<BoardCmd>,
}

#[derive(Subcommand)]
enum BoardCmd {
    /// Add a task to the queue. It starts by itself when picking up is on and there is room.
    Add(AddArgs),
    /// Start tasks from the queue by themselves, or go on after a pause.
    On(Where),
    /// Start nothing more. What works goes on.
    Off(Where),
    /// Set the limits of a board. What you leave out stays.
    Set(SetArgs),
    /// Put a task in the queue, or somewhere else in it. One that ended starts over in a new session.
    Queue {
        /// Task, such as t7.
        id: String,
        /// The task it comes before. Without it, it is last.
        #[arg(long, value_name = "ID")]
        before: Option<String>,
    },
    /// Take a task out of the queue, back to the ideas.
    Ideas {
        /// Task.
        id: String,
    },
    /// Accept a task as done.
    Done {
        /// Task.
        id: String,
        /// Also when its session changed files that were not brought back into the project.
        #[arg(long)]
        without_changes: bool,
    },
    /// Remove a task that nothing works on.
    Remove {
        /// Task.
        id: String,
    },
}

#[derive(Args)]
struct Where {
    /// Project (default: the current directory).
    #[arg(long)]
    workspace: Option<PathBuf>,
}

#[derive(Args)]
struct AddArgs {
    /// What is to be done, in a line.
    title: String,
    /// What the agent needs to know. It cannot see this conversation or your screen.
    #[arg(long, default_value = "")]
    details: String,
    /// Task that must be done first (repeatable).
    #[arg(long, value_name = "ID")]
    after: Vec<String>,
    /// File or folder that it is about, from the project's root (repeatable). Tasks about the same ones do not work side by side.
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<String>,
    /// Model, or external/NAME. By default that of the board.
    #[arg(long)]
    model: Option<String>,
    /// Mode, if it is to be stricter than that of the board.
    #[arg(long, value_parser = run::parse_mode)]
    mode: Option<Mode>,
    /// Most US dollars that it may cost.
    #[arg(long)]
    max_cost: Option<f64>,
    /// Most tokens that it may use.
    #[arg(long)]
    max_tokens: Option<u64>,
    /// Only write it down as an idea.
    #[arg(long)]
    idea: bool,
    #[command(flatten)]
    at: Where,
}

#[derive(Args)]
struct SetArgs {
    /// How many tasks may work at once.
    #[arg(long)]
    slots: Option<u32>,
    /// How many may wait for your review before nothing new starts.
    #[arg(long)]
    review: Option<u32>,
    /// Model of its sessions, or external/NAME. Empty for the usual one.
    #[arg(long)]
    model: Option<String>,
    /// Mode of its sessions.
    #[arg(long, value_parser = run::parse_mode)]
    mode: Option<Mode>,
    /// Most US dollars that a task may cost.
    #[arg(long)]
    task_cost: Option<f64>,
    /// Most tokens that a task may use.
    #[arg(long)]
    task_tokens: Option<u64>,
    /// Most US dollars that all of them may cost in a day. 0 for no such limit.
    #[arg(long)]
    day_cost: Option<f64>,
    /// Most tokens that all of them may use in a day.
    #[arg(long)]
    day_tokens: Option<u64>,
    #[command(flatten)]
    at: Where,
}

async fn call<T: serde::de::DeserializeOwned>(b: &Backend, method: &'static str, p: Value) -> Result<T> {
    Ok(serde_json::from_value(b.call(method, p).await.map_err(|e| anyhow!("{}", clean(&e.message)))?)?)
}

pub fn name(c: TaskColumn) -> &'static str {
    match c {
        TaskColumn::Ideas => "Ideas",
        TaskColumn::Queue => "Queue",
        TaskColumn::Working => "Working",
        TaskColumn::NeedsYou => "Needs you",
        TaskColumn::Review => "Review",
        TaskColumn::Done => "Done",
    }
}

fn about(t: &SharedTask) -> String {
    let mut more: Vec<String> = t.why.iter().map(|w| one_line(w)).collect();
    if !t.changed.is_empty() {
        more.push(format!("{} changed", if t.changed.len() == 1 { "1 file".into() } else { format!("{} files", t.changed.len()) }));
    }
    if !t.overlaps.is_empty() {
        more.push(format!("also changed by {}", t.overlaps.join(", ")));
    }
    if t.untrusted {
        more.push("untrusted content".into());
    }
    let title = one_line(&t.title);
    if more.is_empty() { title } else { format!("{title}  ({})", more.join("; ")) }
}

/// How picking up stands, in a line.
fn standing(b: &BoardInfo) -> String {
    let used = format!("{} of {} tokens today", count(b.used.total_tokens()), count(b.day_tokens));
    let state = match (&b.paused, b.on) {
        (Some(why), _) => format!("Paused: {}. `stewpot board on` goes on", one_line(why)),
        (None, false) => "Picking up is off. `stewpot board on` starts tasks from the queue by themselves".into(),
        (None, true) if !b.service => "On, but no service runs that could start tasks: `stewpot service`".into(),
        (None, true) => format!("On, up to {} at once{}", b.slots, b.waits.as_ref().map(|w| format!("; nothing starts now: {}", one_line(w))).unwrap_or_default()),
    };
    format!("{state}; {used}")
}

/// A board as lines: a label and what it says. Used here and for `/board`.
pub fn rows(b: &BoardInfo) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), standing(b))];
    for c in [TaskColumn::NeedsYou, TaskColumn::Review, TaskColumn::Working, TaskColumn::Queue, TaskColumn::Ideas, TaskColumn::Done] {
        let all: Vec<&SharedTask> = b.tasks.iter().filter(|t| t.column == c).collect();
        // The latest that are done are enough.
        let shown = if c == TaskColumn::Done { &all[all.len().saturating_sub(5)..] } else { &all[..] };
        for (i, t) in shown.iter().enumerate() {
            let label = if i == 0 { format!("{} {}", name(c), all.len()) } else { String::new() };
            out.push((label, format!("{:<4} {}", clean(&t.id), about(t))));
        }
    }
    out
}

fn print(b: &BoardInfo) {
    for (label, text) in rows(b) {
        println!("{}", if label.is_empty() && !text.starts_with('t') { text } else { format!("{label:<14} {text}") });
    }
}

fn say(t: &SharedTask) {
    println!("{} is in {}{}", clean(&t.id), name(t.column), t.why.as_ref().map(|w| format!(": {}", one_line(w))).unwrap_or_default());
}

fn budgets(cost: Option<f64>, tokens: Option<u64>) -> Option<Value> {
    (cost.is_some() || tokens.is_some()).then(|| json!({"max_cost_usd": cost, "max_tokens": tokens}))
}

pub async fn main(common: &Common, a: BoardArgs) -> Result<()> {
    let b = Backend::open(common, Patience::Waiting).await?.0;
    let Some(cmd) = a.cmd else {
        if a.all {
            let r: BoardListResult = call(&b, "board/list", json!({})).await?;
            if a.json {
                println!("{}", serde_json::to_string_pretty(&r.boards)?);
            } else if r.boards.is_empty() {
                println!("no tasks");
            }
            for s in r.boards.iter().filter(|_| !a.json) {
                let on = if s.paused.is_some() { "paused" } else if s.on { "on" } else { "off" };
                println!("{:<6} {} need you, {} to review, {} working, {} queued, {} ideas  {}", on, s.needs_you, s.review, s.working, s.queue, s.ideas, one_line(&s.workspace));
            }
            return Ok(());
        }
        let info: BoardInfo = call(&b, "board/get", json!({"workspace": b.folder(a.workspace.as_deref())?})).await?;
        if a.json {
            println!("{}", serde_json::to_string_pretty(&info)?);
        } else {
            print(&info);
        }
        return Ok(());
    };
    let set = |at: Where, more: Value| -> Result<Value> {
        let mut p = json!({"workspace": b.folder(at.workspace.as_deref())?});
        p.as_object_mut().into_iter().for_each(|p| p.extend(more.as_object().cloned().unwrap_or_default()));
        Ok(p)
    };
    let mv = |id: &str, to: &str, more: Value| {
        let mut p = json!({"id": id, "to": to});
        p.as_object_mut().into_iter().for_each(|p| p.extend(more.as_object().cloned().unwrap_or_default()));
        p
    };
    match cmd {
        BoardCmd::Add(a) => {
            let p = set(a.at, json!({
                "title": a.title, "details": a.details, "after": a.after, "files": a.files, "model": a.model, "mode": a.mode, "budgets": budgets(a.max_cost, a.max_tokens), "queue": !a.idea,
            }))?;
            let t: SharedTask = call(&b, "shared_task/add", p).await?;
            println!("added {}", clean(&t.id));
            if t.short {
                println!("It says very little. A task the agent has to guess at often comes back wrong; --details can say more.");
            }
        }
        BoardCmd::On(at) => println!("{}", standing(&call(&b, "board/set", set(at, json!({"on": true}))?).await?)),
        BoardCmd::Off(at) => println!("{}", standing(&call(&b, "board/set", set(at, json!({"on": false}))?).await?)),
        BoardCmd::Set(s) => {
            let mut more = json!({"slots": s.slots, "review_limit": s.review, "model": s.model, "mode": s.mode, "day_cost_usd": s.day_cost, "day_tokens": s.day_tokens});
            // Both limits of a task are sent, so the one that was not named is kept from what is there.
            if s.task_cost.is_some() || s.task_tokens.is_some() {
                let now: BoardInfo = call(&b, "board/get", json!({"workspace": b.folder(s.at.workspace.as_deref())?})).await?;
                let mut all = now.budgets;
                (all.max_cost_usd, all.max_tokens) = (s.task_cost.or(all.max_cost_usd), s.task_tokens.or(all.max_tokens));
                more["budgets"] = json!(all);
            }
            let i: BoardInfo = call(&b, "board/set", set(s.at, more)?).await?;
            let limit = |c: Option<f64>| c.map(|c| format!(" or ${c:.2}")).unwrap_or_default();
            println!("{} at once, {} to review, {} mode, {}", i.slots, i.review_limit, json!(i.mode).as_str().unwrap_or_default(), i.model.as_deref().map_or("the usual model".into(), clean));
            println!("a task: {} tokens{}; a day: {} tokens{}", count(i.budgets.max_tokens.unwrap_or_default()), limit(i.budgets.max_cost_usd), count(i.day_tokens), limit(i.day_cost_usd));
        }
        BoardCmd::Queue { id, before } => say(&call(&b, "board/move_task", mv(&id, "queue", json!({"before": before}))).await?),
        BoardCmd::Ideas { id } => say(&call(&b, "board/move_task", mv(&id, "ideas", json!({}))).await?),
        BoardCmd::Done { id, without_changes } => say(&call(&b, "board/move_task", mv(&id, "done", json!({"unmerged": without_changes}))).await?),
        BoardCmd::Remove { id } => {
            call::<Value>(&b, "shared_task/remove", json!({"id": id})).await?;
            println!("removed");
        }
    }
    Ok(())
}
