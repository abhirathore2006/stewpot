//! Scratchpads (SCR-1 to SCR-11): a session's working space outside the workspace.

use std::path::{Component, Path, PathBuf};

/// Name of the notes file that survives compaction (SCR-4).
pub const NOTES_FILE: &str = "notes.md";

/// Create the scratch directory and its notes file.
pub fn ensure(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    let notes = root.join(NOTES_FILE);
    if !notes.exists() {
        std::fs::write(&notes, "# Notes\n\nThe agent keeps working notes here. They survive compaction.\n")?;
    }
    Ok(())
}

/// Resolve a path relative to the scratch root, refusing anything that escapes it.
pub fn resolve(root: &Path, rel: &str) -> Option<PathBuf> {
    let p = Path::new(rel);
    // `has_root` also catches `/x` and `\\x` on Windows, which are not "absolute" there.
    if p.is_absolute() || p.has_root() || p.components().any(|c| matches!(c, Component::ParentDir | Component::Prefix(_) | Component::RootDir)) {
        return None;
    }
    Some(root.join(p))
}

/// List files under the scratch root, relative, sorted.
pub fn list(root: &Path) -> Vec<String> {
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

/// Copy a scratchpad, for forks (SCR-5).
pub fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for rel in list(from) {
        let src = from.join(&rel);
        let dst = to.join(&rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// Total size and file count.
pub fn usage(root: &Path) -> (u64, usize) {
    let files = list(root);
    let bytes = files.iter().filter_map(|f| std::fs::metadata(root.join(f)).ok()).map(|m| m.len()).sum();
    (bytes, files.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_basics() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("s");
        ensure(&root).unwrap();
        assert!(root.join(NOTES_FILE).exists());
        assert!(resolve(&root, "../x").is_none());
        assert!(resolve(&root, "/etc/passwd").is_none());
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/b.txt"), "x").unwrap();
        assert_eq!(list(&root), vec!["a/b.txt", "notes.md"]);
        let copy_to = dir.path().join("c");
        copy(&root, &copy_to).unwrap();
        assert_eq!(list(&copy_to).len(), 2);
    }
}
