//! The repository a commit goes into, and Git, which never opens it (REV-7, REV-9).
//!
//! Only a file that is not there counts as empty. What cannot be read, is not understood or is unusual is
//! a reason to refuse, before anything is written.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use stewpot_policy::{Matcher, PathPattern, Rule};
use stewpot_protocol::RpcError;

use super::objects;
use crate::copies::git;
use crate::review::failed;
use crate::runtime::Runtime;
use crate::sandbox::{allowlisted_env, run_streams, CommandSpec, NetworkAccess, ResourceLimits, SandboxProfile};
use crate::tree::{Kind, Root};

/// What Git may say in one answer.
const MAX_SAID: usize = 256 << 20;
/// Largest index, or list of packed branches.
const LARGE: u64 = 512 << 20;

/// Something of the user's repository that Stewpot does not go near.
pub(in crate::review) fn odd(why: impl std::fmt::Display) -> RpcError {
    RpcError::conflict(format!("{why}; commit with Git instead"))
}

/// A folder of ours that goes when we do.
pub(in crate::review) struct Temporary(pub PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A lock as Git takes it: a new file next to the one to change, which then takes its place.
pub(in crate::review) struct Lock {
    at: PathBuf,
    file: fs::File,
    ours: bool,
}

impl Lock {
    pub fn take(file: &Path) -> Result<Lock, RpcError> {
        let at = lock_of(file);
        match fs::OpenOptions::new().read(true).write(true).create_new(true).open(&at) {
            Ok(file) => Ok(Lock { at, file, ours: true }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(busy(&at)),
            Err(e) => Err(failed(format!("the repository cannot be changed: {e}"))),
        }
    }

    /// Write all of it down, so that putting it in place cannot fail for want of space.
    pub fn fill(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.file.write_all(bytes)?;
        self.file.sync_all()
    }

    /// Who may read it stays as it was.
    pub fn like(&self, was: &fs::Metadata) -> io::Result<()> {
        self.file.set_permissions(was.permissions())
    }

    pub fn put(mut self, to: &Path) -> io::Result<()> {
        fs::rename(&self.at, to)?;
        // From here on a lock with this name is somebody else's.
        self.ours = false;
        Ok(())
    }

    /// Whether the file at this path is still the one we made.
    fn is_there(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            matches!((self.file.metadata(), fs::symlink_metadata(&self.at)), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
        }
        #[cfg(not(unix))]
        true
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if self.ours && self.is_there() {
            let _ = fs::remove_file(&self.at);
        }
    }
}

fn lock_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

fn busy(lock: &Path) -> RpcError {
    let name = lock.file_name().unwrap_or_default().to_string_lossy();
    RpcError::conflict(format!("another Git command is changing this repository; try again when it is done. If none is running, one was cut short, and its {name} in the Git folder has to be removed"))
}

/// A file of the Git folder. `None` only when there is none.
fn read(root: &Root, rel: &str) -> Result<Option<Vec<u8>>, RpcError> {
    let no = |why: &dyn std::fmt::Display| odd(format!("{rel} in the Git folder cannot be read: {why}"));
    for (n, _) in rel.match_indices('/').chain([(rel.len(), "")]) {
        let last = n == rel.len();
        match root.meta(&rel[..n]).map_err(|e| no(&e))?.map(|m| m.kind) {
            None => return Ok(None),
            Some(Kind::Link) => return Err(no(&"there is a link on the way")),
            Some(Kind::File) if last => {}
            Some(Kind::Dir) if !last => {}
            Some(_) => return Err(no(&"something else is in its place")),
        }
    }
    match root.read(rel, LARGE) {
        Ok(Some((b, _))) => Ok(Some(b)),
        Ok(None) => Err(no(&"it is too large, or keeps changing")),
        Err(e) => Err(no(&e)),
    }
}

/// The branch that is checked out. Git's own rules for names are stricter; these keep it in its folder.
fn branch_of(head: &str) -> Option<String> {
    let b = head.strip_prefix("ref: ")?.trim_end_matches(['\n', '\r']);
    let fine = |p: &str| !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock") && !p.contains("..") && !p.contains(|c: char| c.is_control() || " ~^:?*[\\".contains(c));
    let name = b.strip_prefix("refs/heads/")?;
    (name.split('/').all(fine) && !name.starts_with('-') && b.len() < 1000).then(|| b.to_string())
}

/// Branches and tags that are kept together in one file.
fn packed(common: &Root) -> Result<HashMap<Vec<u8>, String>, RpcError> {
    let mut out = HashMap::new();
    for l in read(common, "packed-refs")?.unwrap_or_default().split(|b| *b == b'\n').filter(|l| !l.is_empty() && !l.starts_with(b"#") && !l.starts_with(b"^")) {
        let (hash, name) = l.iter().position(|b| *b == b' ').map(|n| (&l[..n], &l[n + 1..])).ok_or_else(|| odd("packed-refs in the Git folder is damaged"))?;
        let hash = std::str::from_utf8(hash).ok().filter(|h| git::is_hash(h)).ok_or_else(|| odd("packed-refs in the Git folder is damaged"))?;
        out.insert(name.to_vec(), hash.to_string());
    }
    Ok(out)
}

/// The branch that is checked out, and the commit it names, if there is one. Refuses while something is
/// going on that a commit would disturb.
fn standing(own: &Root, common: &Root) -> Result<(String, Option<String>), RpcError> {
    for (f, what) in [("MERGE_HEAD", "a merge"), ("CHERRY_PICK_HEAD", "a cherry-pick"), ("REVERT_HEAD", "a revert"), ("rebase-merge", "a rebase"), ("rebase-apply", "a rebase"), ("sequencer", "a cherry-pick or revert"), ("BISECT_LOG", "a bisect")] {
        if own.meta(f).map_err(failed)?.is_some() {
            return Err(RpcError::conflict(format!("{what} is going on in this repository; finish it first")));
        }
    }
    let head = read(own, "HEAD")?.ok_or_else(|| odd("the Git folder has no HEAD"))?;
    let branch = std::str::from_utf8(&head).ok().and_then(branch_of).ok_or_else(|| RpcError::conflict("no branch is checked out here, or one with a name that Stewpot does not use; check out a branch first"))?;
    let packed = packed(common)?;
    // They make Git show other objects than the ones that are there.
    let replaced = packed.keys().any(|n| n.starts_with(b"refs/replace/")) || common.meta("refs/replace").map_err(failed)?.is_some() && !common.list("refs/replace").map_err(failed)?.is_empty();
    if replaced || read(common, "info/grafts")?.is_some_and(|g| !g.is_empty()) {
        return Err(odd("this repository replaces objects or parents of commits by others (git replace, grafts)"));
    }
    let is_folder = common.meta(&branch).map_err(failed)?.is_some_and(|m| m.kind == Kind::Dir);
    let loose = if is_folder { None } else { read(common, &branch)? };
    let head = match loose {
        Some(t) => Some(String::from_utf8_lossy(&t).trim().to_string()).filter(|t| git::is_hash(t)).map(Some).ok_or_else(|| odd("the branch names no commit, but something else"))?,
        None => packed.get(branch.as_bytes()).cloned(),
    };
    let was = |root: &Root, log: &str| read(root, log).map(|l| l.is_some_and(|l| !l.is_empty()));
    let had = was(common, &format!("logs/{branch}"))?;
    was(own, "logs/HEAD")?;
    if head.is_none() && (is_folder || had) {
        return Err(odd("the branch had commits, and names none now"));
    }
    Ok((branch, head))
}

/// The settings that count here: the user's, the computer's and the project's, as Git puts them together.
pub(in crate::review) struct Settings(Vec<(String, Option<String>)>);

impl Settings {
    fn parse(said: &[u8]) -> Settings {
        let one = |e: &[u8]| {
            let e = String::from_utf8_lossy(e).into_owned();
            match e.split_once('\n') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (e, None),
            }
        };
        Settings(said.split(|b| *b == 0).filter(|e| !e.is_empty()).map(one).collect())
    }

    /// The last one with this name. A name without a value means yes.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().rfind(|(k, _)| k == key).map(|(_, v)| v.as_deref().unwrap_or("true"))
    }

    pub fn on(&self, key: &str, else_: bool) -> Result<bool, RpcError> {
        match self.get(key).map(str::to_ascii_lowercase).as_deref() {
            None => Ok(else_),
            Some("true" | "yes" | "on" | "1") => Ok(true),
            Some("false" | "no" | "off" | "0" | "") => Ok(false),
            Some(_) => Err(odd(format!("Git's setting {key} is not understood"))),
        }
    }

    /// Those that say how files are compared and written, for a repository of ours.
    fn plain(&self, linked: bool) -> Result<String, RpcError> {
        let (mut version, mut format) = (0, "");
        for (k, v) in self.0.iter().filter_map(|(k, v)| Some((k.strip_prefix("extensions.")?, v.as_deref().unwrap_or("true")))) {
            match (k, v) {
                ("objectformat", "sha256") => (version, format) = (1, "[extensions]\n\tobjectformat = sha256\n"),
                ("objectformat", "sha1") | ("refstorage", "files") => {}
                ("noop" | "preciousobjects" | "partialclone" | "worktreeconfig" | "relativeworktrees", _) => {}
                _ => return Err(odd(format!("the repository uses {k}, which Stewpot does not know how to change"))),
            }
        }
        if !matches!(self.get("core.repositoryformatversion"), None | Some("0" | "1")) {
            return Err(odd("the repository has a newer format than Stewpot knows"));
        }
        if self.get("core.worktree").is_some() || !linked && self.on("core.bare", false)? {
            return Err(odd("the repository's files are kept in another folder than this"));
        }
        let mut out = format!("[core]\n\trepositoryformatversion = {version}\n\tbare = false\n\tcommitgraph = false\n\tfsync = all\n");
        for k in ["filemode", "ignorecase", "precomposeunicode", "symlinks", "trustctime"] {
            if self.get(&format!("core.{k}")).is_some() {
                out += &format!("\t{k} = {}\n", self.on(&format!("core.{k}"), true)?);
            }
        }
        for (k, known) in [("autocrlf", "true yes on 1 false no off 0 input"), ("eol", "lf crlf native"), ("checkstat", "default minimal"), ("logallrefupdates", "true yes on 1 false no off 0 always"), ("sharedrepository", "true yes on 1 false no off 0 umask group all world everybody")] {
            let Some(v) = self.get(&format!("core.{k}")) else { continue };
            let v = v.to_ascii_lowercase();
            if !known.split(' ').any(|w| w == v) && !(k == "sharedrepository" && !v.is_empty() && v.len() < 6 && v.bytes().all(|b| b.is_ascii_digit())) {
                return Err(odd(format!("Git's setting core.{k} is not understood")));
            }
            out += &format!("\t{k} = {v}\n");
        }
        Ok(out + format)
    }

    /// Whether Git is set to sign commits.
    fn signs(&self) -> Result<(), RpcError> {
        match self.on("commit.gpgsign", false)? {
            true => Err(odd("Git is set to sign commits (commit.gpgsign), and Stewpot does not sign: it does not touch your keys")),
            false => Ok(()),
        }
    }

    fn person(&self, who: &str) -> Option<(String, String)> {
        let one = |k: &str| {
            let v = self.get(&format!("{who}.{k}")).or_else(|| self.get(&format!("user.{k}")))?.replace(|c: char| c.is_control() || "<>".contains(c), "");
            Some(v.trim().to_string()).filter(|v| !v.is_empty())
        };
        Some((one("name")?, one("email")?))
    }
}

/// An entry of an index: how the file is there, and its object.
pub(in crate::review) type Entry = (String, String);

/// A line that `git ls-files` says about an index.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::review) struct Line {
    pub name: Vec<u8>,
    /// `H` for a plain one.
    pub flag: char,
    pub entry: Entry,
}

/// A repository to work with.
pub(in crate::review) struct Repo<'r> {
    rt: &'r Runtime,
    pub folder: PathBuf,
    /// The Git folder of this working tree, and the one all of them share.
    pub own: PathBuf,
    pub common: PathBuf,
    /// The one made for this commit.
    pub tmp: Temporary,
    /// Where Git keeps and looks for objects.
    pub store: PathBuf,
    git: PathBuf,
    rules: Vec<Rule>,
    /// `refs/heads/…`, and the commit it names, if there is one.
    pub branch: String,
    pub head: Option<String>,
    pub settings: Settings,
    pub author: (String, String),
    pub committer: (String, String),
    /// Whether IDs are SHA-256.
    pub long: bool,
}

/// A setting, and whose it is.
pub(in crate::review) struct Scoped {
    /// `system`, `global`, `local` or `worktree`.
    pub scope: String,
    /// The file it is in.
    pub file: PathBuf,
    pub key: String,
    /// A name without a value means yes.
    pub value: Option<String>,
}

impl Scoped {
    /// Whether it is one of the project's own settings.
    pub fn is_projects(&self) -> bool {
        self.scope != "system" && self.scope != "global"
    }

    fn parse(said: &[u8]) -> Option<Vec<Scoped>> {
        let words: Vec<&[u8]> = said.strip_suffix(b"\0").unwrap_or(said).split(|b| *b == 0).collect();
        if said.is_empty() {
            return Some(vec![]);
        }
        let one = |w: &[&[u8]]| {
            let [scope, file, entry] = w else { return None };
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            let (key, value) = match entry.iter().position(|b| *b == b'\n') {
                Some(n) => (text(&entry[..n]), Some(text(&entry[n + 1..]))),
                None => (text(entry), None),
            };
            Some(Scoped { scope: text(scope), file: text(file).trim_start_matches("file:").into(), key, value })
        };
        words.chunks(3).map(one).collect()
    }
}

/// Git, found where the user's programs are and never in the project.
fn program(folder: &Path) -> Option<PathBuf> {
    let name = format!("git{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?).filter(|d| d.is_absolute()).filter_map(|d| fs::canonicalize(&d).ok().map(|real| (d, real))).find(|(d, real)| !real.starts_with(folder) && d.join(&name).is_file()).map(|(d, _)| d.join(&name))
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(not(unix))]
fn link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

impl<'r> Repo<'r> {
    /// `commits`: to make a commit in it, which also needs to know who that is by.
    pub fn open(rt: &'r Runtime, folder: &Path, rules: Vec<Rule>, commits: bool) -> Result<Repo<'r>, RpcError> {
        if cfg!(not(unix)) {
            return Err(odd("Stewpot cannot commit on this system yet"));
        }
        let folder = fs::canonicalize(folder).map_err(failed)?;
        let (own, common) = place(&folder)?;
        let closed = |p: &Path| rules.iter().any(|r| matches!(&r.matcher, Matcher::Path(x) | Matcher::Read(x) if x.matches(&crate::paths::to_policy_path(p))));
        if closed(&own) || closed(&common) || closed(&common.join("objects")) {
            return Err(RpcError::forbidden("a deny rule closes the Git data of this folder"));
        }
        let git = program(&folder).ok_or_else(|| failed("Git is not installed, or not where programs are looked for"))?;
        let tmp = rt.cfg.scratch_dir.join(crate::ids::new_id("commit"));
        crate::confine::make_private(&tmp).map_err(failed)?;
        let tmp = Temporary(fs::canonicalize(&tmp).map_err(failed)?);
        for d in ["objects", "refs", "info", "blobs"] {
            fs::create_dir(tmp.0.join(d)).map_err(failed)?;
        }
        let store = common.join("objects");
        let mut repo = Repo { rt, folder, own, common, tmp, store, git, rules, branch: String::new(), head: None, settings: Settings(vec![]), author: Default::default(), committer: Default::default(), long: false };
        repo.settings = repo.all_settings()?;
        if commits {
            repo.settings.signs()?;
        }
        let mut config = repo.settings.plain(repo.own != repo.common)?;
        repo.long = config.contains("objectformat = sha256");
        let (g, c) = repo.roots()?;
        (repo.branch, repo.head) = standing(&g, &c)?;
        if repo.head.as_ref().is_some_and(|h| h.len() != if repo.long { 64 } else { 40 }) {
            return Err(odd("the branch names no commit, but something else"));
        }
        for f in ["attributes", "exclude"] {
            if let Some(b) = read(&c, &format!("info/{f}"))? {
                fs::write(repo.tmp.0.join("info").join(f), b).map_err(failed)?;
            }
        }
        config += "[core]\n";
        for (k, usual) in [("attributesfile", "attributes"), ("excludesfile", "ignore")] {
            let Some(at) = repo.users_file(k, usual)? else { continue };
            config += &format!("\t{k} = \"{}\"\n", at.replace('\\', "\\\\").replace('"', "\\\""));
        }
        fs::write(repo.tmp.0.join("config"), config).map_err(failed)?;
        fs::write(repo.tmp.0.join("HEAD"), format!("ref: {}\n", repo.branch)).map_err(failed)?;
        if !commits {
            return Ok(repo);
        }
        let (Some(author), Some(committer)) = (repo.settings.person("author"), repo.settings.person("committer")) else {
            return Err(RpcError::conflict("Git does not know who you are; set user.name and user.email with `git config --global` first"));
        };
        (repo.author, repo.committer) = (author, committer);
        Ok(repo)
    }

    fn roots(&self) -> Result<(Root, Root), RpcError> {
        Ok((Root::open(&self.own).map_err(failed)?, Root::open(&self.common).map_err(failed)?))
    }

    /// Whether the branch is where it was when this began, and nobody is about to move it.
    pub fn unmoved(&self) -> Result<bool, RpcError> {
        let (g, c) = self.roots()?;
        for at in [self.own.join("HEAD"), self.common.join(&self.branch)] {
            let lock = lock_of(&at);
            if fs::symlink_metadata(&lock).is_ok() {
                return Err(busy(&lock));
            }
        }
        Ok(standing(&g, &c)? == (self.branch.clone(), self.head.clone()))
    }

    pub fn is_at(&self, commit: &str) -> bool {
        self.roots().and_then(|(g, c)| standing(&g, &c)).is_ok_and(|(b, h)| b == self.branch && h.as_deref() == Some(commit))
    }

    /// Where Git looks for the user's own settings.
    pub fn home(&self) -> Vec<(&'static str, Option<String>)> {
        let home = &self.rt.cfg.home;
        let mut out = vec![("HOME", Some(home.display().to_string())), ("GIT_CONFIG_GLOBAL", None), ("GIT_CONFIG_NOSYSTEM", None)];
        // Said for this user, not for another home folder.
        if dirs::home_dir().as_ref() == Some(home) {
            for k in ["XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_NOSYSTEM"] {
                out.extend(std::env::var(k).ok().map(|v| (k, Some(v))));
            }
        }
        out
    }

    /// Git reads its settings with the project's repository in view, as some count only there. This one
    /// command runs nothing that a repository names.
    fn all_settings(&self) -> Result<Settings, RpcError> {
        let mut env = self.home();
        env.extend([("GIT_DIR", Some(self.own.display().to_string())), ("GIT_INDEX_FILE", None), ("GIT_OBJECT_DIRECTORY", None)]);
        // Of a repository with a format that is new to it, Git leaves out the settings without a word. So
        // the file comes first by itself.
        let file = self.common.join("config");
        let mut out = match read(&self.roots()?.1, "config")? {
            Some(_) => Settings::parse(&self.run(&["config", "--file", &file.display().to_string(), "--list", "-z"], None, &[], &env)?),
            None => Settings(vec![]),
        };
        out.0.extend(Settings::parse(&self.run(&["config", "--includes", "--list", "-z"], None, &[], &env)?).0);
        Ok(out)
    }

    /// A file of patterns that the user keeps for all repositories.
    fn users_file(&self, key: &str, usual: &str) -> Result<Option<String>, RpcError> {
        let home = &self.rt.cfg.home;
        let at = match self.settings.get(&format!("core.{key}")) {
            Some("") => return Ok(None),
            Some(p) => match p.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None if Path::new(p).is_absolute() => p.into(),
                None => return Err(odd(format!("Git's setting core.{key} names a file in a way that Stewpot does not know"))),
            },
            None => {
                let xdg = self.home().into_iter().find(|(k, _)| *k == "XDG_CONFIG_HOME").and_then(|(_, v)| v).filter(|v| !v.is_empty());
                xdg.map_or_else(|| home.join(".config"), PathBuf::from).join("git").join(usual)
            }
        };
        // Git would go on without it, and say so only to a terminal.
        match fs::metadata(&at) {
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(None),
            Ok(m) if m.is_file() && fs::File::open(&at).is_ok() => {}
            _ => return Err(odd(format!("the file that Git's core.{key} names cannot be read"))),
        }
        at.to_str().filter(|p| !p.contains(char::is_control)).map(|p| Some(p.to_string())).ok_or_else(|| odd(format!("the file that Git's core.{key} names cannot be read")))
    }

    /// Run Git in the new repository, and give back what it said. `write`: where else it may write.
    pub fn run(&self, args: &[&str], stdin: Option<Vec<u8>>, write: &[PathBuf], more: &[(&'static str, Option<String>)]) -> Result<Vec<u8>, RpcError> {
        self.ask(args, stdin, write, more, &[0])
    }

    fn ask(&self, args: &[&str], stdin: Option<Vec<u8>>, write: &[PathBuf], more: &[(&'static str, Option<String>)], fine: &[i32]) -> Result<Vec<u8>, RpcError> {
        let tmp = &self.tmp.0;
        // Nothing of ours that Git listens to goes along.
        let mut env = allowlisted_env(&[]);
        let shown = |p: &Path| p.display().to_string();
        for k in ["HOME", "TMPDIR", "TMP", "TEMP"] {
            env.insert(k.into(), shown(tmp));
        }
        let set = [
            ("LC_ALL", "C".into()),
            ("GIT_DIR", shown(tmp)),
            ("GIT_WORK_TREE", shown(&self.folder)),
            ("GIT_OBJECT_DIRECTORY", shown(&self.store)),
            ("GIT_INDEX_FILE", shown(&tmp.join("index"))),
            ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_LITERAL_PATHSPECS", "1".into()),
            ("GIT_NO_REPLACE_OBJECTS", "1".into()),
            ("GIT_NO_LAZY_FETCH", "1".into()),
            ("GIT_ALLOW_PROTOCOL", String::new()),
            ("GIT_TERMINAL_PROMPT", "0".into()),
            ("GIT_OPTIONAL_LOCKS", "0".into()),
            ("GIT_AUTHOR_NAME", self.author.0.clone()),
            ("GIT_AUTHOR_EMAIL", self.author.1.clone()),
            ("GIT_COMMITTER_NAME", self.committer.0.clone()),
            ("GIT_COMMITTER_EMAIL", self.committer.1.clone()),
        ];
        env.extend(set.into_iter().map(|(k, v)| (k.to_string(), v)));
        for (k, v) in more {
            match v {
                Some(v) => env.insert(k.to_string(), v.clone()),
                None => env.remove(*k),
            };
        }
        let under = |r: &Rule| match &r.matcher {
            Matcher::Path(PathPattern::Under(d) | PathPattern::Exact(d)) | Matcher::Read(PathPattern::Under(d) | PathPattern::Exact(d)) => Some(PathBuf::from(d)),
            _ => None,
        };
        let profile = SandboxProfile {
            read_roots: vec![],
            write_roots: [tmp.clone()].into_iter().chain(write.iter().cloned()).collect(),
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
        if !r.status.is_some_and(|s| fine.contains(&s)) || out.len() > MAX_SAID {
            let said: String = String::from_utf8_lossy(&err).trim().chars().take(300).collect();
            let why = if out.len() > MAX_SAID { "it is too much".into() } else if r.timed_out { "it took too long".into() } else if said.is_empty() { "it failed".into() } else { said };
            return Err(failed(format!("Git could not do this ({}): {why}", args[0])));
        }
        Ok(out)
    }

    /// Our copy of the project's index.
    pub fn theirs(&self) -> [(&'static str, Option<String>); 1] {
        [("GIT_INDEX_FILE", Some(self.tmp.0.join("theirs").display().to_string()))]
    }

    /// Bring the project's index over. It may be split in two. Git tells by its time which files to look at
    /// again, as they changed when it was written, so the copy keeps it.
    pub fn borrow_index(&self) -> Result<(), RpcError> {
        let own = self.roots()?.0;
        let bring = |name: &str, to: &str| -> Result<bool, RpcError> {
            let time = |own: &Path| fs::symlink_metadata(own.join(name)).and_then(|m| m.modified()).ok();
            let before = time(&self.own);
            let Some(b) = read(&own, name)? else { return Ok(false) };
            if before.is_none() || time(&self.own) != before {
                return Err(RpcError::conflict("the index changed just now; try again"));
            }
            let mut f = fs::File::create(self.tmp.0.join(to)).map_err(failed)?;
            f.write_all(&b).map_err(failed)?;
            before.map_or(Ok(()), |t| f.set_modified(t)).map_err(failed)?;
            Ok(true)
        };
        for (name, _) in own.list("").map_err(failed)? {
            let Some(name) = name.filter(|n| n.starts_with("sharedindex.")) else { continue };
            bring(&name, &name)?;
        }
        if !bring("index", "theirs")? && self.head.is_some() {
            return Err(odd("the index is not there, so everything counts as removed; `git reset` makes a new one"));
        }
        Ok(())
    }

    /// All entries of that copy.
    pub fn lines(&self) -> Result<Vec<Line>, RpcError> {
        if fs::symlink_metadata(self.tmp.0.join("theirs")).is_err() {
            return Ok(vec![]);
        }
        let said = self.run(&["ls-files", "-s", "-v", "-z"], None, &[], &self.theirs())?;
        let mut out = vec![];
        for e in said.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            // `flag mode hash stage\tname`
            let line = e.iter().position(|b| *b == b'\t').and_then(|n| Some((std::str::from_utf8(&e[..n]).ok()?, &e[n + 1..])));
            let parts = line.map(|(about, name)| (about.split(' ').collect::<Vec<_>>(), name));
            let Some((&[flag, mode, hash, stage], name)) = parts.as_ref().map(|(p, n)| (&p[..], n)).and_then(|(p, n)| Some((<&[&str; 4]>::try_from(p).ok()?, n))) else {
                return Err(odd("Git's answer about the index is not understood"));
            };
            if stage != "0" {
                return Err(RpcError::conflict("there are files with a conflict from a merge; resolve them first"));
            }
            out.push(Line { name: name.to_vec(), flag: flag.chars().next().unwrap_or('?'), entry: (mode.into(), hash.into()) });
        }
        Ok(out)
    }

    /// Objects of one kind by their ID. Each is hashed again.
    pub fn objects(&self, kind: &str, ids: &[&str]) -> Result<HashMap<String, Vec<u8>>, RpcError> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let said = self.run(&["cat-file", "--batch"], Some((ids.join("\n") + "\n").into_bytes()), &[], &[])?;
        let (mut out, mut at) = (HashMap::new(), &said[..]);
        for id in ids {
            let end = at.iter().position(|b| *b == b'\n').ok_or_else(|| failed("Git's answer was cut off"))?;
            let line = String::from_utf8_lossy(&at[..end]).into_owned();
            let w: Vec<&str> = line.split(' ').collect();
            let (is, size) = match w[..] {
                [name, is, size] if name == *id => (is, size.parse::<usize>().map_err(failed)?),
                _ => return Err(odd(format!("the {kind} {id} is not in this repository, or is damaged; `git fsck` tells more"))),
            };
            let content = at.get(end + 1..).and_then(|a| a.get(..size)).ok_or_else(|| failed("Git's answer was cut off"))?;
            if is != kind || objects::id(kind, content, self.long) != *id {
                return Err(RpcError::conflict(format!("the {kind} {id} in this repository is not what its ID says, so somebody may have changed what earlier commits hold; do not commit or push here before `git fsck` finds nothing")));
            }
            out.insert(id.to_string(), content.to_vec());
            at = at.get(end + 1 + size + 1..).unwrap_or_default();
        }
        Ok(out)
    }

    /// Store objects, and read them back: Git leaves what is there already as it is.
    pub fn store(&self, kind: &str, all: &[(String, Vec<u8>)]) -> Result<(), RpcError> {
        if all.is_empty() {
            return Ok(());
        }
        let mut list = String::new();
        for (id, b) in all {
            let at = self.tmp.0.join("blobs").join(id);
            fs::write(&at, b).map_err(failed)?;
            list += &format!("{}\n", at.display());
        }
        self.run(&["hash-object", "-t", kind, "-w", "--no-filters", "--stdin-paths"], Some(list.into_bytes()), &[self.common.join("objects")], &[])?;
        self.objects(kind, &all.iter().map(|o| o.0.as_str()).collect::<Vec<_>>()).map(|_| ())
    }

    /// The files, of these, that Git would pass through a program.
    pub fn filtered(&self, files: &[&str]) -> Result<HashSet<String>, RpcError> {
        if files.is_empty() {
            return Ok(Default::default());
        }
        let said = self.run(&["check-attr", "-z", "--stdin", "filter"], Some(nul(files)), &[], &self.theirs())?;
        let words: Vec<String> = said.split(|b| *b == 0).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
        Ok(words.chunks(3).filter(|w| w.len() == 3 && !["unspecified", "unset"].contains(&&*w[2])).map(|w| w[0].clone()).collect())
    }

    /// The files, of these, that Git would not add without being told to.
    pub fn ignored(&self, files: &[&str]) -> Result<HashSet<String>, RpcError> {
        if files.is_empty() {
            return Ok(Default::default());
        }
        // This command knows no literal names, and one could begin with a colon.
        let names: Vec<String> = files.iter().map(|f| format!("./{f}")).collect();
        let mut env = self.theirs().to_vec();
        env.push(("GIT_LITERAL_PATHSPECS", None));
        let said = self.ask(&["check-ignore", "-z", "--stdin"], Some(nul(&names.iter().map(String::as_str).collect::<Vec<_>>())), &[], &env, &[0, 1])?;
        Ok(said.split(|b| *b == 0).filter_map(|w| String::from_utf8_lossy(w).strip_prefix("./").map(String::from)).collect())
    }

    /// The IDs these files would get from `git add`, after line ends and the like, but without filters.
    pub fn added(&self, files: &[&str]) -> Result<HashMap<String, String>, RpcError> {
        if files.is_empty() {
            return Ok(Default::default());
        }
        let quoted = |f: &str| {
            let one = |c: char| match c {
                '"' | '\\' => format!("\\{c}"),
                c if c.is_ascii_control() => format!("\\{:03o}", c as u32),
                c => c.to_string(),
            };
            format!("\"{}\"\n", f.chars().map(one).collect::<String>())
        };
        let list: String = files.iter().map(|f| quoted(f)).collect();
        let said = self.run(&["hash-object", "--stdin-paths"], Some(list.into_bytes()), &[], &self.theirs())?;
        let ids: Vec<String> = String::from_utf8_lossy(&said).lines().map(String::from).collect();
        if ids.len() != files.len() {
            return Err(failed("Git's answer was cut off"));
        }
        Ok(files.iter().map(|f| f.to_string()).zip(ids).collect())
    }

    /// Let Git move the branch, with its own locks and logs, if it is where it was. It sees the project's
    /// branches from the repository of ours, so no hook of the project's runs.
    pub fn move_to(&self, commit: &str, message: &str) -> Result<(), RpcError> {
        let (tmp, c) = (&self.tmp.0, &self.common);
        let logs = [self.own.join("logs"), c.join("logs/refs")];
        if self.settings.get("core.logallrefupdates").map(str::to_ascii_lowercase) == Some("always".into()) || self.settings.on("core.logallrefupdates", true)? {
            logs.iter().try_for_each(fs::create_dir_all).map_err(failed)?;
        }
        let there = |p: &Path| p.is_dir();
        fs::remove_dir(tmp.join("refs")).and_then(|()| link(&c.join("refs"), &tmp.join("refs"))).map_err(failed)?;
        fs::create_dir(tmp.join("logs")).map_err(failed)?;
        if there(&logs[0]) {
            link(&logs[0].join("HEAD"), &tmp.join("logs/HEAD")).map_err(failed)?;
        }
        if there(&logs[1]) {
            link(&logs[1], &tmp.join("logs/refs")).map_err(failed)?;
        }
        if fs::symlink_metadata(c.join("packed-refs")).is_ok() {
            link(&c.join("packed-refs"), &tmp.join("packed-refs")).map_err(failed)?;
        }
        let zero = "0".repeat(commit.len());
        let kind = if self.head.is_some() { "commit" } else { "commit (initial)" };
        let first = message.lines().next().unwrap_or_default();
        let write: Vec<PathBuf> = [c.join("refs"), logs[0].clone(), logs[1].clone()].into_iter().filter(|p| there(p)).collect();
        self.run(&["update-ref", "-m", &format!("{kind}: {first}"), "HEAD", commit, self.head.as_deref().unwrap_or(&zero)], None, &write, &[]).map(|_| ())
    }

    /// How the person can share it, seen with what the project's settings do to that.
    pub fn by_hand(&self, branch: &str) -> Share {
        if self.settings.get("remote.origin.url").is_none() {
            return Share::default();
        }
        let all = self.scoped(&self.own).ok();
        // Git at the terminal would read it too.
        if let Some(f) = all.as_ref().and_then(|a| self.users_in_reach(a)) {
            return Share { careful: Some(format!("Stewpot shows no command to push: {}.", in_reach(&f))), ..Default::default() };
        }
        let project = all.map(projects);
        let mut share = by_hand(&self.settings, project.as_ref(), branch, self.default_branch().as_deref());
        if !share.commands.is_empty() && fs::symlink_metadata(self.common.join("hooks/pre-push")).is_ok() {
            share.careful = Some("Git runs the hook .git/hooks/pre-push when you push. An agent can have written it, so look at it first.".into());
        }
        share
    }

    /// All settings as Git sees them from a repository, with whose they are. Runs nothing that they name.
    pub fn scoped(&self, from: &Path) -> Result<Vec<Scoped>, RpcError> {
        let mut env = self.home();
        env.extend([("GIT_DIR", Some(from.display().to_string())), ("GIT_INDEX_FILE", None), ("GIT_OBJECT_DIRECTORY", None)]);
        let said = self.run(&["config", "--includes", "--list", "-z", "--show-scope", "--show-origin"], None, &[], &env)?;
        Scoped::parse(&said).ok_or_else(|| odd("Git does not tell which settings are those of the project"))
    }

    /// Where an agent can write: the project with its repository, scratchpads and copies.
    pub fn agents_places(&self) -> Vec<PathBuf> {
        [&self.folder, &self.own, &self.common, &self.rt.cfg.scratch_dir, &self.rt.cfg.copies_dir].map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone())).to_vec()
    }

    /// A file of the user's or the computer's settings that an agent can write, whatever is in it now: it
    /// can have more in it a moment later. `all` is what Git reads, with what it includes. A file that is
    /// not there, or not included at the moment, counts as well.
    pub fn users_in_reach(&self, all: &[Scoped]) -> Option<PathBuf> {
        let home = &self.rt.cfg.home;
        let env: HashMap<_, _> = self.home().into_iter().filter_map(|(k, v)| Some((k, PathBuf::from(v.filter(|v| !v.is_empty())?)))).collect();
        let config = env.get("XDG_CONFIG_HOME").cloned().unwrap_or_else(|| home.join(".config"));
        let mut files = vec![home.join(".gitconfig"), config.join("git/config")];
        files.extend(["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"].iter().filter_map(|k| env.get(k).cloned()));
        // With nothing in it, the computer's own is not in `all`. Older versions of Git do not tell where it is.
        if let Ok(said) = self.run(&["var", "GIT_CONFIG_SYSTEM"], None, &[], &self.home()) {
            files.extend(String::from_utf8_lossy(&said).lines().map(PathBuf::from));
        }
        for s in all.iter().filter(|s| !s.is_projects()) {
            files.push(s.file.clone());
            if s.key == "include.path" || s.key.starts_with("includeif.") && s.key.ends_with(".path") {
                let to = s.value.as_deref().unwrap_or_default();
                files.push(to.strip_prefix("~/").map_or_else(|| s.file.parent().unwrap_or(home).join(to), |t| home.join(t)));
            }
        }
        let places = self.agents_places();
        files.into_iter().find(|f| passes(f, &places))
    }

    /// The address of the remote origin, unless the project's own settings bend what a push does.
    pub fn origin(&self, all: Vec<Scoped>) -> Result<String, String> {
        let project = projects(all);
        origin(&self.settings, Some(&project)).map(String::from)
    }

    /// The branch that others start from, as far as the repository knows.
    pub fn default_branch(&self) -> Option<String> {
        let t = read(&self.roots().ok()?.1, "refs/remotes/origin/HEAD").ok()??;
        Some(std::str::from_utf8(&t).ok()?.trim().strip_prefix("ref: refs/remotes/origin/")?.to_string())
    }

    /// Something in a folder above the file makes it part of another repository.
    pub fn in_another(&self, path: &str) -> bool {
        objects::above(path).any(|d| fs::symlink_metadata(self.folder.join(d).join(".git")).is_ok())
    }
}

/// Whether one of these places decides what is at a path: it is there, or a link on the way to it is.
pub(in crate::review) fn passes(path: &Path, places: &[PathBuf]) -> bool {
    let (mut at, mut links) = (PathBuf::new(), 0);
    let mut rest: Vec<std::ffi::OsString> = path.components().rev().map(|c| c.as_os_str().into()).collect();
    while let Some(c) = rest.pop() {
        let next = if c == ".." { at.parent().unwrap_or(&at).to_path_buf() } else { at.join(&c) };
        match fs::read_link(&next) {
            Ok(to) => {
                links += 1;
                if links > 40 {
                    return true;
                }
                rest.extend(to.components().rev().map(|c| std::ffi::OsString::from(c.as_os_str())));
            }
            // In the letter case that the disk has.
            Err(_) => at = fs::canonicalize(&next).unwrap_or(next),
        }
        if places.iter().any(|p| at.starts_with(p)) {
            return true;
        }
    }
    false
}

/// Said about such a file.
pub(in crate::review) fn in_reach(file: &Path) -> String {
    format!("your own Git settings are, or can be, in {}, where an agent can write", stewpot_protocol::file_shown(&file.display().to_string()))
}

fn nul(files: &[&str]) -> Vec<u8> {
    files.iter().flat_map(|f| f.bytes().chain([0])).collect()
}

/// The Git folder of a working tree and the one it shares.
pub(in crate::review) fn place(folder: &Path) -> Result<(PathBuf, PathBuf), RpcError> {
    git::place(folder).ok_or_else(|| RpcError::conflict("this folder is not the top of a Git repository that Stewpot can use"))
}

/// How the person can share the commit.
#[derive(Debug, Default, PartialEq)]
pub(in crate::review) struct Share {
    pub commands: Vec<String>,
    pub to: Option<String>,
    pub careful: Option<String>,
}

/// Where an address leads, without a sign-in that is in it. `None`: Git would start a program for it, or
/// it is not one of the usual kinds.
fn leads_to(url: &str) -> Option<String> {
    let rest = ["https://", "http://", "ssh://"].iter().find_map(|s| url.strip_prefix(s));
    let rest = match rest {
        Some(r) => r,
        // As in git@example.org:a/b.git
        None => Some(url).filter(|u| !u.contains("://") && !u.contains("::") && u.split_once(':').is_some_and(|(h, _)| h.len() > 1 && !h.contains('/')))?,
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let fine = |c: char| c.is_ascii_graphic();
    (host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[') && path.chars().all(fine) && host.chars().all(fine)).then(|| format!("{host}{path}"))
}

/// A setting of the project that has a push run a program, or go elsewhere than its address says.
fn bends_a_push(key: &str, value: &str) -> bool {
    let k = key.to_ascii_lowercase();
    if let Some(k) = k.strip_prefix("remote.origin.") {
        return !(matches!(k, "url" | "fetch" | "prune" | "tagopt") || k == "gh-resolved" && value == "base");
    }
    ["core.sshcommand", "core.gitproxy", "core.askpass", "core.hookspath", "remote.pushdefault"].contains(&k.as_str())
        || ["credential.", "url.", "http.", "ssh.", "protocol.", "push.", "hook."].iter().any(|g| k.starts_with(g))
}

/// The project's own settings.
fn projects(all: Vec<Scoped>) -> Settings {
    Settings(all.into_iter().filter(Scoped::is_projects).map(|s| (s.key, s.value)).collect())
}

/// A branch with a name that means the same to a shell, to Git and to a reader.
pub(in crate::review) fn plain_name(b: &str) -> bool {
    b.starts_with(char::is_alphanumeric) && b.chars().all(|c| c.is_alphanumeric() || c.is_ascii_graphic()) && branch_of(&format!("ref: refs/heads/{b}")).is_some()
}

/// Branches that others start from, by their usual names.
pub(in crate::review) fn is_usual(settings: &Settings, branch: &str) -> bool {
    [settings.get("init.defaultbranch").unwrap_or("main"), "main", "master", "trunk"].contains(&branch)
}

/// The address of the remote origin, or why nobody should push there. `project` are its own settings.
fn origin<'s>(settings: &'s Settings, project: Option<&Settings>) -> Result<&'s str, String> {
    let url = settings.get("remote.origin.url").ok_or("there is no remote called origin")?;
    let Some(project) = project else { return Err("Git does not tell which settings are those of the project".into()) };
    if let Some((k, _)) = project.0.iter().find(|(k, v)| bends_a_push(k, v.as_deref().unwrap_or("true"))) {
        return Err(format!("the project's own settings have {}, which can run a program or send it elsewhere", stewpot_protocol::file_shown(k)));
    }
    if project.0.iter().filter(|(k, _)| k == "remote.origin.url").count() > 1 {
        return Err("the remote origin has more than one address".into());
    }
    Ok(url)
}

/// What the person can run to share the commit. Nothing for a branch that others start from, or for one
/// with a name that could mean more to a shell, to Git or to a reader. `project` are its own settings,
/// which an agent can have written: `None` when Git cannot tell them.
fn by_hand(settings: &Settings, project: Option<&Settings>, branch: &str, default: Option<&str>) -> Share {
    if settings.get("remote.origin.url").is_none() || is_usual(settings, branch) || default == Some(branch) || !plain_name(branch) {
        return Share::default();
    }
    let no = |why: String| Share { careful: Some(format!("Stewpot shows no command to push: {why}. Look at the settings with `git config --list --show-origin` first.")), ..Default::default() };
    let url = match origin(settings, project) {
        Ok(u) => u,
        Err(why) => return no(why),
    };
    let Some(to) = leads_to(url) else { return no("the address of the remote origin is not a usual one".into()) };
    let mut out = vec![format!("git push -u origin {}", quoted(branch))];
    // `gh` knows no other kind of server.
    if to.to_ascii_lowercase().contains("github") {
        let base = default.filter(|d| plain_name(d)).map(|d| format!(" --base {}", quoted(d))).unwrap_or_default();
        out.push(format!("gh pr create{base} --head {} --fill", quoted(branch)));
    }
    Share { commands: out, to: Some(to), careful: None }
}

/// One word for a shell.
fn quoted(w: &str) -> String {
    match w.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        true => w.into(),
        false => format!("'{}'", w.replace('\'', r"'\''")),
    }
}

/// Everything in an index, to look for what a new file would push out of it.
pub(in crate::review) struct Names<'l> {
    all: std::collections::BTreeSet<&'l [u8]>,
    /// Folders and files in lower case, where the file system knows no other.
    folded: BTreeMap<String, String>,
}

impl<'l> Names<'l> {
    /// `gone` go in the same commit.
    pub fn new(lines: &'l [Line], gone: &HashSet<&str>, any_case: bool) -> Names<'l> {
        let all: std::collections::BTreeSet<&[u8]> = lines.iter().map(|l| &l.name[..]).filter(|n| !std::str::from_utf8(n).is_ok_and(|n| gone.contains(n))).collect();
        let mut folded = BTreeMap::new();
        for n in all.iter().filter(|_| any_case).filter_map(|n| std::str::from_utf8(n).ok()) {
            for p in objects::above(n).chain([n]) {
                folded.insert(p.to_lowercase(), p.to_string());
            }
        }
        Names { all, folded }
    }

    /// Why a file cannot get this name.
    pub fn clash(&self, path: &str) -> Option<String> {
        let below = format!("{path}/").into_bytes();
        let in_it = self.all.range(&below[..]..).next().filter(|n| n.starts_with(&below)).copied();
        let on_the_way = objects::above(path).map(str::as_bytes).find(|a| self.all.contains(a));
        if let Some(n) = in_it.or(on_the_way) {
            return Some(format!("in its place the index has {}, which was not picked", stewpot_protocol::file_shown(&String::from_utf8_lossy(n))));
        }
        let other = |p: &str| self.folded.get(&p.to_lowercase()).is_some_and(|n| n != p);
        (!self.all.contains(path.as_bytes()) && objects::above(path).chain([path]).any(other)).then(|| "Git knows this name with other upper and lower case letters; rename it with `git mv`".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_stays_in_its_folder() {
        assert_eq!(branch_of("ref: refs/heads/a/b\n").as_deref(), Some("refs/heads/a/b"));
        for bad in ["ref: refs/heads/../../config", "ref: refs/heads//a", "ref: refs/heads/a.lock", "ref: refs/tags/a", "ref: refs/heads/a\nb", "ref: refs/heads/.git", "ref: refs/heads/-f", "0123"] {
            assert_eq!(branch_of(bad), None, "{bad}");
        }
    }

    /// The lock of a Git that came after us stays (REV-9).
    #[cfg(unix)]
    #[test]
    fn a_lock_of_somebody_else_stays() {
        let d = tempfile::tempdir().unwrap();
        let (file, lock) = (d.path().join("index"), d.path().join("index.lock"));
        let mut l = Lock::take(&file).unwrap();
        assert!(Lock::take(&file).is_err_and(|e| e.message.contains("index.lock")));
        l.fill(b"longer").unwrap();
        l.fill(b"new").unwrap();
        l.put(&file).unwrap();
        assert_eq!((fs::read(&file).unwrap(), lock.exists()), (b"new".to_vec(), false));
        // Somebody removed ours by hand, and another took its place.
        let l = Lock::take(&file).unwrap();
        fs::remove_file(&lock).unwrap();
        fs::write(d.path().join("other"), "theirs").unwrap();
        fs::rename(d.path().join("other"), &lock).unwrap();
        drop(l);
        assert_eq!(fs::read(&lock).unwrap(), b"theirs");
        fs::remove_file(&lock).unwrap();
        drop(Lock::take(&file).unwrap());
        assert!(!lock.exists());
    }

    #[test]
    fn commands_to_copy_are_words_and_nothing_more() {
        let s = |url: &str| Settings(vec![("remote.origin.url".into(), Some(url.into()))]);
        let show = |s: &Settings, branch: &str, default| by_hand(s, Some(s), branch, default).commands;
        let hub = s("git@github.com:a/b.git");
        assert_eq!(show(&hub, "fix/a-1", Some("main")), ["git push -u origin fix/a-1", "gh pr create --base main --head fix/a-1 --fill"]);
        assert_eq!(show(&hub, "a'b;$(x)", None), [r"git push -u origin 'a'\''b;$(x)'", r"gh pr create --head 'a'\''b;$(x)' --fill"]);
        assert_eq!(show(&s("https://git.example.org/a"), "x", Some("main")).len(), 1);
        // The default branch, known or likely, and what Git would read as an option or as force. The
        // repository can name another one as the default.
        for (branch, default) in [("dev", Some("dev")), ("main", None), ("main", Some("dev")), ("master", None), ("-f", None), ("+x", None), ("a\u{202e}b", None)] {
            assert_eq!(by_hand(&hub, Some(&hub), branch, default), Share::default(), "{branch}");
        }
        assert_eq!(by_hand(&Settings(vec![]), None, "x", None), Share::default());
    }

    #[test]
    fn a_project_does_not_choose_what_a_push_runs() {
        let hub = ("remote.origin.url".to_string(), Some("https://me:secret@github.com/a/b.git".to_string()));
        let with = |k: &str, v: &str| Settings(vec![hub.clone(), (k.into(), Some(v.into()))]);
        let share = |s: &Settings| by_hand(s, Some(s), "x", None);
        let fine = share(&with("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"));
        assert_eq!((fine.commands.len(), fine.to.as_deref(), &fine.careful), (2, Some("github.com/a/b.git"), &None), "without the sign-in");
        for (k, v) in [("remote.origin.pushurl", "https://x.test/a"), ("remote.origin.receivepack", "evil"), ("remote.origin.gh-resolved", "x/y"), ("core.sshcommand", "evil"), ("core.hookspath", "h"), ("credential.helper", "!evil"), ("url.https://x.test/.pushinsteadof", "https://github.com/"), ("http.proxy", "x.test"), ("remote.origin.url", "https://x.test/a")] {
            let s = with(k, v);
            let no = share(&s);
            assert!(no.commands.is_empty() && no.to.is_none() && no.careful.is_some(), "{k}: {no:?}");
        }
        // The same in the user's own settings is the user's choice.
        assert_eq!(by_hand(&with("core.sshcommand", "mine"), Some(&Settings(vec![hub.clone()])), "x", None).commands.len(), 2);
        assert!(by_hand(&Settings(vec![hub.clone()]), None, "x", None).careful.is_some());
        for url in ["ext::sh -c evil", "/tmp/evil", "file:///tmp/evil", "ssh://-oProxyCommand=evil/x", "c:/x", "fd::3", "git@h\u{202e}:x"] {
            assert_eq!(leads_to(url), None, "{url}");
        }
        assert_eq!(leads_to("git@github.com:a/b.git").as_deref(), Some("github.com:a/b.git"));
    }

    #[test]
    fn settings_that_are_not_understood_are_refused() {
        let s = |said: &str| Settings::parse(said.as_bytes()).plain(false);
        assert!(s("core.autocrlf\ninput\0core.filemode\0core.editor\n!evil\0").unwrap().ends_with("\tfilemode = true\n\tautocrlf = input\n"));
        for bad in ["core.autocrlf\nmaybe\0", "core.filemode\n7\0", "extensions.refstorage\nreftable\0", "extensions.new\nx\0", "core.repositoryformatversion\n2\0", "core.bare\ntrue\0", "core.worktree\n/x\0", "core.sharedrepository\n0640\n[x]\0"] {
            assert!(s(bad).is_err(), "{bad:?}");
        }
        assert!(Settings::parse(b"core.bare\ntrue\0").plain(true).is_ok());
        assert!(["commit.gpgsign\0", "commit.gpgsign\nOn\0"].iter().all(|s| Settings::parse(s.as_bytes()).signs().is_err()) && Settings(vec![]).signs().is_ok());
    }
}
