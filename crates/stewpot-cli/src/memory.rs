//! `stewpot memory`: see and correct what the agents remember.

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_core::Engine;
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
    /// Remember something about this workspace, or about you.
    Add {
        /// What to remember. Secrets are taken out.
        text: String,
        /// About you, in every workspace.
        #[arg(long, conflicts_with = "agent")]
        user: bool,
        /// Only for this named agent.
        #[arg(long)]
        agent: Option<String>,
        /// Forget it after so many days.
        #[arg(long)]
        days: Option<u32>,
    },
    /// Show who keeps what is remembered on this computer, or choose it: files, or a plugin.
    Store {
        /// `files`, or a plugin that keeps memory, as PLUGIN.NAME. It is tried first.
        which: Option<String>,
        /// Give the plugin what is in the files now. The files stay.
        #[arg(long)]
        copy: bool,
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
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
}

async fn store(engine: &Engine, which: Option<String>, copy: bool) -> Result<()> {
    let e = anyhow::Error::msg;
    let (cfg, now) = (engine.config(), engine.memory_plugin().map_err(e)?);
    let there = engine.memory_plugins().map_err(e)?;
    let Some(which) = which else {
        anyhow::ensure!(!copy, "--copy needs the plugin that gets the entries");
        match &now {
            Some(p) => println!("The plugin {} keeps memory.{}", clean(p), if there.iter().any(|(n, _)| n == p) { "" } else { " It is not there now, so nothing is remembered." }),
            None => println!("Memory is files in {}.", cfg.memory_root().display()),
        }
        there.iter().filter(|(n, _)| now.as_ref() != Some(n)).for_each(|(n, about)| println!("You can choose {}: {}", clean(n), clean(about)));
        return Ok(());
    };
    let admin = cfg.admin.read().map_err(e)?;
    let save = |p: Option<&str>| stewpot_core::user_config::save_memory(&cfg.data_dir, &admin, p).context("nothing was changed");
    if which == "files" {
        anyhow::ensure!(!copy, "--copy goes from files to a plugin only");
        save(None)?;
        println!("Memory is files in {}.{}", cfg.memory_root().display(), now.map(|p| format!(" What {} has stays there.", clean(&p))).unwrap_or_default());
        return Ok(());
    }
    // An administrator's word counts before the program gets anything.
    for key in ["memory.plugin", "storage.memory"] {
        anyhow::ensure!(!admin.locked(key), "the administrator of this computer locked {key}; nothing was changed");
    }
    let owner = stewpot_server::current_user();
    engine.memory_try(&owner, &which).await.map_err(|why| anyhow::anyhow!("{}; nothing was changed", clean(&why)))?;
    let copied = if copy { Some(engine.memory_copy(&owner, &which).await.map_err(|why| anyhow::anyhow!("{}; files stay in use", clean(&why)))?) } else { None };
    save(Some(&which))?;
    let what = match copied {
        Some(1) => format!("1 entry was copied to it. The files stay in {}.", cfg.memory_root().display()),
        Some(n) => format!("{n} entries were copied to it. The files stay in {}.", cfg.memory_root().display()),
        None => format!("What was in files stays in {} and is not used.", cfg.memory_root().display()),
    };
    println!("The plugin {} keeps memory for new sessions. {what}", clean(&which));
    Ok(())
}

pub async fn main(common: &Common, cmd: MemoryCmd) -> Result<()> {
    if let MemoryCmd::Store { which, copy } = cmd {
        anyhow::ensure!(common.remote().is_none(), "who keeps memory is chosen on the computer that has it");
        let engine = setup::engine(common)?;
        let done = store(&engine, which, copy).await;
        engine.shutdown().await;
        return done;
    }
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
        MemoryCmd::Store { .. } => return Ok(()),
        MemoryCmd::Add { text, user, agent, days } => {
            let scope = if user { "user" } else if agent.is_some() { "agent" } else { "project" };
            ("memory/add", json!({"workspace": ws, "agent": agent, "scope": scope, "text": text, "days": days}))
        }
        MemoryCmd::Undo { entry, agent } => ("memory/undo", one(entry, agent)?),
        MemoryCmd::Forget { entry, agent, yes } => {
            let what = one(entry, agent)?;
            println!("This deletes the entry and its older version for good.");
            if !crate::copies::go_ahead(yes)? {
                return Ok(());
            }
            ("memory/erase", what)
        }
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
    let MemoryListResult { entries, plugin, note } = serde_json::from_value(r)?;
    if let Some(p) = plugin {
        println!("kept by the plugin {}", clean(&p));
    }
    if let Some(n) = note {
        eprintln!("{}", clean(&n));
    }
    if entries.is_empty() {
        println!("nothing remembered");
    }
    for e in entries {
        let until = e.expires_at.as_deref().and_then(|t| t.get(..10)).map(|t| format!(", until {}", clean(t))).unwrap_or_default();
        println!("{}/{}  {}{until}\n    {}", e.scope, e.id, e.created_at.get(..10).unwrap_or_default(), clean(&e.text).replace('\n', "\n    "));
    }
    Ok(())
}
