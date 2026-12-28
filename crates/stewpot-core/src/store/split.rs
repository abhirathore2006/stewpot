//! Large records in an object storage service, everything else in another store.
//!
//! Logs, locks and small records need what object storage does not promise: one writer, order, and
//! locks that end with their holder. So they stay in the main store. A large record becomes an
//! object with a name of its own that is never written twice, and the main store keeps a note in
//! its place: which object, how long, and its hash. Replacing the note is what replaces the
//! record, so a reader sees the old bytes or the new ones, and never those of a half-finished upload.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use stewpot_protocol::SessionId;

use super::{check_key, wait_lock, OpenedLog, Store, StoreLock};
use crate::ids::sha256_hex;

/// Records from this size on are kept as objects.
const LARGE: usize = 64 * 1024;
/// Starts the note that stands for an object.
const NOTE: &[u8] = b"stewpot-object ";
/// Names the folder in the object storage that belongs to this main store.
const SPACE_RECORD: &str = "objects.json";
/// An upload may still be waiting for its note.
const YOUNG: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// A place for large things: names to bytes.
pub trait Objects: Send + Sync {
    /// Where it is, for the user, without any secret.
    fn place(&self) -> String;
    /// See [`Store::private_files`].
    fn private_files(&self) -> Vec<PathBuf> {
        vec![]
    }
    /// See [`Store::secrets`].
    fn secrets(&self) -> Vec<String> {
        vec![]
    }
    /// Write an object. It is there, whole and durable, once this returns `Ok`.
    fn put(&self, name: &str, bytes: &[u8]) -> io::Result<()>;
    /// Read an object.
    fn get(&self, name: &str) -> io::Result<Option<Vec<u8>>>;
    /// Delete an object. One that is not there counts as deleted.
    fn delete(&self, name: &str) -> io::Result<()>;
    /// The full names of all objects that start with `prefix`.
    fn list(&self, prefix: &str) -> io::Result<Vec<String>>;
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
struct Note {
    object: uuid::Uuid,
    size: usize,
    sha256: String,
}

impl Note {
    fn read(bytes: &[u8]) -> Option<Note> {
        serde_json::from_slice(bytes.strip_prefix(NOTE)?).ok()
    }

    fn bytes(&self) -> io::Result<Vec<u8>> {
        Ok([NOTE, &serde_json::to_vec(self)?].concat())
    }
}

/// See the module's description.
pub struct SplitStore {
    main: Arc<dyn Store>,
    objects: Arc<dyn Objects>,
    name: String,
    space: Mutex<Option<String>>,
}

impl SplitStore {
    /// Keep the large records of `main` in `objects`.
    pub fn new(main: Arc<dyn Store>, objects: Arc<dyn Objects>) -> Self {
        SplitStore { name: format!("{}+s3", main.name()), main, objects, space: Mutex::new(None) }
    }

    /// The folder for this main store's objects. Two stores can share a bucket, and an old copy
    /// that was moved away keeps its own.
    fn space(&self, make: bool) -> io::Result<Option<String>> {
        let mut known = self.space.lock().unwrap_or_else(|p| p.into_inner());
        if known.is_none() {
            let read = || -> io::Result<Option<String>> { self.main.get(SPACE_RECORD)?.map(|b| serde_json::from_slice(&b).map_err(io::Error::from)).transpose() };
            *known = read()?;
            if known.is_none() && make {
                let _g = wait_lock(&*self.main, "objects")?;
                *known = read()?;
                if known.is_none() {
                    let new = uuid::Uuid::now_v7().simple().to_string();
                    self.main.put(SPACE_RECORD, &serde_json::to_vec(&new)?)?;
                    *known = Some(new);
                }
            }
        }
        Ok(known.clone())
    }

    /// The object a note at `key` can stand for. It is always below the key itself, so bytes that
    /// only look like a note lead to nothing of anyone else's.
    fn object(&self, space: &str, key: &str, note: &Note) -> String {
        format!("{space}/{key}/{}", note.object.simple())
    }

    fn drop_object(&self, key: &str, old: Option<Note>) -> io::Result<()> {
        match (old, self.space(false)?) {
            (Some(n), Some(space)) => self.objects.delete(&self.object(&space, key, &n)),
            _ => Ok(()),
        }
    }

    /// The names of the objects that a record stands for, below `key`.
    fn used(&self, space: &str, key: &str, out: &mut std::collections::HashSet<String>) -> io::Result<()> {
        let names = self.main.list(key)?;
        if names.is_empty() {
            if let Some(n) = self.main.get(key)?.as_deref().and_then(Note::read) {
                out.insert(self.object(space, key, &n));
            }
        }
        names.iter().filter(|n| !n.ends_with(".lock")).try_for_each(|n| self.used(space, &format!("{key}/{n}"), out))
    }
}

/// Large records that are written once: versions of artifacts, files of checkpoints, bodies of
/// webhooks. Those that change all the time are JSON and stay in the main store.
fn goes_out(key: &str, bytes: &[u8]) -> bool {
    // Something that looks like a note must not be taken for one.
    bytes.starts_with(NOTE) || (bytes.len() >= LARGE && key.contains('/') && !key.ends_with(".json"))
}

impl Store for SplitStore {
    fn name(&self) -> &str {
        &self.name
    }

    fn place(&self) -> String {
        format!("{}, and large things in {}", self.main.place(), self.objects.place())
    }

    fn local_paths(&self) -> Vec<PathBuf> {
        self.main.local_paths()
    }

    fn private_files(&self) -> Vec<PathBuf> {
        [self.main.private_files(), self.objects.private_files()].concat()
    }

    fn secrets(&self) -> Vec<String> {
        [self.main.secrets(), self.objects.secrets()].concat()
    }

    fn reach(&self) -> io::Result<()> {
        self.main.reach()?;
        self.objects.list("reach/").map(drop)
    }

    fn fault(&self) -> Option<String> {
        self.main.fault()
    }

    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>> {
        self.main.open_log(id)
    }

    fn log_is_held(&self, id: &SessionId) -> io::Result<bool> {
        self.main.log_is_held(id)
    }

    fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>> {
        self.main.read_log(id)
    }

    fn delete_session(&self, id: &SessionId) -> io::Result<bool> {
        let space = self.space(false)?;
        if !self.main.delete_session(id)? {
            return Ok(false);
        }
        let Some(space) = space else { return Ok(true) };
        let objects = || self.objects.list(&format!("{space}/sessions/{}/", id.0))?.iter().try_for_each(|o| self.objects.delete(o));
        objects().map_err(|e| {
            io::Error::new(e.kind(), format!("the session is deleted, but not all of its large files: {e}. `stewpot storage check --clean` removes them later"))
        })?;
        Ok(true)
    }

    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let mut seen = None;
        loop {
            let Some(bytes) = self.main.get(key)? else { return Ok(None) };
            let Some(note) = Note::read(&bytes) else { return Ok(Some(bytes)) };
            if seen.as_ref() == Some(&note) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{key} is missing from {}", self.objects.place())));
            }
            let found = match self.space(false)? {
                Some(space) => self.objects.get(&self.object(&space, key, &note))?,
                None => None,
            };
            match found {
                Some(b) if b.len() == note.size && sha256_hex(&b) == note.sha256 => return Ok(Some(b)),
                Some(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{key} is damaged in {}", self.objects.place()))),
                // Replaced between the two reads, or lost: look at the note again.
                None => seen = Some(note),
            }
        }
    }

    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        check_key(key)?;
        if !goes_out(key, bytes) {
            return self.main.put(key, bytes);
        }
        let space = self.space(true)?.unwrap_or_default();
        let old = self.main.get(key)?.as_deref().and_then(Note::read);
        let note = Note { object: uuid::Uuid::now_v7(), size: bytes.len(), sha256: sha256_hex(bytes) };
        self.objects.put(&self.object(&space, key, &note), bytes)?;
        // If this fails, the note may have been written all the same. So the object stays; one that
        // nothing stands for is found by `inspect`.
        self.main.put(key, &note.bytes()?)?;
        if let Err(e) = self.drop_object(key, old) {
            tracing::warn!("could not remove the old version of {key}: {e}");
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        let old = self.main.get(key)?.as_deref().and_then(Note::read);
        let gone = self.main.delete(key)?;
        if gone {
            self.drop_object(key, old)?;
        }
        Ok(gone)
    }

    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        self.main.list(prefix)
    }

    fn get_below(&self, tree: &str, name: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        // Only JSON records are asked for this way, and those are never objects.
        self.main.get_below(tree, name)
    }

    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>> {
        self.main.try_lock(name)
    }

    fn inspect(&self, clean: bool) -> io::Result<Vec<String>> {
        let mut found = self.main.inspect(clean)?;
        let Some(space) = self.space(false)? else { return Ok(found) };
        // Listed before looking for the notes: what is uploaded meanwhile is not in the list.
        let all = self.objects.list(&format!("{space}/"))?;
        let mut used = Default::default();
        super::ALL_TREES.iter().try_for_each(|t| self.used(&space, t, &mut used))?;
        let old = |name: &str| {
            let made = uuid::Uuid::parse_str(name.rsplit('/').next().unwrap_or_default()).ok().and_then(|u| u.get_timestamp()).map(|t| t.to_unix());
            made.is_some_and(|(s, _)| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s) + YOUNG < std::time::SystemTime::now())
        };
        let left: Vec<&String> = all.iter().filter(|n| !used.contains(*n) && old(n)).collect();
        if !left.is_empty() && clean {
            left.iter().try_for_each(|n| self.objects.delete(n))?;
            tracing::info!("removed {} objects that nothing refers to", left.len());
        } else if !left.is_empty() {
            found.push(format!("{} objects in {} belong to nothing any more; --clean removes them", left.len(), self.objects.place()));
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemStore;
    use std::collections::BTreeMap;

    /// Objects in memory. This stands in for the service only as far as names and bytes go.
    #[derive(Default)]
    struct MemObjects(Mutex<BTreeMap<String, Vec<u8>>>, std::sync::atomic::AtomicBool);

    impl MemObjects {
        fn all(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Vec<u8>>> {
            self.0.lock().unwrap()
        }
        fn up(&self) -> io::Result<()> {
            if self.1.load(std::sync::atomic::Ordering::Relaxed) { Err(io::Error::other("away")) } else { Ok(()) }
        }
    }

    impl Objects for MemObjects {
        fn place(&self) -> String {
            "memory".into()
        }
        fn put(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
            self.up()?;
            assert!(self.all().insert(name.into(), bytes.into()).is_none(), "an object is never written twice");
            Ok(())
        }
        fn get(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            self.up()?;
            Ok(self.all().get(name).cloned())
        }
        fn delete(&self, name: &str) -> io::Result<()> {
            self.up()?;
            self.all().remove(name);
            Ok(())
        }
        fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
            self.up()?;
            Ok(self.all().keys().filter(|k| k.starts_with(prefix)).cloned().collect())
        }
    }

    #[test]
    fn conforms_and_leaves_nothing_behind() {
        let (main, objects) = (MemStore::new(), Arc::new(MemObjects::default()));
        super::super::conformance::check(&|| Arc::new(SplitStore::new(Arc::new(main.clone()), objects.clone())));
        super::super::conformance::check_large(&|| Arc::new(SplitStore::new(Arc::new(main.clone()), objects.clone())));
        assert!(objects.all().is_empty(), "{:?}", objects.all().keys());
    }

    #[test]
    fn a_forged_note_leads_nowhere_and_damage_is_noticed() {
        let (main, objects) = (MemStore::new(), Arc::new(MemObjects::default()));
        let s = SplitStore::new(Arc::new(main.clone()), objects.clone());
        let secret = vec![7u8; LARGE];
        s.put("artifacts/a/v1", &secret).unwrap();
        let note = main.get("artifacts/a/v1").unwrap().unwrap();
        assert!(note.len() < 200);
        s.put("artifacts/b/v1", &note).unwrap();
        assert_eq!(s.get("artifacts/b/v1").unwrap().unwrap(), note, "it comes back as it was written");
        main.put("artifacts/c/v1", &note).unwrap();
        assert!(s.get("artifacts/c/v1").is_err(), "a note works only where it was written");
        for v in objects.all().values_mut() {
            v[0] ^= 1;
        }
        assert!(s.get("artifacts/a/v1").unwrap_err().to_string().contains("damaged"));
    }

    #[test]
    fn a_failed_upload_changes_nothing_and_what_is_left_over_is_found() {
        let (main, objects) = (MemStore::new(), Arc::new(MemObjects::default()));
        let s = SplitStore::new(Arc::new(main), objects.clone());
        s.put("artifacts/a/v1", &vec![1; LARGE]).unwrap();
        objects.1.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.put("artifacts/a/v1", &vec![2; LARGE]).is_err());
        assert!(s.get("artifacts/a/v1").is_err(), "away is an error, not a missing record");
        s.put("artifacts/a/meta.json", b"{}").unwrap();
        objects.1.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(s.get("artifacts/a/v1").unwrap().unwrap(), vec![1; LARGE]);
        let space = s.space(false).unwrap().unwrap();
        // One from long ago, and one that may still get its note.
        let long_ago = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, 1_600_000_000, 0));
        objects.put(&format!("{space}/artifacts/x/v1/{}", long_ago.simple()), b"x").unwrap();
        objects.put(&format!("{space}/artifacts/x/v1/{}", uuid::Uuid::now_v7().simple()), b"x").unwrap();
        objects.put("another-store/artifacts/x/v1/1", b"x").unwrap();
        assert_eq!(s.inspect(false).unwrap().len(), 1);
        assert!(s.inspect(true).unwrap().is_empty() && s.inspect(false).unwrap().is_empty());
        assert_eq!(objects.all().len(), 3);
        assert!(s.get("artifacts/a/v1").unwrap().is_some());
    }
}
