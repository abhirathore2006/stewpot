//! `stewpot backup`, `restore` and `export`.

use std::io::{BufReader, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use stewpot_core::{backup, plural};

use crate::tui::clean;
use crate::{setup, Common};

fn is_std(p: &Path) -> bool {
    p.as_os_str() == "-"
}

/// Write to a file that must not exist yet, readable by its owner only. It gets its name once it
/// is complete.
fn write_file<T>(path: &Path, write: impl FnOnce(&mut dyn Write) -> Result<T>) -> Result<T> {
    if path.symlink_metadata().is_ok() {
        bail!("{} already exists; choose another name", path.display());
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut out = BufWriter::new(o.open(&part).with_context(|| part.display().to_string())?);
    let done = write(&mut out).and_then(|r| {
        out.flush()?;
        out.get_ref().sync_all()?;
        std::fs::rename(&part, path)?;
        Ok(r)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

pub fn backup(common: &Common, file: &Path, with_secrets: bool) -> Result<()> {
    let cfg = setup::engine_config(common)?;
    let owner = stewpot_server::current_user();
    let r = if is_std(file) {
        if std::io::stdout().is_terminal() {
            bail!("send the backup to a file: stewpot backup - > stewpot.tar");
        }
        backup::backup(&cfg, &owner, with_secrets, BufWriter::new(std::io::stdout().lock()))?
    } else {
        write_file(file, |out| Ok(backup::backup(&cfg, &owner, with_secrets, out)?))?
    };
    let m = &r.manifest;
    eprintln!("backed up {}, {} in all", plural(m.sessions(), "session"), plural(m.files(), "file"));
    for id in &m.damaged {
        eprintln!("warning: the log of session {id} was already damaged; it is in the backup as it is");
    }
    for s in &r.skipped {
        eprintln!("warning: left out {}", clean(s));
    }
    if with_secrets {
        eprintln!("It holds your access tokens, signed-in browsers, model keys, credentials and ChatGPT sign-in. Whoever has it can act as you.");
    } else {
        eprintln!("Left out: access tokens, signed-in browsers, model keys, credentials and the ChatGPT sign-in (--with-secrets adds them).");
    }
    eprintln!("Your project folders are not in it. What was said in sessions, and what you wrote into config.toml, is.");
    Ok(())
}

pub fn restore(common: &Common, file: &Path, replace: bool) -> Result<()> {
    let cfg = setup::engine_config(common)?;
    let r = if is_std(file) {
        backup::restore(&cfg, BufReader::new(std::io::stdin().lock()), replace)?
    } else {
        let f = std::fs::File::open(file).with_context(|| file.display().to_string())?;
        backup::restore(&cfg, BufReader::new(f), replace)?
    };
    let m = &r.manifest;
    println!("restored {}, {} in all, from {}", plural(m.sessions(), "session"), plural(m.files(), "file"), clean(&m.created_at));
    if let Some(p) = &r.moved {
        println!("What was there before is in {}. Delete it when you no longer need it.", p.display());
    }
    for id in &m.damaged {
        println!("warning: the log of session {} was damaged when it was backed up; continue it with: stewpot resume {0} --salvage", clean(id));
    }
    let me = stewpot_server::current_user();
    if m.owner != me {
        println!("The backup belongs to the user {}, and you are {me} here. Sessions are shown to their owner only: set USER={0} for Stewpot.", clean(&m.owner));
    }
    if !m.secrets {
        println!("Sign-ins were not in the backup. Sign in browsers again (stewpot web login) and add your model key again (stewpot login).");
    }
    println!("Paused agents stay paused. Others, and schedules, go on when the service starts, so do not run it here and in the old place at once.");
    Ok(())
}

pub fn export(common: &Common, session: &str, output: Option<&Path>, json: bool, masked: bool) -> Result<()> {
    let store = setup::engine_config(common)?.open_store();
    let meta = backup::find_session(&store, session)?;
    let id = &meta.session_id;
    let events = stewpot_core::eventlog::read_events(&*store, id)
        .with_context(|| format!("session {id} is damaged; continue from the part before it with: stewpot resume {id} --salvage"))?;
    // To read or to pass on. The log as it is stored stays as it is, so that its hashes fit.
    let events = if masked || !json { setup::engine(common)?.masked(&meta.workspace, events) } else { events };
    let text = if json && masked {
        events.iter().map(|e| Ok(serde_json::to_string(e)? + "\n")).collect::<Result<String>>()?
    } else if json {
        store.read_log(id)?.iter().flat_map(|l| [l.as_str(), "\n"]).collect()
    } else {
        clean(&backup::transcript(meta.agent.as_deref().or(meta.name.as_deref()).unwrap_or(&id.0), &events))
    };
    match output {
        Some(p) => {
            write_file(p, |out| Ok(out.write_all(text.as_bytes())?))?;
            eprintln!("exported {} to {}", plural(events.len(), "event"), p.display());
        }
        None => print!("{text}"),
    }
    Ok(())
}
