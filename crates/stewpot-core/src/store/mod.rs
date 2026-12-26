//! Where the engine keeps its state (P-3): session logs, small records and locks.
//!
//! [`FileStore`] on the local disk is the default. Another backend implements [`Store`],
//! passes [`conformance::check`], and is set as
//! [`EngineConfig::store`](crate::EngineConfig::store).
//!
//! A store only keeps bytes. Numbering events, chaining their hashes and checking the chain
//! happen above it in [`EventLog`](crate::eventlog::EventLog), so a log means the same thing
//! in every backend and can move between them unchanged.
//!
//! Keys are `/`-separated paths such as `sessions/<id>/meta.json`. Config files, skills,
//! plugins, memory, access tokens and scratchpads are not in the store; they are files.

use std::io;

use stewpot_protocol::SessionId;

pub mod conformance;
mod file;
mod mem;

pub use file::FileStore;
pub use mem::MemStore;

/// Address published artifacts are served on. Belongs to this machine, not to the state.
pub(crate) const HOST_RECORD: &str = "artifact-host.json";
/// Notices and what has to be sent. Belongs to this machine too: a copy must not send them again.
pub(crate) const NOTICES_RECORD: &str = "notices.json";
/// Records at the top of a store. A backup takes these and [`TREES`], so each has to be listed.
pub(crate) const RECORDS: [&str; 8] =
    ["agents.json", "board.json", "mail.json", "schedules.json", "spend.json", "published.json", HOST_RECORD, NOTICES_RECORD];
/// What has records and logs below it.
pub(crate) const TREES: &[&str] = &["sessions", "artifacts"];

/// A log opened for writing, with the lines already in it.
pub type OpenedLog = (Box<dyn LogWriter>, Vec<String>);

/// Durable state behind the engine.
pub trait Store: Send + Sync {
    /// Name, for `doctor` and logs.
    fn name(&self) -> &str;

    /// Directories on this machine that hold the state. No tool may read or write them.
    fn local_paths(&self) -> Vec<std::path::PathBuf> {
        vec![]
    }

    /// Open a session's log for writing. `None` when another writer has it open.
    ///
    /// The lines already in the log come back with the writer, so nothing can be written
    /// between reading them and holding the log.
    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>>;

    /// The complete lines of a log, oldest first; none if it does not exist. Works while a
    /// writer has the log open. A line that was only partly written is left out.
    fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>>;

    /// Delete a session: its log and every record below `sessions/<id>`. False, with nothing
    /// deleted, while a writer has the log open. A session that is not there counts as deleted.
    fn delete_session(&self, id: &SessionId) -> io::Result<bool>;

    /// Read a record.
    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>>;

    /// Write a record, replacing it whole: a reader sees the old bytes or the new ones.
    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()>;

    /// Delete a record. False when there was none.
    fn delete(&self, key: &str) -> io::Result<bool>;

    /// Names directly below `prefix`, sorted: the next path component of every key and, below
    /// `sessions`, every session with a log. A record has nothing below it.
    fn list(&self, prefix: &str) -> io::Result<Vec<String>>;

    /// Take a named lock, held until the guard is dropped or the process ends. `None` when
    /// someone else holds it.
    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>>;
}

/// Appends to one session's log. Dropping it lets another writer open the log.
pub trait LogWriter: Send {
    /// Append one line (no newline in it) as entry `seq`, counting from 1. The backend must
    /// refuse a `seq` that is already taken, so a writer that lost the log cannot fork it.
    fn append(&mut self, seq: u64, line: &str) -> io::Result<()>;

    /// Make everything appended so far durable.
    fn sync(&mut self) -> io::Result<()>;
}

/// A held lock; dropping it releases the lock.
pub trait StoreLock: Send {}

/// Check a key: non-empty components of letters, digits, `.`, `_` and `-`, none starting with
/// a dot. Keys can carry IDs that came from a client, so this keeps them inside the store.
pub fn check_key(key: &str) -> io::Result<()> {
    let ok = |c: &str| {
        !c.is_empty() && !c.starts_with('.') && c.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if key.split('/').all(ok) {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad store key {key:?}")))
    }
}

/// Read a JSON record. A missing or unreadable one is `None`; the latter is logged.
pub(crate) fn get_json<T: serde::de::DeserializeOwned>(store: &dyn Store, key: &str) -> Option<T> {
    let read = store.get(key).and_then(|b| b.map(|b| serde_json::from_slice(&b).map_err(io::Error::from)).transpose());
    read.unwrap_or_else(|e| {
        tracing::error!("could not read {key}: {e}");
        None
    })
}

/// Take a named lock, waiting a little for whoever holds it, in this process or another. Hold it
/// only for a quick change.
pub(crate) fn wait_lock(store: &dyn Store, name: &str) -> io::Result<Box<dyn StoreLock>> {
    for _ in 0..500 {
        if let Some(l) = store.try_lock(name)? {
            return Ok(l);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, format!("{name} is locked by another process")))
}

/// Write a JSON record.
pub(crate) fn put_json<T: serde::Serialize + ?Sized>(store: &dyn Store, key: &str, value: &T) -> io::Result<()> {
    debug_assert!(RECORDS.contains(&key) || TREES.iter().any(|t| key.starts_with(t)), "{key} would be missing from backups");
    store.put(key, &serde_json::to_vec_pretty(value)?)
}
