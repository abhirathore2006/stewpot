//! `stewpot checks`: which checks of the project run before an agent is done, and running them now. Also
//! which commands prepare a new copy of it.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Subcommand;
use stewpot_core::checks::{list, suggest, When};
use stewpot_core::config::{LoadedConfig, Loader, Trust};
use stewpot_core::tool::PlanEnv;
use stewpot_core::EngineConfig;
use stewpot_protocol::ConfigSource;
use tokio_util::sync::CancellationToken;

use crate::tui::clean;
use crate::Common;

#[derive(Subcommand)]
pub enum ChecksCmd {
    /// Run them now, in the sandbox, as before an agent is done.
    Run {
        /// Only these, also when they are turned off.
        names: Vec<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

pub fn folder(given: Option<PathBuf>) -> Result<PathBuf> {
    let p = match given {
        Some(p) => std::path::absolute(p)?,
        None => std::env::current_dir()?,
    };
    std::fs::canonicalize(&p).with_context(|| p.display().to_string())
}

pub async fn main(common: &Common, cmd: Option<ChecksCmd>, workspace: Option<PathBuf>) -> Result<ExitCode> {
    let ws = folder(workspace)?;
    match cmd {
        None => show(common, &ws),
        Some(ChecksCmd::Run { names, json }) => {
            let engine = crate::setup::engine(common)?;
            let cancel = CancellationToken::new();
            let stop = cancel.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                stop.cancel();
            });
            let me = stewpot_server::current_user();
            let done = engine.run_checks(&ws, &me, &names, &cancel).await;
            engine.shutdown().await;
            let results = done.map_err(anyhow::Error::msg)?;
            let good = results.iter().all(|r| r.passed()) && !cancel.is_cancelled();
            if json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else if results.is_empty() {
                println!("There is no check to run here. `stewpot checks` says how to add one.");
            }
            for r in results.iter().filter(|_| !json) {
                println!("{}", clean(&r.told()));
                for l in r.output.lines() {
                    println!("    {}", clean(l));
                }
                if let Some(n) = r.note.as_ref().filter(|n| !r.told().contains(n.as_str())) {
                    println!("    {}", clean(n));
                }
            }
            Ok(if good { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
    }
}

fn show(common: &Common, ws: &Path) -> Result<ExitCode> {
    let mut cfg = EngineConfig::from_home();
    if let Some(d) = &common.data_dir {
        cfg.data_dir = std::path::absolute(d)?;
    }
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    let env = PlanEnv { workspace: stewpot_core::paths::normalize(ws), scratch: cfg.scratch_dir.clone(), shared: Default::default(), home: cfg.home.clone(), project: None };
    let loaded = Loader { data_dir: &cfg.data_dir, admin: &admin, env: &env }.load(&[ConfigSource::User, ConfigSource::Project]);
    if let Some(why) = loaded.broken.as_ref().or(loaded.unsafe_config.as_ref()) {
        anyhow::bail!("{why}");
    }
    checks(&cfg, &loaded, ws);
    setups(&cfg, &loaded, ws);
    Ok(ExitCode::SUCCESS)
}

fn origin(o: &str) -> String {
    format!("from the {} configuration", if o == "system" { "administrator's" } else { o })
}

fn where_to(cfg: &EngineConfig, ws: &Path) {
    let mine = stewpot_core::user_config::path(&cfg.data_dir);
    println!("Put them in {} for all your projects, or in .stewpot/config.toml here for this one.", clean(&mine.display().to_string()));
    if !Trust::new(&cfg.data_dir).is_trusted(ws) {
        println!("The file here only counts once you trust this folder: stewpot trust");
    }
}

/// The commands that prepare a new copy, or those that would fit (CPS-8).
fn setups(cfg: &EngineConfig, loaded: &LoadedConfig, ws: &Path) {
    let all = stewpot_core::setup::list(loaded, &|f| ws.join(f).exists());
    if !all.is_empty() {
        println!("\nBefore an agent starts in a new copy of this folder:");
        for (n, off) in &all {
            println!("{}", clean(&format!("{:<14} {}", n.name, n.def.run)));
            let mut facts = vec![origin(&n.origin)];
            facts.extend(off.clone());
            println!("{:<14} {}", "", clean(&facts.join("; ")));
        }
        return;
    }
    let Some(s) = stewpot_core::setup::suggest(ws) else { return };
    println!("\nA copy of this folder for an agent lacks what is installed here. This would install it there first. Nothing was run or changed:\n\n{}", clean(&s));
    println!("The hosts under sandbox are the only ones it reaches. They count in your own file, not in a project's.");
    where_to(cfg, ws);
}

fn checks(cfg: &EngineConfig, loaded: &LoadedConfig, ws: &Path) {
    let (all, rounds, left_out) = list(loaded);
    for l in &all {
        let c = &l.check;
        println!("{}", clean(&format!("{:<14} {}", c.name, c.def.run)));
        let mut facts = vec![match c.def.files.is_empty() {
            true => "for every file".to_string(),
            false => format!("for {}", c.def.files.join(", ")),
        }];
        if c.def.when == When::Edit {
            facts.push("also after each change".into());
        }
        if c.def.before {
            facts.push("also before the first change".into());
        }
        facts.push(origin(&c.origin));
        facts.extend(l.off.clone());
        println!("{:<14} {}", "", clean(&facts.join("; ")));
    }
    for l in &left_out {
        println!("Left out: {}", clean(l));
    }
    if !all.is_empty() {
        println!("\nThey run when an agent wants to end a turn in which it changed such files. It goes on up to {rounds} times without progress.");
        println!("Run them now: stewpot checks run. Without one for a session: stewpot run --skip-check NAME");
        return;
    }
    println!("No checks are set up for {}.", clean(&ws.display().to_string()));
    let Some(s) = suggest(ws) else {
        println!("\nName the command of one in config.toml, such as:\n\n[checks.tests]\nrun = \"make test\"");
        return;
    };
    println!("\nWhat is in this folder suggests these. Nothing was run or changed. Keep those you want:\n\n{}", clean(&s));
    where_to(cfg, ws);
}
