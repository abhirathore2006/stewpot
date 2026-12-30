//! Backup, restore and export (CLD-34).
//!
//! A backup is a plain tar file: `state/` holds what the [`Store`] keeps, `files/` the config,
//! trusted folders, skills and plugins, `memory/` the memory folder, `secrets/` the sign-ins if
//! asked for, and `manifest.json` at the end the hash of every other entry. What goes in is
//! listed by name, so a new secret file is not swept along.
//!
//! It can be made while a service runs. Records are read until two reads agree, and a session's
//! log until its description did not change meanwhile, so what is restored is a state the service
//! was in, up to a turn cut short, which it continues as after a crash.
//!
//! The hashes find damage. They do not prove who made a backup: anyone can write a consistent one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use stewpot_protocol::{ApprovalDecision, ContentBlock, Event, EventKind, SessionId};

use crate::engine::EngineConfig;
use crate::ids::{now, sha256_hex};
use crate::store::{Store, HOST_RECORD, NOTIFICATIONS_RECORD, RECORDS, RENAMED, TREES};

const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";
const LOG: &str = "events.jsonl";
/// In the data folder, besides the store and memory.
const FILES: [&str; 7] = ["config.toml", "trusted.json", "trusted-settings.json", "skills", "themes", "commands", "plugins"];
/// Access tokens, signed-in browsers and model keys; the ChatGPT sign-in; the key for stand-ins.
const SECRETS: [&str; 4] = ["auth", "chatgpt.json", "chatgpt-host", "masking.key"];

/// Why a backup could not be made or restored, for the user.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BackupError(String);

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        BackupError(e.to_string())
    }
}

type Result<T> = std::result::Result<T, BackupError>;

fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(BackupError(why.into()))
}

/// The last entry of a backup.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    format: u32,
    /// Version of Stewpot that made it.
    pub made_by: String,
    /// When.
    pub created_at: String,
    /// Who made it. Sessions belong to a user name, and only that user sees them.
    pub owner: String,
    /// True when it holds access tokens, signed-in browsers, model keys and the ChatGPT sign-in.
    pub secrets: bool,
    /// Sessions whose log was already damaged.
    #[serde(default)]
    pub damaged: Vec<String>,
    /// Hash of every entry.
    files: BTreeMap<String, String>,
}

impl Manifest {
    /// How many sessions it holds.
    pub fn sessions(&self) -> usize {
        self.files.keys().filter(|k| k.starts_with("state/sessions/") && k.ends_with("/meta.json")).count()
    }

    /// How many files it holds.
    pub fn files(&self) -> usize {
        self.files.len()
    }
}

struct Archive<W: Write> {
    tar: tar::Builder<W>,
    hashes: BTreeMap<String, String>,
}

impl<W: Write> Archive<W> {
    fn add(&mut self, name: &str, bytes: &[u8], program: bool) -> Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_size(bytes.len() as u64);
        h.set_mode(if program { 0o700 } else { 0o600 });
        h.set_mtime(time::OffsetDateTime::now_utc().unix_timestamp().max(0) as u64);
        self.tar.append_data(&mut h, name, bytes)?;
        self.hashes.insert(name.into(), sha256_hex(bytes));
        Ok(())
    }

    /// Add a file or a folder. Links are not followed: they can lead anywhere.
    fn add_path(&mut self, name: &str, path: &Path, skipped: &mut Vec<String>) -> Result<()> {
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if gone(&e) => return Ok(()),
            Err(e) => return fail(format!("{}: {e}", path.display())),
        };
        if meta.is_dir() {
            let mut names = vec![];
            for e in std::fs::read_dir(path)? {
                match e?.file_name().into_string() {
                    Ok(n) if safe(&n) => names.push(n),
                    Ok(n) => skipped.push(format!("{} (its name)", path.join(n).display())),
                    Err(n) => skipped.push(format!("{} (its name)", path.join(n).display())),
                }
            }
            names.sort();
            // Locks mean nothing elsewhere.
            for n in names.iter().filter(|n| !n.ends_with(".lock")) {
                self.add_path(&format!("{name}/{n}"), &path.join(n), skipped)?;
            }
        } else if meta.is_file() {
            match std::fs::read(path) {
                Ok(bytes) => self.add(name, &bytes, is_program(&meta))?,
                Err(e) if gone(&e) => {}
                Err(e) => return fail(format!("{}: {e}", path.display())),
            }
        } else {
            skipped.push(format!("{} (a link)", path.display()));
        }
        Ok(())
    }
}

#[cfg(unix)]
fn is_program(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o100 != 0
}
#[cfg(not(unix))]
fn is_program(_: &std::fs::Metadata) -> bool {
    false
}

/// A name that is one plain path component on every system.
fn safe(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', ':']) && !name.chars().any(char::is_control)
}

/// Every record below `key`, except logs and locks.
pub(crate) fn records(store: &dyn Store, key: &str, out: &mut BTreeMap<String, Vec<u8>>) -> io::Result<()> {
    let names = store.list(key)?;
    if names.is_empty() {
        // Deleted meanwhile, or never there.
        if let Some(bytes) = store.get(key)? {
            out.insert(key.into(), bytes);
        }
    }
    for n in names.iter().filter(|n| *n != LOG && !n.ends_with(".lock")) {
        records(store, &format!("{key}/{n}"), out)?;
    }
    Ok(())
}

/// Read until two reads agree. Something that changes all the time is taken as last read.
fn settled<T: PartialEq>(read: impl Fn() -> io::Result<T>) -> io::Result<T> {
    let mut last = read()?;
    for _ in 0..20 {
        let next = read()?;
        if next == last {
            break;
        }
        last = next;
    }
    Ok(last)
}

fn usable(store: &dyn Store) -> Result<()> {
    if store.name() == "memory" {
        return fail("sessions are kept in memory only here (`sessions = \"temporary\"`), so there is nothing to back up or restore");
    }
    Ok(())
}

/// What a backup came to.
#[derive(Debug)]
pub struct BackedUp {
    /// The manifest.
    pub manifest: Manifest,
    /// Files left out, and why.
    pub skipped: Vec<String>,
}

/// Write a backup of everything `cfg` points to. A service may be running.
pub fn backup(cfg: &EngineConfig, owner: &str, secrets: bool, out: impl Write) -> Result<BackedUp> {
    let store = cfg.open_store();
    usable(&*store)?;
    let mut a = Archive { tar: tar::Builder::new(out), hashes: BTreeMap::new() };
    let (mut skipped, mut damaged) = (vec![], vec![]);

    // First what refers to sessions and artifacts, then those: a new one is there before
    // anything refers to it.
    let top = settled(|| {
        let mut all = BTreeMap::new();
        RECORDS.iter().filter(|k| ![HOST_RECORD, NOTIFICATIONS_RECORD, RENAMED[1].1].contains(k)).try_for_each(|k| records(&*store, k, &mut all))?;
        Ok(all)
    })?;
    for (k, bytes) in &top {
        a.add(&format!("state/{k}"), bytes, false)?;
    }
    for tree in TREES {
        for id in store.list(tree)? {
            let key = format!("{tree}/{id}");
            let read = || {
                let mut all = BTreeMap::new();
                records(&*store, &key, &mut all)?;
                all.retain(|k: &String, _| !k.contains(crate::repeat::IN_SESSION));
                Ok(all)
            };
            if *tree != "sessions" {
                for (k, bytes) in settled(read)? {
                    a.add(&format!("state/{k}"), &bytes, false)?;
                }
                continue;
            }
            let session = SessionId(id.clone());
            // The records are the same before and after the log was read, so they belong to it.
            let mut before = match read() {
                // One without its key does not keep the others out.
                Err(e) if store.get(&format!("{key}/meta.json")).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData) => {
                    skipped.push(format!("session {id} ({e})"));
                    continue;
                }
                r => r?,
            };
            let mut log = store.read_log(&session);
            for _ in 0..20 {
                let after = read()?;
                if after == before {
                    break;
                }
                before = after;
                log = store.read_log(&session);
            }
            for (k, bytes) in &before {
                a.add(&format!("state/{k}"), bytes, false)?;
            }
            match log {
                Ok(lines) => {
                    if crate::eventlog::verify(&lines).is_err() {
                        damaged.push(id);
                    }
                    let text: String = lines.iter().flat_map(|l| [l.as_str(), "\n"]).collect();
                    a.add(&format!("state/{key}/{LOG}"), text.as_bytes(), false)?;
                }
                Err(e) => skipped.push(format!("the log of session {id} ({e})")),
            }
        }
    }
    let config = stewpot_protocol::folders::config_dir(&cfg.data_dir);
    for f in FILES {
        a.add_path(&format!("files/{f}"), &place(&config, &cfg.data_dir, f).join(f), &mut skipped)?;
    }
    a.add_path("memory", &cfg.memory_root(), &mut skipped)?;
    if secrets {
        for f in SECRETS {
            a.add_path(&format!("secrets/{f}"), &cfg.data_dir.join(f), &mut skipped)?;
        }
    }
    if a.hashes.is_empty() {
        return fail(format!("there is nothing to back up in {}", cfg.data_dir.display()));
    }
    let manifest = Manifest {
        format: FORMAT,
        made_by: format!("stewpot {}", env!("CARGO_PKG_VERSION")),
        created_at: now(),
        owner: owner.into(),
        secrets,
        damaged,
        files: std::mem::take(&mut a.hashes),
    };
    a.add(MANIFEST, &serde_json::to_vec_pretty(&manifest).map_err(io::Error::from)?, false)?;
    a.tar.into_inner()?.flush()?;
    Ok(BackedUp { manifest, skipped })
}

/// What a restore did.
#[derive(Debug)]
pub struct Restored {
    /// The manifest of the backup.
    pub manifest: Manifest,
    /// Where the state that was there before went, if there was any.
    pub moved: Option<PathBuf>,
}

/// Removes the folder a backup is unpacked in.
struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// True for the names [`backup`] gives its entries.
fn known(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    let within = |all: &[&str]| parts.len() > 1 && all.contains(&parts[1]);
    parts.iter().all(|p| safe(p))
        && match parts[0] {
            "state" => (within(&RECORDS) || within(TREES)) && crate::store::check_key(&parts[1..].join("/")).is_ok(),
            "files" => within(&FILES),
            "secrets" => within(&SECRETS),
            "memory" => parts.len() > 1,
            _ => false,
        }
}

/// Unpack into `stage` and check that everything is there, unchanged, and that the hash chain
/// of every session holds.
fn unpack(input: impl Read, stage: &Path) -> Result<Manifest> {
    let mut found = BTreeMap::new();
    let mut manifest: Option<Manifest> = None;
    let mut tar = tar::Archive::new(input);
    for entry in tar.entries()? {
        let mut e = entry.map_err(|_| BackupError("this is not a Stewpot backup, or part of it is missing".into()))?;
        let name = String::from_utf8(e.path_bytes().into_owned()).unwrap_or_default();
        if manifest.is_some() || !e.header().entry_type().is_file() || (name != MANIFEST && !known(&name)) {
            return fail(format!("this is not a Stewpot backup: it holds {name:?}"));
        }
        let mut bytes = vec![];
        e.read_to_end(&mut bytes)?;
        if bytes.len() as u64 != e.size() {
            return fail("part of the backup is missing");
        }
        if name == MANIFEST {
            let format = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|v| v["format"].as_u64());
            if format != Some(FORMAT.into()) {
                return fail("this backup was made by another version of Stewpot, which this one cannot read");
            }
            manifest = Some(serde_json::from_slice(&bytes).map_err(|e| BackupError(format!("{MANIFEST}: {e}")))?);
            continue;
        }
        let program = e.header().mode().is_ok_and(|m| m & 0o100 != 0);
        create(&stage.join(&name), &bytes, program).map_err(|e| BackupError(format!("{name}: {e}")))?;
        found.insert(name, sha256_hex(&bytes));
    }
    let Some(m) = manifest else { return fail("part of the backup is missing: it has no manifest") };
    let names: BTreeSet<&String> = found.keys().chain(m.files.keys()).collect();
    if let Some(n) = names.into_iter().find(|n| found.get(*n) != m.files.get(*n)) {
        return fail(format!("the backup is damaged: {n} is not what was backed up"));
    }
    for name in found.keys() {
        let Some(id) = name.strip_prefix("state/sessions/").and_then(|n| n.strip_suffix(&format!("/{LOG}"))) else { continue };
        if m.damaged.iter().any(|d| d == id) {
            continue;
        }
        let lines: Vec<String> = std::fs::read_to_string(stage.join(name))?.lines().map(String::from).collect();
        match crate::eventlog::verify(&lines) {
            Ok(events) if events.iter().all(|e| e.session_id.0 == id) => {}
            Ok(_) => return fail(format!("the backup is damaged: session {id} holds the log of another one")),
            Err(e) => return fail(format!("the backup is damaged: session {id}: {e}")),
        }
    }
    Ok(m)
}

/// Write a file that is not there yet, readable by its owner only, and wait until it is on disk.
fn write_new(path: &Path, bytes: &[u8], program: bool) -> io::Result<()> {
    create(path, bytes, program)?.sync_data()
}

fn create(path: &Path, bytes: &[u8], program: bool) -> io::Result<std::fs::File> {
    if let Some(d) = path.parent() {
        make_private_dir(d)?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(if program { 0o700 } else { 0o600 });
    }
    #[cfg(not(unix))]
    let _ = program;
    let mut f = o.open(path)?;
    f.write_all(bytes)?;
    Ok(f)
}

fn make_private_dir(path: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path)
}

/// Every file below `dir`, as `/`-separated names.
fn files_in(dir: &Path, prefix: &str, out: &mut Vec<String>) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for e in entries {
        let e = e?;
        let name = format!("{prefix}{}", e.file_name().to_string_lossy());
        if e.file_type()?.is_dir() {
            files_in(&e.path(), &format!("{name}/"), out)?;
        } else {
            out.push(name);
        }
    }
    out.sort();
    Ok(())
}

/// The folder that a file of [`FILES`] or [`SECRETS`] is in: settings, skills and themes can be apart (CFG-14).
fn place<'a>(config: &'a Path, data: &'a Path, file: &str) -> &'a Path {
    if ["config.toml", "skills", "themes", "commands"].contains(&file.split('/').next().unwrap_or_default()) { config } else { data }
}

/// Restore a backup into where `cfg` points, or into the folders its own config names. Nothing
/// is written before the whole backup has been checked. State that is already there is refused,
/// or moved aside with `replace`. No service or session may be running.
pub fn restore(cfg: &EngineConfig, input: impl Read, replace: bool) -> Result<Restored> {
    let mut cfg = cfg.clone();
    make_private_dir(&cfg.data_dir)?;
    let stage = Stage(cfg.data_dir.join(format!(".restore-{}", uuid::Uuid::now_v7().simple())));
    make_private_dir(&stage.0)?;
    let manifest = unpack(input, &stage.0)?;

    // The service will look where the restored config says.
    let restored = crate::config::StorageToml::load(&stage.0.join("files"), &cfg.admin.read().map_err(BackupError)?).map_err(BackupError)?;
    restored.apply(&mut cfg).map_err(BackupError)?;
    let store = cfg.open_store();
    usable(&*store)?;

    let running = "Stewpot is running with this data; stop it first";
    let Some(_service) = store.try_lock(crate::schedule::LOCK)? else { return fail(running) };
    for id in store.list("sessions")? {
        if store.log_is_held(&SessionId(id))? {
            return fail(running);
        }
    }
    // A deletion that was cut short is finished here, and not on what is moved aside or restored.
    store.inspect(false)?;

    // What the restore would mix with, by the place it is in.
    let root = store.local_paths().first().cloned();
    let mut old: Vec<(PathBuf, String)> = vec![];
    for k in RECORDS.iter().chain(TREES) {
        if !store.list(k)?.is_empty() || (!TREES.contains(k) && store.get(k)?.is_some()) {
            let Some(root) = &root else { return fail("the storage already holds state, which only an empty one can be restored into") };
            old.push((root.join(k), k.to_string()));
        }
    }
    let config = stewpot_protocol::folders::config_dir(&cfg.data_dir);
    let secrets: &[&str] = if manifest.secrets { &SECRETS } else { &[] };
    old.extend(FILES.iter().chain(secrets).map(|f| (place(&config, &cfg.data_dir, f).join(f), f.to_string())).filter(|(p, _)| p.symlink_metadata().is_ok()));
    if std::fs::read_dir(cfg.memory_root()).is_ok_and(|mut d| d.next().is_some()) {
        old.push((cfg.memory_root(), "memory".into()));
    }
    let mut moved = None;
    if !old.is_empty() {
        if !replace {
            let names: Vec<&str> = old.iter().map(|o| o.1.as_str()).collect();
            return fail(format!(
                "{} already holds {}. Nothing was changed. Restore into an empty place, or pass --replace to move what is there aside",
                cfg.data_dir.display(),
                names.join(", ")
            ));
        }
        let aside = cfg.data_dir.join(format!("replaced-{}", now().replace([':', '.'], "-")));
        make_private_dir(&aside)?;
        for (from, name) in old {
            std::fs::rename(&from, aside.join(&name)).map_err(|e| {
                BackupError(format!("could not move {} to {}: {e}. Nothing was deleted or restored", from.display(), aside.display()))
            })?;
        }
        moved = Some(aside);
    }

    // Opened again: this one knows sessions that were moved aside.
    let store = cfg.open_store();
    let mut names = vec![];
    files_in(&stage.0, "", &mut names)?;
    // Sessions and artifacts before what refers to them.
    names.sort_by_key(|n| n.strip_prefix("state/").is_some_and(|k| !k.contains('/')));
    for name in &names {
        let from = stage.0.join(name);
        let (kind, key) = name.split_once('/').unwrap_or_default();
        let bytes = std::fs::read(&from)?;
        let to = match kind {
            "state" => match key.strip_prefix("sessions/").and_then(|k| k.strip_suffix(&format!("/{LOG}"))) {
                Some(id) => {
                    let Some((mut log, _)) = store.open_log(&SessionId(id.into()))? else { return fail(running) };
                    log.append_all(1, &String::from_utf8_lossy(&bytes).lines().map(String::from).collect::<Vec<_>>())?;
                    log.sync()?;
                    continue;
                }
                None => {
                    store.put(key, &bytes)?;
                    continue;
                }
            },
            "memory" => cfg.memory_root().join(key),
            _ => place(&config, &cfg.data_dir, key).join(key),
        };
        write_new(&to, &bytes, is_program(&from.metadata()?)).map_err(|e| BackupError(format!("{}: {e}", to.display())))?;
    }
    Ok(Restored { manifest, moved })
}

/// A session by ID or name.
pub fn find_session(store: &Arc<dyn Store>, session: &str) -> Result<crate::session::SessionMeta> {
    let load = |id: String| crate::session::SessionMeta::load(&**store, &SessionId(id));
    if SessionId(session.into()).is_well_formed() {
        if let Some(m) = load(session.into()) {
            return Ok(m);
        }
    }
    let named = |m: &crate::session::SessionMeta| m.name.as_deref() == Some(session) || m.agent.as_deref() == Some(session);
    // IDs grow with time: the newest first.
    match store.list("sessions")?.into_iter().rev().filter_map(load).find(named) {
        Some(m) => Ok(m),
        None => fail(format!("no session {session}; `stewpot sessions` lists them")),
    }
}

/// A session as Markdown to read: what was said and which tools ran, without their output.
pub fn transcript(title: &str, events: &[Event]) -> String {
    use crate::attachments::{of_event, told};
    let mut out = format!("# {title}\n");
    let mut say = |who: &str, text: &str| {
        if !text.trim().is_empty() {
            out.push_str(&format!("\n**{who}**\n\n{}\n", text.trim()));
        }
    };
    let mut calls: BTreeMap<String, String> = BTreeMap::new();
    for e in events {
        match &e.kind {
            EventKind::SessionStarted { workspace, model, resumed: false, .. } => say("Session", &format!("In {workspace}, with {model}, from {}", e.ts)),
            EventKind::TurnStarted { text, .. } if e.cause.is_none() => say("You", &told(text, of_event(e))),
            EventKind::TurnStarted { text, .. } => say("Stewpot", text),
            EventKind::InputAdded { text, .. } => say(if e.provenance == stewpot_protocol::Provenance::User { "You" } else { "Added" }, &told(text, of_event(e))),
            EventKind::ModelMessage { message, .. } => {
                let text: Vec<&str> = message.content.iter().filter_map(|b| if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }).collect();
                say("Agent", &text.join("\n"));
            }
            EventKind::ToolRequested { tool, input, .. } => {
                let input = input.to_string();
                let short: String = input.chars().take(400).collect();
                let more = if short.len() < input.len() { "…" } else { "" };
                calls.insert(e.call_id.clone().unwrap_or_default(), format!("{} {short}{more}", tool.trim_start_matches("core.")));
            }
            EventKind::ApprovalResolved { decision, by, timed_out, .. } => {
                let did = if *decision == ApprovalDecision::Reject { "rejected" } else { "allowed" };
                if let Some(c) = calls.get_mut(e.call_id.as_deref().unwrap_or_default()) {
                    c.push_str(&format!("\n{did} by {}", if *timed_out { "nobody: no answer in time" } else { by.as_deref().unwrap_or("you") }));
                }
            }
            EventKind::ToolFinished { tool, outcome, .. } => {
                let call = calls.remove(e.call_id.as_deref().unwrap_or_default()).unwrap_or_else(|| tool.clone());
                let outcome = serde_json::to_value(outcome).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                // Quoted line by line, so nothing in it can end the quote.
                say("Tool", &format!("{call}\n{outcome}").lines().map(|l| format!(">     {l}\n")).collect::<String>());
            }
            EventKind::Error { message, .. } => say("Error", message),
            EventKind::TurnFinished { reason, .. } if reason != "end_turn" => say("Stewpot", &format!("The turn ended: {reason}")),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventlog::{EventLog, EventMeta};
    use crate::store::FileStore;

    struct Place(tempfile::TempDir);

    impl Place {
        fn new() -> Self {
            Place(tempfile::tempdir().unwrap())
        }
        fn dir(&self) -> PathBuf {
            self.0.path().join("data")
        }
        fn cfg(&self) -> EngineConfig {
            EngineConfig { data_dir: self.dir(), ..EngineConfig::from_home() }
        }
        fn text(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir().join(name)).unwrap_or_default()
        }
        fn backup(&self, secrets: bool) -> (Vec<u8>, BackedUp) {
            let mut out = vec![];
            let r = backup(&self.cfg(), "me", secrets, &mut out).unwrap();
            (out, r)
        }
        fn restore(&self, bytes: &[u8]) -> std::result::Result<Restored, String> {
            restore(&self.cfg(), bytes, false).map_err(|e| e.to_string())
        }
    }

    fn session(p: &Place, events: usize) -> String {
        let id = crate::ids::new_session_id();
        let store: Arc<dyn Store> = Arc::new(FileStore::new(p.dir()));
        store.put(&format!("sessions/{}/meta.json", id.0), b"{}").unwrap();
        store.put(&format!("sessions/{}/checkpoints/c1/blob", id.0), &[0, 159, 146]).unwrap();
        let log = EventLog::open(store, id.clone()).unwrap();
        for n in 0..events {
            let kind = EventKind::TurnStarted { text: format!("message {n}"), output_schema: None, idempotency_key: None, attachments: vec![] };
            log.append(kind, EventMeta::default()).unwrap();
        }
        id.0
    }

    fn filled() -> (Place, String) {
        let p = Place::new();
        let id = session(&p, 3);
        let put = |name: &str, text: &str| write_new(&p.dir().join(name), text.as_bytes(), name.ends_with(".sh")).unwrap();
        put("agents.json", "[]");
        put("artifact-host.json", "\"http://here\"");
        put("artifacts/a1/meta.json", "{}");
        put("artifacts/a1/v1", "page");
        put("config.toml", "");
        put("plugins/p/hook.sh", "true");
        put("themes/dusk.toml", "dusk");
        put("memory/me/user/pref.md", "tabs");
        put("chatgpt.json", "SECRET");
        put("auth/tokens.json", "SECRET");
        put("something-new.json", "SECRET");
        (p, id)
    }

    #[test]
    fn everything_comes_back_except_secrets_unless_asked() {
        let (p, id) = filled();
        let (plain, r) = p.backup(false);
        assert_eq!((r.manifest.sessions(), r.skipped.len(), r.manifest.damaged.len()), (1, 0, 0));
        assert!(!String::from_utf8_lossy(&plain).contains("SECRET"));

        let q = Place::new();
        q.restore(&plain).unwrap();
        let log = format!("sessions/{id}/events.jsonl");
        assert_eq!(q.text(&log), p.text(&log));
        assert_eq!(std::fs::read(q.dir().join(format!("sessions/{id}/checkpoints/c1/blob"))).unwrap(), [0, 159, 146]);
        assert_eq!((q.text("artifacts/a1/v1").as_str(), q.text("memory/me/user/pref.md").as_str(), q.text("themes/dusk.toml").as_str()), ("page", "tabs", "dusk"));
        for gone in ["chatgpt.json", "auth", "something-new.json", "artifact-host.json"] {
            assert!(!q.dir().join(gone).exists(), "{gone}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |n: &str| std::fs::metadata(q.dir().join(n)).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode("plugins/p/hook.sh"), mode("config.toml"), mode("memory")), (0o700, 0o600, 0o700));
        }
        assert!(std::fs::read_dir(q.dir()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".restore")));

        let (full, _) = p.backup(true);
        let q = Place::new();
        q.restore(&full).unwrap();
        assert_eq!((q.text("chatgpt.json"), q.text("auth/tokens.json")), ("SECRET".into(), "SECRET".into()));
        assert!(!q.dir().join("something-new.json").exists());
    }

    /// CLD-27: what is encrypted is readable in the backup, and encrypted again where the restored settings say so.
    #[test]
    fn encrypted_sessions_are_backed_up_and_restored() {
        let (p, plain) = filled();
        write_new(&p.dir().join("config.toml.new"), b"[storage]\nencrypt = true\n", false).unwrap();
        std::fs::rename(p.dir().join("config.toml.new"), p.dir().join("config.toml")).unwrap();
        let on = |p: &Place| EngineConfig { encrypt_sessions: true, ..p.cfg() };
        let store = on(&p).open_store();
        let ids = [(), ()].map(|()| crate::ids::new_session_id());
        for id in &ids {
            store.put(&format!("sessions/{}/meta.json", id.0), b"{\"name\": \"plum\"}").unwrap();
            store.put(&format!("sessions/{}/calls/2026-01-01_a.json", id.0), b"an answer").unwrap();
            let kind = EventKind::TurnStarted { text: "a plum".into(), output_schema: None, idempotency_key: None, attachments: vec![] };
            EventLog::open(store.clone(), id.clone()).unwrap().append(kind, EventMeta::default()).unwrap();
        }
        // One lost its key.
        let keys = || std::fs::read_dir(p.dir().join("session-keys")).unwrap().map(|e| e.unwrap().path());
        std::fs::remove_file(keys().find(|k| k.to_str().unwrap().contains(&ids[1].0)).unwrap()).unwrap();
        let (bytes, r) = p.backup(false);
        let said = String::from_utf8_lossy(&bytes);
        assert!(said.contains("a plum") && !said.contains("an answer"));
        assert!(r.skipped.len() == 1 && r.skipped[0].contains(&ids[1].0) && r.skipped[0].contains("its key is not in"), "{:?}", r.skipped);
        let c = crate::store::moving::check(&*on(&p).open_store(), false).unwrap();
        assert!(c.sessions == 3 && !c.problems.is_empty() && c.problems.iter().all(|w| w.contains(&ids[1].0)), "{:?}", c.problems);

        // Into a place that had one of them plain, and keys elsewhere.
        let q = Place::new();
        let store = q.cfg().open_store();
        store.put(&format!("sessions/{}/meta.json", ids[0].0), b"{}").unwrap();
        EventLog::open(store, ids[0].clone()).unwrap();
        // The deletion of an encrypted one was cut short before it began.
        let cut = crate::ids::new_session_id();
        let store = on(&q).open_store();
        store.put(&format!("sessions/{}/meta.json", cut.0), b"{}").unwrap();
        let key = std::fs::read_dir(q.dir().join("session-keys")).unwrap().next().unwrap().unwrap().path();
        let note = &crate::ids::sha256_hex(store.place().as_bytes())[..16];
        std::fs::write(key.with_extension(format!("{note}.deleting")), "").unwrap();
        restore(&EngineConfig { keys_dir: Some(q.0.path().join("elsewhere")), ..q.cfg() }, &bytes[..], true).unwrap();
        for id in [&ids[0].0, &plain] {
            assert!(q.text(&format!("sessions/{id}/events.jsonl")).starts_with("stewpot-sealed-1:"), "{id}");
            assert_eq!(q.cfg().open_store().read_log(&SessionId(id.clone())).unwrap(), p.cfg().open_store().read_log(&SessionId(id.clone())).unwrap());
        }
        assert!(!q.0.path().join("elsewhere").exists() && key.exists());
    }

    #[test]
    fn existing_state_is_refused_or_moved_aside() {
        let (p, id) = filled();
        let (bytes, _) = p.backup(false);
        let q = Place::new();
        let other = session(&q, 1);
        write_new(&q.dir().join("auth/tokens.json"), b"mine", false).unwrap();
        let e = q.restore(&bytes).unwrap_err();
        assert!(e.contains("already holds sessions") && e.contains("--replace"), "{e}");
        assert!(!q.dir().join("agents.json").exists() && q.dir().join("sessions").join(&other).exists());

        let r = restore(&q.cfg(), &bytes[..], true).unwrap();
        assert!(r.moved.unwrap().join("sessions").join(&other).join(LOG).exists());
        assert!(q.dir().join("sessions").join(&id).exists() && !q.dir().join("sessions").join(&other).exists());
        assert_eq!(q.text("auth/tokens.json"), "mine", "sign-ins stay when the backup has none");
    }

    #[test]
    fn a_running_service_or_open_session_stops_a_restore() {
        let (p, _) = filled();
        let (bytes, _) = p.backup(false);
        let q = Place::new();
        let store = FileStore::new(q.dir());
        let lock = store.try_lock(crate::schedule::LOCK).unwrap().unwrap();
        assert!(q.restore(&bytes).unwrap_err().contains("running"));
        drop(lock);
        let id = SessionId(session(&q, 1));
        let log = store.open_log(&id).unwrap().unwrap();
        assert!(restore(&q.cfg(), &bytes[..], true).unwrap_err().to_string().contains("running"));
        drop(log);
        assert!(restore(&q.cfg(), &bytes[..], true).is_ok());
    }

    /// Pack a backup again with one entry changed, and the manifest to match if `cover` is set.
    fn forge(bytes: &[u8], name: &str, new: &str, cover: bool) -> Vec<u8> {
        let mut entries: Vec<(String, Vec<u8>)> = vec![];
        for e in tar::Archive::new(bytes).entries().unwrap() {
            let mut e = e.unwrap();
            let mut b = vec![];
            e.read_to_end(&mut b).unwrap();
            entries.push((String::from_utf8(e.path_bytes().into_owned()).unwrap(), b));
        }
        let (_, manifest) = entries.pop().unwrap();
        let mut m: Manifest = serde_json::from_slice(&manifest).unwrap();
        entries.retain(|e| e.0 != name);
        entries.push((name.into(), new.into()));
        if cover {
            m.files.insert(name.into(), sha256_hex(new.as_bytes()));
        }
        let mut a = Archive { tar: tar::Builder::new(vec![]), hashes: BTreeMap::new() };
        for (n, b) in &entries {
            let mut h = tar::Header::new_gnu();
            // The library refuses to write `..`; a forger would not.
            h.as_gnu_mut().unwrap().name[..n.len()].copy_from_slice(n.as_bytes());
            h.set_size(b.len() as u64);
            h.set_cksum();
            a.tar.append(&h, &b[..]).unwrap();
        }
        a.add(MANIFEST, &serde_json::to_vec(&m).unwrap(), false).unwrap();
        a.tar.into_inner().unwrap()
    }

    #[test]
    fn damage_and_forgery_change_nothing() {
        let (p, id) = filled();
        let (bytes, _) = p.backup(false);
        let log = format!("state/sessions/{id}/{LOG}");
        let changed = p.text(&format!("sessions/{id}/{LOG}")).replace("message 1", "message X");
        let cut = p.text(&format!("sessions/{id}/{LOG}")).split_inclusive('\n').skip(1).collect::<String>();
        let q = Place::new();
        for (what, bad, why) in [
            ("cut short", bytes[..bytes.len() / 2].to_vec(), "missing"),
            ("empty", vec![], "missing"),
            ("not a backup", b"hello".repeat(300), "not a Stewpot backup"),
            ("a changed log", forge(&bytes, &log, &changed, false), "damaged"),
            ("a changed log with its hash", forge(&bytes, &log, &changed, true), "hash chain broken"),
            ("a log without its start", forge(&bytes, &log, &cut, true), "hash chain broken"),
            ("an extra file", forge(&bytes, "state/sessions/x/extra", "x", false), "damaged"),
            ("a path outside", forge(&bytes, "memory/../../evil", "x", true), "not a Stewpot backup"),
            ("a file it never writes", forge(&bytes, "files/stewpot.log", "x", true), "not a Stewpot backup"),
        ] {
            let e = q.restore(&bad).unwrap_err();
            assert!(e.contains(why), "{what}: {e}");
            assert_eq!(std::fs::read_dir(q.dir()).unwrap().count(), 0, "{what} left something behind");
        }
    }

    #[test]
    fn a_damaged_session_is_kept_as_it_is() {
        let (p, id) = filled();
        let path = p.dir().join("sessions").join(&id).join(LOG);
        std::fs::write(&path, std::fs::read_to_string(&path).unwrap().replace("message 1", "message X")).unwrap();
        let (bytes, r) = p.backup(false);
        assert_eq!(r.manifest.damaged, [id.as_str()]);
        let q = Place::new();
        assert_eq!(q.restore(&bytes).unwrap().manifest.damaged, [id.as_str()]);
        assert!(q.text(&format!("sessions/{id}/{LOG}")).contains("message X"));
    }

    #[test]
    fn a_backup_made_while_sessions_are_written_restores() {
        let (p, _) = filled();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (stop, store) = (stop.clone(), Arc::new(FileStore::new(p.dir())) as Arc<dyn Store>);
            std::thread::spawn(move || {
                let log = EventLog::open(store.clone(), crate::ids::new_session_id()).unwrap();
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    n += 1;
                    log.append(EventKind::TurnStarted { text: "x".repeat(5000), output_schema: None, idempotency_key: None, attachments: vec![] }, EventMeta::default()).unwrap();
                    store.put("agents.json", format!("[{n}]").as_bytes()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            })
        };
        for _ in 0..8 {
            let (bytes, r) = p.backup(false);
            assert!(r.manifest.damaged.is_empty());
            Place::new().restore(&bytes).unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().unwrap();
    }
}
