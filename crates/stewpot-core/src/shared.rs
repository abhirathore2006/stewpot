//! What the harness knows about a project folder that several sessions may work in: a cheap
//! picture of its files, who changed what, and which calls run right now (STB-3, STB-7).
//!
//! It lives in `snapshots/` in the data folder, on this machine only, whatever keeps the sessions:
//! it is about files that are on this machine too, and can always be made again. What a rewind
//! needs for good is in the session's own records, see [`checkpoint`](crate::checkpoint). No tool
//! can reach the data folder.
//!
//! Everything that says "somebody is at work" is a lock on an open file, so it ends with its
//! holder, however that ends.

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use stewpot_protocol::{LeftOut, SessionId};

use crate::ids::sha256_hex;
use crate::session::lock;
use crate::tree::{Kind, Meta, Root};

/// Largest file whose content is kept around a command.
pub(crate) const MAX_FILE: u64 = 4 << 20;
/// Largest file whose content is kept for a tool that names it.
pub(crate) const MAX_NAMED: u64 = 32 << 20;
/// Files looked at in one folder; a folder that starts beyond this is left out.
const MAX_FILES: usize = 20_000;
/// Content kept of one project folder.
const MAX_TOTAL: u64 = 256 << 20;
/// Longest look at a folder. What was not reached is left out; the next look gets further.
const MAX_LOOK: Duration = Duration::from_secs(5);
/// Threads that read the files of a folder nobody looked at before.
const READERS: usize = 4;
/// With less free space than this, no content is kept.
pub(crate) const LOW_DISK: u64 = 1 << 30;
/// A file that changed this shortly before it was read is read again the next time: a second
/// change may have left the same time.
const FRESH: i64 = 1_000_000_000;
/// Folders that tools fill and can fill again.
pub(crate) const MADE_BY_TOOLS: [&str; 16] = [
    "node_modules", "bower_components", "__pycache__", ".venv", ".tox", ".nox", ".next", ".nuxt", ".gradle", ".terraform", ".mypy_cache",
    ".pytest_cache", ".ruff_cache", ".cache", "DerivedData", "Pods",
];
/// Files that mark such a folder: the standard for caches, which Cargo's `target` has, and a
/// Python environment.
pub(crate) const MARKS: [&str; 2] = ["CACHEDIR.TAG", "pyvenv.cfg"];
/// How long a folder nobody works in is remembered.
const FORGET: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long content stays after no picture has it. Longer than any command runs.
const GRACE: Duration = Duration::from_secs(24 * 3600);
/// Content kept of all project folders together, before the longest unused go.
const MAX_ALL: u64 = 2 << 30;
/// Size at which a new list of changes is started.
const MAX_NOTES: u64 = 512 * 1024;

/// What is at a path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub(crate) enum State {
    /// Nothing.
    Absent,
    /// A file: the SHA-256 of its content, and its permissions.
    File { hash: String, mode: u32, size: u64 },
    /// A link, which is never followed.
    Link { to: String },
    /// A folder.
    Dir,
    /// Something whose content is not kept, and a mark that differs once it changed.
    Uncovered { why: String, mark: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Seen {
    state: State,
    /// What the file looked like when it was read, and when that was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sig: Option<((u64, i64, i64), i64)>,
}

/// The files of a folder at one moment.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Picture {
    files: BTreeMap<String, Seen>,
    /// Folders and files nobody looked into, and why.
    pub skipped: BTreeMap<String, String>,
}

impl Picture {
    /// What was at `path`; `None` when nobody looked.
    fn get(&self, path: &str) -> Option<State> {
        if let Some(s) = self.files.get(path) {
            return Some(s.state.clone());
        }
        let mut up = path;
        loop {
            if self.skipped.contains_key(up) || matches!(self.files.get(up), Some(Seen { state: State::Uncovered { .. }, .. })) {
                return None;
            }
            match up.rsplit_once('/') {
                Some((dir, _)) => up = dir,
                None => return (!self.skipped.contains_key("")).then_some(State::Absent),
            }
        }
    }

    /// Every path that differs, as it was and as it is. Where one of the two did not look, nothing
    /// is known and nothing is said.
    pub fn changes(&self, now: &Picture) -> Vec<(String, State, State)> {
        let mut paths: Vec<&String> = self.files.keys().chain(now.files.keys()).collect();
        paths.sort_unstable();
        paths.dedup();
        let known = |p: &&String| Some(((*p).clone(), self.get(p)?, now.get(p)?));
        paths.iter().filter_map(known).filter(|(_, a, b)| a != b).collect()
    }

    fn same(&self, other: &Picture) -> bool {
        self.skipped == other.skipped && self.files.len() == other.files.len() && self.files.iter().zip(&other.files).all(|(a, b)| a.0 == b.0 && a.1.state == b.1.state && a.1.sig.map(|s| s.0) == b.1.sig.map(|s| s.0))
    }

    /// What is not covered, for people.
    pub fn left_out(&self, root: &Path) -> Vec<LeftOut> {
        let own = self.files.iter().filter_map(|(p, s)| match &s.state {
            State::Uncovered { why, .. } => Some((p, why)),
            _ => None,
        });
        self.skipped.iter().chain(own).map(|(p, why)| LeftOut { path: shown(root, p), why: why.clone() }).collect()
    }
}

/// A path below `root` as events and people see it.
pub(crate) fn shown(root: &Path, rel: &str) -> String {
    crate::paths::to_policy_path(&if rel.is_empty() { root.to_path_buf() } else { root.join(rel) })
}

/// A path below `root`, relative to it.
pub(crate) fn relative(root: &Path, p: &Path) -> Option<String> {
    let rel = crate::paths::to_policy_path(p.strip_prefix(root).ok()?);
    (!rel.is_empty()).then_some(rel)
}

pub(crate) fn now_ns() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

/// What is at one path, with the content of a file up to `max` bytes.
pub(crate) fn look(root: &Root, rel: &str, max: u64) -> (State, Option<Vec<u8>>) {
    match root.meta(rel) {
        Ok(None) => (State::Absent, None),
        Ok(Some(m)) => {
            let (s, _, bytes) = look_at(root, rel, &m, max);
            (s, bytes)
        }
        Err(e) => (uncovered(format!("could not be looked at: {e}"), String::new()), None),
    }
}

fn uncovered(why: impl Into<String>, mark: String) -> State {
    State::Uncovered { why: why.into(), mark }
}

fn look_at(root: &Root, rel: &str, m: &Meta, max: u64) -> (State, Meta, Option<Vec<u8>>) {
    let mark = format!("{}:{}:{}:{}", m.size, m.sig.0, m.sig.1, m.sig.2);
    let state = match m.kind {
        Kind::Dir => State::Dir,
        Kind::Other => uncovered("not a file, folder or link", String::new()),
        Kind::Link => match root.link(rel) {
            Ok(Some(to)) => State::Link { to },
            Ok(None) => uncovered("the link's target is not text", mark),
            Err(e) => uncovered(format!("could not be read: {e}"), mark),
        },
        Kind::File if m.size > max => uncovered(format!("larger than {} MB", max >> 20), mark),
        Kind::File => match root.read(rel, max) {
            Ok(Some((bytes, m))) => {
                let s = State::File { hash: sha256_hex(&bytes), mode: m.mode, size: m.size };
                return (s, m, Some(bytes));
            }
            Ok(None) => uncovered("kept changing while it was read", mark),
            Err(e) => uncovered(format!("could not be read: {e}"), mark),
        },
    };
    (state, m.clone(), None)
}

/// A change one session made.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Note {
    at: i64,
    pub session: SessionId,
    /// The sessions above a subagent's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub family: Vec<SessionId>,
    pub path: String,
    pub state: State,
    /// It may be someone else's: another session's command ran at the same time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsure: bool,
}

impl Note {
    pub fn at_least(&self, since: i64) -> bool {
        self.at >= since
    }
}

/// A call that may change files, while it runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub session: SessionId,
    #[serde(default)]
    pub family: Vec<SessionId>,
    /// It only waits for subagents, which have marks of their own.
    pub waits: bool,
    /// Last event before the call.
    pub seq: u64,
    pub started: i64,
    /// What ran, for people.
    pub what: String,
    /// The picture from before.
    #[serde(default)]
    pub picture: Option<String>,
}

/// A mark that is set. It ends with this value, or with the process.
pub(crate) struct Running {
    path: PathBuf,
    file: File,
    pub mark: Mark,
}

impl Running {
    /// The call is over and recorded.
    pub fn done(self) {
        let _ = std::fs::remove_file(&self.path);
    }

    fn save(&mut self) -> io::Result<()> {
        use std::io::Seek;
        let bytes = serde_json::to_vec(&self.mark)?;
        self.file.rewind()?;
        self.file.write_all(&bytes)?;
        self.file.set_len(bytes.len() as u64)
    }
}

/// Files this session holds for writing.
pub(crate) struct Held(#[allow(dead_code)] Vec<File>);

/// One project folder.
pub(crate) struct Shared {
    dir: PathBuf,
    /// The last picture, and the name it is saved under.
    last: Mutex<Option<(Arc<Picture>, String)>>,
}

pub(crate) fn private_dir(p: &Path) -> io::Result<()> {
    std::fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn open_new(p: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p)
}

pub(crate) fn put(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = p.with_file_name(format!("{}.tmp", uuid::Uuid::now_v7().simple()));
    let done = open_new(&tmp).and_then(|mut f| f.write_all(bytes)).and_then(|()| std::fs::rename(&tmp, p));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Whether somebody holds the lock on a file.
fn held(p: &Path) -> bool {
    File::open(p).is_ok_and(|f| matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

impl Shared {
    /// The records about the folder `workspace` in `all`.
    pub fn open(all: &Path, workspace: &Path) -> io::Result<Shared> {
        let dir = all.join(&sha256_hex(workspace.to_string_lossy().as_bytes())[..32]);
        for d in ["objects", "pictures", "running", "locks"] {
            private_dir(&dir.join(d))?;
        }
        private_dir(all)?;
        private_dir(&dir)?;
        Ok(Shared { dir, last: Mutex::new(None) })
    }

    fn object(&self, hash: &str) -> PathBuf {
        self.dir.join("objects").join(hash)
    }

    fn keep(&self, hash: &str, bytes: &[u8]) -> io::Result<()> {
        let p = self.object(hash);
        if p.exists() {
            return Ok(());
        }
        put(&p, bytes)
    }

    /// Content by its hash, if it was kept.
    pub fn content(&self, hash: &str) -> Option<Vec<u8>> {
        std::fs::read(self.object(hash)).ok().filter(|b| sha256_hex(b) == hash)
    }

    fn load(&self, name: &str) -> Option<Picture> {
        serde_json::from_slice(&std::fs::read(self.dir.join("pictures").join(name)).ok()?).ok()
    }

    /// Look at every file, reading only what changed since the last look, and keep the contents.
    /// `closed` says which paths no tool may open; they are not read.
    pub fn picture(&self, root: &Root, closed: &dyn Fn(&str) -> bool) -> io::Result<(Arc<Picture>, String)> {
        let last = lock(&self.last).clone().or_else(|| {
            let name = std::fs::read_to_string(self.dir.join("latest")).ok()?;
            Some((Arc::new(self.load(&name)?), name))
        });
        let empty = Picture::default();
        let before = last.as_ref().map_or(&empty, |l| &*l.0);
        let now = self.walk(root, before, closed)?;
        if let Some(l) = last.as_ref().filter(|l| l.0.same(&now) && self.dir.join("pictures").join(&l.1).exists()) {
            // Read again when it was fresh: then the later reading counts.
            let l = (Arc::new(now), l.1.clone());
            *lock(&self.last) = Some(l.clone());
            return Ok(l);
        }
        let name = crate::ids::new_id("pic");
        put(&self.dir.join("pictures").join(&name), &serde_json::to_vec(&now)?)?;
        put(&self.dir.join("latest"), name.as_bytes())?;
        self.retire(before, &now);
        let l = (Arc::new(now), name);
        *lock(&self.last) = Some(l.clone());
        Ok(l)
    }

    /// Content no file has any more stays for a while: a call that still runs may need it.
    fn retire(&self, before: &Picture, now: &Picture) {
        for (p, s) in &before.files {
            if let State::File { hash, .. } = &s.state {
                if now.files.get(p).is_none_or(|n| n.state != s.state) {
                    if let Ok(f) = OpenOptions::new().append(true).open(self.object(hash)) {
                        let _ = f.set_modified(SystemTime::now());
                    }
                }
            }
        }
    }

    fn walk(&self, root: &Root, before: &Picture, closed: &dyn Fn(&str) -> bool) -> io::Result<Picture> {
        let started = Instant::now();
        let room = crate::tree::free_space(&self.dir).is_none_or(|b| b > LOW_DISK);
        let mut out = Picture::default();
        let mut total = 0;
        // Folder by folder from the top, so that what is left out for its number lies deepest.
        let mut folders = std::collections::VecDeque::from([String::new()]);
        while let Some(dir) = folders.pop_front() {
            if out.files.len() >= MAX_FILES || started.elapsed() > MAX_LOOK {
                let why = if out.files.len() >= MAX_FILES { format!("the project has more than {MAX_FILES} files") } else { "looking at it took too long".into() };
                out.skipped.insert(dir, why);
                continue;
            }
            let mut list = match root.list(&dir) {
                Ok(l) => l,
                Err(e) if dir.is_empty() => return Err(e),
                Err(e) => {
                    out.skipped.insert(dir, format!("could not be read: {e}"));
                    continue;
                }
            };
            if !dir.is_empty() && list.iter().any(|(n, _)| n.as_deref().is_some_and(|n| MARKS.contains(&n))) {
                out.skipped.insert(dir, "made by tools".into());
                continue;
            }
            if list.len() > MAX_FILES {
                out.skipped.insert(dir, format!("holds more than {MAX_FILES} files"));
                continue;
            }
            list.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let mut to_read = vec![];
            for (name, meta) in list {
                let Some(name) = name else {
                    let p = if dir.is_empty() { "?".into() } else { format!("{dir}/?") };
                    out.skipped.insert(p, "a name is not text".into());
                    continue;
                };
                let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
                if name == ".git" {
                    out.skipped.insert(path, "Git's own data".into());
                    continue;
                }
                if closed(&path) {
                    out.skipped.insert(path, "a rule closes it".into());
                    continue;
                }
                let seen = match meta.kind {
                    Kind::Dir if MADE_BY_TOOLS.contains(&name.as_str()) => {
                        Seen { state: uncovered("made by tools", meta.sig.0.to_string()), sig: None }
                    }
                    Kind::Dir => {
                        folders.push_back(path.clone());
                        Seen { state: State::Dir, sig: None }
                    }
                    Kind::File if meta.size <= MAX_FILE && total + meta.size > MAX_TOTAL => {
                        let mark = format!("{}:{:?}", meta.size, meta.sig);
                        Seen { state: uncovered(format!("the project's files are larger than {} MB together", MAX_TOTAL >> 20), mark), sig: None }
                    }
                    Kind::File => {
                        total += if meta.size <= MAX_FILE { meta.size } else { 0 };
                        let known = before.files.get(&path).filter(|s| {
                            s.sig.is_some_and(|(sig, at)| sig == meta.sig && at - sig.1.max(sig.2) > FRESH)
                                && matches!(&s.state, State::File { mode, size, .. } if *mode == meta.mode && *size == meta.size)
                        });
                        match known {
                            Some(s) => s.clone(),
                            None => {
                                to_read.push((path, meta));
                                continue;
                            }
                        }
                    }
                    _ => Seen { state: look_at(root, &path, &meta, MAX_FILE).0, sig: None },
                };
                out.files.insert(path, seen);
            }
            let read = |part: &[(String, Meta)]| part.iter().map(|(p, m)| (p.clone(), self.read(root, p, m, room))).collect::<Vec<_>>();
            if to_read.len() < 2 * READERS {
                out.files.extend(read(&to_read));
                continue;
            }
            std::thread::scope(|s| {
                let parts: Vec<_> = to_read.chunks(to_read.len().div_ceil(READERS)).map(|c| s.spawn(move || read(c))).collect();
                parts.into_iter().for_each(|p| out.files.extend(p.join().unwrap_or_else(|e| std::panic::resume_unwind(e))));
            });
        }
        Ok(out)
    }

    fn read(&self, root: &Root, path: &str, meta: &Meta, keep: bool) -> Seen {
        let at = now_ns();
        let (state, meta, bytes) = look_at(root, path, meta, MAX_FILE);
        if let (State::File { hash, .. }, Some(b), true) = (&state, &bytes, keep) {
            // Without it the change is still seen, and named as not kept.
            let _ = self.keep(hash, b);
        }
        let sig = matches!(state, State::File { .. }).then_some((meta.sig, at));
        Seen { state, sig }
    }

    /// Say that a call starts, before the first look.
    pub fn start(&self, mark: Mark) -> io::Result<Running> {
        let path = self.dir.join("running").join(format!("{}.json", crate::ids::new_id("run")));
        // Locked before it has its name: whoever sees it unlocked knows that its call is dead.
        let tmp = path.with_extension("tmp");
        let file = open_new(&tmp)?;
        file.lock()?;
        let mut r = Running { path, file, mark };
        r.save()?;
        std::fs::rename(&tmp, &r.path)?;
        Ok(r)
    }

    /// Remember which picture a call started from.
    pub fn from(&self, r: &mut Running, picture: &str) -> io::Result<()> {
        r.mark.picture = Some(picture.into());
        r.save()
    }

    fn marks(&self) -> Vec<(PathBuf, Mark)> {
        let Ok(rd) = std::fs::read_dir(self.dir.join("running")) else { return vec![] };
        let read = |p: PathBuf| Some((p.clone(), serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?));
        rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).filter_map(read).collect()
    }

    /// A session that has nothing to do with this one and runs a call that may change files.
    pub fn other_at_work(&self, me: &SessionId, family: &[SessionId]) -> Option<SessionId> {
        let other = |m: &Mark| m.session != *me && !m.family.contains(me) && !(m.waits && family.contains(&m.session));
        self.marks().into_iter().find(|(p, m)| other(m) && held(p)).map(|(_, m)| m.session)
    }

    /// Calls of a session that never ended, because the process did. Each is returned once.
    pub fn dead(&self, me: &SessionId) -> Vec<(Mark, Option<Picture>)> {
        let mine = self.marks().into_iter().filter(|(p, m)| m.session == *me && !held(p));
        mine.filter(|(p, _)| std::fs::remove_file(p).is_ok())
            .map(|(_, m)| {
                let picture = m.picture.as_deref().and_then(|n| self.load(n));
                (m, picture)
            })
            .collect()
    }

    /// Hold files for writing, so that no other session writes them between this one's look and
    /// its change. `None` when another one does not let go.
    pub fn hold(&self, paths: &[String], wait: Duration) -> io::Result<Option<Held>> {
        // Several files may share a lock, which only makes them wait. In order, so that two
        // sessions cannot wait for each other.
        let names: std::collections::BTreeSet<String> = paths.iter().map(|p| sha256_hex(p.to_lowercase().as_bytes())[..2].to_string()).collect();
        self.locks(names, wait)
    }

    /// Let one session at a time work out what it changed.
    pub fn turn_to_record(&self) -> Option<Held> {
        self.locks(["record".to_string()], Duration::from_secs(10)).ok().flatten()
    }

    fn locks(&self, names: impl IntoIterator<Item = String>, wait: Duration) -> io::Result<Option<Held>> {
        let started = Instant::now();
        let mut out = vec![];
        for n in names {
            let f = OpenOptions::new().create(true).truncate(false).write(true).open(self.dir.join("locks").join(n))?;
            loop {
                match f.try_lock() {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) if started.elapsed() < wait => std::thread::sleep(Duration::from_millis(5)),
                    Err(TryLockError::WouldBlock) => return Ok(None),
                    Err(TryLockError::Error(e)) => return Err(e),
                }
            }
            out.push(f);
        }
        Ok(Some(Held(out)))
    }

    /// Write down who made changes, for the other sessions.
    pub fn note(&self, session: &SessionId, family: &[SessionId], changes: impl IntoIterator<Item = (String, State, bool)>) -> io::Result<()> {
        let (at, mut text) = (now_ns(), String::new());
        for (path, state, unsure) in changes {
            let n = Note { at, session: session.clone(), family: family.to_vec(), path, state, unsure };
            text.push_str(&serde_json::to_string(&n)?);
            text.push('\n');
        }
        if text.is_empty() {
            return Ok(());
        }
        let (new, old) = (self.dir.join("changes.jsonl"), self.dir.join("changes.old.jsonl"));
        let age = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        // The older list may only go when no running call can need it.
        if std::fs::metadata(&new).is_ok_and(|m| m.len() > MAX_NOTES) && age(&old).is_none_or(|a| a > crate::tasks::BACKGROUND_MAX) {
            std::fs::rename(&new, &old)?;
        }
        let mut o = OpenOptions::new();
        o.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(new)?.write_all(text.as_bytes())
    }

    /// Changes written down since a moment, oldest first.
    pub fn notes(&self, since: i64) -> Vec<Note> {
        let read = |n: &str| std::fs::read_to_string(self.dir.join(n)).unwrap_or_default();
        let text = read("changes.old.jsonl") + &read("changes.jsonl");
        text.lines().filter_map(|l| serde_json::from_str::<Note>(l).ok()).filter(|n| n.at >= since).collect()
    }
}

/// Remove what nobody needs any more: folders no session worked in for a week, content no file has
/// had for a day, and the longest unused when it is too much.
pub(crate) fn clean(all: &Path) {
    let age = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
    let below = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let mut rest = vec![];
    for dir in below(all).into_iter().filter(|d| d.is_dir()) {
        let running = below(&dir.join("running"));
        let used = ["latest", "changes.jsonl", "locks", "pictures"].iter().map(|n| dir.join(n)).filter(|p| p.exists()).map(|p| age(&p)).min().unwrap_or_default();
        let busy = running.iter().any(|p| held(p));
        if used > FORGET && !busy {
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        let latest = std::fs::read_to_string(dir.join("latest")).unwrap_or_default();
        let wanted: Vec<String> = running.iter().filter_map(|p| serde_json::from_slice::<Mark>(&std::fs::read(p).ok()?).ok()?.picture).chain([latest]).collect();
        let mut hashes = HashSet::new();
        for p in below(&dir.join("pictures")) {
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if !wanted.contains(&name) && age(&p) > GRACE {
                let _ = std::fs::remove_file(&p);
            } else if let Some(pic) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Picture>(&b).ok()) {
                hashes.extend(pic.files.into_values().filter_map(|s| match s.state {
                    State::File { hash, .. } => Some(hash),
                    _ => None,
                }));
            }
        }
        let mut size = 0;
        for p in below(&dir.join("objects")) {
            if !hashes.contains(p.file_name().unwrap_or_default().to_string_lossy().as_ref()) && age(&p) > GRACE {
                let _ = std::fs::remove_file(&p);
            } else {
                size += std::fs::metadata(&p).map_or(0, |m| m.len());
            }
        }
        rest.push((used, busy, size, dir));
    }
    let mut sum: u64 = rest.iter().map(|r| r.2).sum();
    rest.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (used, busy, size, dir) in rest {
        if sum > MAX_ALL && !busy && used > Duration::from_secs(3600) {
            sum -= size;
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, Shared) {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let s = Shared::open(&t.path().join("snapshots"), &ws).unwrap();
        (t, ws, s)
    }

    fn look_now(s: &Shared, ws: &Path) -> Arc<Picture> {
        s.picture(&Root::open(ws).unwrap(), &|p| p == "closed.key").unwrap().0
    }

    #[test]
    fn large_made_and_closed_things_are_named_and_not_copied() {
        let (_t, ws, s) = setup();
        for d in ["node_modules/a", "target/debug", "src", ".git"] {
            std::fs::create_dir_all(ws.join(d)).unwrap();
        }
        std::fs::write(ws.join("target/CACHEDIR.TAG"), "Signature").unwrap();
        for f in ["node_modules/a/i.js", "target/debug/bin", "src/a.rs", ".git/HEAD", "closed.key"] {
            std::fs::write(ws.join(f), f).unwrap();
        }
        std::fs::File::create(ws.join("big")).unwrap().set_len(MAX_FILE + 1).unwrap();
        let p = look_now(&s, &ws);
        let why: BTreeMap<String, String> = p.left_out(Path::new("/")).into_iter().map(|l| (l.path, l.why)).collect();
        assert_eq!(why.keys().collect::<Vec<_>>(), ["/.git", "/big", "/closed.key", "/node_modules", "/target"]);
        assert!(why["/big"].contains("larger than 4 MB"));
        let kept = std::fs::read_dir(s.dir.join("objects")).unwrap().count();
        assert_eq!(kept, 1, "only src/a.rs");
        // A command that changes them is not said to have changed nothing.
        std::fs::File::create(ws.join("big")).unwrap().set_len(MAX_FILE + 2).unwrap();
        std::fs::remove_dir_all(ws.join("node_modules")).unwrap();
        let changed: Vec<_> = p.changes(&look_now(&s, &ws)).into_iter().map(|c| c.0).collect();
        assert_eq!(changed, ["big", "node_modules"]);
    }

    #[test]
    fn what_was_not_reached_is_unknown_not_gone() {
        let mut a = Picture::default();
        a.files.insert("d/x".into(), Seen { state: State::Link { to: "y".into() }, sig: None });
        let mut b = Picture::default();
        b.skipped.insert("d".into(), "too many files".into());
        assert!(a.changes(&b).is_empty() && b.changes(&a).is_empty());
        assert_eq!(a.changes(&Picture::default()).len(), 1);
    }

    #[test]
    fn a_change_that_keeps_size_and_time_is_seen() {
        let (_t, ws, s) = setup();
        let f = ws.join("a");
        std::fs::write(&f, "one").unwrap();
        let time = std::fs::metadata(&f).unwrap().modified().unwrap();
        let p = look_now(&s, &ws);
        std::fs::write(&f, "two").unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(time).unwrap();
        assert_eq!(p.changes(&look_now(&s, &ws)).len(), 1);
    }

    // Not on Windows: a locked file cannot be read there, and a folder cannot be opened.
    #[cfg(unix)]
    #[test]
    fn marks_and_locks_end_with_their_holder() {
        let (_t, _ws, s) = setup();
        let (a, b) = (SessionId("a".into()), SessionId("b".into()));
        let mark = |of: &SessionId, waits| Mark { session: of.clone(), family: vec![], waits, seq: 1, started: 0, what: "x".into(), picture: None };
        let r = s.start(mark(&a, false)).unwrap();
        assert_eq!(s.other_at_work(&b, &[]), Some(a.clone()));
        assert_eq!(s.other_at_work(&a, &[]), None);
        assert!(s.dead(&a).is_empty(), "it still runs");
        drop(r);
        assert_eq!(s.other_at_work(&b, &[]), None);
        assert_eq!(s.dead(&a).len(), 1);
        assert!(s.dead(&a).is_empty(), "once");
        // A parent that waits for its subagent is no rival, one that runs a command is.
        let r = s.start(mark(&a, true)).unwrap();
        assert_eq!(s.other_at_work(&b, std::slice::from_ref(&a)), None);
        r.done();
        let r = s.start(mark(&a, false)).unwrap();
        assert_eq!(s.other_at_work(&b, std::slice::from_ref(&a)), Some(a));
        r.done();
        let one = ["x".to_string()];
        let h = s.hold(&one, Duration::ZERO).unwrap().unwrap();
        assert!(s.hold(&one, Duration::from_millis(20)).unwrap().is_none());
        drop(h);
        assert!(s.hold(&one, Duration::ZERO).unwrap().is_some());
    }

    // Not on Windows: a locked file cannot be read there, and a folder cannot be opened.
    #[cfg(unix)]
    #[test]
    fn cleaning_keeps_what_is_used() {
        let (t, ws, s) = setup();
        let all = t.path().join("snapshots");
        std::fs::write(ws.join("a"), "one").unwrap();
        look_now(&s, &ws);
        let old = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        let stale = s.dir.join("objects/stale");
        std::fs::write(&stale, "x").unwrap();
        for e in std::fs::read_dir(s.dir.join("objects")).unwrap().flatten() {
            File::options().write(true).open(e.path()).unwrap().set_modified(old).unwrap();
        }
        clean(&all);
        assert!(!stale.exists());
        assert!(s.content(&sha256_hex(b"one")).is_some());
        let older = SystemTime::now() - FORGET - Duration::from_secs(60);
        for n in ["latest", "locks", "pictures"] {
            File::open(s.dir.join(n)).unwrap().set_modified(older).unwrap();
        }
        let r = s.start(Mark { session: SessionId("a".into()), family: vec![], waits: false, seq: 1, started: 0, what: "x".into(), picture: None }).unwrap();
        clean(&all);
        assert!(s.dir.exists(), "a call runs there");
        drop(r);
        clean(&all);
        assert!(!s.dir.exists());
    }
}
