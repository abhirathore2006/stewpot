//! `stewpot checks`: which checks of the project run before an agent is done, and running them now.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Subcommand;
use stewpot_core::checks::{list, suggest, When};
use stewpot_core::config::{Loader, Trust};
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
            let done = engine.run_checks(&ws, &names, &cancel).await;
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

fn show(common: &Common, ws: &std::path::Path) -> Result<ExitCode> {
    let mut cfg = EngineConfig::from_home();
    if let Some(d) = &common.data_dir {
        cfg.data_dir = std::path::absolute(d)?;
    }
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    let env = PlanEnv { workspace: stewpot_core::paths::normalize(ws), scratch: cfg.scratch_dir.clone(), home: cfg.home.clone() };
    let loaded = Loader { data_dir: &cfg.data_dir, admin: &admin, env: &env }.load(&[ConfigSource::User, ConfigSource::Project]);
    if let Some(why) = loaded.broken.as_ref().or(loaded.unsafe_config.as_ref()) {
        anyhow::bail!("{why}");
    }
    let (all, rounds, left_out) = list(&loaded);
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
        facts.push(format!("from the {} configuration", if c.origin == "system" { "administrator's" } else { &c.origin }));
        facts.extend(l.off.clone());
        println!("{:<14} {}", "", clean(&facts.join("; ")));
    }
    for l in &left_out {
        println!("Left out: {}", clean(l));
    }
    if !all.is_empty() {
        println!("\nThey run when an agent wants to end a turn in which it changed such files. It goes on up to {rounds} times without progress.");
        println!("Run them now: stewpot checks run. Without one for a session: stewpot run --skip-check NAME");
        return Ok(ExitCode::SUCCESS);
    }
    println!("No checks are set up for {}.", clean(&ws.display().to_string()));
    let Some(s) = suggest(ws) else {
        println!("\nName the command of one in config.toml, such as:\n\n[checks.tests]\nrun = \"make test\"");
        return Ok(ExitCode::SUCCESS);
    };
    println!("\nWhat is in this folder suggests these. Nothing was run or changed. Keep those you want:\n\n{}", clean(&s));
    let mine = stewpot_core::user_config::path(&cfg.data_dir);
    println!("Put them in {} for all your projects, or in .stewpot/config.toml here for this one.", clean(&mine.display().to_string()));
    if !Trust::new(&cfg.data_dir).is_trusted(ws) {
        println!("The file here only counts once you trust this folder: stewpot trust");
    }
    Ok(ExitCode::SUCCESS)
}
