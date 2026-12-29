//! Sessions that are encrypted, each with a key of its own (CLD-27).
//!
//! Deleting a session deletes its key as well. What is left of it then, in a backup of the database, an old version in
//! object storage or a block that the disk did not write over, is of no use to anybody. The keys are files on this
//! computer and never go into the store itself.
//!
//! A session is encrypted from its first entry or never. So sessions from before go on as they are, and those that are
//! encrypted are read also when the setting is off again.
//!
//! What is encrypted names its key. Two stores with the same session, as while sessions are moved, have a key each, so
//! that one can be deleted without the other.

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

/// A key and its name.
#[derive(Clone)]
struct Key {
    name: String,
    key: Arc<LessSafeKey>,
}

/// How long the name of a key is.
const NAME: usize = 32;

/// The name of the key at the start of something encrypted, and the rest. It comes from the store and goes into the name of a file.
fn named(sealed: &[u8]) -> Option<(&str, &[u8])> {
    let (name, rest) = sealed.split_at_checked(NAME)?;
    let name = std::str::from_utf8(name).ok().filter(|n| n.bytes().all(|b| b.is_ascii_hexdigit()))?;
    Some((name, rest))
}

/// The name of the key of a line of a log, and the line.
fn sealed_line(l: &str) -> Option<(&str, &str)> {
    let (name, rest) = named(l.strip_prefix(LINE)?.as_bytes())?;
    Some((name, std::str::from_utf8(rest).ok()?))
}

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

/// Where the keys of sessions are, as files `<session>.<name>.key`.
struct Keys {
    dir: PathBuf,
    /// Ends the names of notes about deletions. It names the store, as others can have the same session and use the same folder.
    deleting: String,
    /// What sessions of this store are written with. `None` for a session that is not encrypted.
    used: Mutex<HashMap<String, Option<Key>>>,
}

impl Keys {
    fn file(&self, id: &str, name: &str, end: &str) -> io::Result<PathBuf> {
        check_key(id)?;
        if id.contains('/') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad session id {id:?}")));
        }
        Ok(self.dir.join(format!("{id}.{name}.{end}")))
    }

    fn used(&self) -> std::sync::MutexGuard<'_, HashMap<String, Option<Key>>> {
        self.used.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Sessions and names of the files that end so.
    fn all(&self, end: &str) -> io::Result<Vec<(String, String)>> {
        let files = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            r => r?.collect::<io::Result<Vec<_>>>()?,
        };
        let parts = |f: &std::fs::DirEntry| {
            let f = f.file_name().into_string().ok()?;
            let (id, name) = f.strip_suffix(end)?.strip_suffix('.')?.rsplit_once('.')?;
            Some((id.to_string(), name.to_string()))
        };
        Ok(files.iter().filter_map(parts).collect())
    }

    /// Whether there is a key for this session, of this store or another.
    fn any(&self, id: &str) -> io::Result<bool> {
        Ok(self.all("key")?.iter().any(|k| k.0 == id))
    }

    fn get(&self, id: &str, name: &str) -> io::Result<Key> {
        if let Some(Some(k)) = self.used().get(id) {
            if k.name == name {
                return Ok(k.clone());
            }
        }
        let file = self.file(id, name, "key")?;
        let bytes = std::fs::read(&file).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => bad(format!("session {id} is encrypted, and its key is not in {}", self.dir.display())),
            k => io::Error::new(k, format!("the key {} cannot be read: {e}", file.display())),
        })?;
        let key = UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| bad(format!("{} is no key", file.display())))?;
        Ok(Key { name: name.into(), key: Arc::new(LessSafeKey::new(key)) })
    }

    /// A key for a new session. It is on the disk before anything is encrypted with it.
    fn make(&self, id: &str) -> io::Result<Key> {
        private_dir(&self.dir)?;
        let mut bytes = [0u8; 32];
        SystemRandom::new().fill(&mut bytes).map_err(|_| io::Error::other("the system gives no random numbers"))?;
        let name = uuid::Uuid::now_v7().simple().to_string();
        write_new(&self.file(id, &name, "key")?, &bytes)?;
        sync_dir(&self.dir)?;
        self.get(id, &name)
    }

    /// Note that the session goes, so that its key goes too if Stewpot stops in between.
    fn going(&self, id: &str, name: &str) -> io::Result<()> {
        match write_new(&self.file(id, name, &self.deleting)?, b"") {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
            _ => sync_dir(&self.dir),
        }
    }

    fn stays(&self, id: &str, name: &str) -> io::Result<()> {
        remove(&self.file(id, name, &self.deleting)?)
    }

    fn destroy(&self, id: &str, name: &str) -> io::Result<()> {
        let file = self.file(id, name, "key")?;
        // Not every disk writes to the same place, so this is only worth a try.
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&file) {
            let _ = io::Write::write_all(&mut f, &[0; 32]).and_then(|()| f.sync_all());
        }
        remove(&file).map_err(|e| io::Error::new(e.kind(), format!("the session is deleted, but not its key {}: {e}", file.display())))?;
        self.stays(id, name)?;
        sync_dir(&self.dir)
    }
}

fn remove(p: &Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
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
    making: Mutex<()>,
    /// Looked for deletions that were cut short.
    looked: std::sync::Once,
}

impl SealedStore {
    /// Encrypt new sessions in `store` if `on`, and read all that are. The keys go to the folder `keys`.
    pub fn new(store: Arc<dyn Store>, keys: &Path, on: bool) -> Self {
        let deleting = format!("{}.deleting", &crate::ids::sha256_hex(store.place().as_bytes())[..16]);
        SealedStore { store, keys: Keys { dir: keys.into(), deleting, used: Default::default() }, on, making: Mutex::default(), looked: std::sync::Once::new() }
    }

    /// What the store has of a session: nothing, something plain (`Some(None)`), or something encrypted with the key of this name.
    fn there(&self, id: &str) -> io::Result<Option<Option<String>>> {
        if let Some(first) = self.store.read_log(&SessionId(id.into()))?.first() {
            return Ok(Some(sealed_line(first).map(|(name, _)| name.into())));
        }
        let at = format!("sessions/{id}");
        for n in self.store.list(&at)?.iter().filter(|n| !n.ends_with(".lock") && *n != "events.jsonl") {
            // A folder has no content of its own, and comes with files beside it.
            if let Some(b) = self.store.get(&format!("{at}/{n}"))? {
                return Ok(Some(b.strip_prefix(RECORD).and_then(named).map(|(name, _)| name.into())));
            }
        }
        Ok(None)
    }

    /// The key to write something of a session with, or none if it is not encrypted.
    fn to_write(&self, id: &str) -> io::Result<Option<Key>> {
        // Held until it is known, so that one session does not get two keys.
        let _one = self.making.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(k) = self.keys.used().get(id) {
            return Ok(k.clone());
        }
        if !self.on && !self.keys.any(id)? {
            return Ok(None);
        }
        let key = match self.there(id)? {
            Some(None) => None,
            Some(Some(name)) => Some(self.keys.get(id, &name)?),
            // Also when the setting is off: then it is encrypted elsewhere, and is being moved here.
            None => Some(self.keys.make(id)?),
        };
        self.keys.used().insert(id.into(), key.clone());
        Ok(key)
    }

    fn lines(&self, id: &SessionId, lines: Vec<String>) -> io::Result<Vec<String>> {
        // It is encrypted from the first line or not at all.
        let Some((name, _)) = lines.first().and_then(|l| sealed_line(l)) else { return Ok(lines) };
        let key = self.keys.get(&id.0, name)?;
        let one = |(l, seq): (&String, u64)| {
            let (_, text) = sealed_line(l)?;
            let text = unseal(&key.key, &entry(id, seq), &B64.decode(text).ok()?)?;
            String::from_utf8(text).ok()
        };
        Ok(lines.iter().zip(1..).map(|l| one(l).unwrap_or_else(|| UNREADABLE.into())).collect())
    }

    fn record(&self, at: &str, bytes: Vec<u8>) -> io::Result<Vec<u8>> {
        let Some(id) = session_of(at) else { return Ok(bytes) };
        let Some(sealed) = bytes.strip_prefix(RECORD) else {
            return if matches!(self.keys.used().get(id), Some(Some(_))) { Err(bad(format!("{at} is not encrypted, though its session is"))) } else { Ok(bytes) };
        };
        let damaged = || bad(format!("{at} cannot be decrypted"));
        let (name, sealed) = named(sealed).ok_or_else(damaged)?;
        unseal(&self.keys.get(id, name)?.key, at, sealed).ok_or_else(damaged)
    }

    /// Finish deletions of this store that Stewpot was stopped in. The description of a session goes first.
    fn finish(&self) -> io::Result<()> {
        for (id, name) in self.keys.all(&self.keys.deleting)? {
            if self.store.get(&format!("sessions/{id}/meta.json"))?.is_some() {
                self.keys.stays(&id, &name)?;
            } else if self.store.delete_session(&SessionId(id.clone()))? {
                self.keys.destroy(&id, &name)?;
            }
        }
        Ok(())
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
        Ok(format!("{LINE}{}{}", self.key.name, B64.encode(seal(&self.key.key, &entry(&self.id, seq), line.as_bytes())?)))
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
        self.looked.call_once(|| {
            if let Err(e) = self.finish() {
                tracing::warn!("could not look for keys of deleted sessions: {e}");
            }
        });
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
        self.finish()?;
        let name = if self.keys.any(&id.0)? { self.there(&id.0)?.flatten() } else { None };
        name.iter().try_for_each(|n| self.keys.going(&id.0, n))?;
        // After an error nobody knows. `finish` looks later.
        let gone = self.store.delete_session(id)?;
        self.keys.used().remove(&id.0);
        if let Some(n) = name {
            if gone { self.keys.destroy(&id.0, &n)? } else { self.keys.stays(&id.0, &n)? }
        }
        Ok(gone)
    }

    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.store.get(key)?.map(|b| self.record(key, b)).transpose()
    }

    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        check_key(key)?;
        match session_of(key).map(|id| self.to_write(id)).transpose()?.flatten() {
            Some(k) => self.store.put(key, &[RECORD, k.name.as_bytes(), &seal(&k.key, key, bytes)?].concat()),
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
        self.finish()?;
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
        let key = |id: &SessionId| std::fs::read_dir(&keys).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_str().unwrap().starts_with(&id.0)).unwrap();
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
            assert_eq!((mode(&keys), mode(&key(&id))), (0o700, 0o600));
        }

        // Nothing can stand in for something else, and nothing plain is taken for the real thing.
        inner.put(&format!("sessions/{}/other.json", id.0), &left.1).unwrap();
        assert!(s.get(&format!("sessions/{}/other.json", id.0)).unwrap_err().to_string().contains("cannot be decrypted"));
        inner.put(&format!("sessions/{}/other.json", id.0), b"plain").unwrap();
        assert!(s.get(&format!("sessions/{}/other.json", id.0)).is_err());
        let (moved, lines) = (crate::ids::new_session_id(), inner.read_log(&id).unwrap());
        std::fs::copy(key(&id), keys.join(key(&id).file_name().unwrap().to_str().unwrap().replace(&id.0, &moved.0))).unwrap();
        inner.open_log(&moved).unwrap().unwrap().0.append_all(1, &[lines[0].clone(), "plain".into()]).unwrap();
        assert_eq!(s.read_log(&moved).unwrap(), [UNREADABLE, UNREADABLE]);

        // Deleted: the key goes, and what somebody kept of it cannot be read. The others can.
        let (kept, was) = (inner.read_log(&id).unwrap(), key(&id));
        assert!(s.delete_session(&id).unwrap());
        assert!(!was.exists() && std::fs::read_dir(&keys).unwrap().count() == 1);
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

    /// Two stores that share the folder of the keys, as when sessions are moved, do not get in each other's way.
    #[test]
    fn each_store_has_its_own_keys() {
        let t = tempfile::tempdir().unwrap();
        let (a, b, keys) = (Arc::new(MemStore::new()), Arc::new(MemStore::new()), t.path().join("keys"));
        let open = |s: &Arc<MemStore>| SealedStore::new(s.clone(), &keys, true);
        let write = |s: &SealedStore, id: &SessionId, text: &str| {
            s.open_log(id).unwrap().unwrap().0.append(1, text).unwrap();
            s.put(&format!("sessions/{}/meta.json", id.0), text.as_bytes()).unwrap();
        };
        let (plain, id) = (crate::ids::new_session_id(), crate::ids::new_session_id());
        a.open_log(&plain).unwrap().unwrap().0.append(1, "plain").unwrap();
        a.put(&format!("sessions/{}/meta.json", plain.0), b"plain").unwrap();
        write(&open(&a), &id, "one");
        write(&open(&b), &plain, "plain");
        // What is moved stays encrypted, also when the setting is off by now.
        write(&SealedStore::new(b.clone(), &keys, false), &id, "one");
        assert!(b.read_log(&id).unwrap()[0].starts_with(LINE));
        let reads = |s: &Arc<MemStore>, id: &SessionId| (open(s).read_log(id).unwrap(), String::from_utf8(open(s).get(&format!("sessions/{}/meta.json", id.0)).unwrap().unwrap()).unwrap());
        let is = |t: &str| (vec![t.to_string()], t.to_string());
        assert_eq!((reads(&a, &plain), reads(&a, &id), reads(&b, &plain), reads(&b, &id)), (is("plain"), is("one"), is("plain"), is("one")));
        open(&a).open_log(&plain).unwrap().unwrap().0.append(2, "more").unwrap();
        assert_eq!(a.read_log(&plain).unwrap(), ["plain", "more"], "it stays as it was");
        open(&b).delete_session(&id).unwrap();
        assert_eq!(reads(&a, &id), is("one"));
        let left = || std::fs::read_dir(&keys).unwrap().count();
        assert_eq!(left(), 2);

        // Stopped before the session was deleted, in the middle, or before its key was.
        let s = open(&a);
        let name = s.there(&id.0).unwrap().unwrap().unwrap();
        s.keys.going(&id.0, &name).unwrap();
        open(&a).inspect(false).unwrap();
        assert_eq!((reads(&a, &id), left()), (is("one"), 2));
        s.keys.going(&id.0, &name).unwrap();
        a.delete(&format!("sessions/{}/meta.json", id.0)).unwrap();
        // It says nothing to another store, which does not have the session.
        let elsewhere = SealedStore::new(Arc::new(FileStore::new(t.path().join("files"))), &keys, true);
        elsewhere.inspect(false).unwrap();
        assert_eq!(left(), 3);
        open(&a).inspect(false).unwrap();
        assert!(a.read_log(&id).unwrap().is_empty());
        assert_eq!(left(), 1);
    }
}
