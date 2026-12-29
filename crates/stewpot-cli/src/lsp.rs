//! `stewpot lsp`: which language servers count in this folder, and trying one.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use clap::Subcommand;
use stewpot_core::config::{Loader, Trust};
use stewpot_core::lsp::{list, suggest, Server, Tried, TRY};
use stewpot_core::tool::PlanEnv;
use stewpot_core::EngineConfig;
use stewpot_protocol::ConfigSource;

use crate::tui::clean;
use crate::Common;

#[derive(Subcommand)]
pub enum LspCmd {
    /// Start one as a session would, and see whether it answers. Nothing is installed.
    Test {
        /// Its name in the configuration.
        name: String,
        /// A file of the project, to see what the server finds in it.
        file: Option<PathBuf>,
    },
}

pub async fn main(common: &Common, cmd: Option<LspCmd>, workspace: Option<PathBuf>) -> Result<ExitCode> {
    let ws = crate::checks::folder(workspace)?;
    let Some(LspCmd::Test { name, file }) = cmd else { return show(common, &ws) };
    let engine = crate::setup::engine(common)?;
    let me = stewpot_server::current_user();
    let try_it = engine.try_lsp_server(&ws, &name, file.as_deref(), &me);
    let begun = std::time::Instant::now();
    let wait = async {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        eprintln!("Waiting for {name} to read and check the project. The first time can take minutes. Ctrl-C ends it.");
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            eprintln!("Still waiting, for {} s now.", begun.elapsed().as_secs());
        }
    };
    let tried = tokio::select! {
        r = try_it => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
        () = wait => unreachable!("it goes on until the others are done"),
    };
    engine.shutdown().await;
    let t = tried.map_err(|e| anyhow::anyhow!("{name}: {}", e.lines().map(clean).collect::<Vec<_>>().join("\n")))?;
    words(&name, &t).iter().for_each(|l| println!("{}", clean(l)));
    Ok(ExitCode::SUCCESS)
}

/// What trying one showed, in lines. Nothing is left out: no word on a file reads like no errors.
fn words(name: &str, t: &Tried) -> Vec<String> {
    let mut out = vec![format!("{name} answers{}.", if t.name.is_empty() { String::new() } else { format!(" and calls itself {}", t.name) })];
    out.push(match t.ready_ms {
        Some(ms) => format!("It had read the project after {}.{} s.", ms / 1000, ms % 1000 / 100),
        None => format!("It had not read the whole project after {} minutes. Sessions go on without it until it has.", TRY.as_secs() / 60),
    });
    out.push(format!("It offers {}, and counts columns in {}.", t.can.join(", "), t.encoding));
    out.push(t.reach.clone());
    if let Some(found) = &t.found {
        out.push(match (found.is_empty(), t.done) {
            (true, true) => "It finds nothing wrong in the file.".into(),
            (true, false) => "It did not say in time what it finds in the file, so nothing is known about that.".into(),
            (false, true) => "In the file it finds:".into(),
            (false, false) => "In the file it finds this so far. It did not say in time that this is all:".into(),
        });
        out.extend(found.iter().flat_map(|f| f.lines()).map(|l| format!("    {l}")));
    }
    if let Some(w) = &t.unwell {
        out.push("It says that something does not work, so there can be more errors than it finds:".into());
        out.extend(w.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("    {l}")));
    }
    out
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
    let trusted = Trust::new(&cfg.data_dir).is_trusted(ws);
    let (flags, _) = stewpot_protocol::flags::resolve(&loaded.flags, &loaded.locked_flags);
    let all = list(&loaded, &flags, trusted);
    for (s, off) in &all {
        println!("{}", clean(&format!("{:<14} {} {}", s.name, s.def.command, s.def.args.join(" "))));
        let from = if s.origin == "system" { "administrator's" } else { &s.origin };
        let mut facts = vec![format!("for {}", s.def.extensions.join(", ")), format!("from the {from} configuration")];
        facts.extend(off.clone());
        println!("{:<14} {}", "", clean(&facts.join("; ")));
    }
    for i in loaded.skipped.iter().filter(|i| i.kind == "lsp_server" || i.kind == "config" || i.name.starts_with("lsp_servers")) {
        println!("Left out: {}", clean(&format!("{} {}: {}", i.kind, i.name, i.note.as_deref().unwrap_or("left out"))));
    }
    if all.is_empty() {
        println!("No language servers are set up for {}.", clean(&ws.display().to_string()));
    } else {
        println!("\nOne starts when an agent first reads or changes such a file. Try it now: stewpot lsp test NAME [FILE]");
    }
    let has: Vec<Server> = all.into_iter().map(|a| a.0).collect();
    let Some(s) = suggest(ws, &has) else {
        if has.is_empty() {
            println!("\nName one in config.toml, such as:\n\n[lsp_servers.rust]\ncommand = \"rust-analyzer\"\nextensions = [\".rs\"]");
        }
        return Ok(ExitCode::SUCCESS);
    };
    println!("\nWhat is in this folder suggests these. Nothing was started, installed or changed:\n");
    s.lines().for_each(|l| println!("{}", clean(l)));
    let mine = stewpot_core::user_config::path(&cfg.data_dir);
    println!("\nPut them in {} for all your projects, or in .stewpot/config.toml here for this one.", clean(&mine.display().to_string()));
    if !trusted {
        println!("A language server runs code of the project, so none starts here until you trust this folder: stewpot trust");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_outcome_has_a_line() {
        let last = |found: &[&str], done| {
            let found = Some(found.iter().map(|f| f.to_string()).collect());
            words("x", &Tried { name: String::new(), encoding: "utf-8", can: vec![], ready_ms: None, reach: String::new(), found, done, unwell: done.then(|| "no\n\ncompiler".into()) })[4..].join("|")
        };
        assert!(last(&[], true).starts_with("It finds nothing wrong in the file.|It says that something does not work") && last(&[], true).ends_with(":|    no|    compiler"));
        assert!(last(&[], false).contains("nothing is known"));
        assert!(last(&["1:1: a"], false).contains("so far") && last(&["1:1: a"], true).contains(":|    1:1: a"));
    }
}
