//! Scratchpads (SCR-1 to SCR-11): a session's working space outside the workspace.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::limits::Over;

/// Name of the notes file that survives compaction (SCR-4).
pub const NOTES_FILE: &str = "notes.md";

/// Create the scratch directory and its notes file.
pub fn ensure(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    // A link there that leads to nothing is not followed: what it names would be made.
    match std::fs::OpenOptions::new().write(true).create_new(true).open(root.join(NOTES_FILE)) {
        Ok(mut f) => std::io::Write::write_all(&mut f, b"# Notes\n\nThe agent keeps working notes here. They survive compaction.\n"),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Put the notes back.
pub(crate) fn put_notes(root: &Path, notes: &[u8]) -> std::io::Result<()> {
    crate::tree::Root::open(root)?.write(NOTES_FILE, notes, 0o644)
}

/// How the folder of a shared one begins, beside those of the sessions (SCR-8).
const SHARED: &str = "shared-";
/// Of a session.
const MAX_SHARED: usize = 8;

/// Look at the names of shared scratchpads that somebody gave.
pub(crate) fn check_shared(names: &[String]) -> Result<(), String> {
    let good = |n: &str| (1..=40).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if let Some(n) = names.iter().find(|n| !good(n)) {
        let n: String = n.chars().filter(|c| !c.is_control()).take(60).collect();
        return Err(format!("{n:?} is no name for a shared scratchpad: use up to 40 small letters, digits, - and _"));
    }
    if names.len() > MAX_SHARED {
        return Err(format!("a session can share at most {MAX_SHARED} scratchpads"));
    }
    Ok(())
}

/// The shared scratchpads as a session sees them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedPads {
    /// Those it has: names, and folders, canonical.
    pub joined: Vec<(String, PathBuf)>,
    /// Where all of its owner are, and how the names of their folders end.
    pub all: Option<(PathBuf, String)>,
}

impl SharedPads {
    /// The folder of any one, whether the session has it or not.
    pub(crate) fn of_name(&self, name: &str) -> Option<PathBuf> {
        let (dir, end) = self.all.as_ref().filter(|_| check_shared(&[name.into()]).is_ok())?;
        Some(shared(dir, name, end))
    }
}

pub(crate) fn shared(dir: &Path, name: &str, end: &str) -> PathBuf {
    dir.join(format!("{SHARED}{name}-{end}"))
}

pub(crate) fn is_shared(folder: &str) -> bool {
    folder.starts_with(SHARED)
}

/// Make the folder. A link in its place is not taken for it.
pub(crate) fn ensure_shared(at: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(at)?;
    if std::fs::symlink_metadata(at)?.is_dir() { Ok(()) } else { Err(std::io::Error::other("it is a link")) }
}

/// When something in it was last changed.
pub(crate) fn changed(root: &Path) -> Option<std::time::SystemTime> {
    let mut last = std::fs::symlink_metadata(root).and_then(|m| m.modified()).ok();
    walk(root, |_, m| last = last.max(m.modified().ok()));
    last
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

/// What lies below `root`, without following links: a command can make one to any place.
fn walk(root: &Path, mut each: impl FnMut(&Path, &std::fs::Metadata)) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            // Of the entry itself, also when it is a link.
            let Ok(m) = e.metadata() else { continue };
            let p = e.path();
            each(&p, &m);
            if m.is_dir() {
                stack.push(p);
            }
        }
    }
}

/// List files under the scratch root, relative, sorted.
pub fn list(root: &Path) -> Vec<String> {
    let mut out = vec![];
    walk(root, |p, m| {
        if let (false, Ok(rel)) = (m.is_dir(), p.strip_prefix(root)) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    });
    out.sort();
    out
}

/// Copy a scratchpad, for forks (SCR-5). A link is copied as a link: what it leads to may be closed to
/// the agent. Nor is one followed that a command puts in the place of a folder meanwhile.
pub fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    use crate::tree::{Kind, Root};
    std::fs::create_dir_all(to)?;
    let (from, to) = (Root::open(from)?, Root::open(to)?);
    let mut folders = vec![String::new()];
    while let Some(d) = folders.pop() {
        for (name, m) in from.list(&d)? {
            let Some(name) = name else { continue };
            let rel = if d.is_empty() { name } else { format!("{d}/{name}") };
            match m.kind {
                Kind::Dir => {
                    if to.meta(&rel)?.is_none() {
                        to.make_dir(&rel)?;
                    }
                    folders.push(rel);
                }
                Kind::File => drop(to.copy_from(&rel, &from, &rel, None)?),
                Kind::Link if cfg!(unix) => {
                    if let Some(l) = from.link(&rel)? {
                        to.put_link(&rel, &l)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Open a file for Stewpot itself. The last part of the path must not be a link.
fn open(path: &Path, how: &mut std::fs::OpenOptions) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Nor may a pipe that nobody else opens hold Stewpot up.
        how.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = how.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a file"));
    }
    Ok(f)
}

/// The notes. A command can put a link to a closed file in their place, which is not followed.
pub fn notes(root: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = vec![];
    open(&root.join(NOTES_FILE), std::fs::OpenOptions::new().read(true))?.read_to_end(&mut out)?;
    Ok(out)
}

/// A file of a scratchpad, for `scratch/read`. `None` when the path leads out of it.
pub fn read(root: &Path, rel: &str) -> Option<std::io::Result<Vec<u8>>> {
    let p = resolve(root, rel)?;
    let real = match std::fs::canonicalize(&p) {
        Ok(r) => r,
        Err(e) => return Some(Err(e)),
    };
    let root = std::fs::canonicalize(root).ok()?;
    let rel = real.strip_prefix(&root).ok()?.to_str()?.replace('\\', "/");
    // Looked up without links: one may have come there by now.
    Some(crate::tree::Root::open(&root).and_then(|r| r.bytes(&rel)))
}

/// The most that scratchpads may hold (SCR-9). `None` is no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Bytes in one.
    pub bytes: Option<u64>,
    /// Files, folders and links in one.
    pub files: Option<u64>,
    /// Bytes in all together.
    pub total: Option<u64>,
}

impl Default for Limits {
    /// More than a build with its caches, and less than what fills most disks.
    fn default() -> Self {
        Limits { bytes: Some(5 << 30), files: Some(200_000), total: Some(20 << 30) }
    }
}

/// What a scratchpad holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Bytes on the disk. A file with holes counts for what it takes there.
    pub bytes: u64,
    /// Files, folders and links.
    pub files: u64,
}

/// What `root` holds now.
pub fn usage(root: &Path) -> Usage {
    let mut u = Usage::default();
    #[cfg(unix)]
    let mut linked = std::collections::HashSet::new();
    walk(root, |_, m| {
        u.files += 1;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // A file with several names is there once.
            if m.is_dir() || m.nlink() < 2 || linked.insert((m.dev(), m.ino())) {
                u.bytes += m.blocks() * 512;
            }
        }
        #[cfg(not(unix))]
        {
            u.bytes += m.len();
        }
    });
    u
}

/// How old a number may be: for a scratchpad in use, and for the others.
const FRESH: Duration = Duration::from_secs(10);
const OTHERS: Duration = Duration::from_secs(300);

/// Holds scratchpads to their limits. Nothing is ever deleted for that: what would go over is
/// refused, and a command that goes over is ended.
#[derive(Debug)]
pub struct Quota {
    dir: PathBuf,
    /// The limits.
    pub limits: Limits,
    seen: Mutex<HashMap<PathBuf, (Instant, Usage)>>,
}

impl Quota {
    /// For the scratchpads in `dir`.
    pub fn new(dir: &Path, limits: Limits) -> Self {
        Quota { dir: dir.into(), limits, seen: Default::default() }
    }

    fn note(&self, root: &Path, u: Usage) -> Usage {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).insert(root.into(), (Instant::now(), u));
        u
    }

    /// Look at a scratchpad.
    pub fn measure(&self, root: &Path) -> Usage {
        self.note(root, usage(root))
    }

    fn known(&self, root: &Path, age: Duration) -> Usage {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner()).get(root).copied();
        match seen {
            Some((at, u)) if at.elapsed() < age => u,
            _ => self.measure(root),
        }
    }

    /// Every scratchpad and what it holds, the largest first. Numbers can be some minutes old, but not
    /// for `own`.
    pub fn all(&self, own: Option<&Path>) -> Vec<(PathBuf, Usage)> {
        let dirs = std::fs::read_dir(&self.dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path());
        // One from before the setting was changed is somewhere else.
        let elsewhere = own.filter(|o| o.parent() != Some(&self.dir)).map(Path::to_path_buf);
        let mut all: Vec<_> = dirs.chain(elsewhere).map(|p| (p.clone(), self.known(&p, if Some(p.as_path()) == own { FRESH } else { OTHERS }))).collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.1.bytes));
        all
    }

    /// The limit that `root` goes over with `now`. With `before`, only if it has grown since: who is
    /// over must still be able to clean up.
    fn over(&self, root: &Path, now: Usage, before: Option<Usage>) -> Option<Over> {
        let more = before.is_none_or(|b| now.bytes > b.bytes);
        let l = self.limits;
        if let Some(m) = l.bytes.filter(|m| more && now.bytes > *m) {
            return Some(Over::Scratch(m));
        }
        if let Some(m) = l.files.filter(|m| now.files > *m && before.is_none_or(|b| now.files > b.files)) {
            return Some(Over::ScratchFiles(m));
        }
        let others = || self.all(None).iter().filter(|(p, _)| p != root).map(|(_, u)| u.bytes).sum::<u64>();
        l.total.filter(|m| more && now.bytes + others() > *m).map(Over::Scratchpads)
    }

    fn near(&self, u: Usage) -> bool {
        let most = |n: u64, m: Option<u64>| m.is_some_and(|m| n >= m / 10 * 9);
        most(u.bytes, self.limits.bytes) || most(u.files, self.limits.files)
    }
}

/// The scratchpad of one session, and the limits it is under.
#[derive(Clone, Debug)]
pub struct Pad {
    /// Its folder.
    pub root: PathBuf,
    /// Shared by all of them.
    pub quota: Arc<Quota>,
}

impl PartialEq for Pad {
    fn eq(&self, o: &Self) -> bool {
        self.root == o.root && Arc::ptr_eq(&self.quota, &o.quota)
    }
}

impl Eq for Pad {}

impl Pad {
    /// What it holds before something is added. Looks again when that is close to a limit.
    pub fn before(&self) -> Usage {
        let u = self.quota.known(&self.root, FRESH);
        if self.quota.near(u) { self.quota.measure(&self.root) } else { u }
    }

    /// Look at it, and say which limit it is over and has grown since `before`.
    pub fn over(&self, before: Option<Usage>) -> Option<Over> {
        let now = self.quota.measure(&self.root);
        self.quota.over(&self.root, now, before)
    }

    /// Whether `bytes` more fit, in a new file or not. They count as written.
    pub fn take(&self, bytes: u64, new: bool) -> Result<(), Over> {
        let before = self.before();
        let now = Usage { bytes: before.bytes + bytes, files: before.files + u64::from(new) };
        if let Some(o) = self.quota.over(&self.root, now, Some(before)) {
            return Err(o);
        }
        self.quota.note(&self.root, now);
        Ok(())
    }

    /// Whether `path`, which is resolved, lies in it.
    pub fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    /// Keep something of Stewpot's own in a folder of it. False when it does not fit, or when a link is
    /// in the way.
    pub fn store(&self, folder: &str, name: &str, bytes: &[u8]) -> bool {
        use std::io::Write;
        let dir = self.root.join(folder);
        let _ = std::fs::create_dir(&dir);
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) || self.take(bytes.len() as u64, true).is_err() {
            return false;
        }
        open(&dir.join(name), std::fs::OpenOptions::new().write(true).create(true).truncate(true)).and_then(|mut f| f.write_all(bytes)).is_ok()
    }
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
        assert_eq!(read(&root, "a/b.txt").unwrap().unwrap(), b"x");
    }

    /// Stewpot makes the notes outside any sandbox, so a link there must not have it write elsewhere.
    #[cfg(unix)]
    #[test]
    fn notes_are_not_made_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let (root, elsewhere) = (dir.path().join("s"), dir.path().join("elsewhere"));
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(NOTES_FILE)).unwrap();
        ensure(&root).unwrap();
        assert!(!elsewhere.exists());
        put_notes(&root, b"mine").unwrap();
        assert!(!elsewhere.exists() && notes(&root).unwrap() == b"mine");
    }

    /// While a scratchpad is copied or read, a command can put a link in the place of a folder.
    #[cfg(unix)]
    #[test]
    fn no_folder_becomes_a_way_out_while_it_is_read() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let (root, secret) = (dir.path().join("s"), dir.path().join("secret"));
        for (d, text) in [(root.join("a"), "own"), (secret.clone(), "CLOSED")] {
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("f"), text).unwrap();
        }
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !over.load(Ordering::Relaxed) {
                    let _ = std::fs::rename(root.join("a"), root.join("b"));
                    let _ = std::os::unix::fs::symlink(&secret, root.join("a"));
                    let _ = std::fs::remove_file(root.join("a"));
                    let _ = std::fs::rename(root.join("b"), root.join("a"));
                }
            });
            let mut seen = 0;
            let began = std::time::Instant::now();
            for n in 0.. {
                if let Some(Ok(b)) = read(&root, "a/f") {
                    assert_eq!(b, b"own");
                    seen += 1;
                }
                let to = dir.path().join(format!("c{n}"));
                let _ = copy(&root, &to);
                for d in ["a", "b"] {
                    if to.join(d).symlink_metadata().is_ok_and(|m| m.is_dir()) && to.join(d).join("f").exists() {
                        assert_eq!(std::fs::read(to.join(d).join("f")).unwrap(), b"own");
                    }
                }
                if began.elapsed().as_secs() >= 2 {
                    break;
                }
            }
            over.store(true, Ordering::Relaxed);
            assert!(seen > 0);
        });
    }

    fn pad(dir: &Path, limits: Limits) -> Pad {
        let root = dir.join("all/one");
        std::fs::create_dir_all(&root).unwrap();
        Pad { root, quota: Arc::new(Quota::new(&dir.join("all"), limits)) }
    }

    const KB: u64 = 1024;

    #[test]
    fn what_does_not_fit_is_refused_and_cleaning_up_is_not() {
        let t = tempfile::tempdir().unwrap();
        let p = pad(t.path(), Limits { bytes: Some(100 * KB), files: Some(4), total: Some(300 * KB) });
        assert!(p.take(80 * KB, true).is_ok());
        std::fs::write(p.root.join("a"), vec![1; 80 << 10]).unwrap();
        assert_eq!(p.take(40 * KB, true), Err(Over::Scratch(100 * KB)));
        let full = p.before();
        std::fs::write(p.root.join("b"), vec![1; 80 << 10]).unwrap();
        assert_eq!(p.over(Some(full)), Some(Over::Scratch(100 * KB)));
        // Over, but not growing.
        let over = p.before();
        std::fs::write(p.root.join("b"), "").unwrap();
        assert_eq!((p.over(Some(over)), p.over(None)), (None, None));
        for f in ["c", "d", "e"] {
            std::fs::write(p.root.join(f), "").unwrap();
        }
        assert_eq!(p.over(None), Some(Over::ScratchFiles(4)));

        // All together, though this one is small. The other is not touched.
        let other = t.path().join("all/two");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("big"), vec![1; 290 << 10]).unwrap();
        let p = pad(t.path(), Limits { bytes: None, files: None, total: Some(300 * KB) });
        assert_eq!(p.take(KB, true), Err(Over::Scratchpads(300 * KB)));
        assert_eq!(p.quota.all(None)[0].0, other);
        assert!(other.join("big").exists());
        assert!(pad(t.path(), Limits { bytes: None, files: None, total: None }).take(u64::MAX / 2, true).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn links_lead_nowhere() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let p = pad(t.path(), Limits::default());
        std::fs::create_dir(t.path().join("shut")).unwrap();
        let secret = t.path().join("shut/key");
        std::fs::write(&secret, vec![b'S'; 1 << 20]).unwrap();
        for (to, name) in [(secret.as_path(), "notes.md"), (secret.as_path(), "k"), (&t.path().join("shut"), ".outputs"), (Path::new(".."), "up"), (Path::new("own"), "in")] {
            symlink(to, p.root.join(name)).unwrap();
        }
        std::fs::write(p.root.join("own"), "mine").unwrap();
        assert_eq!(list(&p.root), [".outputs", "in", "k", "notes.md", "own", "up"]);
        assert!(usage(&p.root).bytes < 1 << 20);
        assert!(notes(&p.root).is_err(), "the notes go to the model");
        assert!(read(&p.root, "k").is_none() && read(&p.root, "up/one/own").is_none_or(|r| r.is_ok()));
        assert_eq!(read(&p.root, "in").unwrap().unwrap(), b"mine");
        assert!(!p.store(".outputs", "x", b"text") && !t.path().join("shut/x").exists());
        let to = t.path().join("fork");
        copy(&p.root, &to).unwrap();
        assert!(std::fs::symlink_metadata(to.join("k")).unwrap().is_symlink(), "a fork gets no copy of a closed file");
        assert!(p.store(".tasks", "x", b"text"));
        std::fs::hard_link(p.root.join("own"), p.root.join("own2")).unwrap();
        symlink(&secret, p.root.join(".tasks/y")).unwrap();
        assert!(!p.store(".tasks", "y", b"text") && std::fs::metadata(&secret).unwrap().len() == 1 << 20);
    }
}
