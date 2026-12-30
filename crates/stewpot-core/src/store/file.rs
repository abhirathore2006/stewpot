//! The default store: plain files under the data directory.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use stewpot_protocol::SessionId;

use super::{check_key, LogWriter, OpenedLog, Store, StoreLock};

/// Lock attempts (25 ms apart) before a log counts as open elsewhere.
const LOCK_RETRIES: u32 = 20;
/// Marks files that are still being written.
const TMP: &str = ".tmp";

/// Records are files named by their key; a log is `sessions/<id>/events.jsonl`, held through
/// an exclusive lock on `writer.lock` beside it.
pub struct FileStore {
    root: PathBuf,
}

impl FileStore {
    /// A store in `root`, usually `~/.stewpot`. Directories are created as needed.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        FileStore { root: root.into() }
    }

    fn path(&self, key: &str) -> io::Result<PathBuf> {
        check_key(key)?;
        Ok(self.root.join(key))
    }

    fn session_dir(&self, id: &SessionId) -> io::Result<PathBuf> {
        self.path(&format!("sessions/{}", id.0))
    }
}

/// Of the user's only. The folder of the store may be one that others can look into.
fn private(how: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(how, 0o600);
    how
}

fn make_folder(dir: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.recursive(true).create(dir)
}

/// The same for a folder that is there already, perhaps of an earlier version or made by somebody else.
fn close_folder(dir: &Path) -> io::Result<()> {
    make_folder(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = std::fs::metadata(dir)?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        if m.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} belongs to another user", dir.display())));
        }
        if m.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Lock a file, retrying for a short, bounded time: a child process between fork and exec
/// briefly holds a copy of the descriptor, and with it the lock.
fn lock_file(path: &Path, retries: u32) -> io::Result<Option<File>> {
    let f = private(OpenOptions::new().create(true).truncate(false).write(true)).open(path)?;
    for attempt in 0.. {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(TryLockError::WouldBlock) if attempt < retries => std::thread::sleep(Duration::from_millis(25)),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    unreachable!()
}

/// The complete lines of a log file and their length in bytes.
fn complete_lines(path: &Path) -> io::Result<(Vec<String>, u64)> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((vec![], 0)),
        Err(e) => return Err(e),
    };
    // Whatever follows the last newline was cut off by a crash.
    let len = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let text = std::str::from_utf8(&bytes[..len]).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((text.split_terminator('\n').map(String::from).collect(), len as u64))
}

struct FileLog {
    file: File,
    next: u64,
    /// Bytes of the entries written whole.
    len: u64,
    /// A write failed, so half a line may follow them.
    torn: bool,
    _lock: File,
}

impl FileLog {
    /// Cut off what a failed write left, or the next entry would be joined to it.
    fn mend(&mut self) -> io::Result<()> {
        self.file.set_len(self.len)?;
        self.file.seek(SeekFrom::Start(self.len))?;
        self.torn = false;
        Ok(())
    }
}

impl LogWriter for FileLog {
    fn append(&mut self, seq: u64, line: &str) -> io::Result<()> {
        if seq != self.next {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("expected entry {}, got {seq}", self.next)));
        }
        if self.torn {
            self.mend()?;
        }
        let line = format!("{line}\n");
        if let Err(e) = self.file.write_all(line.as_bytes()) {
            // Such as on a full disk. If this fails too, it is tried again before the next entry.
            self.torn = true;
            let _ = self.mend();
            return Err(e);
        }
        self.len += line.len() as u64;
        self.next += 1;
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

struct FileLock(#[allow(dead_code)] File);
impl StoreLock for FileLock {}

impl Store for FileStore {
    fn name(&self) -> &str {
        "file"
    }

    fn local_paths(&self) -> Vec<PathBuf> {
        vec![self.root.clone()]
    }

    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>> {
        let dir = self.session_dir(id)?;
        close_folder(&self.root.join("sessions"))?;
        close_folder(&dir)?;
        let Some(lock) = lock_file(&dir.join("writer.lock"), LOCK_RETRIES)? else { return Ok(None) };
        let path = dir.join("events.jsonl");
        let (lines, len) = complete_lines(&path)?;
        // Not opened for appending: Windows refuses set_len on such a handle.
        let file = private(OpenOptions::new().create(true).truncate(false).write(true)).open(&path)?;
        let mut log = FileLog { file, next: lines.len() as u64 + 1, len, torn: true, _lock: lock };
        log.mend()?;
        Ok(Some((Box::new(log), lines)))
    }

    fn log_is_held(&self, id: &SessionId) -> io::Result<bool> {
        let lock = self.session_dir(id)?.join("writer.lock");
        Ok(lock.exists() && lock_file(&lock, 0)?.is_none())
    }

    fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>> {
        Ok(complete_lines(&self.session_dir(id)?.join("events.jsonl"))?.0)
    }

    fn delete_session(&self, id: &SessionId) -> io::Result<bool> {
        let dir = self.session_dir(id)?;
        // Nothing here may lead out of the store.
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a folder", dir.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(e) => return Err(e),
        }
        let Some(lock) = lock_file(&dir.join("writer.lock"), LOCK_RETRIES)? else { return Ok(false) };
        // Without its meta the session is gone for everyone, so an interrupted delete leaves no half session.
        self.delete(&format!("sessions/{}/meta.json", id.0))?;
        for e in std::fs::read_dir(&dir)?.flatten().filter(|e| e.file_name() != "writer.lock") {
            if e.file_type()?.is_dir() {
                std::fs::remove_dir_all(e.path())?;
            } else {
                std::fs::remove_file(e.path())?;
            }
        }
        drop(lock);
        std::fs::remove_dir_all(&dir)?;
        Ok(true)
    }

    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(self.path(key)?) {
            Ok(b) => Ok(Some(b)),
            // The second when a record is where a folder would be.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(None),
            // A folder that records were in once. Systems disagree on the error for it.
            Err(_) if self.path(key)?.is_dir() => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = self.path(key)?;
        if let Some(dir) = path.parent() {
            make_folder(dir)?;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // Unique per writer, so two writers of one key never share a half-written file.
        let tmp = path.with_file_name(format!(".{name}.{}.{}{TMP}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut opts = OpenOptions::new();
        private(opts.write(true).create_new(true));
        let done = opts.open(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_data())).and_then(|()| std::fs::rename(&tmp, &path));
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        match std::fs::remove_file(self.path(key)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        let rd = match std::fs::read_dir(self.path(prefix)?) {
            Ok(rd) => rd,
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        // Names no key can have, such as `.DS_Store` and files being written, are not records.
        let mut names: Vec<String> =
            rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| check_key(n).is_ok()).collect();
        names.sort();
        Ok(names)
    }

    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>> {
        let path = self.path(&format!("{name}.lock"))?;
        std::fs::create_dir_all(&self.root)?;
        Ok(lock_file(&path, 0)?.map(|f| Box::new(FileLock(f)) as Box<dyn StoreLock>))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conforms() {
        let dir = tempfile::tempdir().unwrap();
        super::super::conformance::check(&|| std::sync::Arc::new(FileStore::new(dir.path())));
    }

    /// The store can be a folder that others look into, and sessions hold what the user said.
    #[cfg(unix)]
    #[test]
    fn nobody_else_reads_a_session() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        // One of an earlier version.
        let old = dir.path().join("sessions/s_1");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
        let store = FileStore::new(dir.path());
        for id in ["s_1", "s_2"] {
            store.put(&format!("sessions/{id}/meta.json"), b"{}").unwrap();
            drop(store.open_log(&SessionId(id.into())).unwrap().unwrap());
            for (of, want) in [("", 0o700), ("/meta.json", 0o600), ("/events.jsonl", 0o600), ("/writer.lock", 0o600)] {
                assert_eq!(std::fs::metadata(dir.path().join(format!("sessions/{id}{of}"))).unwrap().mode() & 0o777, want, "{id}{of}");
            }
        }
        assert_eq!(std::fs::metadata(dir.path().join("sessions")).unwrap().mode() & 0o777, 0o700);
    }

    /// As on a disk that fills up in the middle of an entry, and has room again later.
    #[test]
    fn a_failed_write_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, "one\n").unwrap();
        let open = |write: bool| OpenOptions::new().read(true).write(write).open(&path).unwrap();
        // A handle that cannot write makes both the entry and the repair fail.
        let mut log = FileLog { file: open(false), next: 2, len: 4, torn: false, _lock: open(false) };
        assert!(log.append(2, "two").is_err() && log.torn);
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"tw").unwrap();
        assert!(log.append(2, "two").is_err(), "nothing is written before the repair works");
        log.file = open(true);
        log.append(2, "two").unwrap();
        log.append(3, "three").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\nthree\n");
    }

    #[test]
    fn a_torn_line_is_dropped_and_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let id = crate::ids::new_session_id();
        store.open_log(&id).unwrap().unwrap().0.append(1, "one").unwrap();
        let path = dir.path().join("sessions").join(&id.0).join("events.jsonl");
        // Cut in the middle of a two-byte character.
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"tw\xc3").unwrap();
        assert_eq!(store.read_log(&id).unwrap(), ["one"]);
        let (mut w, lines) = store.open_log(&id).unwrap().unwrap();
        assert_eq!(lines, ["one"]);
        w.append(2, "two").unwrap();
        assert_eq!(store.read_log(&id).unwrap(), ["one", "two"]);
    }

    #[cfg(unix)]
    #[test]
    fn records_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        FileStore::new(dir.path()).put("a/b.json", b"x").unwrap();
        assert_eq!(std::fs::metadata(dir.path().join("a/b.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
