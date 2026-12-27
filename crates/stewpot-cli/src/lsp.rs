//! `stewpot lsp`: which language servers count in this folder, and trying one.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use clap::Subcommand;
use stewpot_core::config::{Loader, Trust};
use stewpot_core::lsp::{list, suggest, Server};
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
    let tried = tokio::select! {
        r = try_it => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    engine.shutdown().await;
    let t = tried.map_err(|e| anyhow::anyhow!("{name}: {}", e.lines().map(clean).collect::<Vec<_>>().join("\n")))?;
    println!("{name} answers{}.", if t.name.is_empty() { String::new() } else { format!(" and calls itself {}", clean(&t.name)) });
    match t.ready_ms {
        Some(ms) => println!("It had read the project after {}.{} s.", ms / 1000, ms % 1000 / 100),
        None => println!("It had not read the whole project after a minute. Sessions go on without it until it has."),
    }
    println!("It offers {}, and counts columns in {}.", t.can.join(", "), t.encoding);
    println!("{}", clean(&t.reach));
    if let Some(found) = t.found {
        println!("{}", if found.is_empty() { "It finds nothing wrong in the file." } else { "In the file it finds:" });
        found.iter().flat_map(|f| f.lines()).for_each(|l| println!("    {}", clean(l)));
    }
    Ok(ExitCode::SUCCESS)
}

fn show(common: &Common, ws: &Path) -> Result<ExitCode> {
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
