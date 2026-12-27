//! Finds what denied patterns match now.
//!
//! Bubblewrap can hide only what is there when a command starts, so it needs every match. Seatbelt
//! knows patterns itself, and needs the matches only to keep the folders above them in place.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use stewpot_core::denied::{ClosedPattern, Denied};
use stewpot_core::paths::to_policy_path;
use stewpot_core::sandbox::SandboxError;

use crate::paths::canonicalize_lossy;

/// How far a search may go. It is made again for every command.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    pub entries: usize,
    pub time: Duration,
}

impl Default for Budget {
    fn default() -> Self {
        Budget { entries: 2_000_000, time: Duration::from_secs(10) }
    }
}

/// What a search found.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Found {
    /// Files and folders that match, and whether they are closed for writing only. What lies in a
    /// folder that is closed altogether is not listed.
    pub matches: BTreeMap<PathBuf, bool>,
    /// A pattern whose place is too large or cannot be read whole.
    pub unfinished: Option<String>,
}

/// Every match of `denied` below `roots`, except in the folders of `skip` that no pattern names.
/// Links are not followed: a rule is about the file itself, wherever a link to it is.
pub(crate) fn find(denied: &Denied, roots: &[PathBuf], skip: &[&str], budget: Budget) -> Result<Found, SandboxError> {
    let mut found = Found::default();
    // For each folder to look through, the patterns that can match in it.
    let mut starts: BTreeMap<PathBuf, Vec<&ClosedPattern>> = BTreeMap::new();
    for p in &denied.paths {
        // One that begins with something else can match no whole path, and does not in the policy.
        if !p.glob.starts_with(['/', '*', '?']) {
            continue;
        }
        let below = canonicalize_lossy(Path::new(p.below()))?;
        for r in roots {
            let r = canonicalize_lossy(r)?;
            let at = if below.starts_with(&r) { below.clone() } else if r.starts_with(&below) { r } else { continue };
            let here = starts.entry(at).or_default();
            if !here.contains(&p) {
                here.push(p);
            }
        }
    }
    let end = Instant::now() + budget.time;
    let mut left = budget.entries;
    for (start, patterns) in starts {
        // A root can lie in a folder that matches, and is a match then.
        if let Some(only_writing) = closed(&patterns, &start, ClosedPattern::covers) {
            found.matches.insert(start.clone(), only_writing);
            if !only_writing {
                continue;
            }
        }
        let mut stack = vec![start];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) => {
                    // A command could make a folder of the user readable again.
                    if e.kind() == std::io::ErrorKind::PermissionDenied && is_own(&dir) {
                        found.unfinished = Some(patterns[0].glob.clone());
                    }
                    continue;
                }
            };
            for e in entries.flatten() {
                if left == 0 || left.is_multiple_of(1024) && Instant::now() > end {
                    found.unfinished = Some(patterns[0].glob.clone());
                    return Ok(found);
                }
                left -= 1;
                let Ok(kind) = e.file_type() else { continue };
                if kind.is_symlink() {
                    continue;
                }
                let path = e.path();
                if kind.is_dir() && skip.iter().any(|s| path == Path::new(s)) {
                    continue;
                }
                let how = closed(&patterns, &path, ClosedPattern::fits);
                if let Some(only_writing) = how {
                    // Of two patterns, the one that closes more.
                    let now = found.matches.entry(path.clone()).or_insert(only_writing);
                    *now &= only_writing;
                }
                if kind.is_dir() && how != Some(false) {
                    stack.push(path);
                }
            }
        }
    }
    Ok(found)
}

/// Whether a pattern closes `path`, and then whether only for writing.
fn closed(patterns: &[&ClosedPattern], path: &Path, by: fn(&ClosedPattern, &str) -> bool) -> Option<bool> {
    let p = to_policy_path(path);
    patterns.iter().filter(|c| by(c, &p)).map(|c| c.only_writing).min()
}

#[cfg(unix)]
fn is_own(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // The user of this process owns its open files, such as this one.
    std::fs::symlink_metadata(dir).is_ok_and(|m| Some(m.uid()) == own_uid())
}

#[cfg(not(unix))]
fn is_own(_: &Path) -> bool {
    true
}

/// The user this process runs as.
#[cfg(unix)]
fn own_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    static UID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *UID.get_or_init(|| tempfile::tempfile().and_then(|f| f.metadata()).ok().map(|m| m.uid()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn denied(globs: &[(&str, bool)], at: &Path) -> Denied {
        let paths = globs.iter().map(|(g, w)| ClosedPattern { glob: format!("{}/{g}", at.display()), only_writing: *w }).collect();
        Denied { paths, hosts: vec![] }
    }

    #[test]
    fn finds_matches_and_says_when_it_could_not_look_everywhere() {
        let t = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(t.path()).unwrap();
        for d in ["a/b", "keys.d/inside", "locks"] {
            std::fs::create_dir_all(at.join(d)).unwrap();
        }
        for f in ["x.pem", "a/b/y.pem", "keys.d/inside/z.pem", "locks/one.pem", "plain"] {
            std::fs::write(at.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(at.join("plain"), at.join("link.pem")).unwrap();
        let d = denied(&[("*.pem", false), ("keys.d", false), ("lock?", true)], &at);
        let all = |roots: &[PathBuf], b| find(&d, roots, &[], b).unwrap();
        let f = all(std::slice::from_ref(&at), Budget::default());
        let names: Vec<_> = f.matches.iter().map(|(p, w)| (p.strip_prefix(&at).unwrap().to_str().unwrap(), *w)).collect();
        assert_eq!(names, [("a/b/y.pem", false), ("keys.d", false), ("locks", true), ("locks/one.pem", false), ("x.pem", false)]);
        assert_eq!(f.unfinished, None);

        // Only where the roots are, also when one lies deeper than the pattern begins.
        assert_eq!(all(&[at.join("a")], Budget::default()).matches.len(), 1);
        assert_eq!(all(&[at.join("keys.d/inside")], Budget::default()).matches.len(), 1);
        assert_eq!(all(&["/nonexistent-place".into()], Budget::default()), Found::default());

        assert!(all(std::slice::from_ref(&at), Budget { entries: 3, ..Default::default() }).unfinished.is_some());
        use std::os::unix::fs::PermissionsExt;
        let shut = |mode| std::fs::set_permissions(at.join("a/b"), std::fs::Permissions::from_mode(mode)).unwrap();
        shut(0o000);
        let hidden = all(std::slice::from_ref(&at), Budget::default());
        let readable = std::fs::read_dir(at.join("a/b")).is_ok();
        shut(0o755);
        assert!(readable || hidden.unfinished.is_some(), "a command could open that folder again");
    }
}
