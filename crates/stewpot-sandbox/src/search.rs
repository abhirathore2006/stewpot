//! Finds what denied patterns match now.
//!
//! Bubblewrap can hide only what is there when a command starts, so it needs every match. Seatbelt
//! knows patterns itself, and needs the matches only to keep the folders above them in place.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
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
#[derive(Clone, Debug, Default, PartialEq)]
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
    let left = AtomicIsize::new(isize::try_from(budget.entries).unwrap_or(isize::MAX));
    for (start, patterns) in starts {
        // A root can lie in a folder that matches, and is a match then.
        if let Some(only_writing) = closed(&patterns, &start, ClosedPattern::covers) {
            found.matches.insert(start.clone(), only_writing);
            if !only_writing {
                continue;
            }
        }
        let walk = Walk { patterns: &patterns, skip, end, left: &left, todo: Mutex::new((vec![start], 0)), more: Condvar::new(), stop: AtomicBool::new(false) };
        // Most of the time goes into asking the system for names, which it answers side by side.
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let parts: Vec<Found> = std::thread::scope(|s| {
            // A thread that cannot be started is one less. The first is this one.
            let others: Vec<_> = (1..threads).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, || walk.work()).ok()).collect();
            let mine = walk.work();
            let lost = Found { unfinished: Some(patterns[0].glob.clone()), ..Default::default() };
            others.into_iter().map(|t| t.join().unwrap_or_else(|_| lost.clone())).chain([mine]).collect()
        });
        for part in parts {
            for (path, only_writing) in part.matches {
                // Of two patterns, the one that closes more.
                *found.matches.entry(path).or_insert(only_writing) &= only_writing;
            }
            found.unfinished = found.unfinished.or(part.unfinished);
        }
        if left.load(Ordering::Relaxed) <= 0 || Instant::now() > end && found.unfinished.is_some() {
            break;
        }
    }
    Ok(found)
}

/// One walk that several threads make together.
struct Walk<'a> {
    patterns: &'a [&'a ClosedPattern],
    skip: &'a [&'a str],
    end: Instant,
    left: &'a AtomicIsize,
    /// Folders still to look through, and how many threads look through one now and may add more.
    todo: Mutex<(Vec<PathBuf>, usize)>,
    more: Condvar,
    stop: AtomicBool,
}

impl Walk<'_> {
    fn next(&self) -> Option<PathBuf> {
        let mut todo = self.todo.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(dir) = todo.0.pop() {
                todo.1 += 1;
                return Some(dir);
            }
            if todo.1 == 0 {
                return None;
            }
            todo = self.more.wait(todo).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn done(&self, below: Vec<PathBuf>) {
        let mut todo = self.todo.lock().unwrap_or_else(PoisonError::into_inner);
        todo.1 -= 1;
        todo.0.extend(below);
        self.more.notify_all();
    }

    fn work(&self) -> Found {
        /// Whatever happens to this thread, the others do not wait for it.
        struct Busy<'a, 'b>(&'a Walk<'b>, Vec<PathBuf>);
        impl Drop for Busy<'_, '_> {
            fn drop(&mut self) {
                self.0.done(std::mem::take(&mut self.1));
            }
        }
        let mut found = Found::default();
        while let Some(dir) = self.next() {
            let mut busy = Busy(self, vec![]);
            if !self.look(&dir, &mut found, &mut busy.1) {
                found.unfinished = Some(self.patterns[0].glob.clone());
                self.stop.store(true, Ordering::Relaxed);
            }
        }
        found
    }

    /// Look through one folder. False when there is no time or budget left.
    fn look(&self, dir: &Path, found: &mut Found, below: &mut Vec<PathBuf>) -> bool {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                // A command could make a folder of the user readable again.
                if e.kind() == std::io::ErrorKind::PermissionDenied && is_own(dir) {
                    found.unfinished = Some(self.patterns[0].glob.clone());
                }
                return true;
            }
        };
        for (n, e) in entries.flatten().enumerate() {
            // Several threads take from it, so it can go a little below zero.
            if self.left.fetch_sub(1, Ordering::Relaxed) <= 0 || n.is_multiple_of(256) && Instant::now() > self.end {
                return false;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            let path = e.path();
            if kind.is_dir() && self.skip.iter().any(|s| path == Path::new(s)) {
                continue;
            }
            let how = closed(self.patterns, &path, ClosedPattern::fits);
            if kind.is_dir() && how != Some(false) {
                below.push(path.clone());
            }
            if let Some(only_writing) = how {
                found.matches.insert(path, only_writing);
            }
        }
        true
    }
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
        Denied { paths, ..Default::default() }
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

    /// Several threads share the walk. None of them may stop while another can still add folders.
    #[test]
    fn many_folders_are_all_looked_through() {
        let t = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(t.path()).unwrap();
        let mut want = std::collections::BTreeSet::new();
        for i in 0..40 {
            // One long chain, and many short ones.
            let dir = if i == 0 { at.join("d/".repeat(60)) } else { at.join(format!("p{i}/q/r")) };
            std::fs::create_dir_all(&dir).unwrap();
            for name in ["k.pem", "other"] {
                std::fs::write(dir.join(name), "").unwrap();
            }
            want.insert(dir.join("k.pem").components().collect::<PathBuf>());
        }
        let d = denied(&[("*.pem", false)], &at);
        for _ in 0..200 {
            let f = find(&d, std::slice::from_ref(&at), &[], Budget::default()).unwrap();
            assert_eq!((f.matches.into_keys().collect::<std::collections::BTreeSet<_>>(), f.unfinished), (want.clone(), None));
        }
    }

    /// For measuring by hand, in a release build, with a folder in `STEWPOT_MEASURE`:
    /// `cargo test --release -p stewpot-sandbox --lib -- --ignored --nocapture how_long`
    #[test]
    #[ignore = "a measurement, and it needs a large folder"]
    fn how_long_a_search_takes() {
        let at = std::fs::canonicalize(std::env::var("STEWPOT_MEASURE").unwrap()).unwrap();
        let d = denied(&[("*.pem", false), ("*/.env", false), ("*secret*", false)], &at);
        for _ in 0..5 {
            let from = Instant::now();
            let f = find(&d, std::slice::from_ref(&at), &[], Budget { entries: usize::MAX, time: Duration::from_secs(60) }).unwrap();
            println!("{:?}, {} matches", from.elapsed(), f.matches.len());
        }
    }
}
