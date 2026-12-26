//! Path resolution: the host side of the policy crate's "resolved, absolute,
//! clean paths only" contract.

use std::path::{Component, Path, PathBuf};

/// Lexically clean a path (drop `.`, apply `..`), then resolve symlinks in the
/// longest prefix that exists, so a link cannot move a path outside a checked root.
pub fn normalize(p: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    // Find the longest existing ancestor and canonicalize it.
    let mut existing = clean.clone();
    let mut tail: Vec<std::ffi::OsString> = vec![];
    loop {
        if let Ok(canon) = std::fs::canonicalize(&existing) {
            let mut out = canon;
            for t in tail.iter().rev() {
                out.push(t);
            }
            return strip_verbatim(out);
        }
        match (existing.file_name().map(|s| s.to_os_string()), existing.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                existing = parent.to_path_buf();
            }
            _ => return clean,
        }
    }
}

#[cfg(windows)]
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

#[cfg(not(windows))]
fn strip_verbatim(p: PathBuf) -> PathBuf {
    p
}

/// The forward-slash string form the policy crate matches on.
pub fn to_policy_path(p: &Path) -> String {
    #[allow(unused_mut)]
    let mut s = p.to_string_lossy().replace('\\', "/");
    // A backslash next to a slash, as in the search pattern `/\.git/`. Not on Windows, where two
    // slashes at the start name another machine.
    #[cfg(unix)]
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    if s.len() > 1 {
        s.trim_end_matches('/').to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn backslashes_give_clean_policy_paths() {
        assert_eq!(to_policy_path(Path::new("/\\.git")), "/.git");
        assert_eq!(to_policy_path(Path::new("/w/\\\\x/")), "/w/x");
        // Still refused by the policy, which accepts no dot-dot.
        assert_eq!(to_policy_path(Path::new("/w/\\../x")), "/w/../x");
    }

    #[test]
    fn dot_dot_cannot_escape() {
        let dir = tempfile::tempdir().unwrap();
        let ws = normalize(dir.path());
        let p = normalize(&ws.join("a/../../etc/passwd"));
        assert!(!p.starts_with(&ws));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let ws = normalize(dir.path());
        std::os::unix::fs::symlink("/etc", ws.join("link")).unwrap();
        let p = normalize(&ws.join("link/hosts"));
        assert!(!p.starts_with(&ws), "{p:?}");
        let new = normalize(&ws.join("new/dir/file.txt"));
        assert!(new.starts_with(&ws));
    }
}
