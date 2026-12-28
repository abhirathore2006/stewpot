//! Whether Git, asked only to show something, starts a program that a repository names.
//!
//! `git status` runs `core.fsmonitor`, filters, a hook for the index and, in submodules, all of that again; `git diff`
//! runs diff programs. Anybody who writes to `.git/config`, or commits a folder that Git takes for a repository, can
//! name one. So the configuration is read here, without Git, and whatever is not known to be harmless counts as a program.
//! The user's own configuration is the user's.

use std::path::{Path, PathBuf};

const MAX_CONFIG: u64 = 1 << 20;
const MAX_INDEX: u64 = 128 << 20;
const MAX_REPOSITORIES: usize = 500;

/// Keys of `[core]` that start nothing when Git shows something. The pager is only for a terminal.
const CORE: &[&str] = &[
    "repositoryformatversion", "filemode", "bare", "logallrefupdates", "ignorecase", "precomposeunicode", "symlinks", "autocrlf", "eol", "safecrlf",
    "longpaths", "untrackedcache", "compression", "quotepath", "editor", "pager", "abbrev", "sparsecheckout", "sparsecheckoutcone", "excludesfile",
    "attributesfile", "commentchar", "whitespace", "protecthfs", "protectntfs", "preloadindex", "fscache", "splitindex", "commitgraph", "multipackindex",
    "trustctime", "checkstat", "bigfilethreshold", "hidedotfiles",
];
/// Sections of which that is so for every key.
const SECTIONS: &[&str] = &[
    "branch", "user", "author", "committer", "init", "gc", "pull", "push", "fetch", "rebase", "commit", "tag", "color", "column", "advice", "status", "log",
    "rerere", "gui", "index", "feature", "maintenance", "pack", "extensions", "github", "gitflow", "stash", "versionsort", "blame", "apply", "am",
    // Names of new commands, and how to reach a server.
    "alias", "http",
];

/// Where a path really is. Links are followed as the system does it: `link/..` is not where it seems to be. Windows puts
/// something before a whole path, which goes again.
fn real(p: PathBuf) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok().map(|p| crate::paths::normalize(&p))
}

/// Whether Git, started in `dir`, starts no program of a repository.
pub(super) fn is_quiet(dir: &Path) -> bool {
    real(dir.to_path_buf()).is_some_and(|d| found(&d, &mut 0))
}

/// Look for the repository as Git does, from `dir` up.
fn found(dir: &Path, seen: &mut usize) -> bool {
    for top in dir.ancestors() {
        let git = top.join(".git");
        if git.symlink_metadata().is_ok() {
            return repository(top, &git, seen);
        }
        // The folder itself may be one, also when it is an ordinary part of a project.
        if top.join("HEAD").symlink_metadata().is_ok() {
            return false;
        }
    }
    true
}

fn read(p: &Path, max: u64) -> Option<Vec<u8>> {
    let m = std::fs::metadata(p).ok()?;
    if !m.is_file() || m.len() > max {
        return None;
    }
    std::fs::read(p).ok()
}

/// What a small file says, `Some("")` if there is none, and `None` when it cannot be told.
fn text(p: &Path) -> Option<String> {
    if p.symlink_metadata().is_err() {
        return Some(String::new());
    }
    String::from_utf8(read(p, MAX_CONFIG)?).ok()
}

fn repository(top: &Path, git: &Path, seen: &mut usize) -> bool {
    *seen += 1;
    *seen <= MAX_REPOSITORIES && checked(top, git, seen).is_some()
}

/// `None` as soon as something could start a program, or cannot be told.
fn checked(top: &Path, git: &Path, seen: &mut usize) -> Option<()> {
    let own = real(if git.is_dir() { git.to_path_buf() } else { top.join(text(git)?.strip_prefix("gitdir: ")?.trim_end_matches(['\n', '\r'])) })?;
    let common = match text(&own.join("commondir"))?.trim_end_matches(['\n', '\r']) {
        "" => own.clone(),
        c => real(own.join(c))?,
    };
    // Git passes over one that is not whole, and takes another one.
    let head = text(&own.join("HEAD"))?;
    let whole = head.starts_with("ref: refs/") || head.trim_end().len() >= 40 && head.trim_end().chars().all(|c| c.is_ascii_hexdigit());
    if !whole || !common.join("objects").is_dir() || !common.join("refs").is_dir() {
        return None;
    }
    let (mut hooks, mut fetches, mut connects, mut long) = (vec![common.join("hooks")], false, false, false);
    for file in [common.join("config"), own.join("config.worktree")] {
        for (section, sub, key, value) in settings(&text(&file)?)? {
            let fine = match (section.as_str(), key.as_str()) {
                ("core", "fsmonitor") => ["true", "false"].contains(&value.as_str()),
                ("core", "worktree") => real(own.join(&value)).is_some_and(|w| w == top),
                ("core", "hookspath") => {
                    hooks.push(top.join(&value));
                    // Written so, it is another folder than it seems.
                    !value.starts_with(['~', '%']) && !value.contains(['"', '\\', '#', ';'])
                }
                // For objects that a partial clone left out.
                ("core", "sshcommand") | ("credential", _) | ("gc", "recentobjectshook") => {
                    connects = true;
                    true
                }
                ("core", k) => CORE.contains(&k),
                ("remote", "promisor") => {
                    fetches = true;
                    true
                }
                ("remote", k) => ["url", "fetch", "pushurl", "tagopt", "prune", "mirror", "skipfetchall", "partialclonefilter", "gh-resolved"].contains(&k),
                ("submodule", k) => ["url", "active", "branch", "ignore", "fetchrecursesubmodules", "recurse"].contains(&k),
                ("merge", k) => !sub && ["ff", "conflictstyle", "tool"].contains(&k),
                // With `diff`, Git also goes into submodules that are not in the index.
                ("diff", "submodule") => ["log", "short"].contains(&value.as_str()),
                ("diff", k) => !sub && k != "external",
                ("lfs", k) => ["url", "access", "locksverify", "fetchinclude", "fetchexclude", "repositoryformatversion"].contains(&k),
                ("extensions", k) => {
                    fetches |= k == "partialclone";
                    long |= k == "objectformat" && value != "sha1";
                    true
                }
                (s, _) => SECTIONS.contains(&s),
            };
            if !fine {
                return None;
            }
        }
    }
    if fetches && connects {
        return None;
    }
    for h in hooks {
        // One for the index, and after objects were fetched any.
        let any = || std::fs::read_dir(&h).is_ok_and(|all| all.flatten().any(|e| !e.file_name().to_string_lossy().ends_with(".sample")));
        if h.join("post-index-change").symlink_metadata().is_ok() || fetches && any() {
            return None;
        }
    }
    // Git goes into the submodules that are there.
    let shared = std::fs::read_dir(&own).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("sharedindex.")).map(|e| e.path());
    for index in shared.chain([own.join("index")]) {
        if index.symlink_metadata().is_err() {
            continue;
        }
        for sub in submodules(&read(&index, MAX_INDEX)?, if long { 32 } else { 20 })? {
            let at = top.join(sub);
            let git = at.join(".git");
            if git.symlink_metadata().is_ok() && !repository(&real(at)?, &git, seen) {
                return None;
            }
        }
    }
    Some(())
}

/// Section, whether it has a name after it, key and value. `None` for what is not written in the usual way.
fn settings(config: &str) -> Option<Vec<(String, bool, String, String)>> {
    let (mut section, mut out) = (None, vec![]);
    for line in config.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            // A setting may follow on the same line, and that is rare.
            let name = rest.strip_suffix(']').filter(|n| !n.contains(']'))?;
            let end = name.find(|c: char| !c.is_ascii_alphanumeric() && c != '-').unwrap_or(name.len());
            section = Some((name[..end].to_ascii_lowercase(), end < name.len()));
            continue;
        }
        // The value would go on in the next line.
        if line.ends_with('\\') {
            return None;
        }
        let (key, value) = line.split_once('=').unwrap_or((line, "true"));
        let (name, sub) = section.clone()?;
        out.push((name, sub, key.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    Some(out)
}

/// The folders in an index that are repositories of their own.
fn submodules(index: &[u8], hash: usize) -> Option<Vec<PathBuf>> {
    let number = |at: usize| Some(u32::from_be_bytes(index.get(at..at + 4)?.try_into().ok()?));
    let version = number(4)?;
    if index.get(..4)? != b"DIRC" || !(2..=4).contains(&version) {
        return None;
    }
    let (mut at, mut name, mut out) = (12, Vec::<u8>::new(), vec![]);
    for _ in 0..number(8)? {
        let start = at;
        let mode = number(at + 24)?;
        at += 40 + hash;
        let more = version > 2 && index.get(at)? & 0x40 != 0;
        at += if more { 4 } else { 2 };
        if version == 4 {
            // How much of the name before goes, then what is new.
            let mut b = *index.get(at)?;
            let mut cut = usize::from(b & 127);
            while b & 128 != 0 {
                at += 1;
                b = *index.get(at)?;
                cut = cut.checked_add(1)?.checked_mul(128)? | usize::from(b & 127);
            }
            at += 1;
            name.truncate(name.len().checked_sub(cut)?);
        } else {
            name.clear();
        }
        let len = index.get(at..)?.iter().position(|b| *b == 0)?;
        name.extend_from_slice(&index[at..at + len]);
        at += len + 1;
        if version < 4 {
            at = start + (at - start).div_ceil(8) * 8;
        }
        if mode & 0o170000 == 0o160000 {
            out.push(PathBuf::from(String::from_utf8(name.clone()).ok()?));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(at: &Path, args: &[&str]) {
        let mut ran = Command::new("git");
        ran.args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "protocol.file.allow=always"]).args(args).current_dir(at);
        let ran = ran.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stderr));
    }

    fn fresh() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        // Git cannot do anything with what Windows puts before a whole path.
        let ws = real(t.path().into()).unwrap().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        git(&ws, &["init", "-q"]);
        std::fs::write(ws.join("a"), "a").unwrap();
        git(&ws, &["add", "."]);
        git(&ws, &["commit", "-qm", "a"]);
        (t, ws)
    }

    #[test]
    fn a_repository_that_names_a_program_is_not_quiet() {
        let (_t, ws) = fresh();
        assert!(is_quiet(&ws) && is_quiet(&ws.join("src")));
        let config = ws.join(".git/config");
        let was = std::fs::read_to_string(&config).unwrap();
        let with = |more: &str| {
            std::fs::write(&config, format!("{was}{more}\n")).unwrap();
            is_quiet(&ws)
        };
        for fine in [
            "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"main\"]\n\tremote = origin",
            "[user]\n\tname = A # a note", "[core]\n\tfsmonitor = true\n\thooksPath = .husky/_", "[core]\n\tsshCommand = ssh -i key", "[diff]\n\talgorithm = histogram\n\tsubmodule = log", "[remote \"o\"]\n\tpromisor = true",
            "[lfs]\n\trepositoryformatversion = 0\n[lfs \"https://example.com/a\"]\n\taccess = basic",
        ] {
            assert!(with(fine), "{fine}");
        }
        std::fs::create_dir(ws.join(".h")).unwrap();
        std::fs::write(ws.join(".h/post-index-change"), "").unwrap();
        for not in [
            "[core]\n\tfsmonitor = ./run", "[core]\n\tFSMonitor=./run", "[core] fsmonitor = ./run", "[core]\n\tfsmonitor = \\\n./run", "[diff]\n\texternal = ./run",
            "[diff \"x\"]\n\ttextconv = ./run", "[filter \"x\"]\n\tclean = ./run", "[gpg]\n\tprogram = ./run", "[include]\n\tpath = ../more", "[includeIf \"gitdir:/\"]\n\tpath = x",
            "[hook \"x\"]\n\tcommand = ./run", "[core]\n\tworktree = ../../else", "[merge \"x\"]\n\tdriver = ./run", "[submodule \"x\"]\n\tupdate = !./run",
            "[core]\n\tsshCommand = ./run\n[remote \"o\"]\n\tpromisor = true", "[remote \"o\"]\n\tuploadpack = ./run", "[core]\n\thooksPath = ~/x", "[filter.x]\n\tclean = ./run",
            "[core]\n\thooksPath = \".h\"", "[core]\n\thooksPath = .h # note", "[core]\n\thooksPath = .h\n\thooksPath = none", "[lfs \"extension.x\"]\n\tclean = ./run",
            "[diff]\n\tsubmodule = diff", "[gc]\n\trecentObjectsHook = ./run\n[extensions]\n\tpartialClone = o",
        ] {
            assert!(!with(not), "{not}");
        }
        std::fs::write(&config, &was).unwrap();
        std::fs::write(ws.join(".git/config.worktree"), "[core]\n\tfsmonitor = ./run\n").unwrap();
        assert!(!is_quiet(&ws));
        std::fs::remove_file(ws.join(".git/config.worktree")).unwrap();
        std::fs::write(ws.join(".git/hooks/pre-auto-gc"), "").unwrap();
        assert!(with("") && !with("[remote \"o\"]\n\tpromisor = true"));
        std::fs::write(&config, &was).unwrap();
        std::fs::write(ws.join(".git/hooks/post-index-change"), "").unwrap();
        assert!(!is_quiet(&ws));
    }

    #[test]
    fn a_folder_that_git_takes_for_a_repository_is_not_quiet() {
        let (_t, ws) = fresh();
        git(&ws, &["init", "-q", "--bare", "vendor/x"]);
        assert!(is_quiet(&ws));
        assert!(!is_quiet(&ws.join("vendor/x")) && !is_quiet(&ws.join("vendor/x/refs")));
        // One that is not whole is passed over.
        std::fs::create_dir(ws.join("src/.git")).unwrap();
        assert!(!is_quiet(&ws.join("src")));
        for (head, folders) in [("x", ["objects", "refs"].as_slice()), ("ref: refs/heads/a", &["objects"]), ("ref: refs/heads/a", &["refs"])] {
            let at = ws.join("src/.git");
            std::fs::remove_dir_all(&at).unwrap();
            std::fs::create_dir(&at).unwrap();
            std::fs::write(at.join("HEAD"), head).unwrap();
            for f in folders {
                std::fs::create_dir(at.join(f)).unwrap();
            }
            assert!(!is_quiet(&ws.join("src")), "{head} {folders:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_as_the_system_does_it() {
        let (_t, ws) = fresh();
        git(&ws, &["init", "-q", "--separate-git-dir", "g", "a1"]);
        std::fs::create_dir_all(ws.join("other/deep")).unwrap();
        git(&ws, &["init", "-q", "--separate-git-dir", "other/g", "a2"]);
        git(&ws.join("a2"), &["config", "core.fsmonitor", "./run"]);
        std::os::unix::fs::symlink("other/deep", ws.join("link")).unwrap();
        assert!(is_quiet(&ws.join("a1")) && !is_quiet(&ws.join("a2")));
        std::fs::write(ws.join("a1/.git"), "gitdir: ../link/../g\n").unwrap();
        assert!(!is_quiet(&ws.join("a1")));
    }

    #[test]
    fn worktrees_and_submodules_are_looked_into() {
        let (t, ws) = fresh();
        git(&ws, &["worktree", "add", "-q", "../other"]);
        let other = real(t.path().into()).unwrap().join("other");
        assert!(is_quiet(&other));
        let (_l, lib) = fresh();
        git(&ws, &["submodule", "--quiet", "add", lib.to_str().unwrap(), "deep/lib"]);
        assert!(is_quiet(&ws) && is_quiet(&ws.join("deep/lib")));
        for version in ["2", "3", "4"] {
            git(&ws, &["update-index", "--index-version", version]);
            let config = ws.join(".git/modules/deep/lib/config");
            let was = std::fs::read_to_string(&config).unwrap();
            assert!(is_quiet(&ws), "version {version}");
            std::fs::write(&config, format!("{was}[core]\n\tfsmonitor = ./run\n")).unwrap();
            assert!(!is_quiet(&ws) && is_quiet(&other), "version {version}");
            std::fs::write(&config, was).unwrap();
        }
        git(&ws, &["update-index", "--split-index"]);
        assert!(is_quiet(&ws));
        std::fs::write(ws.join(".git/config"), "[core]\n\tfsmonitor = ./run\n").unwrap();
        assert!(!is_quiet(&other), "it shares the configuration");
    }

    #[test]
    fn an_index_that_is_cut_off_says_nothing() {
        let (_t, ws) = fresh();
        let whole = std::fs::read(ws.join(".git/index")).unwrap();
        assert_eq!(submodules(&whole, 20), Some(vec![]));
        for n in 0..75 {
            assert_eq!(submodules(&whole[..n], 20), None, "{n}");
        }
    }
}
