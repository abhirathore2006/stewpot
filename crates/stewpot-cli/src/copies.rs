//! `stewpot copies`: own copies of a project that sessions and subagents work in, and bringing back
//! what was done in them (SUB-5, CLD-55).

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::{CopyApplyResult, CopyChange, CopyDiffResult, CopyInfo, CopyListResult, LeftOut, RewindAction};

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum CopiesCmd {
    /// List the copies of this folder (the default), or of all folders.
    List {
        /// Copies of every folder.
        #[arg(long)]
        all: bool,
    },
    /// Show what differs between a copy and the project as it is now.
    Diff {
        /// Copy ID. Not needed when this folder has only one.
        copy: Option<String>,
        /// Only this file. Repeat for more.
        #[arg(long, value_name = "FILE")]
        file: Vec<String>,
    },
    /// Bring the changes of a copy back into the project. Shows them first, and asks.
    ///
    /// A file that was changed in the project too since the copy was made is a conflict, and is left
    /// as it is.
    Apply {
        /// Copy ID. Not needed when this folder has only one.
        copy: Option<String>,
        /// Only this file. Repeat for more.
        #[arg(long, value_name = "FILE")]
        file: Vec<String>,
        /// Replace this file although it has a conflict. Repeat for more.
        #[arg(long, value_name = "FILE")]
        overwrite: Vec<String>,
        /// Only show what would happen.
        #[arg(long)]
        preview: bool,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
    /// Delete a copy.
    Discard {
        /// Copy ID.
        copy: String,
        /// Also when it holds work that was not brought back. That work is then gone.
        #[arg(long)]
        unmerged: bool,
    },
}

/// What to tell somebody whose session works in a copy, when it ends.
pub fn hint(id: &str) -> String {
    let id = clean(id);
    format!("This session works in its own copy of the project. See its changes with: stewpot copies diff {id}\nBring them back with: stewpot copies apply {id}")
}

/// Ask before something is changed, unless that was answered with `--yes`.
pub fn go_ahead(yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        bail!("nothing was changed; add --yes to go ahead without being asked");
    }
    eprint!("Go ahead? [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let yes = matches!(line.trim(), "y" | "Y" | "yes");
    if !yes {
        println!("Nothing was changed.");
    }
    Ok(yes)
}

struct Here(setup::Backend);

impl Here {
    async fn call(&self, method: &'static str, p: Value) -> Result<Value> {
        self.0.call(method, p).await.map_err(|e| anyhow!("{}", e.message))
    }

    async fn list(&self, all: bool) -> Result<Vec<CopyInfo>> {
        let folder = match self.0.remote() {
            _ if all => None,
            Some(r) => r.folder().map(str::to_string),
            None => Some(self.0.folder(None)?),
        };
        let r: CopyListResult = serde_json::from_value(self.call("copy/list", json!({"workspace": folder})).await?)?;
        Ok(r.copies)
    }

    async fn one(&self, given: Option<String>) -> Result<String> {
        if let Some(id) = given {
            return Ok(id);
        }
        let mut l = self.list(false).await?;
        match l.len() {
            0 => bail!("this folder has no copies; `stewpot copies list --all` shows those of others"),
            1 => Ok(l.remove(0).copy_id),
            n => bail!("this folder has {n} copies; name one of those that `stewpot copies` lists"),
        }
    }
}

pub async fn copies(common: &Common, cmd: Option<CopiesCmd>) -> Result<ExitCode> {
    let b = Here(setup::Backend::open(common, setup::Patience::Waiting).await?.0);
    match cmd.unwrap_or(CopiesCmd::List { all: false }) {
        CopiesCmd::List { all } => {
            let l = b.list(all).await?;
            if l.is_empty() {
                println!("no copies{}", if all { "" } else { " of this folder" });
            }
            for c in l {
                let what = holds(&c);
                println!("{}  {}  session {}  {what}\n    {}\n    a copy of {}", c.copy_id, c.created_at, c.session_id.0, clean(&c.path), clean(&c.source));
            }
        }
        CopiesCmd::Diff { copy, file } => {
            let id = b.one(copy).await?;
            let r: CopyDiffResult = serde_json::from_value(b.call("copy/diff", json!({"copy_id": id, "files": file})).await?)?;
            differences(&r);
        }
        CopiesCmd::Apply { copy, file, overwrite, preview, yes } => {
            let id = b.one(copy).await?;
            let ask = |preview: bool| b.call("copy/apply", json!({"copy_id": id, "files": file, "overwrite": overwrite, "preview": preview}));
            let r: CopyApplyResult = serde_json::from_value(ask(true).await?)?;
            show(&r.changes, &r.left_out, true);
            if preview || r.changes.iter().all(|c| c.conflict.is_some()) {
                return Ok(ExitCode::SUCCESS);
            }
            if !go_ahead(yes)? {
                return Ok(ExitCode::SUCCESS);
            }
            println!();
            let r: CopyApplyResult = serde_json::from_value(ask(false).await?)?;
            show(&r.changes, &[], false);
            if let Some(p) = &r.replaced {
                println!("What was in the project before is kept in {}, as long as the copy is there.", clean(p));
            }
            println!("The copy is still there. Delete it with: stewpot copies discard {id}");
        }
        CopiesCmd::Discard { copy, unmerged } => {
            b.call("copy/discard", json!({"copy_id": copy, "unmerged": unmerged})).await?;
            println!("discarded {copy}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn differences(r: &CopyDiffResult) {
    if let Some(p) = &r.copy.problem {
        println!("{}", clean(p));
    }
    if r.changes.is_empty() {
        println!("Nothing differs.");
    }
    for c in &r.changes {
        let why = c.conflict.as_ref().map(|w| format!(" (conflict: {})", clean(w))).unwrap_or_default();
        println!("== {}{why}{}", clean(&c.path), by_setup(c));
        print!("{}", c.diff.as_deref().map(clean).unwrap_or_default());
    }
    commits(r.copy.commits);
    left_out(&r.left_out);
}

/// What a setup did to a file comes along with what the agent did, so nobody should miss it.
fn by_setup(c: &CopyChange) -> &'static str {
    if c.by_setup { " (the setup of the copy changed it too, and that comes along)" } else { "" }
}

fn commits(any: bool) {
    if any {
        println!("Commits were made in it. They are not brought back, only files are.");
    }
}

/// What becomes of a file in the project, in one line.
pub fn happens(c: &CopyChange, would: bool) -> String {
    let what = match (&c.conflict, c.action) {
        (Some(why), _) => return format!("left as it is: {} ({})", clean(&c.path), clean(why)),
        (None, RewindAction::Create) => "created",
        (None, RewindAction::Replace) => "changed",
        (None, RewindAction::Remove) => "removed",
    };
    format!("{}{what}: {}{}", if would { "would be " } else { "" }, clean(&c.path), by_setup(c))
}

/// What a copy holds, for a list.
pub fn holds(c: &CopyInfo) -> String {
    match &c.problem {
        Some(p) => clean(p),
        None => format!("{} changed files not brought back{}", c.changed, if c.commits { ", and commits" } else { "" }),
    }
}

fn show(changes: &[CopyChange], left: &[LeftOut], would: bool) {
    if changes.is_empty() {
        println!("There is nothing to bring back.");
    }
    for c in changes.iter().filter(|c| c.conflict.is_none()) {
        println!("{}", happens(c, would));
        print!("{}", c.diff.as_deref().map(clean).unwrap_or_default());
    }
    changes.iter().filter(|c| c.conflict.is_some()).for_each(|c| println!("{}", happens(c, would)));
    if changes.iter().any(|c| c.conflict.is_some()) {
        println!("To replace a file that was changed in both, name it with --overwrite.");
    }
    left_out(left);
}

pub fn left_out(l: &[LeftOut]) {
    if !l.is_empty() {
        println!("Not covered:");
        l.iter().take(20).for_each(|l| println!("  {} ({})", clean(&l.path), clean(&l.why)));
        if l.len() > 20 {
            println!("  and {} more", l.len() - 20);
        }
    }
}
