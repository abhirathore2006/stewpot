//! The folders of servers below `servers`, and when they go. What a server builds there can take
//! gigabytes, and can be built again.
//!
//! Beside each folder, where the server cannot write, is a small file that names the project. Its time
//! is the last use, and who uses the folder holds a lock on it, also from another process.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const NOTE: &str = "lsp";
const GONE: &str = "gone";
/// How long the folder of a project stays that is not there. It can be on a disk that comes back.
const DAY: Duration = Duration::from_secs(24 * 3600);

/// Held while a server runs.
pub(crate) struct InUse {
    file: File,
    note: PathBuf,
}

impl Drop for InUse {
    fn drop(&mut self) {
        let _ = self.file.set_modified(SystemTime::now());
    }
}

impl InUse {
    /// Remove the folder, unless somebody else still uses it: a subagent without a copy of its own
    /// works in that of its parent. Then the last one does.
    pub fn over(self) {
        let Some(Ok(gate)) = self.note.parent().map(gate) else { return };
        if self.file.unlock().is_err() || self.file.try_lock().is_err() {
            return;
        }
        let old = aside(&self.note);
        drop(gate);
        if let Ok(Some(old)) = old {
            let _ = std::fs::remove_dir_all(old);
        }
    }
}

/// Held for a moment while a folder is taken or removed, so that both do not happen at once.
fn gate(all: &Path) -> io::Result<File> {
    let f = OpenOptions::new().create(true).truncate(false).write(true).open(all.join(".lsp.lock"))?;
    f.lock()?;
    Ok(f)
}

/// Take the folder `home` for a server of `project`.
pub(crate) fn hold(home: &Path, project: &Path) -> io::Result<InUse> {
    let all = home.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(all)?;
    let _gate = gate(all)?;
    let note = home.with_extension(NOTE);
    let mut file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&note)?;
    if file.metadata()?.len() == 0 {
        file.write_all(project.to_string_lossy().as_bytes())?;
    }
    file.set_modified(SystemTime::now())?;
    file.lock_shared()?;
    Ok(InUse { file, note })
}

/// Remove the folders that nobody used for `keep`, and those of projects that are gone.
pub(crate) fn sweep(all: &Path, keep: Duration) {
    for e in std::fs::read_dir(all).into_iter().flatten().flatten() {
        let p = e.path();
        match p.extension().and_then(|x| x.to_str()) {
            Some(NOTE) => {
                if let Some(old) = take(all, &p, keep) {
                    let _ = std::fs::remove_dir_all(old);
                }
            }
            // Stewpot ended before it was done with it.
            Some(GONE) => _ = std::fs::remove_dir_all(&p),
            _ => {}
        }
    }
}

/// Put a folder aside whose time has come. Removing it takes longer, and nobody should wait for that.
fn take(all: &Path, note: &Path, keep: Duration) -> Option<PathBuf> {
    let _gate = gate(all).ok()?;
    let mut file = OpenOptions::new().read(true).write(true).open(note).ok()?;
    file.try_lock().ok()?;
    let age = file.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    let mut project = String::new();
    file.read_to_string(&mut project).ok()?;
    let gone = matches!(std::fs::symlink_metadata(&project), Err(e) if e.kind() == io::ErrorKind::NotFound);
    if age <= if gone { keep.min(DAY) } else { keep } {
        return None;
    }
    drop(file);
    aside(note).ok()?
}

/// Move the folder of a note to where nobody starts in it, and remove the note. Hold the gate.
fn aside(note: &Path) -> io::Result<Option<PathBuf>> {
    let (home, old) = (note.with_extension(""), note.with_extension(GONE));
    let moved = match std::fs::rename(&home, &old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        r => r.is_ok(),
    };
    let _ = std::fs::remove_file(note);
    Ok(moved.then_some(old))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_go_when_nobody_needs_them() {
        let t = tempfile::tempdir().unwrap();
        let (all, project, no) = (t.path().join("servers"), t.path().join("project"), t.path().join("no"));
        std::fs::create_dir_all(&project).unwrap();
        let days = |n: u32| DAY * n;
        // The folder, its project, the days since its use, and whether it stays.
        let cases = [("fresh", &project, 13, true), ("old", &project, 15, false), ("moved", &no, 2, false), ("unplugged", &no, 0, true)];
        for (name, of, age, _) in cases {
            let home = all.join(name);
            std::fs::create_dir_all(home.join("target")).unwrap();
            drop(hold(&home, of).unwrap());
            File::options().write(true).open(home.with_extension(NOTE)).unwrap().set_modified(SystemTime::now() - days(age)).unwrap();
        }
        // In use for a long time, a folder of an MCP server, and one whose removal was cut short.
        let used = hold(&all.join("used"), &project).unwrap();
        used.file.set_modified(SystemTime::now() - days(99)).unwrap();
        for d in ["used", "mcp-1", "half.gone"] {
            std::fs::create_dir_all(all.join(d)).unwrap();
        }
        sweep(&all, days(14));
        for (name, _, _, stays) in cases {
            assert_eq!((all.join(name).exists(), all.join(name).with_extension(NOTE).exists()), (stays, stays), "{name}");
        }
        assert!(all.join("used").exists() && all.join("mcp-1").exists() && !all.join("half.gone").exists() && !all.join("old.gone").exists());
        // Its time counts from when it was let go.
        drop(used);
        sweep(&all, days(14));
        assert!(all.join("used").exists());
    }
}
