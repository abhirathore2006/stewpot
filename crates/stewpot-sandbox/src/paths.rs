//! Path canonicalization shared by the backends.
//!
//! Sandbox rules match the path the kernel resolves, not the one the caller wrote. On macOS
//! `/var`, `/tmp` and `/etc` are symlinks into `/private`, so a rule for `/var/folders/...`
//! never matches. Paths that do not exist yet (a deny entry for a file that may be created
//! later) are resolved through their longest existing ancestor.

use std::path::{Component, Path, PathBuf};

use stewpot_core::sandbox::{SandboxError, SandboxProfile};

/// Resolve `path` as far as the file system allows.
///
/// The longest existing ancestor is canonicalized and the rest is appended lexically, with
/// `.` dropped and `..` popping a component. `path` must be absolute.
pub fn canonicalize_lossy(path: &Path) -> Result<PathBuf, SandboxError> {
    if !path.is_absolute() {
        return Err(SandboxError(format!("path must be absolute: {}", path.display())));
    }
    if let Ok(p) = std::fs::canonicalize(path) {
        return Ok(p);
    }
    let mut tail: Vec<Component<'_>> = Vec::new();
    let mut cur = path;
    loop {
        match cur.parent() {
            Some(parent) => {
                if let Some(last) = cur.components().next_back() {
                    tail.push(last);
                }
                cur = parent;
                if let Ok(base) = std::fs::canonicalize(cur) {
                    let mut out = base;
                    for c in tail.iter().rev() {
                        match c {
                            Component::CurDir => {}
                            Component::ParentDir => {
                                out.pop();
                            }
                            other => out.push(other.as_os_str()),
                        }
                    }
                    return Ok(out);
                }
            }
            None => return Ok(path.to_path_buf()),
        }
    }
}

/// Where a root of `profile` is. An error if it was checked before and leads elsewhere by now.
pub(crate) fn place(profile: &SandboxProfile, root: &Path) -> Result<PathBuf, SandboxError> {
    let at = canonicalize_lossy(root)?;
    match at != root && profile.fixed.iter().any(|f| f == root) {
        true => Err(SandboxError(format!("{} leads somewhere else than when it was checked, so nothing was run", root.display()))),
        false => Ok(at),
    }
}

/// The canonical form of `path`, and the path as written when it differs.
///
/// Rules are emitted for both so that a deny still holds if one form fails to resolve.
pub fn rule_forms(path: &Path) -> Result<Vec<PathBuf>, SandboxError> {
    let canon = canonicalize_lossy(path)?;
    let mut out = vec![canon.clone()];
    if canon != path {
        out.push(path.to_path_buf());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative() {
        assert!(canonicalize_lossy(Path::new("relative/path")).is_err());
    }

    #[test]
    fn missing_tail_is_appended_to_canonical_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        let p = dir.path().join("does/not/../exist");
        assert_eq!(canonicalize_lossy(&p).unwrap(), real.join("does/exist"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tmp_resolves_into_private() {
        assert_eq!(canonicalize_lossy(Path::new("/tmp")).unwrap(), PathBuf::from("/private/tmp"));
        let forms = rule_forms(Path::new("/var/nonexistent-stewpot")).unwrap();
        assert_eq!(forms[0], PathBuf::from("/private/var/nonexistent-stewpot"));
        assert_eq!(forms[1], PathBuf::from("/var/nonexistent-stewpot"));
    }
}
