//! Own copies of a project for sessions and subagents to work in (SUB-5, CLD-55), and bringing
//! back what was done in them.
//!
//! A copy is a folder outside the project with the project's files as they were, changes that are
//! not committed included. It is made without running anything of the project, Git included. What
//! differs from then is what the agent did. Bringing it back changes a file in the project only if
//! that is still as it was when the copy was made; anything else is a conflict, which is named.
//!
//! What is known about a copy is kept in `copies/` in the data folder, which no tool can reach. A
//! copy with work in it that was not brought back is only ever removed when somebody says so.

pub(crate) mod git;
pub(crate) mod saved;
pub(crate) mod start;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_policy::{self as policy, Matcher, PathPattern};
use stewpot_protocol::{
    CapabilityDecl, ConfigSource, CopyApplyParams, CopyApplyResult, CopyChange, CopyDiffResult, CopyInfo, CopyRef, Effect, EventKind, FlagSetting,
    FileChange, LeftOut, UntrustedSource, ParentKind, RewindAction, RpcError, RuleSpec, SessionId, SetupResult, ToolKind, ToolSpec,
};

use crate::denied::ClosedPattern;
use crate::engine::ClientCtx;
use crate::eventlog::{EventLog, EventMeta};
use crate::paths::{normalize, to_policy_path};
use crate::runtime::Runtime;
use crate::sandbox::SandboxProfile;
use crate::session::{lock, SessionMeta};
use crate::shared::{private_dir, put, shown, State, LOW_DISK, MADE_BY_TOOLS, MARKS};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};
use crate::tree::{Kind, Meta, Root};

/// Most files in a copy.
const MAX_FILES: usize = 200_000;
/// Most bytes in a copy on a disk where files cannot share space.
const MAX_BYTES: u64 = 4 << 30;
const COPIERS: usize = 4;
/// How long a copy without work in it stays after its last use. A session that is resumed later gets
/// a new one.
const IDLE: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long to wait for somebody else who uses the copy.
const PATIENCE: Duration = Duration::from_secs(10);
/// Most text of one file, and of all files, in an answer with differences.
pub(crate) const MAX_TEXT: u64 = 512 << 10;
pub(crate) const MAX_ALL_TEXT: usize = 4 << 20;
/// Files an event or a list names.
const MAX_LISTED: usize = 200;
/// Rule that keeps an agent in a copy from writing to what it is a copy of.
const GUARD: &str = "copy.source:";
/// The tool.
pub(crate) const TOOL: &str = "core.copy";

/// Which copy a session works in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InCopy {
    /// Copy ID.
    pub id: String,
    /// Its folder.
    pub path: String,
    /// The folder it is a copy of; then, when that is a copy too, the folder that one is of, and so on.
    pub of: Vec<String>,
}

impl InCopy {
    /// For the protocol.
    pub fn for_clients(&self) -> CopyRef {
        CopyRef { copy_id: self.id.clone(), path: self.path.clone() }
    }

    /// The folders with Git objects that the repository of the copy reads from.
    pub(crate) fn lent(&self) -> Vec<PathBuf> {
        self.of.iter().filter_map(|f| git::lent(Path::new(f))).collect()
    }
}

/// A file as it was when the copy was made, or when it was last brought back.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Known {
    state: State,
    /// What it looked like then without reading it.
    sig: (u64, i64, i64),
    /// What the source had when this was brought back. If the source has that again, somebody went
    /// back, and this can be brought once more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<State>,
    /// What the source had when the setup of the copy changed this. That change is not the agent's, and
    /// makes no conflict either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<State>,
    /// What the copy started with, once `state` is something else because work was brought back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start: Option<State>,
}

/// Whether the commands that prepare a copy ran in it (CPS-5).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Setup {
    /// They run before the first turn in it.
    Due,
    /// They run, or were cut short with Stewpot itself. What is new is theirs, but for this, which was
    /// there before they began, and what it was then.
    Running {
        others: BTreeMap<String, State>,
        /// Parts that nobody looked into.
        #[serde(default)]
        hidden: BTreeSet<String>,
        #[serde(default)]
        commits: BTreeSet<String>,
    },
    /// Nothing is left to run. Also said of copies that are older than this.
    #[default]
    Over,
}

/// What the setup did in a copy. It stays when a file is brought back or changed again, so that a
/// person is asked each time (CPS-6).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct BySetup {
    #[serde(default)]
    paths: BTreeSet<String>,
    /// Hashes of what it left, to know a file again that was moved or copied.
    #[serde(default)]
    texts: BTreeSet<String>,
    /// It was cut short, so any file may be its work.
    #[serde(default)]
    any: bool,
}

impl BySetup {
    fn has(&self, path: &str, mine: &State) -> bool {
        self.any || self.paths.contains(path) || matches!(mine, State::File { hash, .. } if self.texts.contains(hash))
    }

    fn add(&mut self, path: &str, is: &State) {
        self.paths.insert(path.into());
        // Empty files are all the same.
        if let State::File { hash, size: 1.., .. } = is {
            self.texts.insert(hash.clone());
        }
    }
}

type Files = BTreeMap<String, Known>;
type Skipped = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    place: InCopy,
    owner: String,
    session: SessionId,
    /// The session whose subagent it was made for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<SessionId>,
    /// The project, which is the source unless that is a copy itself.
    project: String,
    created_at: String,
    /// It is whole. Before that, no agent has worked in it.
    ready: bool,
    /// Somebody said to throw it away, and that is not finished.
    #[serde(default)]
    discarded: bool,
    config_sources: Vec<ConfigSource>,
    /// They say whether files of another harness count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    flags: Vec<FlagSetting>,
    deny: Vec<RuleSpec>,
    #[serde(default)]
    skipped: Skipped,
    /// Commits its repository had at the start.
    #[serde(default)]
    commits: BTreeSet<String>,
    #[serde(default)]
    setup: Setup,
    #[serde(default)]
    by_setup: BySetup,
    /// What of the setup did not work, for every agent that comes to work here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    broken: Vec<SetupResult>,
    /// Where text in their output may come from.
    #[serde(default, alias = "outside", skip_serializing_if = "Vec::is_empty")]
    untrusted: Vec<UntrustedSource>,
    /// The commands that are over, while others are due.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    done: BTreeSet<String>,
    /// Those that the time limit of a turn cut short once.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    cut: BTreeSet<String>,
}

impl Record {
    fn source(&self) -> &Path {
        Path::new(self.place.of.first().unwrap_or(&self.project))
    }
}

fn say(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// `rule` with the paths below `from` moved to `to`. `None` when it names none of them.
fn moved(rule: &policy::Rule, from: &str, to: &str) -> Option<Matcher> {
    let at = |s: &String| policy::is_under(from, s).then(|| format!("{to}{}", &s[from.len()..]));
    let path = |p: &PathPattern| {
        Some(match p {
            PathPattern::Exact(p) => PathPattern::Exact(at(p)?),
            PathPattern::Under(p) => PathPattern::Under(at(p)?),
            PathPattern::Glob(p) => PathPattern::Glob(at(p)?),
        })
    };
    Some(match &rule.matcher {
        Matcher::Path(p) => Matcher::Path(path(p)?),
        Matcher::Read(p) => Matcher::Read(path(p)?),
        Matcher::Write(p) => Matcher::Write(path(p)?),
        _ => return None,
    })
}

/// What stands behind the name of a rule that is there for `to` too.
pub(crate) fn tag(to: &str) -> String {
    format!("#{}", &crate::ids::sha256_hex(to.as_bytes())[..8])
}

/// What `rules` say about paths below `from`, said about `to` as well.
pub(crate) fn also(rules: &[policy::Rule], from: &Path, to: &Path) -> Vec<policy::Rule> {
    let (from, to) = (to_policy_path(from), to_policy_path(to));
    let tag = tag(&to);
    rules.iter().filter(|r| guards(r).is_none()).filter_map(|r| Some(policy::Rule::new(format!("{}{tag}", r.id), r.layer, moved(r, &from, &to)?))).collect()
}

/// An allow rule about `from`, as it is for a copy of that in `to`: about the copy, and no longer about
/// `from`.
pub(crate) fn instead(mut rule: policy::Rule, to: &Path, from: &Path) -> policy::Rule {
    if let Some(m) = moved(&rule, &to_policy_path(from), &to_policy_path(to)) {
        rule.matcher = m;
    }
    rule
}

/// The deny rules of a session in a copy, given those for the project.
pub(crate) fn rules(mut all: Vec<policy::Rule>, place: &InCopy, project: &Path) -> Vec<policy::Rule> {
    let base = all.clone();
    for f in place.of.iter().chain([&place.path]).map(Path::new).filter(|f| *f != project) {
        all.extend(also(&base, project, f));
    }
    let above: BTreeSet<String> = place.of.iter().cloned().chain([project.display().to_string()]).collect();
    for f in above {
        let f = to_policy_path(Path::new(&f));
        all.push(policy::Rule::new(format!("{GUARD}{f}"), policy::Layer::System, Matcher::Write(PathPattern::Under(f))));
    }
    all
}

/// The folder of a rule that only keeps an agent from writing to the source of its copy.
pub(crate) fn guards(r: &policy::Rule) -> Option<&str> {
    match &r.matcher {
        Matcher::Write(PathPattern::Under(p)) if r.layer == policy::Layer::System && r.id.starts_with(GUARD) => Some(p),
        _ => None,
    }
}

/// Keep a program that runs for a session in a copy from writing to the source of that. What it may
/// read stays as it is.
pub(crate) fn protect(p: &mut SandboxProfile, rules: &[policy::Rule]) {
    for g in rules.iter().filter_map(guards).map(PathBuf::from) {
        p.write_roots.retain(|w| !w.starts_with(&g));
        p.exceptions.iter_mut().filter(|e| e.0.starts_with(&g)).for_each(|e| e.1 = false);
        // Inside a folder that is closed altogether, an exception would open it for reading.
        if p.write_roots.iter().any(|w| g.starts_with(w)) && !p.deny_paths.iter().any(|d| g.starts_with(d)) {
            p.deny_paths.push(g.clone());
            p.exceptions.push((g, false));
        }
    }
    keep_git(p);
}

/// What Git acts on later, outside any sandbox, when the user works with the project: hooks, settings that name programs,
/// and `commondir`, which says that both are elsewhere. No program changes these, unless the user's settings open a place
/// in `.git` by name.
fn keep_git(p: &mut SandboxProfile) {
    // In a working tree or a submodule it is a file, which says where the rest is. On a Mac a link can be closed itself.
    let files = p.write_roots.iter().map(|r| r.join(".git")).filter(|g| g.symlink_metadata().is_ok_and(|m| m.is_file() || cfg!(target_os = "macos") && m.is_symlink()));
    p.denied.paths.extend(files.map(|g| ClosedPattern { glob: g.display().to_string(), only_writing: true }));
    for root in p.write_roots.iter().filter(|r| r.join(".git").is_dir()) {
        let git = root.join(".git");
        if p.fixed.iter().chain(&p.write_roots).any(|f| f.starts_with(&git)) {
            continue;
        }
        const OWN: [&str; 4] = ["hooks", "config", "config.worktree", "commondir"];
        let others = ["worktrees/*", "modules/*"].iter().flat_map(|d| OWN.iter().map(move |n| format!("{d}/{n}")));
        let closed = OWN.iter().map(|n| n.to_string()).chain(others).map(|n| ClosedPattern { glob: git.join(n).display().to_string(), only_writing: true });
        p.denied.paths.extend(closed);
        // Linux can close only what is there. An empty folder for hooks means the same to Git as none.
        if cfg!(target_os = "linux") {
            let _ = std::fs::create_dir(git.join("hooks"));
        }
        // An empty file would not mean the same, so somebody has to look.
        p.limits.absent.extend(Some(git.join("commondir")).filter(|c| c.symlink_metadata().is_err()));
    }
}

/// How the words about a copy begin, now and in earlier versions, and how they end.
const NOTICE: [&str; 2] = ["\n\nYour workspace is your own copy of a project: ", "\n\nYour workspace is your own copy of the project "];
const NOTICE_END: &str = "install or build again if you need them.";

/// What an agent in a copy is told. Both folders by name: told only of the original, a model took that
/// for its own.
pub(crate) fn notice(place: &InCopy) -> String {
    format!(
        "{}the folder {}, with the uncommitted changes there were. Work only in it. The project itself is at {}: you can read it, but \
         not change it. Nothing you do reaches the project until the user or the agent that started you brings your changes \
         back. Only files are brought back, so commits you make stay in the copy. Folders that tools make, such as \
         node_modules or target, are not in it; {NOTICE_END}",
        NOTICE[0],
        place.path,
        place.of.first().map_or("", String::as_str)
    )
}

/// A system prompt without what [`notice`] said, for a second run in another copy.
pub(crate) fn without_notice(prompt: &str) -> String {
    let at = NOTICE.iter().find_map(|n| prompt.find(n)).and_then(|i| Some((i, i + prompt[i..].find(NOTICE_END)? + NOTICE_END.len())));
    at.map_or(prompt.into(), |(from, to)| format!("{}{}", &prompt[..from], &prompt[to..]))
}

/// What rules say about single files.
struct Closed {
    read: Vec<PathPattern>,
    write: Vec<PathPattern>,
}

impl Closed {
    fn new(rules: &[policy::Rule]) -> Self {
        let mut c = Closed { read: vec![], write: vec![] };
        for r in rules.iter().filter(|r| guards(r).is_none()) {
            match &r.matcher {
                Matcher::Path(p) => {
                    c.read.push(p.clone());
                    c.write.push(p.clone());
                }
                Matcher::Read(p) => c.read.push(p.clone()),
                Matcher::Write(p) => c.write.push(p.clone()),
                _ => {}
            }
        }
        c
    }

    fn reading(&self, p: &str) -> bool {
        self.read.iter().any(|r| r.closes(p))
    }

    fn writing(&self, p: &str) -> bool {
        self.write.iter().any(|r| r.closes(p))
    }
}

struct Listing {
    files: Vec<(String, Meta)>,
    folders: Vec<String>,
    skipped: Skipped,
}

const BY_TOOLS: &str = "made by tools";

/// Everything below a folder, but for Git's data, what tools made, and what is closed.
fn list(root: &Root, closed: &dyn Fn(&str) -> bool) -> io::Result<Listing> {
    let mut out = Listing { files: vec![], folders: vec![], skipped: Skipped::new() };
    let mut folders = VecDeque::from([String::new()]);
    while let Some(dir) = folders.pop_front() {
        let mut names = match root.list(&dir) {
            Ok(l) => l,
            Err(e) if dir.is_empty() => return Err(e),
            Err(e) => {
                out.skipped.insert(dir, format!("could not be read: {e}"));
                continue;
            }
        };
        if !dir.is_empty() {
            if names.iter().any(|(n, _)| n.as_deref().is_some_and(|n| MARKS.contains(&n))) {
                out.skipped.insert(dir, BY_TOOLS.into());
                continue;
            }
            out.folders.push(dir.clone());
        }
        names.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (name, meta) in names {
            let below = |n: &str| if dir.is_empty() { n.to_string() } else { format!("{dir}/{n}") };
            let Some(name) = name else {
                out.skipped.insert(below("?"), "a name is not text".into());
                continue;
            };
            let path = below(&name);
            let why = if name.eq_ignore_ascii_case(".git") {
                // The project's own gets its own treatment.
                if path == ".git" {
                    continue;
                }
                Some("Git's own data")
            } else if closed(&path) {
                Some("a rule closes it")
            } else if meta.kind == Kind::Dir && MADE_BY_TOOLS.contains(&name.as_str()) {
                Some(BY_TOOLS)
            } else if meta.kind == Kind::Other {
                Some("not a file, folder or link")
            } else {
                None
            };
            if let Some(why) = why {
                out.skipped.insert(path, why.into());
            } else if meta.kind == Kind::Dir {
                folders.push_back(path);
            } else {
                out.files.push((path, meta));
                if out.files.len() > MAX_FILES {
                    return Err(say(format!("it has more than {MAX_FILES} files")));
                }
            }
        }
    }
    Ok(out)
}

/// How the files of a copy are now. Only those are read that do not look as they did in one of `before`.
fn look(mine: &Root, before: &[&Files], closed: &dyn Fn(&str) -> bool) -> io::Result<(Files, Skipped)> {
    let all = list(mine, closed)?;
    let (mut now, mut skipped) = (Files::new(), all.skipped);
    for (p, m) in all.files {
        let before = before.iter().filter_map(|b| b.get(&p)).find(|k| k.sig == m.sig && matches!(&k.state, State::File { mode, size, .. } if *mode == m.mode && *size == m.size));
        let state = match before {
            Some(k) => k.state.clone(),
            None => match known(mine, &p, &m) {
                Ok(s) => s,
                Err(e) => {
                    skipped.insert(p, e.to_string());
                    continue;
                }
            },
        };
        now.insert(p, Known { state, sig: m.sig, before: None, source: None, start: None });
    }
    Ok((now, skipped))
}

fn had_files(base: &Files, d: &str) -> bool {
    base.range(format!("{d}/")..).take_while(|(p, _)| p.starts_with(&format!("{d}/"))).any(|(_, k)| k.state != State::Absent)
}

/// Whether a path is in a part that was looked into.
fn covered(p: &str, skipped: &Skipped) -> bool {
    let mut up = Some(p);
    while let Some(d) = up {
        if skipped.contains_key(d) {
            return false;
        }
        up = d.rsplit_once('/').map(|(d, _)| d);
    }
    true
}

/// What is at a path. A folder has no content of its own here, as in Git.
fn state(root: &Root, rel: &str) -> State {
    let gone = |e: io::Error| State::Uncovered { why: format!("could not be read: {e}"), mark: String::new() };
    match root.meta(rel) {
        Ok(None) => State::Absent,
        Ok(Some(m)) => known(root, rel, &m).unwrap_or_else(gone),
        Err(e) => gone(e),
    }
}

fn known(root: &Root, rel: &str, m: &Meta) -> io::Result<State> {
    Ok(match m.kind {
        Kind::Dir => State::Dir,
        Kind::Link => State::Link { to: root.link(rel)?.ok_or_else(|| say("the link's target is not text"))? },
        Kind::Other => return Err(say("it is not a file, folder or link")),
        Kind::File => {
            let (hash, m) = root.hash(rel)?.ok_or_else(|| say("it kept changing"))?;
            State::File { hash, mode: m.mode, size: m.size }
        }
    })
}

/// One file that the agent changed.
struct Item {
    path: String,
    mine: State,
    theirs: State,
    /// Why it stays as it is in the source, and whether naming it helps.
    conflict: Option<(String, bool)>,
    /// The setup of the copy changed it as well.
    by_setup: bool,
}

impl Item {
    fn action(&self) -> RewindAction {
        match (&self.theirs, &self.mine) {
            (_, State::Absent) => RewindAction::Remove,
            (State::Absent, _) => RewindAction::Create,
            _ => RewindAction::Replace,
        }
    }
}

/// How a copy differs from its source.
struct Compared {
    items: Vec<Item>,
    /// Parts that nobody looked into and that were not there at the start.
    unseen: BTreeSet<String>,
    /// Files that are the same in both by now, though the copy started with something else.
    same: Vec<(String, Option<Known>)>,
    left_out: Vec<LeftOut>,
    /// Something may have changed where nobody can look.
    hidden: bool,
    commits: bool,
    now: Files,
}

impl Compared {
    fn unmerged(&self) -> bool {
        !self.items.is_empty() || self.hidden || self.commits
    }
}

/// The copies of this data folder.
pub(crate) struct Copies {
    /// Where the folders go.
    dir: PathBuf,
    /// Where it is written down what they are.
    records: PathBuf,
    /// One copy is made at a time: it is the disk that takes the time.
    making: Mutex<()>,
    /// Held while a record is written.
    writing: Mutex<()>,
    /// Hashes of files that attempts changed, by copy.
    read: Mutex<std::collections::HashMap<String, Arc<Mutex<Files>>>>,
}

/// A copy that a session has entered.
pub(crate) struct Entered {
    pub place: InCopy,
    /// Held while the session is open, so that nobody removes the folder.
    pub held: File,
    /// It was made just now.
    pub new: bool,
    /// The session it was made for.
    pub of: SessionId,
    pub left_out: Vec<LeftOut>,
}

fn wait_for(f: File, all: bool, patience: Duration) -> io::Result<Option<File>> {
    let started = Instant::now();
    loop {
        match if all { f.try_lock() } else { f.try_lock_shared() } {
            Ok(()) => return Ok(Some(f)),
            Err(TryLockError::WouldBlock) if started.elapsed() < patience => std::thread::sleep(Duration::from_millis(20)),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

#[cfg(unix)]
fn same_file(f: &File, p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((f.metadata(), std::fs::metadata(p)), (Ok(a), Ok(b)) if a.ino() == b.ino() && a.dev() == b.dev())
}

#[cfg(not(unix))]
fn same_file(_: &File, p: &Path) -> bool {
    p.exists()
}

fn well_formed(id: &str) -> bool {
    id.strip_prefix("copy_").is_some_and(|r| r.len() == 32 && r.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn left_out(root: &Path, skipped: &Skipped) -> Vec<LeftOut> {
    skipped.iter().map(|(p, why)| LeftOut { path: shown(root, p), why: why.clone() }).collect()
}

impl Copies {
    pub fn new(cfg: &crate::EngineConfig) -> Self {
        Copies { dir: normalize(&cfg.copies_dir), records: cfg.data_dir.join("copies"), making: Mutex::new(()), writing: Mutex::new(()), read: Default::default() }
    }

    /// Where a new copy of `source` would be. `above` is the copy that `source` is, if it is one.
    pub fn place(&self, source: &Path, above: Option<&InCopy>) -> InCopy {
        let id = crate::ids::new_id("copy");
        // Some tools go by the folder's name.
        let name = source.file_name().map_or("project".into(), |n| n.to_string_lossy().into_owned());
        let path = self.dir.join(&id).join(name).display().to_string();
        let of = std::iter::once(source.display().to_string()).chain(above.into_iter().flat_map(|a| a.of.clone())).collect();
        InCopy { id, path, of }
    }

    fn file(&self, id: &str, what: &str) -> PathBuf {
        self.records.join(format!("{id}.{what}"))
    }

    fn record(&self, id: &str) -> io::Result<Option<Record>> {
        if !well_formed(id) {
            return Ok(None);
        }
        match std::fs::read(self.file(id, "json")) {
            // A path in it is not taken for granted: folders are removed by it.
            Ok(b) => serde_json::from_slice::<Record>(&b).map_err(say).and_then(|r| match r.place.id == id && Path::new(&r.place.path).parent().is_some_and(|p| p.ends_with(id)) {
                true => Ok(Some(r)),
                false => Err(say("the record of the copy is damaged")),
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn all(&self) -> Vec<Record> {
        let names = std::fs::read_dir(&self.records).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let mut ids: Vec<String> = names.filter_map(|n| n.strip_suffix(".json").filter(|i| well_formed(i)).map(String::from)).collect();
        // Their IDs go by time.
        ids.sort();
        let read = |id: &String| self.record(id).inspect_err(|e| tracing::error!("could not read what is known about {id}: {e}")).ok().flatten();
        ids.iter().filter_map(read).collect()
    }

    /// Another copy was made from this one, and its changes go here.
    fn made_from(&self, r: &Record) -> bool {
        self.all().iter().any(|o| o.ready && !o.discarded && o.source() == Path::new(&r.place.path))
    }

    /// The rules in it stay those on the disk: they can have changed while the setup ran.
    fn save(&self, r: &Record) -> io::Result<()> {
        let _one = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let deny = self.record(&r.place.id)?.map_or_else(|| r.deny.clone(), |old| old.deny);
        put(&self.file(&r.place.id, "json"), &serde_json::to_vec(&Record { deny, ..r.clone() })?)
    }

    /// Other deny rules for the sessions of a copy.
    pub(crate) fn set_deny(&self, id: &str, deny: Vec<RuleSpec>) -> io::Result<()> {
        let _one = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = self.record(id)? else { return Ok(()) };
        put(&self.file(id, "json"), &serde_json::to_vec(&Record { deny, ..r })?)
    }

    fn base(&self, id: &str) -> io::Result<Files> {
        let bad = |e: String| say(format!("nobody can tell what changed, because the list of its files at the start is lost: {e}"));
        std::fs::read(self.file(id, "files")).map_err(|e| bad(e.to_string())).and_then(|b| serde_json::from_slice(&b).map_err(|e| bad(e.to_string())))
    }

    fn save_base(&self, id: &str, files: &Files) -> io::Result<()> {
        put(&self.file(id, "files"), &serde_json::to_vec(files)?)
    }

    /// Hold a copy: alone, or with others that work in it. `None` when somebody else has it.
    fn hold(&self, id: &str, alone: bool, patience: Duration) -> io::Result<Option<File>> {
        let mut o = OpenOptions::new();
        o.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        loop {
            let Some(f) = wait_for(o.open(self.file(id, "lock"))?, alone, patience)? else { return Ok(None) };
            // Whoever held it may have removed the copy, and the file with it.
            if same_file(&f, &self.file(id, "lock")) {
                return Ok(Some(f));
            }
        }
    }

    /// Go into the copy `r` describes. It is made if it is not there: it is new, or it was removed
    /// when nothing was in it.
    fn enter(&self, mut new: Record, rules: &[policy::Rule]) -> io::Result<Entered> {
        private_dir(&self.records)?;
        let id = new.place.id.clone();
        if !well_formed(&id) {
            return Err(say("the session names a copy that is not one"));
        }
        let busy = || say("another Stewpot process is making or removing it");
        let whole = |r: &Record| r.ready && !r.discarded && Path::new(&r.place.path).is_dir();
        let mut made_now = false;
        for _ in 0..3 {
            let held = self.hold(&id, false, PATIENCE)?.ok_or_else(busy)?;
            if let Some(r) = self.record(&id)?.filter(whole) {
                let _ = held.set_modified(SystemTime::now());
                let left_out = left_out(Path::new(&r.place.path), &r.skipped);
                return Ok(Entered { place: r.place, held, new: made_now, of: r.session, left_out });
            }
            drop(held);
            let _alone = self.hold(&id, true, PATIENCE)?.ok_or_else(busy)?;
            if let Some(old) = self.record(&id)? {
                if whole(&old) {
                    continue;
                }
                let place = Path::new(&old.place.path).ancestors().nth(2);
                if old.ready && !old.discarded && !place.is_some_and(Path::is_dir) {
                    // A disk that is not there now may still hold work.
                    let place = place.unwrap_or(&self.dir).display();
                    return Err(say(format!("its folder is gone, and so is {place}, where it was; put that back, or discard the copy {id}")));
                }
                self.clear(&old)?;
            }
            // Where copies go may have been changed since.
            let name = Path::new(&new.place.path).file_name().unwrap_or("project".as_ref());
            new.place.path = self.dir.join(&id).join(name).display().to_string();
            let _one = lock(&self.making);
            if let Err(e) = self.make(new.clone(), rules) {
                let _ = self.clear(&new);
                let _ = std::fs::remove_file(self.file(&id, "json"));
                let _ = std::fs::remove_file(self.file(&id, "files"));
                let _ = std::fs::remove_file(self.file(&id, "setup"));
                let _ = std::fs::remove_file(self.file(&id, "lock"));
                return Err(e);
            }
            made_now = true;
        }
        Err(busy())
    }

    fn make(&self, mut r: Record, rules: &[policy::Rule]) -> io::Result<()> {
        let started = Instant::now();
        let source = r.source().to_path_buf();
        if self.dir.starts_with(&source) {
            return Err(say(format!("the folder for copies, {}, is inside the project; name another one as storage.copies in config.toml", self.dir.display())));
        }
        if self.dir.starts_with(self.records.parent().unwrap_or(&self.records)) {
            return Err(say("the folder for copies must not be inside Stewpot's data folder, which agents cannot reach"));
        }
        let closed = Closed::new(rules);
        let from = Root::open(&source)?;
        let all = list(&from, &|p| closed.reading(&shown(&source, p)))?;
        (r.ready, r.discarded) = (false, false);
        self.save(&r)?;
        private_dir(&self.dir)?;
        let path = PathBuf::from(&r.place.path);
        private_dir(path.parent().unwrap_or(&path))?;
        std::fs::create_dir(&path)?;
        let to = Root::open(&path)?;
        for d in &all.folders {
            to.make_dir(d)?;
        }
        let (files, lost) = copy_all(&from, &to, &all.files, &self.dir)?;
        r.skipped = all.skipped;
        r.skipped.extend(lost);
        let closed_folder = |p: &Path| closed.reading(&to_policy_path(p));
        if let Err(why) = git::make(&from, &to, &closed_folder) {
            r.skipped.insert(".git".into(), why);
            // A part of a repository is worse than none.
            if to.meta(".git")?.is_some() {
                remove_all(&path.join(".git"))?;
            }
        }
        r.commits = git::commits(&to);
        // So that a change of the agent never has the same time as the copy.
        std::thread::sleep(Duration::from_millis(20));
        self.save_base(&r.place.id, &files)?;
        r.ready = true;
        self.save(&r)?;
        tracing::info!(copy = %r.place.id, files = files.len(), ms = started.elapsed().as_millis() as u64, "made a copy");
        Ok(())
    }

    /// Remove the folder of a copy.
    fn clear(&self, r: &Record) -> io::Result<()> {
        let id = &r.place.id;
        let folder = Path::new(&r.place.path).parent().filter(|p| well_formed(id) && p.ends_with(id)).ok_or_else(|| say("the record of the copy is damaged"))?;
        match std::fs::symlink_metadata(folder) {
            Ok(_) => remove_all(folder),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Remove a copy and what is known about it. Its lock must be held alone.
    fn remove(&self, mut r: Record) -> io::Result<()> {
        // If this does not get to its end, the next start of Stewpot finishes it.
        r.discarded = true;
        self.save(&r)?;
        self.clear(&r)?;
        let kept = self.file(&r.place.id, "replaced");
        if kept.exists() {
            remove_all(&kept)?;
        }
        for f in ["files", "json", "setup", "lock"] {
            let _ = std::fs::remove_file(self.file(&r.place.id, f));
        }
        Ok(())
    }

    /// Compare a copy with its source and with how it started.
    fn compared(&self, r: &Record, rules: &[policy::Rule]) -> io::Result<Compared> {
        let (source, path) = (r.source().to_path_buf(), PathBuf::from(&r.place.path));
        let closed = Closed::new(rules);
        let base = self.base(&r.place.id)?;
        let mine = Root::open(&path).map_err(|e| say(format!("its folder is gone: {e}")))?;
        let theirs = Root::open(&source).map_err(|e| say(format!("the folder it is a copy of is gone: {e}")))?;
        let mut out = Compared { items: vec![], unseen: BTreeSet::new(), same: vec![], left_out: vec![], hidden: false, commits: false, now: Files::new() };
        let skipped;
        (out.now, skipped) = look(&mine, &[&base], &|p| closed.reading(&shown(&path, p)) || closed.reading(&shown(&source, p)))?;
        out.unseen = skipped.iter().filter(|(p, why)| !r.skipped.contains_key(*p) && (*why != BY_TOOLS || had_files(&base, p))).map(|(p, _)| p.clone()).collect();
        out.hidden = !out.unseen.is_empty();
        let paths: BTreeSet<&String> = base.keys().chain(out.now.keys()).collect();
        let cut_short = matches!(r.setup, Setup::Running { .. });
        for p in paths {
            let was = base.get(p).map_or(State::Absent, |k| k.state.clone());
            let mine = out.now.get(p).map_or(State::Absent, |k| k.state.clone());
            let undone = base.get(p).and_then(|k| k.before.as_ref()).is_some_and(|b| *b == state(&theirs, p));
            if was == mine && !undone || !out.now.contains_key(p) && !covered(p, &skipped) {
                continue;
            }
            let theirs = state(&theirs, p);
            // A folder in the source where the copy has nothing: the files in it are listed by themselves.
            if mine == theirs || mine == State::Absent && theirs == State::Dir {
                out.same.push((p.clone(), out.now.get(p).cloned()));
                continue;
            }
            let conflict = if closed.writing(&shown(&source, p)) || closed.reading(&shown(&source, p)) {
                Some(("a rule forbids to write it".to_string(), false))
            } else if let State::Uncovered { why, .. } = &theirs {
                Some((why.clone(), false))
            } else if theirs == State::Dir {
                Some(("there is a folder in its place".to_string(), false))
            } else if theirs != *base.get(p).and_then(|k| k.source.as_ref()).unwrap_or(&was) && !undone {
                Some(("it was changed in the project too since the copy was made".to_string(), true))
            } else {
                None
            };
            let by_setup = cut_short || r.by_setup.has(p, &mine);
            out.items.push(Item { path: p.clone(), mine, theirs, conflict, by_setup });
        }
        out.commits = !git::commits(&mine).is_subset(&r.commits);
        out.left_out = left_out(&path, &skipped);
        Ok(out)
    }

    /// What differs. While the setup runs, without what it is making. When it was cut short and nobody
    /// runs it, all of that shows: nothing says then that it is not work.
    fn compare(&self, r: &Record, rules: &[policy::Rule]) -> io::Result<Compared> {
        let mut out = self.compared(r, rules)?;
        if let Setup::Running { others, hidden, commits } = &r.setup {
            if self.hold_setup(&r.place.id)?.is_none() {
                out.items.retain(|i| others.contains_key(&i.path));
                (out.hidden, out.commits) = (!hidden.is_empty(), !commits.is_empty());
            }
        }
        Ok(out)
    }

    /// Hold the setup of a copy, so that only one session runs it. `None`: another one does.
    fn hold_setup(&self, id: &str) -> io::Result<Option<File>> {
        let mut o = OpenOptions::new();
        o.create(true).truncate(false).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        wait_for(o.open(self.file(id, "setup"))?, true, Duration::ZERO)
    }

    /// The setup is about to run. What differs by now is not its work.
    fn begin_setup(&self, mut r: Record, rules: &[policy::Rule]) -> io::Result<Record> {
        // After a crash nobody can tell what it left from what somebody did since. So all of it counts as
        // work: to show too much is better than to lose some.
        let now = self.compared(&r, rules)?;
        let same = now.same.into_iter().map(|(p, k)| (p, k.map_or(State::Absent, |k| k.state)));
        let others = now.items.into_iter().map(|i| (i.path, i.mine)).chain(same).collect();
        r.by_setup.any |= matches!(r.setup, Setup::Running { .. });
        let commits = git::commits(&Root::open(Path::new(&r.place.path))?).difference(&r.commits).cloned().collect();
        r.setup = Setup::Running { others, hidden: now.unseen, commits };
        self.save(&r)?;
        Ok(r)
    }

    /// The setup ended. What it left is how the copy started, so none of it is a change of the agent.
    /// Returns the files it changed that the project had.
    fn end_setup(&self, mut r: Record, rules: &[policy::Rule], then: Setup) -> io::Result<Vec<String>> {
        let (source, path) = (r.source().to_path_buf(), PathBuf::from(&r.place.path));
        let closed = Closed::new(rules);
        let mut base = self.base(&r.place.id)?;
        let mine = Root::open(&path)?;
        let (mut now, skipped) = look(&mine, &[&base], &|p| closed.reading(&shown(&path, p)) || closed.reading(&shown(&source, p)))?;
        let (others, hidden, commits) = match &r.setup {
            Setup::Running { others, hidden, commits } => (others.clone(), hidden.clone(), commits.clone()),
            _ => Default::default(),
        };
        let mut changed = vec![];
        let paths: BTreeSet<String> = base.keys().chain(now.keys()).cloned().collect();
        for p in paths {
            // Still work of somebody else, but now with something of the setup in it.
            if let Some(was) = others.get(&p) {
                let is = now.get(&p).map_or(State::Absent, |k| k.state.clone());
                if is != *was {
                    r.by_setup.add(&p, &is);
                }
                continue;
            }
            let was = base.get(&p).map_or(State::Absent, |k| k.state.clone());
            let is = now.remove(&p);
            if is.as_ref().map_or(State::Absent, |k| k.state.clone()) == was || is.is_none() && !covered(&p, &skipped) {
                continue;
            }
            let source = base.get(&p).and_then(|k| k.source.clone()).or(Some(was));
            if source != Some(State::Absent) {
                changed.push(p.clone());
            }
            let is = is.unwrap_or(Known { state: State::Absent, sig: (0, 0, 0), before: None, source: None, start: None });
            r.by_setup.add(&p, &is.state);
            base.insert(p, Known { source, ..is });
        }
        // A folder of the project that looks like one of a tool now can still get work of the agent.
        r.skipped.extend(skipped.into_iter().filter(|(p, why)| !hidden.contains(p) && (why != BY_TOOLS || !had_files(&base, p))));
        r.commits.extend(git::commits(&mine).into_iter().filter(|c| !commits.contains(c)));
        // As when the copy was made.
        std::thread::sleep(Duration::from_millis(20));
        self.save_base(&r.place.id, &base)?;
        r.setup = then;
        self.save(&r)?;
        Ok(changed)
    }

    /// Bring changes back into the source. `may` has the last word about each file.
    fn apply(&self, r: &Record, rules: &[policy::Rule], want: &Wanted, may: &dyn Fn(&Path) -> bool) -> io::Result<Applied> {
        // Both write down what the copy started with.
        let _held = match r.setup {
            Setup::Over => None,
            _ => Some(self.hold_setup(&r.place.id)?.ok_or_else(|| say("its setup commands still run; bring the work back when they are over"))?),
        };
        let now = self.compared(r, rules)?;
        let source = r.source().to_path_buf();
        let (mine, theirs) = (Root::open(Path::new(&r.place.path))?, Root::open(&source)?);
        let mut items = want.pick(now.items, &source)?;
        for i in items.iter_mut().filter(|i| i.conflict.is_none() && !may(&source.join(&i.path))) {
            i.conflict = Some(("this was not part of what was approved, so it changed a moment ago; try again".into(), false));
        }
        let mut out = Applied { items: vec![], left_out: now.left_out, replaced: None };
        let mut base = self.base(&r.place.id)?;
        let mut settled = now.same;
        // What goes makes room first, such as a file where there is a folder now.
        items.sort_by_key(|i| i.mine != State::Absent);
        for mut i in items {
            if i.conflict.is_none() {
                match self.bring(r, &i, &mine, &theirs) {
                    Ok(kept) => {
                        let gone = Known { state: State::Absent, sig: (0, 0, 0), before: None, source: None, start: None };
                        let k = now.now.get(&i.path).cloned().unwrap_or(gone);
                        settled.push((i.path.clone(), Some(Known { before: Some(i.theirs.clone()), ..k })));
                        out.replaced = out.replaced.or(kept);
                    }
                    Err(e) => i.conflict = Some((format!("it could not be brought back: {e}"), false)),
                }
            }
            out.items.push(i);
        }
        out.items.sort_by(|a, b| a.path.cmp(&b.path));
        if !settled.is_empty() {
            for (p, k) in settled {
                let start = start::of(&base, &p);
                match k {
                    Some(k) => _ = base.insert(p, Known { start: Some(start), ..k }),
                    None if start != State::Absent => _ = base.insert(p, Known { state: State::Absent, sig: (0, 0, 0), before: None, source: None, start: Some(start) }),
                    None => _ = base.remove(&p),
                }
            }
            self.save_base(&r.place.id, &base)?;
        }
        Ok(out)
    }

    /// Bring one file back. Returns the folder with what was there, if anything was.
    fn bring(&self, r: &Record, i: &Item, mine: &Root, theirs: &Root) -> io::Result<Option<PathBuf>> {
        if state(theirs, &i.path) != i.theirs {
            return Err(say("it changed a moment ago"));
        }
        let mut kept = None;
        if matches!(i.theirs, State::File { .. }) {
            let folder = self.file(&r.place.id, "replaced");
            private_dir(&folder)?;
            // Never over an older one: each time has a folder of its own.
            let n = format!("{}", crate::shared::now_ns());
            let k = Root::open(&folder)?;
            k.make_dir(&n)?;
            make_parents(&k, &format!("{n}/{}", i.path))?;
            k.copy_from(&format!("{n}/{}", i.path), theirs, &i.path, None)?;
            kept = Some(folder);
        }
        place_file(i, mine, theirs)?;
        Ok(kept)
    }
}

/// Make a file in `theirs` what it is in `mine`.
fn place_file(i: &Item, mine: &Root, theirs: &Root) -> io::Result<()> {
    match &i.mine {
        State::Absent => {
            theirs.remove(&i.path)?;
            // Folders that are empty now, unless the copy has them too.
            let mut up = i.path.as_str();
            while let Some((d, _)) = up.rsplit_once('/') {
                if mine.meta(d)?.is_some_and(|m| m.kind == Kind::Dir) || theirs.remove_dir(d).is_err() {
                    break;
                }
                up = d;
            }
        }
        State::File { hash, .. } => {
            make_parents(theirs, &i.path)?;
            theirs.copy_from(&i.path, mine, &i.path, Some(hash))?;
        }
        State::Link { to } => {
            make_parents(theirs, &i.path)?;
            theirs.put_link(&i.path, to)?;
        }
        State::Dir | State::Uncovered { .. } => return Err(say("it is not a file")),
    }
    Ok(())
}

fn make_parents(root: &Root, path: &str) -> io::Result<()> {
    for (at, _) in path.match_indices('/') {
        if root.meta(&path[..at])?.is_none() {
            root.make_dir(&path[..at])?;
        }
    }
    Ok(())
}

/// Remove a folder, also when something in it made folders that cannot be changed. Links are not followed.
fn remove_all(p: &Path) -> io::Result<()> {
    if std::fs::remove_dir_all(p).is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut folders = vec![p.to_path_buf()];
        while let Some(d) = folders.pop() {
            let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
            folders.extend(std::fs::read_dir(&d).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
        }
    }
    std::fs::remove_dir_all(p)
}

/// Copy files between two folders. Those that cannot be read are named and left out.
fn copy_all(from: &Root, to: &Root, files: &[(String, Meta)], disk: &Path) -> io::Result<(Files, Skipped)> {
    enum One {
        Is(Known, bool),
        Not(String),
    }
    let one = |(p, m): &(String, Meta)| -> io::Result<One> {
        let full = |e: &io::Error| matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded | io::ErrorKind::ReadOnlyFilesystem);
        let done = match m.kind {
            Kind::Link => from.link(p).and_then(|t| t.ok_or_else(|| say("the link's target is not text"))).and_then(|t| {
                to.put_link(p, &t)?;
                let sig = to.meta(p)?.ok_or_else(|| say("it is gone"))?.sig;
                Ok(One::Is(Known { state: State::Link { to: t }, sig, before: None, source: None, start: None }, true))
            }),
            _ => to.copy_from(p, from, p, None).map(|c| One::Is(Known { state: State::File { hash: c.hash, mode: c.meta.mode, size: c.meta.size }, sig: c.meta.sig, before: None, source: None, start: None }, c.shares)),
        };
        match done {
            Err(e) if full(&e) => Err(e),
            Err(e) => Ok(One::Not(format!("could not be copied: {e}"))),
            ok => ok,
        }
    };
    let (mut out, mut lost) = (Files::new(), Skipped::new());
    let mut add = |p: &str, o: One| match o {
        One::Is(k, _) => _ = out.insert(p.into(), k),
        One::Not(why) => _ = lost.insert(p.into(), why),
    };
    // The first file shows whether files can share space here.
    let first = files.iter().position(|f| f.1.kind == Kind::File && f.1.size > 0);
    let mut shares = false;
    if let Some(f) = first.map(|i| &files[i]) {
        let o = one(f)?;
        shares = matches!(o, One::Is(_, true));
        add(&f.0, o);
    }
    let bytes: u64 = files.iter().map(|f| f.1.size).sum();
    let free = crate::tree::free_space(disk).unwrap_or(u64::MAX);
    if !shares && bytes > MAX_BYTES {
        return Err(say(format!("its files are larger than {} GB together, and this disk cannot share them between two folders", MAX_BYTES >> 30)));
    }
    if free < LOW_DISK || !shares && free - LOW_DISK < bytes {
        return Err(say("there is not enough free space on the disk"));
    }
    let rest: Vec<&(String, Meta)> = files.iter().enumerate().filter(|(i, _)| Some(*i) != first).map(|f| f.1).collect();
    let done: Vec<io::Result<Vec<(&str, One)>>> = std::thread::scope(|s| {
        let one = &one;
        let parts: Vec<_> = rest.chunks(rest.len().div_ceil(COPIERS).max(1)).map(|c| s.spawn(move || c.iter().map(|f| Ok((f.0.as_str(), one(f)?))).collect())).collect();
        parts.into_iter().map(|p| p.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    for part in done {
        part?.into_iter().for_each(|(p, o)| add(p, o));
    }
    Ok((out, lost))
}

/// Which files to bring back.
#[derive(Default)]
struct Wanted {
    files: Vec<String>,
    overwrite: Vec<String>,
}

impl Wanted {
    fn pick(&self, mut items: Vec<Item>, source: &Path) -> io::Result<Vec<Item>> {
        // Relative to the folder, or the whole path.
        let named = |list: &[String], p: &str| list.iter().any(|n| n.trim_start_matches("./") == p || *n == shown(source, p));
        for n in self.files.iter().chain(&self.overwrite) {
            if !items.iter().any(|i| named(std::slice::from_ref(n), &i.path)) {
                return Err(say(format!("{n} does not differ")));
            }
        }
        if !self.files.is_empty() {
            items.retain(|i| named(&self.files, &i.path) || named(&self.overwrite, &i.path));
        }
        for i in &mut items {
            if i.conflict.as_ref().is_some_and(|c| c.1) && named(&self.overwrite, &i.path) {
                i.conflict = None;
            }
        }
        Ok(items)
    }
}

struct Applied {
    items: Vec<Item>,
    left_out: Vec<LeftOut>,
    replaced: Option<PathBuf>,
}

impl Applied {
    fn brought(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| i.conflict.is_none())
    }
}

// ------------------------------------------------------------------ for the runtime

fn record_of(m: &SessionMeta, place: &InCopy) -> Record {
    Record {
        place: place.clone(),
        owner: m.owner.clone(),
        session: m.session_id.clone(),
        parent: m.parent.as_ref().filter(|p| p.kind == ParentKind::Subagent).map(|p| p.session_id.clone()),
        project: normalize(Path::new(&m.workspace)).display().to_string(),
        created_at: crate::ids::now(),
        ready: false,
        discarded: false,
        config_sources: m.params.config_sources.clone(),
        flags: crate::session::flags_asked(&m.params),
        deny: m.params.deny.clone(),
        skipped: Skipped::new(),
        commits: BTreeSet::new(),
        setup: Setup::Due,
        by_setup: BySetup::default(),
        broken: vec![],
        untrusted: vec![],
        done: BTreeSet::new(),
        cut: BTreeSet::new(),
    }
}

/// Run something that waits for the disk where waiting is allowed.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("an internal error: {e}"))
}

/// Go into the copy a session works in, and make it if it is not there. `rules` are those for the project.
pub(crate) async fn enter(rt: &Arc<Runtime>, m: &SessionMeta, place: &InCopy, rules_for_project: Vec<policy::Rule>) -> Result<Entered, String> {
    let (rt, r) = (rt.clone(), record_of(m, place));
    let all = rules(rules_for_project, place, Path::new(&r.project));
    aside(move || rt.copies.enter(r, &all)).await?.map_err(|e| format!("no copy of the project could be made: {e}"))
}

/// A copy that was made for a session before that exists. It goes with this value, unless the
/// session has taken it.
pub(crate) struct Prepared {
    rt: Arc<Runtime>,
    id: Option<String>,
}

impl Prepared {
    pub fn taken(mut self) {
        self.id = None;
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else { return };
        let rt = self.rt.clone();
        // Nobody has worked in it.
        std::thread::spawn(move || {
            let c = &rt.copies;
            if let (Ok(Some(_alone)), Ok(Some(r))) = (c.hold(&id, true, PATIENCE), c.record(&id)) {
                let _ = c.remove(r);
            }
        });
    }
}

/// Make the copy `m` names, while others can still open sessions.
pub(crate) async fn prepare(rt: &Arc<Runtime>, m: &SessionMeta) -> Result<Prepared, String> {
    let mut out = Prepared { rt: rt.clone(), id: None };
    if let Some(place) = &m.copy {
        let (rt2, m2) = (rt.clone(), m.clone());
        let rules = aside(move || rules_for_project(&rt2, &m2.workspace, &m2.params.config_sources, &crate::session::flags_asked(&m2.params), &recorded_for(&rt2, &m2)?, &m2.params.deny)).await??;
        let e = enter(rt, m, place, rules).await?;
        out.id = e.new.then(|| place.id.clone());
    }
    Ok(out)
}

/// The deny rules of a session in the project itself.
pub(crate) fn rules_for_project(rt: &Runtime, project: &str, sources: &[ConfigSource], flags: &[FlagSetting], recorded: &[stewpot_protocol::FlagState], deny: &[RuleSpec]) -> Result<Vec<policy::Rule>, String> {
    let admin = rt.admin()?;
    let env = PlanEnv { workspace: normalize(Path::new(project)), scratch: rt.cfg.scratch_dir.clone(), shared: Default::default(), home: rt.cfg.home.clone(), project: None };
    let loader = crate::config::Loader { data_dir: &rt.cfg.data_dir, admin: &admin, env: &env };
    let cfg = loader.load_for(sources, flags, recorded);
    match &cfg.broken {
        Some(why) => Err(why.clone()),
        None => Ok(crate::session::deny_rules(rt, &cfg, deny, &env)),
    }
}

/// The same for a session that is not open here.
pub(crate) fn rules_of_session(rt: &Runtime, m: &SessionMeta) -> Result<Vec<policy::Rule>, String> {
    let recorded = recorded(rt, &m.params.config_sources, &m.session_id)?;
    rules_for_project(rt, &m.workspace, &m.params.config_sources, &crate::session::flags_asked(&m.params), &recorded, &m.params.deny)
}

/// The flags a session was recorded with, if they can matter here (FLG-7): only the one for imported files does, and a log
/// can be long.
fn recorded(rt: &Runtime, sources: &[ConfigSource], id: &SessionId) -> Result<Vec<stewpot_protocol::FlagState>, String> {
    if !imports(sources) {
        return Ok(vec![]);
    }
    Ok(crate::session::flags_recorded(rt.events(id).map_err(|e| e.to_string())?))
}

/// The same for a session that begins: only a replay has a record then, that of the session it runs again.
fn recorded_for(rt: &Runtime, m: &SessionMeta) -> Result<Vec<stewpot_protocol::FlagState>, String> {
    match &m.replay {
        Some(of) if imports(&m.params.config_sources) => {
            let events = rt.events(&of.session).map_err(|e| e.to_string())?;
            Ok(crate::session::flags_recorded(events.into_iter().filter(|e| e.seq <= of.upto).collect()))
        }
        _ => Ok(vec![]),
    }
}

fn imports(sources: &[ConfigSource]) -> bool {
    sources.iter().any(|s| matches!(s, ConfigSource::Import { .. }))
}

/// The deny rules in a copy.
pub(crate) fn rules_in(rt: &Runtime, id: &str) -> io::Result<Vec<policy::Rule>> {
    rules_of(rt, &rt.copies.record(id)?.filter(|r| r.ready && !r.discarded).ok_or_else(|| say("the copy this session worked in is gone"))?)
}

fn rules_of(rt: &Runtime, r: &Record) -> io::Result<Vec<policy::Rule>> {
    let recorded = recorded(rt, &r.config_sources, &r.session).map_err(io::Error::other)?;
    let of_project = rules_for_project(rt, &r.project, &r.config_sources, &r.flags, &recorded, &r.deny).map_err(io::Error::other)?;
    Ok(rules(of_project, &r.place, Path::new(&r.project)))
}

fn compared(rt: &Runtime, r: &Record) -> io::Result<Compared> {
    rt.copies.compare(r, &rules_of(rt, r)?)
}

fn info(rt: &Runtime, r: &Record) -> CopyInfo {
    describe(r, &compared(rt, r))
}

fn describe(r: &Record, now: &io::Result<Compared>) -> CopyInfo {
    let (changed, unmerged, commits, problem) = match now {
        Ok(c) => (c.items.len() as u64, c.unmerged(), c.commits, None),
        Err(e) => (0, true, false, Some(e.to_string())),
    };
    CopyInfo {
        copy_id: r.place.id.clone(),
        path: r.place.path.clone(),
        source: r.source().display().to_string(),
        session_id: r.session.clone(),
        created_at: r.created_at.clone(),
        changed,
        unmerged,
        commits,
        problem,
    }
}

/// Remove a copy that holds nothing and that nobody uses.
fn tidy(rt: &Runtime, id: &str, patience: Duration) -> bool {
    let c = &rt.copies;
    let Ok(Some(_alone)) = c.hold(id, true, patience) else { return false };
    let Ok(Some(r)) = c.record(id) else { return false };
    if !r.ready || c.made_from(&r) || compared(rt, &r).map_or(true, |n| n.unmerged()) {
        return false;
    }
    c.remove(r).inspect_err(|e| tracing::error!("could not remove {id}: {e}")).is_ok()
}

/// After a start: finish what a crash interrupted, and remove copies without work in them that
/// nobody used for a while.
pub(crate) fn clean(rt: &Weak<Runtime>) {
    let all = rt.upgrade().map(|rt| rt.copies.all()).unwrap_or_default();
    // Copies of copies first.
    for r in all.into_iter().rev() {
        let Some(rt) = rt.upgrade() else { return };
        let rt = &*rt;
        let id = r.place.id.clone();
        let c = &rt.copies;
        let unused = std::fs::metadata(c.file(&id, "lock")).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > IDLE);
        if r.ready && !r.discarded && !unused {
            continue;
        }
        if r.ready && !r.discarded {
            tidy(rt, &id, Duration::ZERO);
            continue;
        }
        // Read again once it is held: it may have been finished meanwhile.
        if let (Ok(Some(_alone)), Ok(Some(r))) = (c.hold(&id, true, Duration::ZERO), c.record(&id)) {
            if !r.ready || r.discarded {
                let _ = c.remove(r).inspect_err(|e| tracing::error!("could not remove {id}: {e}"));
            }
        }
    }
}

/// A session is gone. Its copy goes too, if nobody else works in it and nothing would be lost.
pub(crate) async fn left(rt: &Arc<Runtime>, place: InCopy) {
    let used = |m: &SessionMeta| m.copy.as_ref().is_some_and(|c| c.id == place.id);
    if !rt.all_meta().iter().any(used) {
        let (rt, id) = (rt.clone(), place.id);
        let _ = aside(move || tidy(&rt, &id, Duration::from_secs(1))).await;
    }
}

/// What the agent that started a subagent is told about its copy.
pub(crate) async fn report(rt: &Arc<Runtime>, place: &InCopy) -> String {
    let (rt, id) = (rt.clone(), place.id.clone());
    let said = aside(move || {
        if tidy(&rt, &id, Duration::from_secs(1)) {
            return "It worked in its own copy of the project and changed no files.".to_string();
        }
        let Ok(Some(r)) = rt.copies.record(&id) else { return "Its copy of the project is gone.".into() };
        match compared(&rt, &r) {
            Ok(c) => {
                let commits = if c.commits { " It made commits there; only files can be brought back." } else { "" };
                format!(
                    "It worked in its own copy of the project, {id}. Your folder is unchanged. {}{commits} \
                     Use {TOOL} to look at them (diff), bring them back (take), or throw the copy away (discard).",
                    names("Files that differ", &c.items)
                )
            }
            Err(e) => format!("It worked in its own copy of the project, {id}, but: {e}"),
        }
    });
    said.await.unwrap_or_else(|e| e)
}

fn names(what: &str, items: &[Item]) -> String {
    let note = |i: &Item| match (i.conflict.is_some(), i.by_setup) {
        (true, _) => " (conflict)",
        (_, true) => " (its setup changed this too, and that comes along)",
        _ => "",
    };
    // Those with a note first, so that it is not among those that are only counted.
    let (noted, plain): (Vec<&Item>, Vec<&Item>) = items.iter().partition(|i| !note(i).is_empty());
    let some: Vec<String> = noted.into_iter().chain(plain).take(30).map(|i| format!("{}{}", stewpot_protocol::file_shown(&i.path), note(i))).collect();
    let more = if items.len() > 30 { format!(" and {} more", items.len() - 30) } else { String::new() };
    format!("{what}: {}{more}.", if some.is_empty() { "none".into() } else { some.join(", ") })
}

/// What a file is, for people.
pub(crate) fn kind_of(s: &State) -> String {
    match s {
        State::Absent => "nothing".to_string(),
        State::File { size, .. } => format!("a file of {size} bytes"),
        State::Link { to } => format!("a link to {to}"),
        State::Dir => "a folder".into(),
        State::Uncovered { why, .. } => why.clone(),
    }
}

/// How the permissions of a file change, as a line of its own.
pub(crate) fn mode_line(was: &State, is: &State) -> String {
    match (was, is) {
        (State::File { mode: a, .. }, State::File { mode: b, .. }) if a != b => format!("permissions {a:o} -> {b:o}\n"),
        (State::Absent, State::File { mode, .. }) if mode & 0o111 != 0 => "a program\n".into(),
        _ => String::new(),
    }
}

/// A unified diff from the source to the copy, or what kind of change it is.
fn diff(i: &Item, mine: &Root, theirs: &Root) -> String {
    let text = |root: &Root, s: &State| match s {
        State::File { size, .. } if *size <= MAX_TEXT => root.read(&i.path, MAX_TEXT).ok().flatten().and_then(|(b, _)| String::from_utf8(b).ok()).filter(|t| !t.contains('\0')),
        State::Absent => Some(String::new()),
        _ => None,
    };
    let mode = mode_line(&i.theirs, &i.mine);
    match (text(theirs, &i.theirs), text(mine, &i.mine)) {
        (Some(a), Some(b)) => mode + &crate::difference::unified((&format!("a/{}", i.path), &format!("b/{}", i.path)), &a, &b),
        _ => format!("{mode}{} -> {}\n", kind_of(&i.theirs), kind_of(&i.mine)),
    }
}

/// Items for an answer, with differences when `roots` are given: the copy and its source.
fn changes(items: &[Item], roots: Option<(&Root, &Root)>, mask: &crate::masking::Masker) -> Vec<CopyChange> {
    let mut room = MAX_ALL_TEXT;
    let mut one = |i: &Item| {
        let diff = roots.map(|(mine, theirs)| {
            if room == 0 {
                return "not shown: too much for one answer; ask for this file\n".to_string();
            }
            let d = mask.at(stewpot_protocol::MaskPlace::Stored).text(&diff(i, mine, theirs)).into_owned();
            room = room.saturating_sub(d.len());
            d
        });
        CopyChange { path: i.path.clone(), action: i.action(), conflict: i.conflict.as_ref().map(|c| c.0.clone()), by_setup: i.by_setup, diff }
    };
    items.iter().map(&mut one).collect()
}

pub(crate) fn short(mut l: Vec<LeftOut>) -> Vec<LeftOut> {
    l.truncate(MAX_LISTED);
    l
}

// ------------------------------------------------------------------ setup

/// A copy whose setup this session may run now.
pub(crate) struct Unprepared {
    rt: Arc<Runtime>,
    r: Record,
    rules: Vec<policy::Rule>,
    /// Files that are in it, but for what was left out.
    pub files: Vec<String>,
    /// A folder beside the copy for what a setup loads. It goes with the copy and not before: Yarn, for
    /// one, leaves the packages there and only writes down where they are.
    pub cache: PathBuf,
    _held: File,
}

/// What a session finds in its copy.
pub(crate) enum Ready {
    /// The setup is over. What of it did not work, and where text in that may come from.
    Over(Vec<SetupResult>, Vec<UntrustedSource>),
    /// This session has to run it.
    Now(Box<Unprepared>),
    /// Another session runs it.
    Busy,
}

/// How far the setup of a copy is (CPS-5).
pub(crate) async fn ready(rt: &Arc<Runtime>, place: &InCopy) -> Result<Ready, String> {
    let (rt, id) = (rt.clone(), place.id.clone());
    aside(move || {
        let c = &rt.copies;
        let gone = || say("nothing is known about the copy any more");
        let over = |r: Record| (r.setup == Setup::Over).then_some(Ready::Over(r.broken, r.untrusted));
        if let Some(o) = over(c.record(&id)?.ok_or_else(gone)?) {
            return Ok(o);
        }
        let Some(held) = c.hold_setup(&id)? else { return Ok(Ready::Busy) };
        // Whoever held it may have finished it.
        let r = c.record(&id)?.ok_or_else(gone)?;
        if let Some(o) = over(r.clone()) {
            return Ok(o);
        }
        let rules = rules_of(&rt, &r)?;
        let files = c.base(&id)?.into_keys().collect();
        let cache = Path::new(&r.place.path).with_file_name(".setup-cache");
        Ok::<_, io::Error>(Ready::Now(Box::new(Unprepared { rt: rt.clone(), r, rules, files, cache, _held: held })))
    })
    .await?
    .map_err(|e| e.to_string())
}

/// How the commands of a turn ended.
#[derive(Default)]
pub(crate) struct Outcome {
    /// Those that are over, whether they worked or not.
    pub done: Vec<String>,
    /// Those that the time limit of the turn cut short.
    pub cut: Vec<String>,
    /// Those that did not work.
    pub broken: Vec<SetupResult>,
    /// Where text in what they printed may come from.
    pub untrusted: Vec<UntrustedSource>,
    /// Some have to run before the next turn.
    pub again: bool,
}

impl Unprepared {
    /// Whether this command is over, from an earlier turn.
    pub fn done(&self, name: &str) -> bool {
        self.r.done.contains(name)
    }

    /// Whether the time limit of a turn cut it short before.
    pub fn cut(&self, name: &str) -> bool {
        self.r.cut.contains(name)
    }

    /// Before the first command runs.
    pub async fn begin(mut self: Box<Self>) -> Result<Box<Self>, String> {
        aside(move || {
            self.r = self.rt.copies.begin_setup(self.r.clone(), &self.rules)?;
            private_dir(&self.cache)?;
            Ok::<_, io::Error>(self)
        })
        .await?
        .map_err(|e| e.to_string())
    }

    /// Nothing has to run here any more. Another session, or `Ready::Over`, tells what did not work.
    pub async fn nothing(mut self: Box<Self>) -> Result<(), String> {
        self.r.setup = Setup::Over;
        aside(move || self.rt.copies.save(&self.r)).await?.map_err(|e| e.to_string())
    }

    /// The commands ended. Returns the files they changed that the project had.
    pub async fn end(mut self: Box<Self>, o: Outcome) -> Result<Vec<String>, String> {
        self.r.done.extend(o.done);
        self.r.cut.extend(o.cut);
        self.r.broken.extend(o.broken);
        for from in o.untrusted {
            if !self.r.untrusted.contains(&from) {
                self.r.untrusted.push(from);
            }
        }
        aside(move || {
            let c = &self.rt.copies;
            let then = if o.again { Setup::Due } else { Setup::Over };
            c.end_setup(self.r.clone(), &self.rules, then.clone()).inspect_err(|_| {
                // Its files show as changes then, but it does not run over the agent's work.
                let by_setup = BySetup { any: true, ..self.r.by_setup.clone() };
                let _ = c.save(&Record { setup: then, by_setup, ..self.r.clone() });
            })
        })
        .await?
        .map_err(|e| e.to_string())
    }
}

// ------------------------------------------------------------------ for clients

fn failed(e: impl std::fmt::Display) -> RpcError {
    RpcError::conflict(e.to_string())
}

/// A copy the client may see. Unknown and invisible look the same.
fn visible(rt: &Runtime, client: &ClientCtx, id: &str) -> Result<Record, RpcError> {
    let r = rt.copies.record(id).map_err(failed)?.filter(|r| client.may_see(&r.owner, &r.session));
    r.filter(|r| r.ready && !r.discarded).ok_or_else(|| RpcError::not_found("no such copy"))
}

pub(crate) async fn copies(rt: &Arc<Runtime>, client: &ClientCtx, workspace: Option<String>) -> Result<Vec<CopyInfo>, RpcError> {
    let of = workspace.map(|w| normalize(Path::new(&w)).display().to_string());
    let mut all = rt.copies.all();
    all.retain(|r| r.ready && !r.discarded && client.may_see(&r.owner, &r.session) && of.as_ref().is_none_or(|w| *w == r.project || r.place.of.contains(w)));
    let rt = rt.clone();
    aside(move || all.iter().map(|r| info(&rt, r)).collect()).await.map_err(RpcError::internal)
}

pub(crate) async fn differences(rt: &Arc<Runtime>, client: &ClientCtx, id: &str, files: Vec<String>) -> Result<CopyDiffResult, RpcError> {
    let r = visible(rt, client, id)?;
    let rt = rt.clone();
    let done = aside(move || {
        let now = compared(&rt, &r);
        let copy = describe(&r, &now);
        let now = now?;
        let items = Wanted { files, overwrite: vec![] }.pick(now.items, r.source())?;
        let (mine, theirs) = (Root::open(Path::new(&r.place.path))?, Root::open(r.source())?);
        Ok::<_, io::Error>(CopyDiffResult { copy, changes: changes(&items, Some((&mine, &theirs)), &rt.mask_in(Some(&r.project))), left_out: short(now.left_out) })
    });
    done.await.map_err(RpcError::internal)?.map_err(failed)
}

/// Which files of a copy differ from its source, for a review of the session that works in it.
pub(crate) struct Differs {
    pub source: PathBuf,
    /// Each with what stands against bringing it back, and whether the copy's setup changed it too.
    pub files: Vec<(String, Option<String>)>,
    pub left_out: Vec<LeftOut>,
    /// Something could not be looked at that could be when the copy was made, so `files` may lack changes.
    pub hidden: bool,
    /// What stays in the copy when its files are brought back.
    pub kept: Option<&'static str>,
}

/// Whether a copy that was made from this one, such as that of a subagent, has something that is only there.
fn unmerged_below(rt: &Runtime, r: &Record) -> bool {
    let below = rt.copies.all().into_iter().filter(|o| o.ready && !o.discarded && o.source() == Path::new(&r.place.path));
    below.into_iter().any(|o| compared(rt, &o).map_or(true, |n| n.unmerged()) || unmerged_below(rt, &o))
}

pub(crate) fn differs(rt: &Runtime, id: &str) -> io::Result<Differs> {
    let r = rt.copies.record(id)?.filter(|r| r.ready && !r.discarded).ok_or_else(|| say("the copy this session worked in is gone"))?;
    let now = compared(rt, &r)?;
    let by_setup = |i: &Item| i.by_setup.then(|| "the setup of the copy changed it too".to_string());
    let note = |i: &Item| Some([i.conflict.as_ref().map(|c| c.0.clone()), by_setup(i)].into_iter().flatten().collect::<Vec<_>>().join("; ")).filter(|n| !n.is_empty());
    let files = now.items.iter().map(|i| (i.path.clone(), note(i))).collect();
    let kept = if unmerged_below(rt, &r) {
        Some("a subagent changed files in a copy of its own, and they were not brought back")
    } else {
        now.commits.then_some("it made commits, which are not brought back with its files")
    };
    Ok(Differs { source: r.source().to_path_buf(), files, left_out: now.left_out, hidden: now.hidden, kept })
}

/// Whether nothing is left of a copy, because somebody threw it away or it has no record any more.
pub(crate) fn is_gone(rt: &Runtime, id: &str) -> io::Result<bool> {
    Ok(rt.copies.record(id)?.is_none_or(|r| r.discarded))
}

/// Sessions here that work in a copy, or below one of them.
fn at_work(rt: &Runtime, id: &str) -> Vec<Arc<crate::session::Session>> {
    let all: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    all.into_iter().filter(|s| lock(&s.meta).copy.as_ref().is_some_and(|c| c.id == id)).collect()
}

async fn idle(rt: &Runtime, id: &str) -> Result<(), RpcError> {
    for s in at_work(rt, id) {
        if s.at_work().await || !lock(&s.around_tasks).is_empty() {
            return Err(RpcError::conflict(format!("session {} is working in this copy; wait for it or stop it first", s.id)));
        }
    }
    Ok(())
}

/// Write down what happened to a copy in the session it was made for, open or not.
fn note(rt: &Runtime, r: &Record, kind: EventKind) {
    note_in(rt, &r.session, kind, EventMeta::default());
}

/// Write something down in a session, open or not.
pub(crate) fn note_in(rt: &Runtime, session: &SessionId, kind: EventKind, meta: EventMeta) {
    match rt.live(session) {
        Some(s) => _ = s.emit(kind, meta),
        // It may be open elsewhere, or deleted.
        None if rt.meta(session).is_some() => {
            let done = EventLog::open(rt.store.clone(), session.clone()).and_then(|log| log.append(kind, meta).and_then(|_| log.sync()));
            if let Err(e) = done {
                tracing::warn!(%session, "what was done is not in the history of the session, which is open in another program or cannot be written: {e}");
            }
        }
        None => {}
    }
}

pub(crate) async fn bring_back(rt: &Arc<Runtime>, client: &ClientCtx, p: CopyApplyParams) -> Result<CopyApplyResult, RpcError> {
    let r = visible(rt, client, &p.copy_id)?;
    if !p.preview {
        idle(rt, &p.copy_id).await?;
    }
    let rt = rt.clone();
    let done = aside(move || -> io::Result<CopyApplyResult> {
        let want = Wanted { files: p.files, overwrite: p.overwrite };
        let rules = rules_of(&rt, &r)?;
        let mask = rt.mask_in(Some(&r.project));
        let now = rt.copies.compare(&r, &rules)?;
        let items = want.pick(now.items, r.source())?;
        if p.preview {
            // Nobody expects what a setup did to a file that the agent changed, so that is shown here too.
            let (mine, theirs) = (Root::open(Path::new(&r.place.path))?, Root::open(r.source())?);
            let mut all = changes(&items, None, &mask);
            let (odd, _): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| i.by_setup);
            for c in changes(&odd, Some((&mine, &theirs)), &mask) {
                all.iter_mut().filter(|a| a.path == c.path).for_each(|a| a.diff.clone_from(&c.diff));
            }
            return Ok(CopyApplyResult { files: vec![], changes: all, left_out: short(now.left_out), replaced: None });
        }
        // As a call of an agent that names its files.
        let shared = rt.shared(r.source())?;
        let paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
        let busy = || say("another session is writing these files; try again");
        let _held = shared.hold(&paths, PATIENCE)?.ok_or_else(busy)?;
        let _one_at_a_time = shared.turn_to_record().ok_or_else(busy)?;
        let done = rt.copies.apply(&r, &rules, &want, &|_| true)?;
        shared.note(&r.session, &[], done.brought().map(|i| (i.path.clone(), i.mine.clone(), false)))?;
        let files: Vec<String> = done.brought().map(|i| i.path.clone()).collect();
        crate::untrusted::brought(&rt, &r.owner, Path::new(&r.place.path), r.source(), files.iter().map(String::as_str));
        let conflicts = done.items.iter().filter(|i| i.conflict.is_some()).map(|i| i.path.clone()).take(MAX_LISTED).collect();
        note(&rt, &r, EventKind::CopyApplied { copy_id: r.place.id.clone(), files: files.iter().take(MAX_LISTED).cloned().collect(), conflicts });
        Ok(CopyApplyResult { files, changes: changes(&done.items, None, &mask), left_out: short(done.left_out), replaced: done.replaced.map(|p| p.display().to_string()) })
    });
    done.await.map_err(RpcError::internal)?.map_err(failed)
}

/// Why a copy must not be thrown away without being told that it holds work.
fn refusal(now: &io::Result<Compared>) -> Option<String> {
    let ask = "To throw it away all the same, say so (unmerged)";
    match now {
        Ok(n) if !n.unmerged() => None,
        Ok(n) => {
            let mut what = vec![];
            if !n.items.is_empty() {
                what.push(names("Files", &n.items));
            }
            if n.commits {
                what.push("It has commits, which are not brought back.".into());
            }
            if n.hidden {
                what.push("Parts of it cannot be looked into.".into());
            }
            Some(format!("this copy holds work that was not brought back. {} {ask}", what.join(" ")))
        }
        Err(e) => Some(format!("{e}. This copy may hold work that was not brought back. {ask}")),
    }
}

/// Delete a copy, unless it holds work and nobody said that this may go.
fn throw_away(rt: &Runtime, r: &Record, unmerged: bool) -> io::Result<()> {
    let c = &rt.copies;
    let _alone = c.hold(&r.place.id, true, Duration::from_secs(2))?.ok_or_else(|| say("a session of another Stewpot process works in this copy; close it first"))?;
    let lost = may_go(rt, r, unmerged)?;
    c.remove(r.clone())?;
    note(rt, r, EventKind::CopyDiscarded { copy_id: r.place.id.clone(), unmerged: lost });
    Ok(())
}

/// Whether work is lost if this copy goes. An error if it must not go.
fn may_go(rt: &Runtime, r: &Record, unmerged: bool) -> io::Result<bool> {
    if rt.copies.made_from(r) {
        return Err(say("a subagent has a copy of this copy; bring its changes back or discard it first"));
    }
    match refusal(&compared(rt, r)) {
        Some(why) if !unmerged => Err(say(why)),
        why => Ok(why.is_some()),
    }
}

pub(crate) async fn discard(rt: &Arc<Runtime>, client: &ClientCtx, id: &str, unmerged: bool) -> Result<(), RpcError> {
    let r = visible(rt, client, id)?;
    idle(rt, id).await?;
    // Asked before any session is closed, so that a refusal changes nothing.
    let (rt2, r2) = (rt.clone(), r.clone());
    aside(move || may_go(&rt2, &r2, unmerged)).await.map_err(RpcError::internal)?.map_err(failed)?;
    for s in at_work(rt, id) {
        let sid = s.id.clone();
        drop(s);
        crate::extras::call(rt, client, "session/close", json!({"session_id": sid})).await?;
    }
    let rt = rt.clone();
    aside(move || throw_away(&rt, &r, unmerged)).await.map_err(RpcError::internal)?.map_err(failed)
}

// ------------------------------------------------------------------ for agents

/// `core.copy`: what a subagent did in its own copy, and bringing it back.
pub(crate) struct CopyTool {
    rt: Weak<Runtime>,
    /// The session, and those it was forked from: a rewind goes on in a fork.
    line: Vec<SessionId>,
}

impl CopyTool {
    pub fn new(rt: &Arc<Runtime>, m: &SessionMeta) -> Self {
        let mut line = vec![m.session_id.clone()];
        let mut parent = m.parent.clone();
        while let Some(p) = parent.take().filter(|p| p.kind == ParentKind::Fork && line.len() < 64) {
            parent = rt.meta(&p.session_id).filter(|x| x.owner == m.owner).and_then(|x| x.parent);
            line.push(p.session_id);
        }
        CopyTool { rt: Arc::downgrade(rt), line }
    }

    /// Copies of this folder that were made for the session's own subagents.
    fn mine(&self, env: &PlanEnv) -> Result<(Arc<Runtime>, Vec<Record>), ToolError> {
        let rt = self.rt.upgrade().ok_or_else(|| ToolError::Failed("Stewpot is stopping".into()))?;
        let mut all = rt.copies.all();
        all.retain(|r| r.ready && !r.discarded && r.parent.as_ref().is_some_and(|p| self.line.contains(p)) && r.source() == env.workspace);
        Ok((rt, all))
    }

    fn one(&self, input: &Value, env: &PlanEnv) -> Result<(Arc<Runtime>, Record), ToolError> {
        let id = input["copy"].as_str().ok_or_else(|| ToolError::InvalidInput("name the copy".into()))?;
        let (rt, all) = self.mine(env)?;
        let r = all.into_iter().find(|r| r.place.id == id).ok_or_else(|| ToolError::InvalidInput(format!("your subagents have no copy {id}; list shows them")))?;
        if !at_work(&rt, id).is_empty() && input["action"] != "diff" {
            return Err(ToolError::InvalidInput(format!("a subagent still works in {id}; wait for it")));
        }
        Ok((rt, r))
    }
}

fn wanted(input: &Value) -> Wanted {
    let list = |k: &str| input[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
    Wanted { files: list("files"), overwrite: list("overwrite") }
}

#[async_trait]
impl Tool for CopyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.into(),
            description: "What your subagents did in their own copies of the project (own_copy). list: the copies. diff: how one differs \
                          from your folder. take: bring its changes into your folder, all or only files; a file that was changed in \
                          your folder too since the copy was made is a conflict and stays as it is, unless you name it in overwrite. \
                          discard: throw a copy away, with unmerged: true if it holds changes you did not take. Look at the diff \
                          before you take or discard."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "diff", "take", "discard"]},
                    "copy": {"type": "string", "description": "ID of the copy"},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "diff, take: only these files"},
                    "overwrite": {"type": "array", "items": {"type": "string"}, "description": "take: files with a conflict to replace all the same"},
                    "unmerged": {"type": "boolean", "description": "discard: also when changes in it were not taken, which are then gone"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: vec!["workspace".into()],
                fs_write: vec!["workspace".into()],
                effect: Effect::Destructive,
                parallel: false,
                idempotent: false,
                max_output: Some(64 * 1024),
                ..CapabilityDecl::read_only()
            },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let looks = |summary: String| CallPlan { summary, effect: Some(Effect::ReadOnly), ..Default::default() };
        let bad = |e: io::Error| ToolError::InvalidInput(e.to_string());
        match input["action"].as_str().unwrap_or_default() {
            "list" => Ok(looks("list copies".into())),
            "diff" => {
                let (_, r) = self.one(input, env)?;
                Ok(looks(format!("look at the changes in {}", r.place.id)))
            }
            "take" => {
                let (rt, r) = self.one(input, env)?;
                let items = wanted(input).pick(compared(&rt, &r).map_err(bad)?.items, r.source()).map_err(bad)?;
                let (keep, take): (Vec<_>, Vec<_>) = items.into_iter().partition(|i| i.conflict.is_some());
                let left = if keep.is_empty() { String::new() } else { format!(" {}", names("Left as they are", &keep)) };
                // The work of a script in some package, which nobody has looked at (CPS-6).
                let by_setup: Vec<&str> = take.iter().filter(|i| i.by_setup).map(|i| i.path.as_str()).collect();
                let person = (!by_setup.is_empty()).then(|| {
                    let some: Vec<String> = by_setup.iter().take(5).map(|p| stewpot_protocol::file_shown(p).to_string()).collect();
                    let more = if by_setup.len() > 5 { format!(" and {} more", by_setup.len() - 5) } else { String::new() };
                    let did = if r.by_setup.any || matches!(r.setup, Setup::Running { .. }) { "was cut short and may have changed" } else { "changed" };
                    format!("the setup of the copy {did} {}{more} too, and only you can let that into the project. To see it: stewpot copies diff {}", some.join(", "), r.place.id)
                });
                Ok(CallPlan {
                    person,
                    summary: format!("bring back changes from {}. {}{left}", r.place.id, names("Files", &take)),
                    writes: take.iter().map(|i| env.workspace.join(&i.path)).collect(),
                    effect: Some(Effect::Mutating),
                    ..Default::default()
                })
            }
            "discard" => {
                let (rt, r) = self.one(input, env)?;
                let i = info(&rt, &r);
                if i.unmerged && input["unmerged"] != true {
                    return Err(ToolError::InvalidInput(format!("{} holds changes that were not taken; look at them, and add unmerged: true to throw them away", r.place.id)));
                }
                let what = if i.unmerged { format!("throw away {} with {} changed files that were not brought back", r.place.id, i.changed) } else { format!("remove {}, which holds nothing new", r.place.id) };
                Ok(CallPlan { summary: what, effect: Some(if i.unmerged { Effect::Destructive } else { Effect::Mutating }), ..Default::default() })
            }
            _ => Err(ToolError::InvalidInput("action is list, diff, take or discard".into())),
        }
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let env = ctx.env.clone();
        let act = input["action"].as_str().unwrap_or_default().to_string();
        let internal = ToolError::Failed;
        if act == "list" {
            let (rt, all) = self.mine(&env)?;
            let lines = aside(move || {
                let line = |r: &Record| {
                    let i = info(&rt, r);
                    let what = i.problem.unwrap_or_else(|| format!("{} changed files{}", i.changed, if i.commits { ", and commits" } else { "" }));
                    format!("{}  session {}  {what}", i.copy_id, i.session_id)
                };
                all.iter().map(line).collect::<Vec<_>>()
            });
            let lines = lines.await.map_err(internal)?;
            return Ok(ToolResult::ok(if lines.is_empty() { "Your subagents have no copies.".into() } else { lines.join("\n") }));
        }
        let (rt, r) = self.one(&input, &env)?;
        // The subagent may still be at work, so its answer has not told of what it read.
        if let (Some(h), Some(m)) = (crate::extras::current(), rt.meta(&r.session)) {
            if matches!(act.as_str(), "diff" | "take") && crate::untrusted::was_marked(&rt, &m) {
                h.session.mark(stewpot_protocol::UntrustedKind::Session, &crate::untrusted::name_of(&m));
            }
        }
        let want = wanted(&input);
        let unmerged = input["unmerged"] == true;
        let done = aside(move || -> io::Result<ToolResult> {
            let rules = rules_of(&rt, &r)?;
            match act.as_str() {
                "diff" => {
                    let now = rt.copies.compare(&r, &rules)?;
                    let items = want.pick(now.items, r.source())?;
                    let (mine, theirs) = (Root::open(Path::new(&r.place.path))?, Root::open(r.source())?);
                    let mut out = names("Files that differ", &items) + "\n";
                    let mask = crate::masking::Masker::new(Arc::new(crate::secrets::EnvSecrets::new()), crate::masking::Rules::none(), [0; 32]);
                    for c in changes(&items, Some((&mine, &theirs)), &mask) {
                        out.push_str(&format!("\n## {}{}\n{}", c.path, c.conflict.map(|w| format!(" (conflict: {w})")).unwrap_or_default(), c.diff.unwrap_or_default()));
                    }
                    Ok(ToolResult::ok(out))
                }
                "take" => {
                    let shared = rt.shared(r.source())?;
                    let _one_at_a_time = shared.turn_to_record().ok_or_else(|| say("another session is recording its changes; try again"))?;
                    let (mine, theirs) = (Root::open(Path::new(&r.place.path))?, Root::open(r.source())?);
                    // Before anything is replaced.
                    let before = want.pick(rt.copies.compare(&r, &rules)?.items, r.source())?;
                    let texts: BTreeMap<String, String> = before.iter().map(|i| (i.path.clone(), diff(i, &mine, &theirs))).collect();
                    let done = rt.copies.apply(&r, &rules, &want, &|p| ctx.check_write(p).is_ok())?;
                    let took: Vec<&str> = done.brought().map(|i| i.path.as_str()).collect();
                    crate::untrusted::brought(&rt, &r.owner, Path::new(&r.place.path), r.source(), took);
                    let hash = |s: &State| match s {
                        State::File { hash, .. } => Some(hash.clone()),
                        _ => None,
                    };
                    let change = |i: &Item| FileChange { path: shown(r.source(), &i.path), hash_before: hash(&i.theirs), hash_after: hash(&i.mine), diff: texts.get(&i.path).cloned().unwrap_or_default() };
                    let changes: Vec<FileChange> = done.brought().map(change).collect();
                    let mut out = format!("Brought back {} from {}.", crate::plural(changes.len(), "file"), r.place.id);
                    for i in done.items.iter() {
                        if let Some((why, helps)) = &i.conflict {
                            out.push_str(&format!("\nLeft as it is: {} ({why}{})", i.path, if *helps { "; to replace it all the same, name it in overwrite" } else { "" }));
                        }
                    }
                    let conflicts: Vec<String> = done.items.iter().filter(|i| i.conflict.is_some()).map(|i| i.path.clone()).take(MAX_LISTED).collect();
                    let failed = changes.is_empty() && !conflicts.is_empty();
                    note(&rt, &r, EventKind::CopyApplied { copy_id: r.place.id.clone(), files: done.brought().map(|i| i.path.clone()).take(MAX_LISTED).collect(), conflicts });
                    if tidy(&rt, &r.place.id, Duration::ZERO) {
                        out.push_str("\nNothing else was in the copy, so it was removed.");
                    }
                    Ok(ToolResult { output: out, is_error: failed, changes, ..Default::default() })
                }
                _ => throw_away(&rt, &r, unmerged).map(|()| ToolResult::ok(format!("{} is gone.", r.place.id))),
            }
        });
        done.await.map_err(internal)?.map_err(|e| ToolError::Failed(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_policy::{Layer, Rule};

    fn place(path: &str, of: &[&str]) -> InCopy {
        InCopy { id: "copy_x".into(), path: path.into(), of: of.iter().map(|s| s.to_string()).collect() }
    }

    /// A second run in another copy is told of that one only, also when the first was of an earlier version.
    #[test]
    fn the_words_about_a_copy_can_be_replaced() {
        let one = notice(&place("/copies/1", &["/ws"]));
        assert!(one.contains("the folder /copies/1,") && one.contains("is at /ws:"));
        let earlier = format!("\n\nYour workspace is your own copy of the project /ws, with its uncommitted changes. {NOTICE_END}");
        for n in [one, earlier] {
            assert_eq!(without_notice(&format!("before{n}\n\nafter")), "before\n\nafter");
        }
        assert_eq!(without_notice("before"), "before");
    }

    /// Text of others in a copy that an earlier version made still counts.
    #[test]
    fn a_record_of_an_earlier_version_keeps_its_mark() {
        let old = serde_json::json!({
            "place": place("/c", &["/p"]), "owner": "o", "session": "s1", "project": "/p", "created_at": "", "ready": true,
            "config_sources": [], "deny": [], "outside": [{"kind": "command", "name": "npm"}],
        });
        assert_eq!(serde_json::from_value::<Record>(old).unwrap().untrusted[0].name, "npm");
    }

    #[test]
    fn rules_hold_in_the_project_and_every_copy() {
        let under = |p: &str| PathPattern::Under(p.into());
        let given = vec![
            Rule::new("a", Layer::User, Matcher::Path(under("/p/secret"))),
            Rule::new("b", Layer::User, Matcher::Write(PathPattern::Glob("/p/**/*.lock".into()))),
            Rule::new("c", Layer::User, Matcher::Read(under("/home/.ssh"))),
            Rule::new("d", Layer::User, Matcher::Path(under("/px"))),
        ];
        let all = rules(given.clone(), &place("/c/2/p", &["/c/1/p", "/p"]), Path::new("/p"));
        for given in &given {
            assert!(all.contains(given), "none is lost");
        }
        let c = Closed::new(&all);
        for f in ["/p", "/c/1/p", "/c/2/p"] {
            assert!(c.reading(&format!("{f}/secret/key")) && c.writing(&format!("{f}/x/y.lock")) && !c.reading(&format!("{f}/a")));
        }
        let guarded: Vec<&str> = all.iter().filter_map(guards).collect();
        assert_eq!(guarded, ["/c/1/p", "/p"]);
        // Other names that look alike are not the project.
        assert!(!all.iter().any(|r| r.id.starts_with("d#")));
        // A rule somebody else wrote is not one of these, whatever it is called.
        assert!(guards(&Rule::new("copy.source:/p", Layer::User, Matcher::Write(under("/p")))).is_none());
    }

    #[test]
    fn programs_cannot_write_to_the_source() {
        let all = rules(vec![], &place("/c/1/p", &["/w/p"]), Path::new("/w/p"));
        let profile = |write: &[&str], deny: &[&str]| {
            let mut p = SandboxProfile {
                fixed: vec![],
                read_roots: vec![],
                write_roots: write.iter().map(PathBuf::from).collect(),
                denied: Default::default(),
                deny_paths: deny.iter().map(PathBuf::from).collect(),
                network: crate::sandbox::NetworkAccess::None,
                credentials: None,
                exceptions: vec![("/w/p/open".into(), true)],
                refused: None,
                reached: None,
                limits: Default::default(),
            };
            protect(&mut p, &all);
            p
        };
        // Given by name, or as a part of something else.
        let p = profile(&["/c/1/p", "/w/p", "/w/p/sub"], &[]);
        assert_eq!((p.write_roots, p.deny_paths, p.exceptions), (vec!["/c/1/p".into()], vec![], vec![("/w/p/open".into(), false)]));
        let p = profile(&["/c/1/p", "/w"], &[]);
        assert_eq!((p.deny_paths, p.exceptions), (vec!["/w/p".into()], vec![("/w/p/open".into(), false), ("/w/p".into(), false)]));
        // What is closed stays closed for reading too.
        let p = profile(&["/"], &["/w"]);
        assert_eq!((p.deny_paths, p.exceptions.len()), (vec!["/w".into()], 1));
    }
}
