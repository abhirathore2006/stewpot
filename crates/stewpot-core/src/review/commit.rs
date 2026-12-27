//! A commit that a person makes from a review (REV-6 to REV-8).
//!
//! Git runs programs that a repository names: hooks, filters, `core.fsmonitor`, credential helpers. An
//! agent may have written them. So Git never opens the project's repository here. It gets one of its own,
//! made new for each commit, with a few plain settings of the project's, and borrows the objects. What
//! Git makes is new objects and an index of our own; the branch and the project's index are then put in
//! place here, as Git does it, under the same locks. All of Git runs in the sandbox, without network,
//! and can write only the new repository and the objects.
//!
//! No method of the protocol leads here, and no tool: [`crate::Engine::commit`] is called by the web
//! app's address for a signed-in browser, and by the command line at a terminal.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_policy::{Matcher, PathPattern, Rule};
use stewpot_protocol::{LeftOut, ReviewFile, RpcError, Scope, SessionId};

use super::{changes, failed, masker, named, Found, Side, MAX_WORDS};
use crate::copies::git;
use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::sandbox::{allowlisted_env, run_streams, CommandSpec, NetworkAccess, ResourceLimits, SandboxProfile};
use crate::session::lock;
use crate::shared::{look, State, MAX_NAMED};
use crate::tree::Root;

/// Files of one commit.
const MAX_FILES: usize = 1000;
/// What Git may say in one answer.
const MAX_SAID: usize = 128 << 20;

/// What to commit.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CommitParams {
    /// Session whose changes these are.
    pub session_id: SessionId,
    /// The files, relative to the folder, whole.
    pub files: Vec<String>,
    /// The message. Not needed to look.
    #[serde(default)]
    pub message: String,
    /// [`CommitPreview::state`] of what the person saw.
    #[serde(default)]
    pub state: String,
    /// The person read the warnings and wants it all the same.
    #[serde(default)]
    pub confirmed: bool,
}

/// What a commit would hold.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitPreview {
    /// The branch it goes on.
    pub branch: String,
    /// Who it is by, from Git's settings.
    pub author: String,
    /// The files, compared with the last commit. This may be more than the session's changes, when
    /// there were others before.
    pub files: Vec<ReviewFile>,
    /// Files that cannot be in it, and why.
    pub left_out: Vec<LeftOut>,
    /// What needs a clear yes.
    pub warnings: Vec<String>,
    /// A message to begin with.
    pub message: String,
    /// Names all of this. A commit is only made of exactly this.
    pub state: String,
}

/// A commit that was made.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitDone {
    /// Its ID.
    pub commit: String,
    /// The branch it is on.
    pub branch: String,
}

/// Removes a lock, or a folder, when it was not used up.
struct Gone(PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = if self.0.is_dir() { fs::remove_dir_all(&self.0) } else { fs::remove_file(&self.0) };
    }
}

/// Take a lock the way Git does: a new file next to the one to change.
fn take(file: &Path) -> Result<Gone, RpcError> {
    let mut name = file.as_os_str().to_owned();
    name.push(".lock");
    let at = PathBuf::from(name);
    match fs::OpenOptions::new().write(true).create_new(true).open(&at) {
        Ok(_) => Ok(Gone(at)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(RpcError::conflict("another Git command is changing this repository; try again when it is done")),
        Err(e) => Err(failed(format!("the repository cannot be changed: {e}"))),
    }
}

/// Fill the file that is the lock, and put it in place.
fn put(lock: &Gone, to: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = fs::OpenOptions::new().write(true).truncate(true).open(&lock.0)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::rename(&lock.0, to)
}

/// An entry of an index: how the file is there, and its object.
type Entry = (String, String);

/// A file that goes into the commit.
struct Picked {
    found: Found,
    /// Its bytes, or `None` when it is removed.
    bytes: Option<Vec<u8>>,
    /// How Git writes down what it is.
    mode: &'static str,
}

/// A repository to work with.
struct Repo<'r> {
    rt: &'r Runtime,
    folder: PathBuf,
    /// The Git folder of this working tree, and the one all of them share.
    own: PathBuf,
    common: PathBuf,
    /// The one made for this commit.
    tmp: Gone,
    git: PathBuf,
    rules: Vec<Rule>,
    /// `refs/heads/…`, and the commit it names, if there is one.
    branch: String,
    head: Option<String>,
    author: (String, String),
}

fn sha(b: &[u8]) -> String {
    crate::ids::sha256_hex(b)
}

fn small(root: &Root, rel: &str) -> Option<String> {
    String::from_utf8(root.read(rel, 64 << 20).ok()??.0).ok()
}

/// The branch that is checked out. Git's own rules for names are stricter; these keep it in its folder.
fn branch_of(head: &str) -> Option<String> {
    let b = head.strip_prefix("ref: ")?.trim_end_matches(['\n', '\r']);
    let fine = |p: &str| !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock") && !p.contains("..") && !p.contains(|c: char| c.is_control() || " ~^:?*[\\".contains(c));
    (b.strip_prefix("refs/heads/")?.split('/').all(fine) && b.len() < 1000).then(|| b.to_string())
}

/// The commit a branch names.
fn commit_of(common: &Root, branch: &str) -> Result<Option<String>, RpcError> {
    if common.meta(branch).map_err(failed)?.is_some() {
        let t = small(common, branch).unwrap_or_default();
        return Some(t.trim().to_string()).filter(|t| git::is_hash(t)).map(Some).ok_or_else(|| failed("its branch is kept in a way that Stewpot does not know"));
    }
    let packed = small(common, "packed-refs").unwrap_or_default();
    Ok(packed.lines().filter_map(|l| l.split_once(' ')).find(|(h, name)| *name == branch && git::is_hash(h)).map(|(h, _)| h.to_string()))
}

/// Git, found where the user's programs are and never in the project.
fn program(folder: &Path) -> Option<PathBuf> {
    let name = format!("git{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?).filter(|d| d.is_absolute()).filter_map(|d| fs::canonicalize(&d).ok().map(|real| (d, real))).find(|(d, real)| !real.starts_with(folder) && d.join(&name).is_file()).map(|(d, _)| d.join(&name))
}

impl<'r> Repo<'r> {
    fn open(rt: &'r Runtime, folder: &Path, rules: Vec<Rule>) -> Result<Repo<'r>, RpcError> {
        let folder = fs::canonicalize(folder).map_err(failed)?;
        let (own, common) = git::place(&folder).ok_or_else(|| RpcError::conflict("this folder is not the top of a Git repository that Stewpot can use"))?;
        let closed = |p: &Path| rules.iter().any(|r| matches!(&r.matcher, Matcher::Path(x) | Matcher::Read(x) if x.matches(&crate::paths::to_policy_path(p))));
        if closed(&own) || closed(&common) || closed(&common.join("objects")) {
            return Err(RpcError::forbidden("a deny rule closes the Git data of this folder"));
        }
        let (g, c) = (Root::open(&own).map_err(failed)?, Root::open(&common).map_err(failed)?);
        for (f, what) in [("MERGE_HEAD", "a merge"), ("CHERRY_PICK_HEAD", "a cherry-pick"), ("REVERT_HEAD", "a revert"), ("rebase-merge", "a rebase"), ("rebase-apply", "a rebase")] {
            if g.meta(f).map_err(failed)?.is_some() {
                return Err(RpcError::conflict(format!("{what} is going on in this repository; finish it first")));
            }
        }
        let branch = branch_of(&small(&g, "HEAD").unwrap_or_default()).ok_or_else(|| RpcError::conflict("no branch is checked out here; check one out first"))?;
        let head = commit_of(&c, &branch)?;
        let theirs = small(&c, "config").unwrap_or_default();
        let config = git::config(&theirs).map_err(failed)?;
        let git = program(&folder).ok_or_else(|| failed("Git is not installed, or not where programs are looked for"))?;

        let tmp = rt.cfg.scratch_dir.join(crate::ids::new_id("commit"));
        crate::confine::make_private(&tmp).map_err(failed)?;
        let tmp = Gone(fs::canonicalize(&tmp).map_err(failed)?);
        for d in ["objects", "refs", "info", "blobs"] {
            fs::create_dir(tmp.0.join(d)).map_err(failed)?;
        }
        let write = |f: &str, b: &[u8]| fs::write(tmp.0.join(f), b).map_err(failed);
        write("config", config.as_bytes())?;
        write("HEAD", b"ref: refs/heads/none\n")?;
        if let Some(a) = small(&c, "info/attributes") {
            write("info/attributes", a.as_bytes())?;
        }
        let mut repo = Repo { rt, folder, own, common, tmp, git, rules, branch, head, author: Default::default() };
        let user = |k: &str| git::settings(&config).into_iter().rfind(|(s, n, _)| s == "user" && n == k).map(|(_, _, v)| v);
        let ask = |k: &str| -> Option<String> {
            // The user's own file. Reading a value starts nothing.
            let file = [".gitconfig", ".config/git/config"].iter().map(|f| rt.cfg.home.join(f)).find(|f| f.exists())?;
            let home = [("HOME", rt.cfg.home.display().to_string()), ("GIT_CONFIG_GLOBAL", file.display().to_string())];
            let said = repo.run(&["config", "--global", "--includes", "--get", k], None, false, &home).ok()?;
            Some(String::from_utf8_lossy(&said).trim().to_string())
        };
        let author = |k: &str| user(k).or_else(|| ask(&format!("user.{k}"))).map(|v| v.replace(|c: char| c.is_control() || "<>".contains(c), "")).filter(|v| !v.trim().is_empty());
        let (Some(name), Some(email)) = (author("name"), author("email")) else {
            return Err(RpcError::conflict("Git does not know who you are; set user.name and user.email with `git config --global` first"));
        };
        repo.author = (name, email);
        Ok(repo)
    }

    /// Run Git in the new repository, and give back what it said. `keep`: it writes objects.
    fn run(&self, args: &[&str], stdin: Option<Vec<u8>>, keep: bool, more: &[(&str, String)]) -> Result<Vec<u8>, RpcError> {
        let (tmp, objects) = (&self.tmp.0, self.common.join("objects"));
        // Nothing of ours that Git listens to goes along.
        let mut env = allowlisted_env(&[]);
        let shown = |p: &Path| p.display().to_string();
        for k in ["HOME", "TMPDIR", "TMP", "TEMP"] {
            env.insert(k.into(), shown(tmp));
        }
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let set = [
            ("LC_ALL", "C".into()),
            ("GIT_DIR", shown(tmp)),
            ("GIT_WORK_TREE", shown(&self.folder)),
            ("GIT_OBJECT_DIRECTORY", shown(&objects)),
            ("GIT_INDEX_FILE", shown(&tmp.join("index"))),
            ("GIT_CONFIG_GLOBAL", null.into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_ATTR_NOSYSTEM", "1".into()),
            ("GIT_LITERAL_PATHSPECS", "1".into()),
            ("GIT_NO_REPLACE_OBJECTS", "1".into()),
            ("GIT_NO_LAZY_FETCH", "1".into()),
            ("GIT_ALLOW_PROTOCOL", String::new()),
            ("GIT_TERMINAL_PROMPT", "0".into()),
            ("GIT_OPTIONAL_LOCKS", "0".into()),
            ("GIT_AUTHOR_NAME", self.author.0.clone()),
            ("GIT_AUTHOR_EMAIL", self.author.1.clone()),
            ("GIT_COMMITTER_NAME", self.author.0.clone()),
            ("GIT_COMMITTER_EMAIL", self.author.1.clone()),
        ];
        env.extend(set.iter().cloned().chain(more.iter().cloned()).map(|(k, v)| (k.to_string(), v)));
        let under = |r: &Rule| match &r.matcher {
            Matcher::Path(PathPattern::Under(d) | PathPattern::Exact(d)) | Matcher::Read(PathPattern::Under(d) | PathPattern::Exact(d)) => Some(PathBuf::from(d)),
            _ => None,
        };
        let profile = SandboxProfile {
            read_roots: vec![],
            write_roots: [Some(tmp.clone()), keep.then(|| objects.clone())].into_iter().flatten().collect(),
            deny_paths: self.rules.iter().filter_map(under).collect(),
            denied: crate::denied::Denied::new(&self.rules),
            exceptions: vec![(tmp.clone(), true)],
            network: NetworkAccess::None,
            credentials: None,
            refused: None,
            reached: None,
            limits: ResourceLimits { wall: Duration::from_secs(60), max_output: 4096, ..Default::default() },
        };
        let spec = CommandSpec { program: shown(&self.git), args: args.iter().map(|a| a.to_string()).collect(), cwd: self.folder.clone(), env, stdin };
        let spec = self.rt.cfg.sandbox.wrap(spec, &profile).map_err(failed)?;
        let (mut out, mut err) = (vec![], vec![]);
        let sink = |is_err: bool, b: &[u8]| {
            let (to, room) = if is_err { (&mut err, 4096) } else { (&mut out, MAX_SAID + 1) };
            to.extend_from_slice(&b[..b.len().min(room - to.len().min(room))]);
        };
        let cancel = Default::default();
        let r = tokio::runtime::Handle::current().block_on(run_streams(&spec, &profile.limits, &cancel, None, &|| Duration::ZERO, sink)).map_err(|e| failed(format!("Git could not be started: {e}")))?;
        if r.status != Some(0) || out.len() > MAX_SAID {
            let said: String = String::from_utf8_lossy(&err).trim().chars().take(300).collect();
            let why = if r.timed_out { "it took too long".into() } else if said.is_empty() { "it failed".into() } else { said };
            return Err(failed(format!("Git could not do this ({}): {why}", args[0])));
        }
        Ok(out)
    }

    fn index(&self, name: &str) -> [(&'static str, String); 1] {
        [("GIT_INDEX_FILE", self.tmp.0.join(name).display().to_string())]
    }

    /// The entries of these files in an index of ours. `None` for a file that is not merged.
    fn entries(&self, index: &str, files: &[String]) -> Result<HashMap<String, Option<Entry>>, RpcError> {
        if !self.tmp.0.join(index).exists() {
            return Ok(Default::default());
        }
        let args: Vec<&str> = ["ls-files", "-s", "-z", "--"].into_iter().chain(files.iter().map(String::as_str)).collect();
        let said = self.run(&args, None, false, &self.index(index))?;
        let mut out = HashMap::new();
        for e in said.split(|b| *b == 0) {
            // `mode hash stage\tname`
            let Some((about, name)) = std::str::from_utf8(e).ok().and_then(|e| e.split_once('\t')) else { continue };
            let mut w = about.split(' ').map(String::from);
            if let (Some(mode), Some(hash), Some(stage)) = (w.next(), w.next(), w.next()) {
                out.insert(name.to_string(), (stage == "0").then_some((mode, hash)));
            }
        }
        Ok(out)
    }

    /// The content of objects.
    fn contents(&self, hashes: &[&str]) -> Result<HashMap<String, Vec<u8>>, RpcError> {
        if hashes.is_empty() {
            return Ok(Default::default());
        }
        let said = self.run(&["cat-file", "--batch"], Some((hashes.join("\n") + "\n").into_bytes()), false, &[])?;
        let (mut out, mut at) = (HashMap::new(), &said[..]);
        while let Some(end) = at.iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&at[..end]).into_owned();
            at = &at[end + 1..];
            let mut w = line.split(' ');
            let (Some(hash), Some("blob"), Some(size)) = (w.next(), w.next(), w.next().and_then(|n| n.parse::<usize>().ok())) else {
                return Err(failed("a file of the last commit is not in this repository, or cannot be read"));
            };
            let content = at.get(..size).ok_or_else(|| failed("Git's answer was cut off"))?;
            out.insert(hash.to_string(), content.to_vec());
            at = &at[(size + 1).min(at.len())..];
        }
        Ok(out)
    }

    /// What Git's attributes say about files that it would not take as they are.
    fn attributes(&self, files: &[String]) -> Result<HashMap<String, BTreeMap<String, String>>, RpcError> {
        let names: Vec<u8> = files.iter().flat_map(|f| f.bytes().chain([0])).collect();
        let said = self.run(&["check-attr", "-z", "--stdin", "filter", "ident", "working-tree-encoding", "text", "eol"], Some(names), false, &[])?;
        let mut out: HashMap<String, BTreeMap<String, String>> = HashMap::new();
        let mut w = said.split(|b| *b == 0).map(|w| String::from_utf8_lossy(w).into_owned());
        while let (Some(f), Some(k), Some(v)) = (w.next(), w.next(), w.next()) {
            if !["unspecified", "unset"].contains(&&*v) {
                out.entry(f).or_default().insert(k, v);
            }
        }
        Ok(out)
    }

    /// Bring the project's index over. It may be split in two.
    fn borrow_index(&self) -> Result<(), RpcError> {
        for (name, m) in Root::open(&self.own).and_then(|g| g.list("")).map_err(failed)? {
            let Some(name) = name.filter(|n| (n == "index" || n.starts_with("sharedindex.")) && m.kind == crate::tree::Kind::File) else { continue };
            fs::copy(self.own.join(&name), self.tmp.0.join(if name == "index" { "theirs" } else { &name })).map_err(failed)?;
        }
        Ok(())
    }
}

/// Everything about a commit, before it is made.
struct Prepared<'r> {
    repo: Repo<'r>,
    picked: Vec<Picked>,
    shown: CommitPreview,
}

fn mode_of(s: &State) -> Option<&'static str> {
    match s {
        State::File { mode, .. } if mode & 0o100 != 0 => Some("100755"),
        State::File { .. } => Some("100644"),
        State::Link { .. } => Some("120000"),
        _ => None,
    }
}

/// How a file looks as Git keeps it.
fn kept(mode: &str, bytes: &[u8]) -> Option<State> {
    let file = |mode| Some(State::File { hash: sha(bytes), mode, size: bytes.len() as u64 });
    match mode {
        "100755" => file(0o755),
        "100644" => file(0o644),
        "120000" => Some(State::Link { to: String::from_utf8_lossy(bytes).into_owned() }),
        _ => None,
    }
}

/// Why this file cannot go into the commit as it is.
fn unfit(attributes: Option<&BTreeMap<String, String>>, autocrlf: bool, bytes: &[u8]) -> Option<&'static str> {
    let has = |k: &str| attributes.is_some_and(|a| a.contains_key(k));
    if has("filter") || has("ident") || has("working-tree-encoding") {
        return Some("Git passes it through a program or changes it first, as with Git LFS, and Stewpot runs none of those; commit it with Git");
    }
    let ends = has("text") || has("eol") || autocrlf;
    (ends && bytes.windows(2).any(|w| w == b"\r\n")).then_some("Git would change its line ends; commit it with Git")
}

/// Check who asks. There is no scope that a token could have for this: whoever gets here answers
/// approvals as a person, for all sessions.
fn person(client: &ClientCtx) -> Result<(), RpcError> {
    match client.scopes.contains(&Scope::AnswerApprovals) && client.sessions.is_none() && client.agent.is_none() {
        true => Ok(()),
        false => Err(RpcError::forbidden("only the user can commit")),
    }
}

fn prepare<'r>(rt: &'r Runtime, client: &ClientCtx, p: &CommitParams) -> Result<Prepared<'r>, RpcError> {
    person(client)?;
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    if m.copy.is_some() {
        return Err(RpcError::conflict("this session works in its own copy; bring its changes back into the project first, and commit them there with Git"));
    }
    if rt.live(&m.session_id).is_some_and(|s| lock(&s.turn).is_some()) {
        return Err(RpcError::conflict("the agent is at work; wait until it is done, or stop it"));
    }
    if p.files.is_empty() || p.files.len() > MAX_FILES {
        return Err(RpcError::invalid_params(format!("pick between 1 and {MAX_FILES} files")));
    }
    let folder = crate::checkpoint::folder(&m);
    let mut names: Vec<String> = p.files.iter().map(|f| named(&folder, f)).collect();
    names.sort();
    names.dedup();
    let c = changes(rt, &m, &|f| names.iter().any(|n| n == f)).map_err(failed)?;
    let mut left_out: Vec<LeftOut> = vec![];
    let mut leave = |path: &str, why: &str| left_out.push(LeftOut { path: path.into(), why: why.into() });
    for n in names.iter().filter(|n| !c.files.iter().any(|f| f.path == **n)) {
        let why = c.left_out.iter().find(|l| l.path == crate::shared::shown(&c.folder, n)).map(|l| l.why.as_str());
        leave(n, why.unwrap_or("this session did not change it, or it is as it was before"));
    }
    let rules = match rt.live(&m.session_id) {
        Some(s) => lock(&s.live).deny_rules.clone(),
        None => crate::copies::rules_for_project(rt, &m.workspace, &m.params.config_sources, &m.params.deny).map_err(failed)?,
    };
    let repo = Repo::open(rt, &folder, rules)?;
    if let Some(h) = &repo.head {
        repo.run(&["read-tree", h], None, false, &[])?;
    }
    repo.borrow_index()?;
    let files: Vec<String> = c.files.iter().map(|f| f.path.clone()).collect();
    let (last, theirs, attributes) = match files.is_empty() {
        true => Default::default(),
        false => (repo.entries("index", &files)?, repo.entries("theirs", &files)?, repo.attributes(&files)?),
    };
    let hashes: Vec<&str> = last.values().flatten().filter(|e| e.0 != "160000").map(|e| e.1.as_str()).collect();
    let contents = repo.contents(&hashes)?;
    let autocrlf = git::settings(&fs::read_to_string(repo.tmp.0.join("config")).unwrap_or_default()).iter().any(|(s, k, v)| s == "core" && k == "autocrlf" && v != "false");
    let mine = Root::open(&folder).map_err(failed)?;
    let mut picked = vec![];
    for f in c.files {
        let path = f.path;
        let was = last.get(&path).cloned().flatten();
        let staged = theirs.get(&path).cloned();
        // Read once more, this time for the bytes. What is shown and committed is what is read here.
        let (state, content) = look(&mine, &path, MAX_NAMED);
        let (mode, bytes) = match (&state, content) {
            (State::Absent, _) => ("0", None),
            (State::Link { to }, _) => ("120000", Some(to.clone().into_bytes())),
            (State::File { .. }, Some(c)) => (mode_of(&state).unwrap_or("100644"), Some(c)),
            _ => {
                leave(&path, "it is a folder, no plain file, or too large");
                continue;
            }
        };
        let (before, old) = match &was {
            None => (State::Absent, None),
            Some((mode, hash)) => {
                let Some(state) = contents.get(hash).and_then(|c| kept(mode, c)) else {
                    leave(&path, "it is another repository in the last commit");
                    continue;
                };
                (state, contents.get(hash).cloned())
            }
        };
        let after = bytes.as_ref().map_or(Some(State::Absent), |b| kept(mode, b)).unwrap_or(State::Absent);
        if after == before {
            leave(&path, "it is as it is in the last commit");
            continue;
        }
        if let Some(why) = bytes.as_ref().and_then(|b| unfit(attributes.get(&path), autocrlf, b)) {
            leave(&path, why);
            continue;
        }
        if staged == Some(None) {
            leave(&path, "a merge left it with a conflict");
            continue;
        }
        // Something of the user's would go with it, or be lost.
        let staged = staged.flatten();
        if staged != was && !same(&repo, staged.as_ref(), &after)? {
            leave(&path, "something else is staged for it; commit or unstage that first");
            continue;
        }
        let found = Found { path, before: Side::new((before, old)), after: Side::new((after, bytes.clone())), note: f.note };
        picked.push(Picked { found, bytes, mode });
    }
    left_out.sort_by(|a, b| a.path.cmp(&b.path));
    let mask = masker(rt, &m);
    // All of it: nothing is committed that was not shown.
    let shown: Vec<ReviewFile> = picked.iter().map(|k| k.found.shown(&mask, true)).collect();
    // Also in what has no lines to show.
    let holds = |k: &&Picked| k.bytes.as_ref().is_some_and(|b| mask.holds(&String::from_utf8_lossy(b)));
    let mut warnings: Vec<String> = picked.iter().filter(holds).map(|k| format!("{} holds something that looks like a key or another value that masking hides. In a commit it can be read by everyone who gets the repository.", k.found.path)).collect();
    if mask.holds(&p.message) {
        warnings.push("The message holds something that looks like a key or another value that masking hides.".into());
    }
    let author = format!("{} <{}>", repo.author.0, repo.author.1);
    let branch = repo.branch.trim_start_matches("refs/heads/").to_string();
    // The message is not in it: the person writes it after looking.
    let exact: Vec<_> = picked.iter().map(|k| (&k.found.path, &k.found.before.state, &k.found.after.state)).collect();
    let left: Vec<_> = left_out.iter().map(|l| (&l.path, &l.why)).collect();
    let state = mask.state(&repo.folder, None, &json!([repo.branch, repo.head, author, exact, left]));
    let shown = CommitPreview { branch, author, message: suggest(&shown), files: shown, left_out, warnings, state };
    Ok(Prepared { repo, picked, shown })
}

/// Whether what is staged is what would be committed.
fn same(repo: &Repo, staged: Option<&Entry>, after: &State) -> Result<bool, RpcError> {
    let Some((mode, hash)) = staged else { return Ok(*after == State::Absent) };
    if mode == "160000" {
        return Ok(false);
    }
    let c = repo.contents(&[hash])?;
    Ok(c.get(hash).and_then(|c| kept(mode, c)).as_ref() == Some(after))
}

/// A first line from the names of the files. The person writes a better one.
fn suggest(files: &[ReviewFile]) -> String {
    use stewpot_protocol::RewindAction::*;
    let verb = match files.first().map(|f| f.action) {
        Some(a) if files.iter().any(|f| f.action != a) => "Change",
        Some(Create) => "Add",
        Some(Remove) => "Remove",
        _ => "Change",
    };
    let name = |f: &ReviewFile| f.path.rsplit('/').next().unwrap_or_default().chars().filter(|c| !c.is_control()).take(40).collect::<String>();
    match files {
        [] => String::new(),
        [a] => format!("{verb} {}", name(a)),
        [a, b] => format!("{verb} {} and {}", name(a), name(b)),
        [a, rest @ ..] => format!("{verb} {} and {} other files", name(a), rest.len()),
    }
}

/// What a commit of these files would hold. Blocks.
pub(crate) fn preview(rt: &Runtime, client: &ClientCtx, p: &CommitParams) -> Result<CommitPreview, RpcError> {
    Ok(prepare(rt, client, p)?.shown)
}

/// Make the commit that a person looked at. Blocks.
pub(crate) fn commit(rt: &Runtime, client: &ClientCtx, p: &CommitParams) -> Result<CommitDone, RpcError> {
    let message = p.message.trim();
    if message.is_empty() || message.contains('\0') || message.chars().count() > MAX_WORDS {
        return Err(RpcError::invalid_params(format!("a commit needs a message of up to {MAX_WORDS} characters")));
    }
    // From here on nobody else changes the index, so what was staged stays.
    person(client)?;
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    let (own, _) = fs::canonicalize(crate::checkpoint::folder(&m)).ok().and_then(|f| git::place(&f)).ok_or_else(|| RpcError::conflict("this folder is not the top of a Git repository that Stewpot can use"))?;
    let index = take(&own.join("index"))?;
    let Prepared { repo, picked, shown } = prepare(rt, client, p)?;
    if shown.state != p.state {
        return Err(RpcError::conflict("something changed since this was shown; look at it again"));
    }
    if picked.is_empty() {
        return Err(RpcError::conflict("none of these files can be committed"));
    }
    if !shown.warnings.is_empty() && !p.confirmed {
        return Err(RpcError::conflict(format!("this needs a clear yes: {}", shown.warnings.join(" "))));
    }
    // The bytes that were compared, not the files, which may be others by now.
    let mut list = String::new();
    for (i, b) in picked.iter().filter_map(|k| k.bytes.as_ref()).enumerate() {
        let at = repo.tmp.0.join("blobs").join(i.to_string());
        fs::write(&at, b).map_err(failed)?;
        list += &format!("{}\n", at.display());
    }
    let said = if list.is_empty() { vec![] } else { repo.run(&["hash-object", "-w", "--no-filters", "--stdin-paths"], Some(list.into_bytes()), true, &[])? };
    let said = String::from_utf8_lossy(&said).into_owned();
    let mut hashes = said.lines().filter(|h| git::is_hash(h));
    let mut put_in: Vec<u8> = vec![];
    for k in &picked {
        let hash = match &k.bytes {
            Some(_) => hashes.next().ok_or_else(|| failed("Git did not say what it stored"))?.to_string(),
            None => "0".repeat(repo.head.as_ref().map_or(40, String::len)),
        };
        put_in.extend(format!("{} {hash}\t{}\0", k.mode, k.found.path).into_bytes());
    }
    for i in ["index", "theirs"] {
        repo.run(&["update-index", "--no-split-index", "-z", "--index-info"], Some(put_in.clone()), true, &repo.index(i))?;
    }
    let one = |args: &[&str], stdin| -> Result<String, RpcError> {
        let h = String::from_utf8_lossy(&repo.run(args, stdin, true, &[])?).trim().to_string();
        if git::is_hash(&h) { Ok(h) } else { Err(failed("Git gave an answer that is no ID")) }
    };
    let tree = one(&["write-tree"], None)?;
    if let Some(h) = &repo.head {
        // Nothing else may have come along, whatever the names of the files do to each other.
        let said = repo.run(&["diff-tree", "-r", "-z", "--name-only", "--no-renames", h, &tree], None, false, &[])?;
        let other = said.split(|b| *b == 0).filter(|n| !n.is_empty()).any(|n| !picked.iter().any(|k| k.found.path.as_bytes() == n));
        if other {
            return Err(RpcError::conflict("this would change files that were not picked; commit it with Git"));
        }
    }
    let mut args = vec!["commit-tree", &tree, "-F", "-"];
    if let Some(h) = &repo.head {
        args.extend(["-p", h]);
    }
    let commit = one(&args, Some(format!("{message}\n").into_bytes()))?;
    // One place for the branch, and it names what it named when this began.
    let at = repo.common.join(&repo.branch);
    let folder = at.parent().unwrap_or(&repo.common);
    fs::create_dir_all(folder).map_err(failed)?;
    if fs::canonicalize(folder).ok().as_deref() != Some(folder) || at.is_symlink() {
        return Err(RpcError::conflict("a link is in the way of the branch"));
    }
    let branch = take(&at)?;
    let common = Root::open(&repo.common).map_err(failed)?;
    let still = Root::open(&repo.own).ok().and_then(|g| branch_of(&small(&g, "HEAD")?)) == Some(repo.branch.clone()) && commit_of(&common, &repo.branch)? == repo.head;
    if !still {
        return Err(RpcError::conflict("something changed since this was shown; look at it again"));
    }
    put(&branch, &at, format!("{commit}\n").as_bytes()).map_err(failed)?;
    if let Err(e) = fs::read(repo.tmp.0.join("theirs")).and_then(|b| put(&index, &repo.own.join("index"), &b)) {
        tracing::warn!("the commit was made, but the index could not be brought up to date: {e}");
    }
    note(&repo, &commit, message);
    tracing::info!(session = %p.session_id, commit, "the user made a commit");
    Ok(CommitDone { commit, branch: shown.branch })
}

/// Write it down where `git reflog` looks. Only in files that are there.
fn note(repo: &Repo, commit: &str, message: &str) {
    let now = jiff::Zoned::now();
    let zone = now.strftime("%z").to_string();
    let zero = "0".repeat(commit.len());
    let first = message.lines().next().unwrap_or_default();
    let kind = if repo.head.is_some() { "commit" } else { "commit (initial)" };
    let line = format!("{} {commit} {} <{}> {} {zone}\t{kind}: {first}\n", repo.head.as_ref().unwrap_or(&zero), repo.author.0, repo.author.1, now.timestamp().as_second());
    for f in [repo.own.join("logs/HEAD"), repo.common.join("logs").join(&repo.branch)] {
        let plain = fs::symlink_metadata(&f).is_ok_and(|m| m.is_file()) && fs::canonicalize(&f).is_ok_and(|real| real == f);
        if let Ok(mut to) = fs::OpenOptions::new().append(true).open(&f).and_then(|t| if plain { Ok(t) } else { Err(io::ErrorKind::InvalidInput.into()) }) {
            let _ = to.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_stays_in_its_folder() {
        assert_eq!(branch_of("ref: refs/heads/a/b\n").as_deref(), Some("refs/heads/a/b"));
        for bad in ["ref: refs/heads/../../config", "ref: refs/heads//a", "ref: refs/heads/a.lock", "ref: refs/tags/a", "ref: refs/heads/a\nb", "ref: refs/heads/.git", "0123"] {
            assert_eq!(branch_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn files_that_git_would_change_are_left() {
        let a = |k: &str, v: &str| Some(BTreeMap::from([(k.to_string(), v.to_string())]));
        assert!(unfit(a("filter", "lfs").as_ref(), false, b"x").is_some() && unfit(a("ident", "set").as_ref(), false, b"x").is_some());
        assert!(unfit(a("text", "auto").as_ref(), false, b"a\r\n").is_some() && unfit(None, true, b"a\r\n").is_some());
        assert!(unfit(a("text", "auto").as_ref(), true, b"a\n").is_none() && unfit(None, false, b"a\r\n").is_none());
    }
}
