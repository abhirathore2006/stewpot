//! Sessions that are encrypted, each with a key of its own (CLD-27).
//!
//! Deleting a session deletes its key as well. What is left of it then, in a backup of the database, an old version in
//! object storage or a block that the disk did not write over, is of no use to anybody. The keys are files on this
//! computer and never go into the store itself.
//!
//! A session is encrypted from its first entry or never. So sessions from before go on as they are, and those that are
//! encrypted are read also when the setting is off again.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use stewpot_protocol::SessionId;

use super::{check_key, LogWriter, OpenedLog, Store, StoreLock};
use crate::shared::private_dir;

/// Starts an encrypted record.
const RECORD: &[u8] = b"stewpot-sealed 1\n";
/// Starts an encrypted line of a log.
const LINE: &str = "stewpot-sealed-1:";
/// Stands for a line that cannot be decrypted. It is no event, so the log counts as damaged from there on.
const UNREADABLE: &str = "(this entry cannot be decrypted)";

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD_NO_PAD;

type Key = Arc<LessSafeKey>;

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// `at` is where it belongs, so that nobody can put it in the place of another.
fn seal(key: &LessSafeKey, at: &str, text: &[u8]) -> io::Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).map_err(|_| io::Error::other("the system gives no random numbers"))?;
    let mut out = text.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(at.as_bytes()), &mut out).map_err(|_| io::Error::other("it could not be encrypted"))?;
    Ok([&nonce[..], &out].concat())
}

fn unseal(key: &LessSafeKey, at: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, text) = sealed.split_first_chunk::<NONCE_LEN>()?;
    let mut text = text.to_vec();
    let len = key.open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(at.as_bytes()), &mut text).ok()?.len();
    text.truncate(len);
    Some(text)
}

/// The session that a record belongs to.
fn session_of(key: &str) -> Option<&str> {
    key.strip_prefix("sessions/")?.split_once('/').map(|(id, _)| id)
}

/// Where the keys of sessions are.
struct Keys {
    dir: PathBuf,
    /// Those that were used. `None` for a session that is not encrypted.
    known: Mutex<HashMap<String, Option<Key>>>,
}

impl Keys {
    fn file(&self, id: &str) -> io::Result<PathBuf> {
        check_key(id)?;
        if id.contains('/') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad session id {id:?}")));
        }
        Ok(self.dir.join(format!("{id}.key")))
    }

    fn known(&self) -> std::sync::MutexGuard<'_, HashMap<String, Option<Key>>> {
        self.known.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The key of a session that is encrypted.
    fn get(&self, id: &str) -> io::Result<Option<Key>> {
        if let Some(k) = self.known().get(id) {
            return Ok(k.clone());
        }
        let file = self.file(id)?;
        let bytes = match std::fs::read(&file) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io::Error::new(e.kind(), format!("the key {} cannot be read: {e}", file.display()))),
        };
        let key = UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| bad(format!("{} is no key", file.display())))?;
        let key = Arc::new(LessSafeKey::new(key));
        self.known().insert(id.into(), Some(key.clone()));
        Ok(Some(key))
    }

    /// A key for a new session. It is on the disk before anything is encrypted with it.
    fn make(&self, id: &str) -> io::Result<Key> {
        let file = self.file(id)?;
        private_dir(&self.dir)?;
        let mut bytes = [0u8; 32];
        SystemRandom::new().fill(&mut bytes).map_err(|_| io::Error::other("the system gives no random numbers"))?;
        let draft = self.dir.join(format!("{id}.{}.new", uuid::Uuid::now_v7().simple()));
        write_new(&draft, &bytes)?;
        // Fails if another process was first. Then its key counts.
        let linked = std::fs::hard_link(&draft, &file);
        let _ = std::fs::remove_file(&draft);
        match linked {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => sync_dir(&self.dir)?,
        }
        self.known().remove(id);
        self.get(id)?.ok_or_else(|| io::Error::other("the new key is gone"))
    }

    fn destroy(&self, id: &str) -> io::Result<()> {
        let file = self.file(id)?;
        self.known().remove(id);
        // Not every disk writes to the same place, so this is only worth a try.
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&file) {
            let _ = io::Write::write_all(&mut f, &[0; 32]).and_then(|()| f.sync_all());
        }
        match std::fs::remove_file(&file) {
            Ok(()) => sync_dir(&self.dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io::Error::new(e.kind(), format!("the session is deleted, but not its key {}: {e}", file.display()))),
        }
    }
}

fn write_new(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(p)?;
    io::Write::write_all(&mut f, bytes)?;
    f.sync_all()
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(_dir)?.sync_all()?;
    Ok(())
}

/// Another store, with sessions encrypted before they get there.
pub struct SealedStore {
    store: Arc<dyn Store>,
    keys: Keys,
    /// New sessions are encrypted.
    on: bool,
}

impl SealedStore {
    /// Encrypt new sessions in `store` if `on`, and read all that are. The keys go to the folder `keys`.
    pub fn new(store: Arc<dyn Store>, keys: &Path, on: bool) -> Self {
        SealedStore { store, keys: Keys { dir: keys.into(), known: Default::default() }, on }
    }

    /// The key to write something of a session with, or none if it is not encrypted.
    fn to_write(&self, id: &str) -> io::Result<Option<Key>> {
        if let Some(k) = self.keys.get(id)? {
            return Ok(Some(k));
        }
        if !self.on || self.keys.known().contains_key(id) {
            return Ok(None);
        }
        let lines = self.store.read_log(&SessionId(id.into()))?;
        if lines.first().is_some_and(|l| l.starts_with(LINE)) {
            return Err(self.no_key(id));
        }
        if lines.is_empty() && self.store.list(&format!("sessions/{id}"))?.iter().all(|n| n.ends_with(".lock") || n == "events.jsonl") {
            return self.keys.make(id).map(Some);
        }
        self.keys.known().insert(id.into(), None);
        Ok(None)
    }

    fn no_key(&self, id: &str) -> io::Error {
        bad(format!("session {id} is encrypted, and its key is not in {}", self.keys.dir.display()))
    }

    fn lines(&self, id: &SessionId, lines: Vec<String>) -> io::Result<Vec<String>> {
        let Some(key) = self.keys.get(&id.0)? else {
            return if lines.iter().any(|l| l.starts_with(LINE)) { Err(self.no_key(&id.0)) } else { Ok(lines) };
        };
        let one = |(l, seq): (&String, u64)| {
            let text = unseal(&key, &entry(id, seq), &B64.decode(l.strip_prefix(LINE)?).ok()?)?;
            String::from_utf8(text).ok()
        };
        Ok(lines.iter().zip(1..).map(|l| one(l).unwrap_or_else(|| UNREADABLE.into())).collect())
    }

    fn record(&self, at: &str, bytes: Vec<u8>) -> io::Result<Vec<u8>> {
        let Some(id) = session_of(at) else { return Ok(bytes) };
        match (self.keys.get(id)?, bytes.strip_prefix(RECORD)) {
            (Some(key), Some(sealed)) => unseal(&key, at, sealed).ok_or_else(|| bad(format!("{at} cannot be decrypted"))),
            (Some(_), None) => Err(bad(format!("{at} is not encrypted, though its session is"))),
            (None, Some(_)) => Err(self.no_key(id)),
            (None, None) => Ok(bytes),
        }
    }
}

/// Where a line belongs.
fn entry(id: &SessionId, seq: u64) -> String {
    format!("{}#{seq}", id.0)
}

struct SealedLog {
    log: Box<dyn LogWriter>,
    id: SessionId,
    key: Key,
}

impl SealedLog {
    fn line(&self, seq: u64, line: &str) -> io::Result<String> {
        Ok(format!("{LINE}{}", B64.encode(seal(&self.key, &entry(&self.id, seq), line.as_bytes())?)))
    }
}

impl LogWriter for SealedLog {
    fn append(&mut self, seq: u64, line: &str) -> io::Result<()> {
        let l = self.line(seq, line)?;
        self.log.append(seq, &l)
    }

    fn append_all(&mut self, seq: u64, lines: &[String]) -> io::Result<()> {
        let all = lines.iter().zip(seq..).map(|(l, n)| self.line(n, l)).collect::<io::Result<Vec<_>>>()?;
        self.log.append_all(seq, &all)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.log.sync()
    }
}

impl Store for SealedStore {
    fn name(&self) -> &str {
        self.store.name()
    }

    fn place(&self) -> String {
        self.store.place()
    }

    fn local_paths(&self) -> Vec<PathBuf> {
        self.store.local_paths()
    }

    fn private_files(&self) -> Vec<PathBuf> {
        [self.store.private_files(), vec![self.keys.dir.clone()]].concat()
    }

    fn secrets(&self) -> Vec<String> {
        self.store.secrets()
    }

    fn reach(&self) -> io::Result<()> {
        self.store.reach()
    }

    fn fault(&self) -> Option<String> {
        self.store.fault()
    }

    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>> {
        let Some((log, lines)) = self.store.open_log(id)? else { return Ok(None) };
        let lines = self.lines(id, lines)?;
        Ok(Some(match self.to_write(&id.0)? {
            Some(key) => (Box::new(SealedLog { log, id: id.clone(), key }), lines),
            None => (log, lines),
        }))
    }

    fn log_is_held(&self, id: &SessionId) -> io::Result<bool> {
        self.store.log_is_held(id)
    }

    fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>> {
        self.lines(id, self.store.read_log(id)?)
    }

    fn delete_session(&self, id: &SessionId) -> io::Result<bool> {
        if !self.store.delete_session(id)? {
            return Ok(false);
        }
        self.keys.destroy(&id.0)?;
        Ok(true)
    }

    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.store.get(key)?.map(|b| self.record(key, b)).transpose()
    }

    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        check_key(key)?;
        match session_of(key).map(|id| self.to_write(id)).transpose()?.flatten() {
            Some(k) => self.store.put(key, &[RECORD, &seal(&k, key, bytes)?].concat()),
            None => self.store.put(key, bytes),
        }
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        self.store.delete(key)
    }

    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        self.store.list(prefix)
    }

    fn get_below(&self, tree: &str, name: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        let all = self.store.get_below(tree, name)?;
        // One that cannot be read does not take the others along.
        let read = |(id, b): (String, Vec<u8>)| match self.record(&format!("{tree}/{id}/{name}"), b) {
            Ok(b) => Some((id, b)),
            Err(e) => {
                tracing::error!("{e}");
                None
            }
        };
        Ok(all.into_iter().filter_map(read).collect())
    }

    fn inspect(&self, clean: bool) -> io::Result<Vec<String>> {
        self.store.inspect(clean)
    }

    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>> {
        self.store.try_lock(name)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{conformance, FileStore, MemStore};
    use super::*;

    #[test]
    fn it_is_a_store_like_the_others() {
        let t = tempfile::tempdir().unwrap();
        for on in [true, false] {
            let at = t.path().join(on.to_string());
            conformance::check(&|| Arc::new(SealedStore::new(Arc::new(FileStore::new(&at)), &t.path().join("keys"), on)));
            conformance::check_large(&|| Arc::new(SealedStore::new(Arc::new(FileStore::new(&at)), &t.path().join("keys"), on)));
        }
    }

    /// CLD-27: what is left of a session after it was deleted says nothing.
    #[test]
    fn nothing_can_be_read_without_the_key() {
        let t = tempfile::tempdir().unwrap();
        let (inner, keys) = (Arc::new(MemStore::new()), t.path().join("keys"));
        let open = |on: bool| SealedStore::new(inner.clone(), &keys, on);
        let (id, old, s) = (crate::ids::new_session_id(), crate::ids::new_session_id(), open(true));
        let meta = |id: &SessionId| format!("sessions/{}/meta.json", id.0);
        // From before the setting: it stays as it was.
        inner.put(&meta(&old), b"plum").unwrap();
        s.put(&meta(&old), b"more plums").unwrap();
        s.open_log(&old).unwrap().unwrap().0.append(1, "plum").unwrap();
        assert_eq!((inner.get(&meta(&old)).unwrap().unwrap(), inner.read_log(&old).unwrap()), (b"more plums".to_vec(), vec!["plum".to_string()]));

        let mut log = s.open_log(&id).unwrap().unwrap().0;
        log.append(1, "one plum").unwrap();
        log.append_all(2, &["two plums".into(), "three".into()]).unwrap();
        drop(log);
        s.put(&meta(&id), b"plum").unwrap();
        s.put("agents.json", b"shared").unwrap();
        let left = (inner.read_log(&id).unwrap(), inner.get(&meta(&id)).unwrap().unwrap());
        assert!(!left.0.concat().contains("plum") && !String::from_utf8_lossy(&left.1).contains("plum"));
        assert_ne!(left.0[0], { s.put(&meta(&id), b"plum").unwrap(); inner.read_log(&id).unwrap()[1].clone() });
        assert_ne!(inner.get(&meta(&id)).unwrap().unwrap(), left.1, "no two are encrypted alike");
        assert_eq!(inner.get("agents.json").unwrap().unwrap(), b"shared");
        // Read also when the setting is off again, and what is added is encrypted too.
        let off = open(false);
        assert_eq!(off.read_log(&id).unwrap(), ["one plum", "two plums", "three"]);
        off.open_log(&id).unwrap().unwrap().0.append(4, "four plums").unwrap();
        assert!(inner.read_log(&id).unwrap()[3].starts_with(LINE));
        assert_eq!(off.get_below("sessions", "meta.json").unwrap().len(), 2);
        let plain = crate::ids::new_session_id();
        off.open_log(&plain).unwrap().unwrap().0.append(1, "a new one").unwrap();
        assert_eq!(inner.read_log(&plain).unwrap(), ["a new one"]);
        assert!(s.private_files().contains(&keys));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&keys), mode(&keys.join(format!("{}.key", id.0)))), (0o700, 0o600));
        }

        // Nothing can stand in for something else, and nothing plain is taken for the real thing.
        inner.put(&format!("sessions/{}/other.json", id.0), &left.1).unwrap();
        assert!(s.get(&format!("sessions/{}/other.json", id.0)).unwrap_err().to_string().contains("cannot be decrypted"));
        inner.put(&format!("sessions/{}/other.json", id.0), b"plain").unwrap();
        assert!(s.get(&format!("sessions/{}/other.json", id.0)).is_err());
        let (moved, lines) = (crate::ids::new_session_id(), inner.read_log(&id).unwrap());
        std::fs::copy(keys.join(format!("{}.key", id.0)), keys.join(format!("{}.key", moved.0))).unwrap();
        inner.open_log(&moved).unwrap().unwrap().0.append_all(1, &[lines[0].clone(), "plain".into()]).unwrap();
        assert_eq!(s.read_log(&moved).unwrap(), [UNREADABLE, UNREADABLE]);

        // Deleted: the key goes, and what somebody kept of it cannot be read. The others can.
        let kept = inner.read_log(&id).unwrap();
        assert!(s.delete_session(&id).unwrap());
        assert!(!keys.join(format!("{}.key", id.0)).exists());
        inner.open_log(&id).unwrap().unwrap().0.append_all(1, &kept).unwrap();
        inner.put(&meta(&id), &left.1).unwrap();
        for s in [&s, &off, &open(true)] {
            // One that still runs elsewhere may know the key until it ends.
            if std::ptr::eq(s, &off) {
                continue;
            }
            assert!(s.read_log(&id).unwrap_err().to_string().contains("its key is not in"));
            assert!(s.get(&meta(&id)).is_err() && s.put(&meta(&id), b"x").is_err() && s.open_log(&id).is_err());
            assert_eq!(s.get_below("sessions", "meta.json").unwrap().len(), 1);
        }
    }
}
