//! `stewpot memory`: see and correct what the agents remember.

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::MemoryListResult;

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum MemoryCmd {
    /// Show what is remembered about you and this workspace.
    List {
        /// Only entries with these words.
        query: Option<String>,
        /// Also show what this named agent remembers for itself.
        #[arg(long)]
        agent: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Take back the last change or deletion of an entry.
    Undo {
        /// Entry, as `list` shows it: scope/id.
        entry: String,
        /// Agent, for an entry of the agent scope.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Delete an entry for good, with its older version.
    Forget {
        /// Entry, as `list` shows it: scope/id.
        entry: String,
        /// Agent, for an entry of the agent scope.
        #[arg(long)]
        agent: Option<String>,
    },
}

pub async fn main(common: &Common, cmd: MemoryCmd) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let ws = backend.folder(None)?;
    let one = |entry: String, agent: Option<String>| -> Result<Value> {
        let (scope, id) = entry.split_once('/').context("name the entry as scope/id, as `stewpot memory list` shows it")?;
        Ok(json!({"workspace": ws, "agent": agent, "scope": scope, "id": id}))
    };
    let mut as_json = false;
    let (method, params) = match cmd {
        MemoryCmd::List { query, agent, json } => {
            as_json = json;
            ("memory/list", json!({"workspace": ws, "agent": agent, "query": query}))
        }
        MemoryCmd::Undo { entry, agent } => ("memory/undo", one(entry, agent)?),
        MemoryCmd::Forget { entry, agent } => ("memory/erase", one(entry, agent)?),
    };
    let r: Value = backend.call(method, params).await.map_err(|e| anyhow::anyhow!(e.message))?;
    if method != "memory/list" {
        println!("done");
        return Ok(());
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&r["entries"])?);
        return Ok(());
    }
    let entries = serde_json::from_value::<MemoryListResult>(r)?.entries;
    if entries.is_empty() {
        println!("nothing remembered");
    }
    for e in entries {
        println!("{}/{}  {}\n    {}", e.scope, e.id, e.created_at.get(..10).unwrap_or_default(), clean(&e.text).replace('\n', "\n    "));
    }
    Ok(())
}
