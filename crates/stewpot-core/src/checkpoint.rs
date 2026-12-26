//! File checkpoints before edits, and rewind (STB-3).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use stewpot_protocol::SessionId;

use crate::session::record_key;
use crate::store::Store;

#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    existed: bool,
    blob: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    checkpoint_id: String,
    seq: u64,
    entries: Vec<Entry>,
}

/// Checkpoints for one session, stored under `sessions/<id>/checkpoints/`.
pub struct Checkpoints<'a> {
    store: &'a dyn Store,
    prefix: String,
}

impl<'a> Checkpoints<'a> {
    /// A session's checkpoints.
    pub fn new(store: &'a dyn Store, id: &SessionId) -> Self {
        Checkpoints { store, prefix: record_key(id, "checkpoints") }
    }

    fn manifest(&self, id: &str) -> Option<Manifest> {
        crate::store::get_json(self.store, &format!("{}/{}/manifest.json", self.prefix, safe(id)?))
    }

    /// Snapshot `files` before an edit. `seq` is the last event before the edit.
    pub fn create(&self, files: &[PathBuf], seq: u64) -> std::io::Result<String> {
        let id = crate::ids::new_id("cp");
        let dir = format!("{}/{id}", self.prefix);
        let mut entries = vec![];
        for (i, f) in files.iter().enumerate() {
            match std::fs::read(f) {
                Ok(bytes) => {
                    let blob = format!("{i}.bin");
                    self.store.put(&format!("{dir}/{blob}"), &bytes)?;
                    entries.push(Entry { path: f.to_string_lossy().into_owned(), existed: true, blob: Some(blob) });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    entries.push(Entry { path: f.to_string_lossy().into_owned(), existed: false, blob: None });
                }
                Err(e) => return Err(e),
            }
        }
        let m = Manifest { checkpoint_id: id.clone(), seq, entries };
        crate::store::put_json(self.store, &format!("{dir}/manifest.json"), &m)?;
        Ok(id)
    }

    /// Sequence number recorded with a checkpoint.
    pub fn seq_of(&self, id: &str) -> Option<u64> {
        Some(self.manifest(id)?.seq)
    }

    /// Restore every file in a checkpoint. Files that did not exist are removed.
    pub fn restore(&self, id: &str) -> std::io::Result<Vec<String>> {
        let missing = |what: &str| std::io::Error::new(std::io::ErrorKind::NotFound, format!("checkpoint {id}: no {what}"));
        let m = self.manifest(id).ok_or_else(|| missing("manifest"))?;
        // Fetch everything first, so a missing blob does not leave the files half restored.
        let mut contents = vec![];
        for e in &m.entries {
            contents.push(match (e.existed, &e.blob) {
                (true, Some(blob)) => {
                    let key = format!("{}/{id}/{blob}", self.prefix);
                    Some(self.store.get(&key)?.ok_or_else(|| missing(blob))?)
                }
                _ => None,
            });
        }
        for (e, bytes) in m.entries.iter().zip(contents) {
            let p = PathBuf::from(&e.path);
            match bytes {
                Some(b) => {
                    if let Some(parent) = p.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&p, b)?;
                }
                None => {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        Ok(m.entries.into_iter().map(|e| e.path).collect())
    }
}

fn safe(id: &str) -> Option<&str> {
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "old").unwrap();
        let store = crate::store::MemStore::new();
        let cps = Checkpoints::new(&store, &crate::ids::new_session_id());
        let id = cps.create(&[a.clone(), b.clone()], 7).unwrap();
        std::fs::write(&a, "new").unwrap();
        std::fs::write(&b, "created").unwrap();
        assert_eq!(cps.seq_of(&id), Some(7));
        cps.restore(&id).unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "old");
        assert!(!b.exists());
        assert!(cps.restore("../../etc").is_err());
    }
}
