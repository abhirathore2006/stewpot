//! Git data for a copy, written without running Git.
//!
//! The copy gets a repository of its own: its own branches, index and configuration, and the
//! objects of the project's repository to read from (`objects/info/alternates`). So nothing the
//! agent does in it reaches the project's repository, and nothing the project's repository says is
//! run: of its configuration only a few plain values come along, and no hook, filter or alias.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::paths::normalize;
use crate::tree::{Kind, Root};

/// Most branches and tags that are copied.
const MAX_REFS: usize = 100_000;
/// Largest file with one of them, or with a path.
const SMALL: u64 = 4096;
/// Largest configuration, list of packed branches, and so on.
const LARGE: u64 = 64 << 20;

/// Values of `[core]` that say how files are compared, and what they may be.
const CORE: [&str; 6] = ["filemode", "ignorecase", "precomposeunicode", "symlinks", "autocrlf", "eol"];
const PLAIN: [&str; 6] = ["true", "false", "input", "lf", "crlf", "native"];
/// Extensions that change nothing here.
const HARMLESS: [&str; 5] = ["noop", "preciousobjects", "partialclone", "worktreeconfig", "relativeworktrees"];

fn why(e: io::Error) -> String {
    format!("its Git data could not be read: {e}")
}

fn text(root: &Root, rel: &str, max: u64) -> Option<String> {
    String::from_utf8(root.read(rel, max).ok()??.0).ok()
}

/// Section, key and value of each line, in lower case but for the value.
pub(crate) fn settings(config: &str) -> Vec<(String, String, String)> {
    let (mut section, mut out) = (String::new(), vec![]);
    for line in config.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix('[') {
            section = rest.split(']').next().unwrap_or_default().trim().to_ascii_lowercase();
        } else if let Some((k, v)) = line.split_once('=').filter(|_| !line.starts_with(['#', ';'])) {
            let v = v.split(['#', ';']).next().unwrap_or_default().trim().trim_matches('"');
            out.push((section.clone(), k.trim().to_ascii_lowercase(), v.to_string()));
        }
    }
    out
}

/// The configuration of the copy, given the project's.
pub(crate) fn config(theirs: &str) -> Result<String, String> {
    let (mut format, mut core, mut user, mut version) = (String::new(), String::new(), String::new(), 0);
    for (section, k, v) in settings(theirs) {
        match (section.as_str(), k.as_str()) {
            ("extensions", "objectformat") if v == "sha256" => (version, format) = (1, "[extensions]\n\tobjectformat = sha256\n".into()),
            ("extensions", "objectformat") if v == "sha1" => {}
            ("extensions", "refstorage") if v == "files" => {}
            ("extensions", k) if HARMLESS.contains(&k) => {}
            ("extensions", k) => return Err(format!("the repository uses {k} = {v}, which copies cannot do yet")),
            ("core", k) if CORE.contains(&k) && PLAIN.contains(&v.as_str()) => core.push_str(&format!("\t{k} = {v}\n")),
            ("user", "name" | "email") if !v.is_empty() && !v.contains(['"', '\\']) && !v.contains(char::is_control) => user.push_str(&format!("\t{k} = \"{v}\"\n")),
            _ => {}
        }
    }
    let user = if user.is_empty() { user } else { format!("[user]\n{user}") };
    Ok(format!("[core]\n\trepositoryformatversion = {version}\n\tbare = false\n\tlogallrefupdates = true\n{core}{format}{user}"))
}

/// The folder a file such as `.git` or `commondir` names.
fn named(from: &Path, said: &str) -> PathBuf {
    normalize(&from.join(said.trim_end_matches(['\n', '\r'])))
}

/// Give the copy in `to` a repository like that of `project`. False when the project has none.
/// Nothing of a folder that `closed` names is read.
pub(super) fn make(project: &Root, to: &Root, closed: &dyn Fn(&Path) -> bool) -> Result<bool, String> {
    let own = match project.meta(".git").map_err(why)?.map(|m| m.kind) {
        None => return Ok(false),
        Some(Kind::Dir) => project.path().join(".git"),
        Some(Kind::File) => {
            let t = text(project, ".git", SMALL).unwrap_or_default();
            named(project.path(), t.strip_prefix("gitdir: ").ok_or("its .git file names no folder")?)
        }
        Some(_) => return Err("its .git is a link".into()),
    };
    let open = |p: &Path| if closed(p) { Err("a rule closes its Git data".to_string()) } else { Root::open(p).map_err(why) };
    let g = open(&own)?;
    let c = open(&text(&g, "commondir", SMALL).map_or(own.clone(), |t| named(&own, &t)))?;
    // A file can name the repository of somebody else, so that one has to name this folder too, as a working tree or a submodule.
    if own != project.path().join(".git") && place(project.path()).is_none() {
        let set = settings(&text(&g, "config", LARGE).unwrap_or_default());
        let tree = set.iter().rfind(|(s, k, _)| s == "core" && k == "worktree").and_then(|(_, _, v)| std::fs::canonicalize(named(&own, v)).ok());
        if tree.is_none() || tree != std::fs::canonicalize(project.path()).ok() {
            return Err("its .git file names a repository that does not name this folder".into());
        }
    }
    if c.meta("objects").map_err(why)?.map(|m| m.kind) != Some(Kind::Dir) {
        return Err("its Git data has no objects".into());
    }
    let objects = c.path().join("objects");
    if closed(&objects) {
        return Err("a rule closes its Git data".into());
    }
    // A line that starts so means something else in this file.
    let objects = objects.to_str().filter(|o| !o.contains('\n') && !o.starts_with(['"', '#'])).ok_or("the project's path cannot be written down for Git")?;
    let config = config(&text(&c, "config", LARGE).unwrap_or_default())?;
    let head = text(&g, "HEAD", SMALL).filter(|h| h.starts_with("ref: refs/") || is_hash(h.trim())).ok_or("its Git data has no HEAD")?;

    let write = |rel: &str, t: &[u8]| to.write(rel, t, 0o644).map_err(|e| format!("its Git data could not be written: {e}"));
    for d in [".git", ".git/objects", ".git/objects/info", ".git/objects/pack", ".git/refs", ".git/refs/heads", ".git/info"] {
        to.make_dir(d).map_err(|e| format!("its Git data could not be written: {e}"))?;
    }
    write(".git/config", config.as_bytes())?;
    write(".git/objects/info/alternates", format!("{objects}\n").as_bytes())?;
    for f in ["packed-refs", "shallow", "info/exclude"] {
        if let Ok(Some((b, _))) = c.read(f, LARGE) {
            write(&format!(".git/{f}"), &b)?;
        }
    }
    let mut folders = vec!["refs".to_string()];
    let mut n = 0;
    while let Some(d) = folders.pop() {
        for (name, m) in c.list(&d).map_err(why)? {
            let Some(name) = name else { continue };
            let rel = format!("{d}/{name}");
            n += 1;
            if n > MAX_REFS {
                return Err(format!("the repository has more than {MAX_REFS} branches and tags"));
            }
            match m.kind {
                Kind::Dir => {
                    if to.meta(&format!(".git/{rel}")).map_err(why)?.is_none() {
                        to.make_dir(&format!(".git/{rel}")).map_err(why)?;
                    }
                    folders.push(rel);
                }
                Kind::File => {
                    if let Ok(Some((b, _))) = c.read(&rel, SMALL) {
                        write(&format!(".git/{rel}"), &b)?;
                    }
                }
                _ => {}
            }
        }
    }
    for (name, m) in g.list("").map_err(why)? {
        // An index may be split in two.
        if let Some(name) = name.filter(|n| (n == "index" || n.starts_with("sharedindex.")) && m.kind == Kind::File) {
            to.copy_from(&format!(".git/{name}"), &g, &name, None).map_err(why)?;
        }
    }
    // Last: without it, this is no repository.
    write(".git/HEAD", head.as_bytes())?;
    Ok(true)
}

/// The Git folder of the working tree `project`, and the one it shares with the others.
///
/// Whoever could write to the project may have written where its Git data is. So that counts only when it
/// is in the project, or when the repository it is a working tree of says so too.
pub(crate) fn place(project: &Path) -> Option<(PathBuf, PathBuf)> {
    let project = std::fs::canonicalize(project).ok()?;
    let root = Root::open(&project).ok()?;
    let (own, common) = match root.meta(".git").ok()??.kind {
        Kind::Dir => (project.join(".git"), project.join(".git")),
        Kind::File => {
            let own = std::fs::canonicalize(named(&project, text(&root, ".git", SMALL)?.strip_prefix("gitdir: ")?)).ok()?;
            let g = Root::open(&own).ok()?;
            let back = std::fs::canonicalize(named(&own, &text(&g, "gitdir", SMALL)?)).ok()?;
            let common = std::fs::canonicalize(named(&own, &text(&g, "commondir", SMALL)?)).ok()?;
            if back != project.join(".git") || !own.starts_with(common.join("worktrees")) {
                return None;
            }
            (own, common)
        }
        _ => return None,
    };
    let objects = common.join("objects");
    // No link on the way.
    std::fs::canonicalize(&objects).ok().filter(|o| *o == objects && o.is_dir()).map(|_| (own, common))
}

/// The folder with the objects of the repository of `project`, for a program that may read little else.
pub(crate) fn lent(project: &Path) -> Option<PathBuf> {
    place(project).map(|(_, common)| common.join("objects"))
}

pub(crate) fn is_hash(s: &str) -> bool {
    s.len() >= 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The commits that branches and tags of the repository in `root` name.
pub(super) fn commits(root: &Root) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |t: &str| out.extend(t.split_whitespace().next().filter(|h| is_hash(h)).map(String::from));
    add(&text(root, ".git/HEAD", SMALL).unwrap_or_default());
    text(root, ".git/packed-refs", LARGE).unwrap_or_default().lines().for_each(&mut add);
    let mut folders = vec![".git/refs".to_string()];
    let mut n = 0;
    while let Some(d) = folders.pop() {
        for (name, m) in root.list(&d).unwrap_or_default() {
            let Some(name) = name else { continue };
            let rel = format!("{d}/{name}");
            n += 1;
            if n > 2 * MAX_REFS {
                return out;
            }
            match m.kind {
                Kind::Dir => folders.push(rel),
                Kind::File => add(&text(root, &rel, SMALL).unwrap_or_default()),
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What somebody wrote into the project opens nothing elsewhere.
    #[cfg(unix)]
    #[test]
    fn only_the_projects_own_objects_are_lent() {
        let dir = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        let make = |d: &str| std::fs::create_dir_all(at.join(d)).unwrap();
        let put = |f: &str, t: String| std::fs::write(at.join(f), t).unwrap();
        for d in ["p/.git/objects", "secret/objects", "main/.git/objects", "main/.git/worktrees/w", "w", "linked/.git", "evil/fake"] {
            make(d);
        }
        assert_eq!(lent(&at.join("p")), Some(at.join("p/.git/objects")));
        // Borrowed further: Git may go there, and it is not opened for that.
        make("p/.git/objects/info");
        put("p/.git/objects/info/alternates", at.join("secret").display().to_string());
        assert_eq!(lent(&at.join("p")), Some(at.join("p/.git/objects")));
        std::os::unix::fs::symlink(at.join("secret"), at.join("linked/.git/objects")).unwrap();
        assert_eq!(lent(&at.join("linked")), None);
        // A working tree that its repository knows.
        put("w/.git", format!("gitdir: {}\n", at.join("main/.git/worktrees/w").display()));
        put("main/.git/worktrees/w/commondir", "../..\n".into());
        assert_eq!(lent(&at.join("w")), None, "its repository does not name it");
        put("main/.git/worktrees/w/gitdir", format!("{}\n", at.join("w/.git").display()));
        assert_eq!(lent(&at.join("w")), Some(at.join("main/.git/objects")));
        // One that only says so itself.
        put("evil/.git", "gitdir: fake\n".into());
        put("evil/fake/gitdir", "../.git\n".into());
        put("evil/fake/commondir", at.join("secret").display().to_string());
        assert_eq!(lent(&at.join("evil")), None);
        assert_eq!(lent(&at.join("secret")), None);

        // Nor does a copy get the branches of a repository that does not name the folder.
        for r in ["main", "sub", "secret"] {
            make(&format!("{r}/.git/refs/heads"));
            make(&format!("{r}/.git/objects"));
            put(&format!("{r}/.git/HEAD"), "ref: refs/heads/main\n".into());
        }
        put("main/.git/worktrees/w/HEAD", "ref: refs/heads/w\n".into());
        let copy = |d: &str| {
            let to = tempfile::tempdir().unwrap();
            super::make(&Root::open(&at.join(d)).unwrap(), &Root::open(to.path()).unwrap(), &|_| false)
        };
        assert_eq!(copy("w"), Ok(true));
        make("thief");
        put("thief/.git", format!("gitdir: {}\n", at.join("secret/.git").display()));
        assert!(copy("thief").unwrap_err().contains("does not name this folder"));
        // A submodule.
        make("mod");
        put("mod/.git", "gitdir: ../sub/.git\n".into());
        assert!(copy("mod").is_err());
        put("sub/.git/config", "[core]\n\tworktree = ../../mod\n".into());
        assert_eq!(copy("mod"), Ok(true));
    }

    #[test]
    fn only_plain_settings_come_along() {
        let hostile = "[core]\n\tfsmonitor = touch /tmp/x\n\thooksPath = /tmp/hooks\n\tautocrlf = input\n\tfilemode = true; rm\n\teditor = vi\n\
                       [filter \"x\"]\n\tsmudge = evil\n\tclean = evil\n[include]\n\tpath = /tmp/more\n[alias]\n\tst = !evil\n\
                       [user]\n\tname = \"A B\"\n\temail = a@example.org\n[credential]\n\thelper = !evil\n[core \"x\"]\n\tsymlinks = false\n";
        let c = config(hostile).unwrap();
        assert_eq!(c, "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tlogallrefupdates = true\n\tautocrlf = input\n\tfilemode = true\n[user]\n\tname = \"A B\"\n\temail = \"a@example.org\"\n");
        assert!(config("[extensions]\nobjectFormat = sha256").unwrap().contains("repositoryformatversion = 1"));
        assert!(config("[extensions]\nrefStorage = reftable").is_err());
    }
}
