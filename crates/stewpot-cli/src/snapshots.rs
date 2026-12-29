//! `stewpot snapshots`: a project's files as they were at one moment, and going back to them (CLD-6).

use std::process::ExitCode;

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::{SnapshotDiffResult, SnapshotInfo, SnapshotListResult, SnapshotRestoreResult};

use crate::copies::{go_ahead, happens, left_out};
use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum SnapshotsCmd {
    /// List the snapshots of this folder (the default), or of all folders.
    List {
        /// Snapshots of every folder.
        #[arg(long)]
        all: bool,
    },
    /// Keep the files of this folder as they are now.
    Create {
        /// What to call it, such as "before the move".
        name: Option<String>,
    },
    /// Show what going back would change.
    Diff {
        /// Snapshot ID, or a name that only one has.
        snapshot: String,
        /// Only this file. Repeat for more.
        #[arg(long, value_name = "FILE")]
        file: Vec<String>,
    },
    /// Go back to a snapshot. Shows what changes first, and asks.
    ///
    /// The files as they are now are kept as a snapshot too, so that you can undo this.
    Restore {
        /// Snapshot ID, or a name that only one has.
        snapshot: String,
        /// Only this file. Repeat for more.
        #[arg(long, value_name = "FILE")]
        file: Vec<String>,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
    /// Delete a snapshot.
    Delete {
        /// Snapshot ID, or a name that only one has.
        snapshot: String,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
}

struct Here(setup::Backend);

impl Here {
    async fn call(&self, method: &'static str, p: Value) -> Result<Value> {
        self.0.call(method, p).await.map_err(|e| anyhow!("{}", e.message))
    }

    fn folder(&self) -> Result<Option<String>> {
        Ok(match self.0.remote() {
            Some(r) => r.folder().map(str::to_string),
            None => Some(self.0.folder(None)?),
        })
    }

    async fn list(&self, all: bool) -> Result<Vec<SnapshotInfo>> {
        let folder = if all { None } else { self.folder()? };
        let r: SnapshotListResult = serde_json::from_value(self.call("snapshot/list", json!({"workspace": folder})).await?)?;
        Ok(r.snapshots)
    }

    /// The ID of what was named. A name only counts in this folder.
    async fn one(&self, given: String) -> Result<String> {
        let mut named: Vec<SnapshotInfo> = self.list(false).await?.into_iter().filter(|s| !s.before_restore && s.name.as_deref() == Some(&given)).collect();
        match named.len() {
            0 => Ok(given),
            1 => Ok(named.remove(0).snapshot_id),
            n => bail!("{n} snapshots of this folder are called {}; use the ID that `stewpot snapshots` shows", clean(&given)),
        }
    }
}

fn line(s: &SnapshotInfo) -> String {
    let name = match (s.name.as_deref().map(clean), s.before_restore) {
        (Some(n), true) => format!("  (taken before going back to {n})"),
        (None, true) => "  (taken before going back)".into(),
        (Some(n), false) => format!("  {n}"),
        (None, false) => String::new(),
    };
    let files = if s.files == 1 { "1 file".into() } else { format!("{} files", s.files) };
    format!("{}  {}{name}\n    {files} of {}", s.snapshot_id, s.created_at, clean(&s.workspace))
}

pub async fn snapshots(common: &Common, cmd: Option<SnapshotsCmd>) -> Result<ExitCode> {
    let b = Here(setup::Backend::open(common, setup::Patience::Waiting).await?.0);
    match cmd.unwrap_or(SnapshotsCmd::List { all: false }) {
        SnapshotsCmd::List { all } => {
            let l = b.list(all).await?;
            if l.is_empty() {
                println!("no snapshots{}", if all { "" } else { " of this folder" });
            }
            l.iter().for_each(|s| println!("{}", line(s)));
        }
        SnapshotsCmd::Create { name } => {
            let Some(folder) = b.folder()? else { bail!("name the folder on the server") };
            let s: SnapshotInfo = serde_json::from_value(b.call("snapshot/create", json!({"workspace": folder, "name": name})).await?)?;
            println!("{}", line(&s));
        }
        SnapshotsCmd::Diff { snapshot, file } => {
            let id = b.one(snapshot).await?;
            let r: SnapshotDiffResult = serde_json::from_value(b.call("snapshot/diff", json!({"snapshot_id": id, "files": file})).await?)?;
            if r.changes.is_empty() {
                println!("Nothing differs.");
            }
            for c in &r.changes {
                println!("== {}", happens(c, true));
                print!("{}", c.diff.as_deref().map(clean).unwrap_or_default());
            }
            left_out(&r.left_out);
        }
        SnapshotsCmd::Restore { snapshot, file, yes } => {
            let id = b.one(snapshot).await?;
            let r: SnapshotDiffResult = serde_json::from_value(b.call("snapshot/diff", json!({"snapshot_id": id, "files": file})).await?)?;
            r.changes.iter().for_each(|c| println!("{}", happens(c, true)));
            left_out(&r.left_out);
            if r.changes.iter().all(|c| c.conflict.is_some()) {
                println!("There is nothing to put back.");
                return Ok(ExitCode::SUCCESS);
            }
            if !go_ahead(yes)? {
                return Ok(ExitCode::SUCCESS);
            }
            println!();
            let r: SnapshotRestoreResult = serde_json::from_value(b.call("snapshot/restore", json!({"snapshot_id": id, "files": file, "seen": r.state})).await?)?;
            r.changes.iter().for_each(|c| println!("{}", happens(c, false)));
            if let Some(u) = &r.undo {
                println!("Undo this with: stewpot snapshots restore {u}");
            }
        }
        SnapshotsCmd::Delete { snapshot, yes } => {
            let id = b.one(snapshot).await?;
            println!("This deletes the snapshot {} for good. The folder stays as it is.", clean(&id));
            if !crate::copies::go_ahead(yes)? {
                return Ok(ExitCode::SUCCESS);
            }
            b.call("snapshot/delete", json!({"snapshot_id": id})).await?;
            println!("deleted {}", clean(&id));
        }
    }
    Ok(ExitCode::SUCCESS)
}
