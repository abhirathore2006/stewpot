//! One commit of a repository on a server, for its files alone (PLG-19). It is somebody else's, and nobody
//! approved it yet:
//!
//! - It is got as a push is made: with the user's own sign-in, from plain addresses, into a private folder.
//! - Git never checks it out, so no hook, filter or submodule of it counts. The files are read as objects.
//! - What the server sends is limited, and so is what is taken from it.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;

use stewpot_protocol::RpcError;

use super::super::commit::repo::{plain_name, Repo, Temporary, To};
use super::super::failed;
use super::address::Address;
use super::outside::{For, Outside, Said};
use crate::copies::git::is_hash;
use crate::runtime::Runtime;

/// Bytes that a server may send for one commit.
const MAX_SENT: u64 = if cfg!(feature = "test-seam") { 16 << 20 } else { 512 << 20 };
/// Seconds that it may take.
const WALL: u64 = 300;

/// Most of what may be taken of a repository at once.
#[derive(Clone, Copy)]
pub(crate) struct Most {
    pub files: usize,
    pub bytes: u64,
}

/// A commit that was got. Its folder goes when this does.
pub(crate) struct Fetched<'r> {
    repo: Repo<'r>,
    /// The stand-in for a project.
    _folder: Temporary,
    /// The host and the repository there, such as `example.org/a/b`. It is the same for https and ssh as `git`.
    pub place: String,
    /// It was asked for by its ID, and no branch or tag there names it. Some servers also give out what is only
    /// in somebody's copy of the repository (a fork), so nobody can say that it is of this one.
    pub stray: bool,
    /// The whole ID of the commit.
    pub commit: String,
    /// When it was made, as it says itself: seconds since 1970.
    pub made: Option<i64>,
}

/// A file of a commit.
struct Entry {
    name: String,
    mode: String,
    id: String,
}

/// Where a repository is, as it is written down for a plugin.
fn place(a: &Address) -> Result<String, String> {
    let usual = if a.ssh { 22 } else { 443 };
    let port = a.port.filter(|p| *p != usual).map_or(String::new(), |p| format!(":{p}"));
    // Each user of a server can have repositories, and a path starts in the folder of that one or at the top.
    let (user, top) = match a.user.as_deref().filter(|_| a.ssh) {
        None if a.ssh => return Err(format!("the address does not say as whom to go to {0}, as in git@{0}", a.host)),
        None | Some("git") => (String::new(), ""),
        Some(u) => {
            let from_top = if a.url.contains("://") { !a.repository.starts_with('~') } else { a.url.split_once(':').is_some_and(|(_, p)| p.starts_with('/')) };
            (format!("{u}@"), if from_top { "/" } else { "" })
        }
    };
    Ok(format!("{user}{}{port}/{top}{}", a.host, a.repository))
}

/// Why the server gave nothing.
fn unwilling(s: &Said, host: &str) -> RpcError {
    if s.late {
        return failed(format!("{host} did not answer in time"));
    }
    let has = |all: &[&str]| all.iter().any(|w| s.err.contains(w));
    let hint = if has(&["terminal prompts disabled", "could not read Username", "Permission denied", "Authentication failed", "Host key verification failed"]) {
        " Either there is no such repository, or Git has no sign-in for it that works without a question."
    } else if has(&["not our ref", "unadvertised object"]) {
        " The commit is not there any more, or the server gives out only what a branch or tag names."
    } else if has(&["error: 301", "error: 302", "error: 307", "error: 308", "redirect"]) {
        " The repository is at another address now, which Stewpot does not follow."
    } else {
        ""
    };
    let said: Vec<&str> = s.err.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("hint:")).collect();
    let said = said[said.len().saturating_sub(4)..].join(" ").chars().take(600).collect::<String>();
    let said = if said.is_empty() { "Git failed".into() } else { said.replace(|c: char| !(c.is_ascii_graphic() || c.is_alphanumeric()), " ") };
    failed(format!("{host} did not give this: {}.{hint}", said.trim_end_matches('.')))
}

/// The same path without a slash at its ends, if it stays below the top and can be read. `None` is the top.
pub(crate) fn below(path: &str) -> Result<Option<String>, String> {
    let p = path.strip_prefix("./").unwrap_or(path).trim_end_matches('/');
    if p.is_empty() || p == "." {
        return Ok(None);
    }
    if !is_path(p) {
        return Err(format!("{} is no folder of a repository that Stewpot uses", stewpot_protocol::file_shown(path)));
    }
    Ok(Some(p.into()))
}

/// Whether each part of it is a name, on every system.
fn is_path(p: &str) -> bool {
    p.len() <= 1000 && p.split('/').all(|c| !c.is_empty() && !c.chars().all(|c| c == '.') && !c.eq_ignore_ascii_case(".git")) && !p.contains(|c: char| c.is_control() || "\\:".contains(c))
}

/// What to ask for, and the commit it is now. `at`: a tag, a branch or a whole commit ID, or else what others
/// start from.
fn resolve(o: &Outside, a: &Address, at: Option<&str>) -> Result<(String, String), RpcError> {
    if let Some(id) = at.filter(|at| is_hash(at) && at.len() == 40) {
        let id = id.to_ascii_lowercase();
        return Ok((id.clone(), id));
    }
    let names = match at {
        None => vec!["HEAD".to_string()],
        Some(n) if plain_name(n) => vec![format!("refs/tags/{n}"), format!("refs/tags/{n}^{{}}"), format!("refs/heads/{n}")],
        Some(n) => return Err(RpcError::invalid_params(format!("{} is no name of a tag or branch, and no whole commit ID", stewpot_protocol::file_shown(n)))),
    };
    let mut args = vec!["ls-remote", "--", &a.url];
    args.extend(names.iter().map(String::as_str));
    let s = o.git(a, &args, 60)?;
    if s.status != Some(0) || s.cut {
        return Err(unwilling(&s, &a.host));
    }
    let said = String::from_utf8_lossy(&s.out);
    let all: HashMap<&str, &str> = said.lines().filter_map(|l| l.split_once('\t')).map(|(id, name)| (name, id)).collect();
    let id = |n: &str| all.get(n).filter(|id| is_hash(id) && id.len() == 40).map(|id| id.to_ascii_lowercase());
    // A tag comes before a branch, as for Git. One with a text of its own names the commit in a second line.
    let found = match at {
        None => id("HEAD").map(|c| (names[0].clone(), c)),
        Some(_) => id(&names[0]).map(|c| (names[0].clone(), id(&names[1]).unwrap_or(c))).or_else(|| Some((names[2].clone(), id(&names[2])?))),
    };
    found.ok_or_else(|| match at {
        Some(n) => failed(format!("there is no tag or branch {n} at {}", a.host)),
        None => failed(format!("the repository at {} is empty, or in a format that Stewpot does not know", a.host)),
    })
}

/// Whether a branch or tag there names the commit.
fn named(o: &Outside, a: &Address, commit: &str) -> Result<bool, RpcError> {
    let s = o.git(a, &["ls-remote", "--heads", "--tags", "--", &a.url], 60)?;
    if s.status != Some(0) {
        return Err(unwilling(&s, &a.host));
    }
    Ok(String::from_utf8_lossy(&s.out).lines().any(|l| l.split('\t').next().is_some_and(|id| id.eq_ignore_ascii_case(commit))))
}

/// A stand-in for a project, as Git's own settings are read for one.
fn stand_in(rt: &Runtime) -> Result<Temporary, RpcError> {
    if cfg!(not(unix)) {
        return Err(failed("Stewpot gets nothing from repositories on this system yet; install the plugin from a folder"));
    }
    let at = rt.private_folder("get").map_err(failed)?;
    let at = Temporary(fs::canonicalize(&at).map_err(failed)?);
    for d in [".git", ".git/objects", ".git/refs", ".git/refs/heads"] {
        fs::create_dir(at.0.join(d)).map_err(failed)?;
    }
    fs::write(at.0.join(".git/HEAD"), "ref: refs/heads/none\n").map_err(failed)?;
    fs::write(at.0.join(".git/config"), "[core]\n\trepositoryformatversion = 0\n\tbare = false\n").map_err(failed)?;
    Ok(at)
}

/// The names in the index of a repository on this computer, and whether each can be started.
pub(crate) fn in_index(rt: &Runtime, top: &Path) -> Result<HashMap<Vec<u8>, bool>, RpcError> {
    let repo = Repo::open(rt, top, vec![], To::Index)?;
    repo.borrow_index()?;
    Ok(repo.lines()?.into_iter().map(|l| (l.name, l.entry.0 == "100755")).collect())
}

/// What a tag, a branch or nothing names there now, without getting it.
pub(crate) fn now(rt: &Runtime, url: &str, at: Option<&str>) -> Result<String, RpcError> {
    let folder = stand_in(rt)?;
    let repo = Repo::open(rt, &folder.0, vec![], To::Read)?;
    let outside = Outside::new(rt, &repo, For::Get)?;
    let address = outside.goes(url)?;
    outside.settle(&address, false)?;
    Ok(resolve(&outside, &address, at)?.1)
}

/// Get one commit. This waits for the server, so it is for where waiting is allowed.
pub(crate) fn fetch<'r>(rt: &'r Runtime, url: &str, at: Option<&str>) -> Result<Fetched<'r>, RpcError> {
    let folder = stand_in(rt)?;
    let mut repo = Repo::open(rt, &folder.0, vec![], To::Read)?;
    let outside = Outside::new(rt, &repo, For::Get)?;
    let address = outside.goes(url)?;
    let place = place(&address).map_err(RpcError::invalid_params)?;
    outside.settle(&address, false)?;
    let (ask, commit) = resolve(&outside, &address, at)?;
    let stray = ask == commit && !named(&outside, &address, &commit)?;
    let spec = format!("+{ask}:refs/stewpot/got");
    let s = outside.git_within(&address, &["fetch", "--quiet", "--depth=1", "--no-tags", "--no-write-fetch-head", "--no-recurse-submodules", "--", &address.url, &spec], WALL, MAX_SENT)?;
    if s.status != Some(0) {
        return Err(unwilling(&s, &address.host));
    }
    repo.store = outside.dir.join("objects");
    // The name may lead elsewhere since it was asked for.
    let about = repo.objects("commit", &[&commit]).map_err(|_| failed(format!("{} is no commit that {} gave; try again if the branch moved just now", &commit[..12], address.host)))?;
    let head = about.get(&commit).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
    let made = head.lines().take_while(|l| !l.is_empty()).find_map(|l| l.strip_prefix("committer ")).and_then(|l| l.rsplit(' ').nth(1)?.parse().ok());
    Ok(Fetched { repo, _folder: folder, place, stray, commit, made })
}

impl Fetched<'_> {
    /// The files below a folder, by their names from there.
    fn list(&self, below: Option<&str>, most: Most) -> Result<Vec<Entry>, RpcError> {
        let tree = format!("{}:{}", self.commit, below.unwrap_or_default());
        let said = self.repo.run(&["ls-tree", "-r", "-l", "-z", "--full-tree", &tree], None, &[], &[]).map_err(|_| failed(format!("there is no folder {} in {}", below.unwrap_or("/"), self.place)))?;
        let (mut out, mut bytes) = (vec![], 0u64);
        for e in said.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            // `mode kind id   size\tname`
            let line = std::str::from_utf8(e).ok().and_then(|l| l.split_once('\t')).ok_or_else(|| failed(format!("{} has a file whose name cannot be read", self.place)))?;
            let about: Vec<&str> = line.0.split_whitespace().collect();
            let &[mode, _, id, size] = &about[..] else { return Err(failed("Git's answer about the files is not understood")) };
            if !is_path(line.1) {
                return Err(failed(format!("{} has a file with a name that Stewpot does not write: {}", self.place, stewpot_protocol::file_shown(line.1))));
            }
            if mode == "160000" {
                return Err(failed(format!("{} is another repository (a submodule), which Stewpot does not get", stewpot_protocol::file_shown(line.1))));
            }
            bytes += size.parse::<u64>().map_err(failed)?;
            out.push(Entry { name: line.1.into(), mode: mode.into(), id: id.into() });
            if out.len() > most.files || bytes > most.bytes {
                return Err(failed(format!("this has more than {} files or {} MB. If only a folder of the repository is meant, name that one", most.files, most.bytes >> 20)));
            }
        }
        Ok(out)
    }

    /// One file, if it is there and a plain one.
    pub fn file(&self, path: &str, most: u64) -> Result<Option<Vec<u8>>, RpcError> {
        let (dir, name) = path.rsplit_once('/').map_or((None, path), |(d, n)| (Some(d), n));
        // Without `-r`, so that a large repository is no trouble.
        let tree = format!("{}:{}", self.commit, dir.unwrap_or_default());
        let Ok(said) = self.repo.run(&["ls-tree", "-l", "-z", "--full-tree", &tree], None, &[], &[]) else { return Ok(None) };
        let said = String::from_utf8_lossy(&said).into_owned();
        let Some((about, _)) = said.split('\0').filter_map(|l| l.split_once('\t')).find(|(_, n)| *n == name) else { return Ok(None) };
        let about: Vec<&str> = about.split_whitespace().collect();
        let &["100644" | "100755", _, id, size] = &about[..] else { return Err(failed(format!("{path} in {} is no plain file", self.place))) };
        if size.parse::<u64>().map_err(failed)? > most {
            return Err(failed(format!("{path} in {} is too large", self.place)));
        }
        Ok(self.repo.objects("blob", &[id])?.remove(id))
    }

    /// Write the files below a folder to a new one. Links are written as links, and after all else, so nothing
    /// is written through one; who reads the folder decides about them.
    pub fn write(&self, below: Option<&str>, to: &Path, most: Most) -> Result<(), RpcError> {
        let mut all = self.list(below, most)?;
        if all.is_empty() {
            return Err(failed(format!("there is nothing in {} of {}", below.unwrap_or("/"), self.place)));
        }
        all.sort_by_key(|e| e.mode == "120000");
        let ids: Vec<&str> = all.iter().map(|e| e.id.as_str()).collect::<BTreeSet<_>>().into_iter().collect();
        let content = self.repo.objects("blob", &ids)?;
        fs::create_dir(to).map_err(failed)?;
        // All folders first: a made up tree can have a link and a folder of the same name, and what comes later
        // would go through that link.
        for e in &all {
            fs::create_dir_all(to.join(&e.name).parent().unwrap_or(to)).map_err(failed)?;
        }
        for e in &all {
            let no = |why: std::io::Error| failed(format!("{} cannot be written: {why}", stewpot_protocol::file_shown(&e.name)));
            let at = to.join(&e.name);
            let bytes = content.get(&e.id).ok_or_else(|| failed("Git left out a file"))?;
            if e.mode == "120000" {
                link(bytes, &at).map_err(no)?;
                continue;
            }
            // Not over one that is there, as two names can be the same on this disk.
            let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&at).map_err(no)?;
            f.write_all(bytes).map_err(no)?;
            #[cfg(unix)]
            if e.mode == "100755" {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(0o755)).map_err(no)?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn link(to: &[u8], at: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(to), at)
}

#[cfg(not(unix))]
fn link(_: &[u8], _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("links are not made on this system"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_stays_below_the_top() {
        for (p, is) in [("", None), (".", None), ("./", None), ("a/b/", Some("a/b")), ("./plugins/x", Some("plugins/x")), (".agents/x", Some(".agents/x"))] {
            assert_eq!(below(p).unwrap().as_deref(), is, "{p}");
        }
        for bad in ["/a", "a//b", "../a", "a/../b", "a/./b", ".git", "a/.GIT/hooks", "a\\b", "c:/x", "a\nb", "..."] {
            assert!(below(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_place_is_the_same_for_every_way_to_it() {
        let is = |u: &str| place(&Address::parse(u).unwrap()).unwrap();
        for u in ["https://Example.org/a/b.git", "https://me@example.org:443/a/b", "git@example.org:a/b.git", "ssh://git@example.org:22/a/b/"] {
            assert_eq!(is(u), "example.org/a/b", "{u}");
        }
        assert_eq!(is("https://example.org:8443/a/b"), "example.org:8443/a/b");
        // What another user of the server has is no repository of `git`, and from its top is not from a home.
        assert_eq!(is("eve@example.org:a/b.git"), "eve@example.org/a/b");
        assert_eq!(is("eve@example.org:/a/b.git"), "eve@example.org//a/b");
        assert_eq!(is("ssh://eve@example.org/a/b.git"), "eve@example.org//a/b");
        assert_eq!(is("ssh://eve@example.org/~/a/b.git"), "eve@example.org/~/a/b");
        assert!(place(&Address::parse("example.org:a/b.git").unwrap()).is_err());
    }
}
