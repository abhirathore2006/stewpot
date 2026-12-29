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
pub(crate) mod moving;
mod sealed;
mod split;

pub use file::FileStore;
pub use mem::MemStore;
pub use moving::{check, move_to, Checked, Moved, Options};
pub use sealed::SealedStore;
pub use split::{Objects, SplitStore};

/// Address published artifacts are served on. Belongs to this machine, not to the state.
pub(crate) const HOST_RECORD: &str = "artifact-host.json";
/// Notifications and what has to be sent. Belongs to this machine too: a copy must not send them again.
pub(crate) const NOTIFICATIONS_RECORD: &str = "notifications.json";
/// The task list that named agents share.
pub(crate) const SHARED_TASKS_RECORD: &str = "shared_tasks.json";
/// Records that had another name in earlier versions: the name now, then the one before. The old one
/// is read while the new one is not there, and goes away when the new one is written.
pub(crate) const RENAMED: [(&str, &str); 2] = [(SHARED_TASKS_RECORD, "board.json"), (NOTIFICATIONS_RECORD, "notices.json")];
/// Records at the top of a store. A backup takes these and [`TREES`], so each has to be listed.
pub(crate) const RECORDS: [&str; 12] = [
    "agents.json", SHARED_TASKS_RECORD, "mail.json", "schedules.json", "spend.json", "published.json", HOST_RECORD, NOTIFICATIONS_RECORD, crate::untrusted::FILES, crate::server_skills::RECORD,
    RENAMED[0].1, RENAMED[1].1,
];
/// Says that everything here was moved, or is being moved. About this store, so it never moves along.
pub(crate) const MOVE_RECORD: &str = "moving.json";
/// What has records and logs below it.
pub(crate) const TREES: &[&str] = &["sessions", "artifacts"];
/// Every tree. The others are in no backup, because a copy must not act on them again, but move
/// along with the rest.
pub(crate) const ALL_TREES: &[&str] = &["sessions", "artifacts", "webhooks", "calls"];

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

    /// Where it is, for the user. Never with a password in it.
    fn place(&self) -> String {
        match self.local_paths().first() {
            Some(p) => format!("files in {}", p.display()),
            None => self.name().to_string(),
        }
    }

    /// Files on this machine that hold the keys to the store. No tool may read or write them.
    fn private_files(&self) -> Vec<std::path::PathBuf> {
        vec![]
    }

    /// Passwords and keys of the store, which must not show up in sessions or telemetry.
    fn secrets(&self) -> Vec<String> {
        vec![]
    }

    /// An error when it cannot be used: not there, a wrong password, a missing bucket.
    fn reach(&self) -> io::Result<()> {
        self.get(HOST_RECORD).map(drop)
    }

    /// Why the store does not answer, when the last call found it away.
    fn fault(&self) -> Option<String> {
        None
    }

    /// Open a session's log for writing. `None` when another writer has it open.
    ///
    /// The lines already in the log come back with the writer, so nothing can be written
    /// between reading them and holding the log.
    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>>;

    /// Whether a writer has the log open, asked once and without reading it. For what is shown and looked at again.
    fn log_is_held(&self, id: &SessionId) -> io::Result<bool> {
        Ok(self.open_log(id)?.is_none())
    }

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

    /// The record `name` of everything directly below `tree`, such as every session's `meta.json`.
    /// A store on another machine does this in one round trip.
    fn get_below(&self, tree: &str, name: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        let mut out = vec![];
        for id in self.list(tree)? {
            if let Some(b) = self.get(&format!("{tree}/{id}/{name}"))? {
                out.push((id, b));
            }
        }
        Ok(out)
    }

    /// Look for what the store itself can find wrong, one sentence each. With `clean`, remove what
    /// belongs to nothing any more.
    fn inspect(&self, clean: bool) -> io::Result<Vec<String>> {
        let _ = clean;
        Ok(vec![])
    }

    /// Take a named lock, held until the guard is dropped or the process ends. `None` when
    /// someone else holds it.
    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>>;
}

/// Appends to one session's log. Dropping it lets another writer open the log.
pub trait LogWriter: Send {
    /// Append one line (no newline in it) as entry `seq`, counting from 1. The backend must
    /// refuse a `seq` that is already taken, so a writer that lost the log cannot fork it.
    ///
    /// After an error the entry does not count as written: the next one takes its number.
    fn append(&mut self, seq: u64, line: &str) -> io::Result<()>;

    /// Append several lines, the first as entry `seq`.
    fn append_all(&mut self, seq: u64, lines: &[String]) -> io::Result<()> {
        lines.iter().zip(seq..).try_for_each(|(l, n)| self.append(n, l))
    }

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

/// The name a record had before, if it had another.
fn old_name(key: &str) -> Option<&'static str> {
    RENAMED.iter().find(|(new, _)| *new == key).map(|(_, old)| *old)
}

/// Read a record, also when only an earlier version wrote it. When both are there the new one counts:
/// the old one was left behind when that was written.
fn read(store: &dyn Store, key: &str) -> io::Result<Option<Vec<u8>>> {
    match (store.get(key)?, old_name(key)) {
        (None, Some(old)) => store.get(old),
        (found, _) => Ok(found),
    }
}

/// Read a JSON record. A missing or unreadable one is `None`; the latter is logged.
pub fn get_json<T: serde::de::DeserializeOwned>(store: &dyn Store, key: &str) -> Option<T> {
    let read = read(store, key).and_then(|b| b.map(|b| serde_json::from_slice(&b).map_err(io::Error::from)).transpose());
    read.unwrap_or_else(|e| {
        tracing::error!("could not read {key}: {e}");
        None
    })
}

/// Read a JSON record. One that is there and cannot be read is an error.
pub(crate) fn json_if_there<T: serde::de::DeserializeOwned>(store: &dyn Store, key: &str) -> io::Result<Option<T>> {
    read(store, key)?.map(|b| serde_json::from_slice(&b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{key}: {e}")))).transpose()
}

/// Read a JSON record in order to change it; the default when there is none. One that cannot be read
/// is an error: taking it for an empty one would write over what it holds.
pub(crate) fn read_json<T: serde::de::DeserializeOwned + Default>(store: &dyn Store, key: &str) -> io::Result<T> {
    match read(store, key)? {
        Some(b) => serde_json::from_slice(&b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{key}: {e}"))),
        None => Ok(T::default()),
    }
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
    debug_assert!(RECORDS.contains(&key) || key == MOVE_RECORD || TREES.iter().any(|t| key.starts_with(t)), "{key} would be missing from backups");
    store.put(key, &serde_json::to_vec_pretty(value)?)?;
    // Only now, so that there is one at any time.
    if let Some(old) = old_name(key) {
        store.delete(old)?;
    }
    Ok(())
}

#[cfg(test)]
mod renamed_tests {
    use super::*;

    /// A record that only an earlier version wrote is read, and has its new name when it is written.
    #[test]
    fn a_record_with_an_old_name_is_read_until_the_new_one_is_there() {
        for (new, old) in RENAMED {
            let dir = tempfile::tempdir().unwrap();
            let s = FileStore::new(dir.path());
            s.put(old, b"[1]").unwrap();
            assert_eq!((get_json::<Vec<u8>>(&s, new), read_json::<Vec<u8>>(&s, new).unwrap()), (Some(vec![1]), vec![1]));
            put_json(&s, new, &[1, 2]).unwrap();
            assert!(s.get(old).unwrap().is_none(), "{old} would come back when {new} is removed");
            // Both, as after a stop between the two steps.
            s.put(old, b"[1]").unwrap();
            assert_eq!((get_json::<Vec<u8>>(&s, new), read_json::<Vec<u8>>(&s, new).unwrap()), (Some(vec![1, 2]), vec![1, 2]));
            // A new one that is torn is an error, and not a reason to go back to the old one.
            s.put(new, b"[1,").unwrap();
            assert!(read_json::<Vec<u8>>(&s, new).is_err() && get_json::<Vec<u8>>(&s, new).is_none());
        }
    }
}
