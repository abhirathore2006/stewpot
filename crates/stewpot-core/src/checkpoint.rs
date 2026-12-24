//! File checkpoints before edits, and rewind (STB-3).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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

/// Checkpoints for one session, stored under `<session dir>/checkpoints/`.
pub struct Checkpoints {
    dir: PathBuf,
}

impl Checkpoints {
    /// Checkpoints in a session directory.
    pub fn new(session_dir: &Path) -> Self {
        Checkpoints { dir: session_dir.join("checkpoints") }
    }

    /// Snapshot `files` before an edit. `seq` is the last event before the edit.
    pub fn create(&self, files: &[PathBuf], seq: u64) -> std::io::Result<String> {
        let id = crate::ids::new_id("cp");
        let dir = self.dir.join(&id);
        std::fs::create_dir_all(&dir)?;
        let mut entries = vec![];
        for (i, f) in files.iter().enumerate() {
            match std::fs::read(f) {
                Ok(bytes) => {
                    let blob = format!("{i}.bin");
                    std::fs::write(dir.join(&blob), bytes)?;
                    entries.push(Entry { path: f.to_string_lossy().into_owned(), existed: true, blob: Some(blob) });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    entries.push(Entry { path: f.to_string_lossy().into_owned(), existed: false, blob: None });
                }
                Err(e) => return Err(e),
            }
        }
        let m = Manifest { checkpoint_id: id.clone(), seq, entries };
        std::fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(&m)?)?;
        Ok(id)
    }

    /// Sequence number recorded with a checkpoint.
    pub fn seq_of(&self, id: &str) -> Option<u64> {
        let m: Manifest = serde_json::from_slice(&std::fs::read(self.dir.join(safe(id)?).join("manifest.json")).ok()?).ok()?;
        Some(m.seq)
    }

    /// Restore every file in a checkpoint. Files that did not exist are removed.
    pub fn restore(&self, id: &str) -> std::io::Result<Vec<String>> {
        let id = safe(id).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad checkpoint id"))?;
        let dir = self.dir.join(id);
        let m: Manifest = serde_json::from_slice(&std::fs::read(dir.join("manifest.json"))?)?;
        let mut restored = vec![];
        for e in m.entries {
            let p = PathBuf::from(&e.path);
            match (e.existed, e.blob) {
                (true, Some(blob)) => {
                    if let Some(parent) = p.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&p, std::fs::read(dir.join(blob))?)?;
                }
                _ => {
                    let _ = std::fs::remove_file(&p);
                }
            }
            restored.push(e.path);
        }
        Ok(restored)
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
        let cps = Checkpoints::new(&dir.path().join("session"));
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
