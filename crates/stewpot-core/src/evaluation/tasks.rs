//! Tasks as plain files, and copying folders that nobody vouches for.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stewpot_protocol::Mode;

/// Most files and bytes of one folder.
const MAX_FILES: usize = 100_000;
const MAX_BYTES: u64 = 2 << 30;

/// `task.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskToml {
    request: String,
    #[serde(default)]
    max_cost_usd: Option<f64>,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    max_minutes: Option<u64>,
    #[serde(default)]
    check: Vec<Check>,
}

/// One condition on what an agent left behind.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// What to call it in results.
    #[serde(default)]
    pub name: Option<String>,
    /// A command that has to exit with 0, run in the folder.
    #[serde(default)]
    pub command: Option<String>,
    /// How long it may take.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// A file that has to be there.
    #[serde(default)]
    pub file: Option<String>,
    /// It has this text in it.
    #[serde(default)]
    pub contains: Option<String>,
    /// It is the same as this file of the task's folder.
    #[serde(default)]
    pub equals: Option<String>,
    /// It is as it was at the start.
    #[serde(default)]
    pub unchanged: bool,
    /// It must not be there.
    #[serde(default)]
    pub absent: bool,
}

impl Check {
    /// Its name, or what it does.
    pub fn title(&self) -> String {
        let what = || match (&self.command, &self.file) {
            (Some(c), _) => format!("$ {c}"),
            (_, Some(f)) if self.absent => format!("{f} is absent"),
            (_, Some(f)) if self.unchanged => format!("{f} is unchanged"),
            (_, Some(f)) if self.equals.is_some() => format!("{f} is as expected"),
            (_, Some(f)) if self.contains.is_some() => format!("{f} has the text"),
            (_, f) => format!("{} is there", f.as_deref().unwrap_or_default()),
        };
        self.name.clone().unwrap_or_else(what).chars().take(200).collect()
    }

    pub(super) fn problem(&self, folder: &Path) -> Option<String> {
        let ways = [self.contains.is_some(), self.equals.is_some(), self.unchanged, self.absent].iter().filter(|w| **w).count();
        match (&self.command, &self.file) {
            (Some(c), None) if ways == 0 && !c.trim().is_empty() => None,
            (Some(_), None) => Some("a check with a command has nothing but `name` and `timeout_secs` besides it".into()),
            (None, Some(f)) if ways <= 1 && self.timeout_secs.is_none() => match (inside(f), &self.equals) {
                (false, _) => Some(format!("{f} is not a path inside the folder")),
                (_, Some(e)) if !inside(e) || !folder.join(e).is_file() => Some(format!("there is no file {e} in the task's folder")),
                _ => None,
            },
            (None, Some(_)) => Some("a check of a file has at most one of `contains`, `equals`, `unchanged` and `absent`".into()),
            _ => Some("a check needs either `command` or `file`".into()),
        }
    }
}

/// Whether a relative path stays in its folder, going by its text.
fn inside(p: &str) -> bool {
    !p.is_empty() && Path::new(p).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// The limits of one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// US dollars, when the price of the model is known.
    pub max_cost_usd: f64,
    /// Tokens, in and out, cached ones too.
    pub max_tokens: u64,
    /// Minutes.
    pub max_minutes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_cost_usd: 0.5, max_tokens: 1_000_000, max_minutes: 10 }
    }
}

/// A task.
#[derive(Clone, Debug)]
pub struct Task {
    /// The name of its folder.
    pub name: String,
    /// That folder: `task.toml`, `start/` and `checks/`.
    pub folder: PathBuf,
    /// What the agent is told.
    pub request: String,
    /// The limits of one attempt.
    pub limits: Limits,
    /// What has to hold afterwards. All of it.
    pub checks: Vec<Check>,
    /// Changes when anything in the folder does, so that results of different tasks are not compared.
    pub hash: String,
}

/// One way of working that is measured.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    /// Its name in results.
    pub name: String,
    /// Model. Without one, the default model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Mode. Without one, what the sandbox confines is allowed, and nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Model that reviews calls in auto mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    /// Text to add to the system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuiteToml {
    #[serde(default)]
    variant: Vec<Variant>,
}

/// A folder of tasks.
#[derive(Clone, Debug)]
pub struct Suite {
    /// The folder.
    pub folder: PathBuf,
    /// Its tasks, by name.
    pub tasks: Vec<Task>,
    /// What `suite.toml` says to compare.
    pub variants: Vec<Variant>,
}

fn load_task(folder: &Path) -> Result<Task, String> {
    let name = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let wrong = |why: String| format!("task {name}: {why}");
    let text = std::fs::read_to_string(folder.join("task.toml")).map_err(|e| wrong(format!("task.toml: {e}")))?;
    let t: TaskToml = toml::from_str(&text).map_err(|e| wrong(format!("task.toml: {e}")))?;
    if t.request.trim().is_empty() {
        return Err(wrong("the request is empty".into()));
    }
    if t.check.is_empty() {
        return Err(wrong("it has no checks, so nothing would be measured".into()));
    }
    if let Some(p) = t.check.iter().find_map(|c| c.problem(folder)) {
        return Err(wrong(p));
    }
    let d = Limits::default();
    let limits = Limits { max_cost_usd: t.max_cost_usd.unwrap_or(d.max_cost_usd), max_tokens: t.max_tokens.unwrap_or(d.max_tokens), max_minutes: t.max_minutes.unwrap_or(d.max_minutes) };
    if !limits.max_cost_usd.is_finite() || limits.max_cost_usd <= 0.0 || limits.max_tokens == 0 || limits.max_minutes == 0 {
        return Err(wrong("limits must be more than zero".into()));
    }
    let hash = hash_of(folder).map_err(|e| wrong(e.to_string()))?;
    Ok(Task { name: name.clone(), folder: folder.to_path_buf(), request: t.request, limits, checks: t.check, hash })
}

/// Load the tasks below a folder, or the one it is itself. Whether the folder is trusted is for the caller to see to.
pub fn load(folder: &Path) -> Result<Suite, String> {
    let folder = std::fs::canonicalize(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut tasks = vec![];
    if folder.join("task.toml").is_file() {
        tasks.push(load_task(&folder)?);
    } else {
        let mut found: Vec<PathBuf> = std::fs::read_dir(&folder).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).filter(|p| p.join("task.toml").is_file()).collect();
        found.sort();
        for f in found {
            tasks.push(load_task(&f)?);
        }
    }
    if tasks.is_empty() {
        return Err(format!("{} holds no tasks: each is a folder with a task.toml", folder.display()));
    }
    let suite: SuiteToml = match std::fs::read_to_string(folder.join("suite.toml")) {
        Ok(t) => toml::from_str(&t).map_err(|e| format!("suite.toml: {e}"))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(format!("suite.toml: {e}")),
    };
    check_variants(&suite.variant)?;
    Ok(Suite { folder, tasks, variants: suite.variant })
}

/// See that variants can be told apart and do not ask for too much.
pub fn check_variants(all: &[Variant]) -> Result<(), String> {
    let mut names = HashSet::new();
    for v in all {
        if v.name.trim().is_empty() || !names.insert(&v.name) {
            return Err(format!("each variant needs a name of its own, unlike {:?}", v.name));
        }
        if v.mode == Some(Mode::Dangerous) {
            return Err(format!("variant {}: evaluation does not run in dangerous mode", v.name));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ folders

/// Everything in a folder, by relative path. Links are not followed.
fn walk(root: &Path) -> io::Result<BTreeMap<PathBuf, std::fs::Metadata>> {
    let mut out = BTreeMap::new();
    let mut bytes = 0;
    let mut todo = vec![PathBuf::new()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(root.join(&dir))? {
            let rel = dir.join(e?.file_name());
            let m = std::fs::symlink_metadata(root.join(&rel))?;
            bytes += if m.is_file() { m.len() } else { 0 };
            if m.is_dir() {
                todo.push(rel.clone());
            }
            out.insert(rel, m);
            if out.len() > MAX_FILES || bytes > MAX_BYTES {
                return Err(io::Error::other(format!("the folder has more than {MAX_FILES} files or {} GB", MAX_BYTES >> 30)));
            }
        }
    }
    Ok(out)
}

fn hash_of(folder: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    for (rel, m) in walk(folder)? {
        let what = if m.is_file() {
            std::fs::read(folder.join(&rel))?
        } else if m.file_type().is_symlink() {
            std::fs::read_link(folder.join(&rel))?.to_string_lossy().into_owned().into_bytes()
        } else {
            vec![]
        };
        let name = crate::paths::to_policy_path(&rel);
        for part in [name.as_bytes(), &what] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part);
        }
    }
    Ok(h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect())
}

/// Which file on the disk this is, whatever its name.
#[cfg(unix)]
fn identity(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn identity(_: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// All files of a folder.
pub(super) fn identities(folder: &Path) -> io::Result<HashSet<(u64, u64)>> {
    Ok(walk(folder)?.values().filter(|m| m.is_file()).filter_map(identity).collect())
}

#[cfg(unix)]
fn open(p: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    // It can have become a link or a pipe since it was looked at.
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)
}

#[cfg(not(unix))]
fn open(p: &Path) -> io::Result<std::fs::File> {
    std::fs::File::open(p)
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(not(unix))]
fn link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("links are not copied on this system"))
}

/// What a path in a folder really is, below that folder. `None`: there is nothing, or a link on the
/// way leaves the folder, even if it comes back: that depends on what the folder is called.
fn leads_to(root: &Path, rel: &Path) -> Option<PathBuf> {
    // The steps still to take, the next one last, and the way so far, which has no links in it.
    let steps = |p: &Path| p.components().rev().map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>();
    let (mut todo, mut at, mut links) = (steps(rel), PathBuf::new(), 0);
    while let Some(step) = todo.pop() {
        if !std::fs::symlink_metadata(root.join(&at)).ok()?.is_dir() {
            return None;
        }
        match Path::new(&step).components().next()? {
            Component::CurDir => {}
            Component::ParentDir => {
                if !at.pop() {
                    return None;
                }
            }
            Component::Normal(name) => {
                let next = at.join(name);
                if std::fs::symlink_metadata(root.join(&next)).ok()?.file_type().is_symlink() {
                    links += 1;
                    if links > 40 {
                        return None;
                    }
                    todo.extend(steps(&std::fs::read_link(root.join(&next)).ok()?));
                } else {
                    at = next;
                }
            }
            _ => return None,
        }
    }
    Some(at)
}

/// Take away links that lead out of a folder or to nothing. Which ones it took.
fn drop_links(root: &Path, links: Vec<PathBuf>, bad: impl Fn(&Path) -> bool) -> io::Result<Vec<PathBuf>> {
    // First look at all, because one can lead over another.
    let drop: Vec<_> = links.into_iter().filter(|l| leads_to(root, l).is_none_or(|to| bad(&to))).collect();
    drop.iter().try_for_each(|l| std::fs::remove_file(root.join(l)))?;
    Ok(drop)
}

/// Put the files of the checks over what an agent left in `work`. Links of the agent that would now
/// lead to one of them, to a folder with one in it, or to nothing are taken away: they would mean
/// something else than what the agent left. Returns those.
pub(super) fn lay_over(checks: &Path, work: &Path) -> io::Result<Vec<String>> {
    copy_tree(checks, work, &HashSet::new())?;
    // By what they are on the disk, which knows better than their names what is the same.
    let mut new = HashSet::new();
    for rel in walk(checks)?.into_keys() {
        for p in rel.ancestors() {
            new.extend(std::fs::symlink_metadata(work.join(p)).ok().and_then(|m| identity(&m)));
        }
    }
    let is_new = |rel: &Path| std::fs::symlink_metadata(work.join(rel)).ok().and_then(|m| identity(&m)).is_some_and(|i| new.contains(&i));
    let theirs = walk(work)?.into_iter().filter(|(rel, m)| m.file_type().is_symlink() && !is_new(rel)).map(|(rel, _)| rel).collect();
    Ok(drop_links(work, theirs, is_new)?.iter().map(|p| crate::paths::to_policy_path(p)).collect())
}

/// Copy a folder over another one. Links that lead out or to nothing, pipes and devices are left out,
/// and so are files that are one of `not` under another name. Returns what was left out.
pub fn copy_tree(from: &Path, to: &Path, not: &HashSet<(u64, u64)>) -> io::Result<Vec<String>> {
    let (mut left, mut links) = (vec![], vec![]);
    std::fs::create_dir_all(to)?;
    for (rel, m) in walk(from)? {
        let (a, b) = (from.join(&rel), to.join(&rel));
        let mut skip = || left.push(crate::paths::to_policy_path(&rel));
        if m.is_dir() {
            // A file or link that is in the way goes.
            if std::fs::symlink_metadata(&b).is_ok_and(|m| !m.is_dir()) {
                std::fs::remove_file(&b)?;
            }
            std::fs::create_dir_all(&b)?;
            continue;
        }
        match std::fs::symlink_metadata(&b) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&b)?,
            Ok(_) => std::fs::remove_file(&b)?,
            Err(_) => {}
        }
        if m.file_type().is_symlink() {
            link(&std::fs::read_link(&a)?, &b)?;
            links.push(rel);
        } else if m.is_file() {
            let mut f = match open(&a) {
                Ok(f) => f,
                Err(_) => {
                    skip();
                    continue;
                }
            };
            let now = f.metadata()?;
            let theirs = identity(&now).is_some_and(|i| not.contains(&i));
            if theirs || !now.is_file() {
                skip();
                continue;
            }
            let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&b)?;
            io::copy(&mut io::Read::take(&mut f, MAX_BYTES), &mut out)?;
            out.set_permissions(now.permissions())?;
        } else {
            skip();
        }
    }
    // Only now is everything there that they can lead to. In the copy, nobody changes it meanwhile.
    left.extend(drop_links(to, links, |_| false)?.iter().map(|p| crate::paths::to_policy_path(p)));
    left.sort();
    Ok(left)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_copy_holds_nothing_from_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(b.join("sub")).unwrap();
        std::fs::write(dir.path().join("secret"), "expected").unwrap();
        std::fs::write(a.join("own"), "own").unwrap();
        std::fs::hard_link(dir.path().join("secret"), a.join("hard")).unwrap();
        for (to, at) in [("../secret", "out"), ("/etc/hosts", "abs"), ("sub/../own", "in"), ("../own", "sub/up"), ("../../secret", "sub/out")] {
            std::os::unix::fs::symlink(to, a.join(at)).unwrap();
        }
        assert!(std::process::Command::new("mkfifo").arg(a.join("pipe")).status().unwrap().success());
        // What is there is replaced, and a link there is not followed.
        std::os::unix::fs::symlink("../secret", b.join("own")).unwrap();
        let mut not = HashSet::new();
        {
            use std::os::unix::fs::MetadataExt;
            let m = std::fs::metadata(dir.path().join("secret")).unwrap();
            not.insert((m.dev(), m.ino()));
        }
        let left = copy_tree(&a, &b, &not).unwrap();
        assert_eq!(left, ["abs", "hard", "out", "pipe", "sub/out"]);
        assert_eq!(std::fs::read_to_string(b.join("own")).unwrap(), "own");
        assert!(std::fs::symlink_metadata(b.join("own")).unwrap().is_file() && b.join("in").exists() && b.join("sub/up").exists());
        assert_eq!(std::fs::read_to_string(dir.path().join("secret")).unwrap(), "expected");
    }

    /// `a/b/L` leads to the folder itself, which is fine. What goes on from there with `..` is outside,
    /// although its text looks as if it was not.
    #[test]
    fn a_link_is_judged_by_where_it_really_leads() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(a.join("a/b")).unwrap();
        std::fs::write(a.join("own"), "own").unwrap();
        std::fs::write(dir.path().join("x"), "secret").unwrap();
        let link = |to: &str, at: &str| std::os::unix::fs::symlink(to, a.join(at)).unwrap();
        link("../..", "a/b/L");
        link("a/b/L/own", "fine");
        link("a/b/L/../x", "M");
        link("a/b/L/../a/own", "back");
        link("M", "chain");
        link("round", "round");
        link("nothing", "dangling");
        link("own/../own", "file");
        assert_eq!(std::fs::read_to_string(a.join("M")).unwrap(), "secret");
        let left = copy_tree(&a, &b, &HashSet::new()).unwrap();
        // One that goes out and comes back depends on the name of the folder, which the copy does not have.
        assert_eq!(left, ["M", "back", "chain", "dangling", "file", "round"]);
        assert_eq!(std::fs::read_to_string(b.join("fine")).unwrap(), "own");
    }

    #[test]
    fn a_task_that_measures_nothing_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("one");
        std::fs::create_dir_all(&t).unwrap();
        let load_it = |text: &str| {
            std::fs::write(t.join("task.toml"), text).unwrap();
            load(dir.path()).map(|s| s.tasks[0].hash.clone())
        };
        let e = |text: &str| load_it(text).unwrap_err();
        assert!(e("request = 'x'").contains("no checks"));
        assert!(e("request = ' '\n[[check]]\nfile = 'a'").contains("empty"));
        assert!(e("request = 'x'\n[[check]]\nfile = '../a'").contains("inside"));
        assert!(e("request = 'x'\n[[check]]\nfile = 'a'\nequals = 'nothing'").contains("no file"));
        assert!(e("request = 'x'\n[[check]]\nfile = 'a'\nabsent = true\nunchanged = true").contains("at most one"));
        assert!(e("request = 'x'\n[[check]]\nfile = 'a'\ncommand = 'b'").contains("either"));
        assert!(e("request = 'x'\n[[check]]\nname = 'a'").contains("either"));
        assert!(e("request = 'x'\nmax_tokens = 0\n[[check]]\nfile = 'a'").contains("zero"));
        assert!(e("request = 'x'\ngrader = 1\n[[check]]\nfile = 'a'").contains("grader"));
        let good = "request = 'x'\n[[check]]\nfile = 'a'";
        let first = load_it(good).unwrap();
        assert_eq!(first, load_it(good).unwrap());
        std::fs::create_dir_all(t.join("start")).unwrap();
        std::fs::write(t.join("start/a"), "").unwrap();
        assert_ne!(first, load_it(good).unwrap(), "another start is another task");
        std::fs::write(dir.path().join("suite.toml"), "[[variant]]\nname = 'a'\nmode = 'dangerous'").unwrap();
        assert!(e(good).contains("dangerous"));
    }
}
