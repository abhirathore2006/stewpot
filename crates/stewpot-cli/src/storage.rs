//! `stewpot storage`: where the state is kept, whether it is sound, and moving it.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use stewpot_core::config::{Destination, LargeIn, StateIn};
use stewpot_core::limits::size;
use stewpot_core::plural;
use stewpot_core::store::{self, Store};

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Clone, Copy, ValueEnum)]
pub enum State {
    /// Files on this computer.
    Files,
    /// The database described in [storage.postgres].
    Postgres,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Large {
    /// With everything else.
    State,
    /// The service described in [storage.s3].
    S3,
}

#[derive(Subcommand)]
pub enum StorageCmd {
    /// Where everything is, and whether it can be reached.
    Show,
    /// Read everything and check the hash chain of every session. Works while the service runs.
    Check {
        /// Also remove uploads that belong to nothing any more, such as after a crash.
        #[arg(long)]
        clean: bool,
    },
    /// Move everything to another place, and use that from then on.
    ///
    /// Describe the database or the object storage in config.toml first. Everything is copied, read
    /// back and compared, and the hash chain of every session is checked, before config.toml is
    /// changed. What was there stays as an old copy until you remove it. Stop the service first. A
    /// move that was cut short goes on when you run it again.
    Move {
        /// What is to keep sessions, records and locks.
        #[arg(long)]
        state: State,
        /// Where artifacts, checkpoints and other large things are to go.
        #[arg(long, default_value = "state")]
        large: Large,
        /// For files: an empty folder, instead of the one in the config.
        #[arg(long)]
        folder: Option<std::path::PathBuf>,
        /// For the database: another schema, instead of the one in the config.
        #[arg(long)]
        schema: Option<String>,
        /// Copy a session whose log is damaged as it is, instead of stopping.
        #[arg(long)]
        keep_damaged: bool,
    },
}

pub fn run(common: &Common, cmd: StorageCmd) -> Result<ExitCode> {
    match cmd {
        StorageCmd::Show => show(common),
        StorageCmd::Check { clean } => check(common, clean),
        StorageCmd::Move { state, large, folder, schema, keep_damaged } => {
            let to = Destination {
                state: match state {
                    State::Files => StateIn::Files,
                    State::Postgres => StateIn::Postgres,
                },
                large: match large {
                    Large::State => LargeIn::State,
                    Large::S3 => LargeIn::S3,
                },
                folder: folder.map(|f| std::path::absolute(f).map(|f| f.display().to_string())).transpose()?,
                schema,
            };
            move_to(common, &to, keep_damaged)
        }
    }
}

fn show(common: &Common) -> Result<ExitCode> {
    let cfg = setup::engine_config(common)?;
    let store = cfg.open_store();
    println!("sessions, records and artifacts: {}", clean(&store.place()));
    let keys = cfg.session_keys_dir();
    match (cfg.encrypt_sessions, keys.is_dir()) {
        (true, _) => println!("               new sessions are encrypted; their keys are in {}", keys.display()),
        (false, true) => println!("               new sessions are not encrypted; keys of earlier ones are in {}", keys.display()),
        (false, false) => {}
    }
    println!("memory:        {}", cfg.memory_root().display());
    println!("scratchpads:   {}", cfg.scratch_dir.display());
    let pads = stewpot_core::scratch::Quota::new(&cfg.scratch_dir, cfg.scratch_limits).all(None);
    let most = |m: Option<u64>| m.map_or("no limit".into(), |m| format!("limit {}", size(m)));
    println!("               {} in {} of them ({}; each {})", size(pads.iter().map(|p| p.1.bytes).sum()), pads.len(), most(cfg.scratch_limits.total), most(cfg.scratch_limits.bytes));
    for (p, u) in pads.iter().take(5).filter(|p| p.1.bytes >= 1 << 20) {
        println!("               {:>9}  {:>7} files  {}", size(u.bytes), u.files, clean(&p.file_name().unwrap_or_default().to_string_lossy()));
    }
    println!("own copies:    {}", cfg.copies_dir.display());
    println!("settings and sign-ins: {}", cfg.data_dir.display());
    let start = std::time::Instant::now();
    // Asks for both: records are in one place, large things perhaps in another.
    match store.list("sessions").and_then(|s| store.reach().map(|()| s)) {
        Ok(s) => {
            println!("{}; it answered in {} ms", plural(s.len(), "session"), start.elapsed().as_millis());
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            println!("It cannot be used: {}", clean(&e.to_string()));
            Ok(ExitCode::FAILURE)
        }
    }
}

fn check(common: &Common, remove: bool) -> Result<ExitCode> {
    let store = setup::engine_config(common)?.open_store();
    let c = store::check(&*store, remove)?;
    println!("{}: {} with {}, {}", clean(&store.place()), plural(c.sessions as usize, "session"), plural(c.events as usize, "event"), plural(c.records as usize, "other record"));
    for p in &c.problems {
        println!("problem: {}", clean(p));
    }
    if c.problems.is_empty() {
        println!("Everything can be read, and every hash chain holds.");
        return Ok(ExitCode::SUCCESS);
    }
    Ok(ExitCode::FAILURE)
}

fn move_to(common: &Common, to: &Destination, keep_damaged: bool) -> Result<ExitCode> {
    let (cfg, now) = setup::storage_config(common)?;
    let open = |s: &stewpot_core::config::StorageToml| -> Result<Arc<dyn Store>> {
        let mut c = cfg.clone();
        s.apply(&mut c).map_err(anyhow::Error::msg)?;
        Ok(c.open_store())
    };
    let (from, target) = (open(&now)?, open(&to.over(&now).map_err(anyhow::Error::msg)?)?);
    // Before anything is copied.
    target.reach()?;
    eprintln!("from {}\nto   {}", clean(&from.place()), clean(&target.place()));
    let live = std::io::stderr().is_terminal();
    let progress = |done: usize, all: usize| {
        if live {
            eprint!("\r{done} of {all} sessions");
            let _ = std::io::stderr().flush();
        }
    };
    let options = store::Options { keep_damaged, progress: Some(&progress) };
    let moved = store::move_to(&from, &target, &options, || to.save(&cfg.data_dir, &now));
    if live {
        eprintln!();
    }
    let m = moved.context("nothing was switched; what you had is still in use")?;
    println!("moved {} with {} and {}. Every one was read back and is the same.", plural(m.sessions as usize, "session"), plural(m.events as usize, "event"), plural(m.records as usize, "other record"));
    for id in &m.damaged {
        println!("warning: the log of session {} was damaged before, and is as it was", clean(id));
    }
    println!("config.toml now says to use {}", clean(&target.place()));
    println!("The old copy stays in {} until you remove it. Nothing uses it any more.", clean(&from.place()));
    println!("Memory, settings, plugins and sign-ins stay in {}.", cfg.data_dir.display());
    Ok(ExitCode::SUCCESS)
}
