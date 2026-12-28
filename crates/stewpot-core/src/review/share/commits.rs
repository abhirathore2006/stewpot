//! Which commits a push sends, and what is in them (REV-12). Git walks through the history, and what it
//! says is believed only as far as the commits themselves say so, each hashed again: an agent can write
//! into the project's objects, and could make a commit look like one that the server has.
//! Looking has an end: what is too much to look through is not pushed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use stewpot_protocol::{file_shown, MaskPlace, RpcError};

use super::super::commit::objects::{items, Item};
use super::super::commit::repo::Repo;
use super::super::failed;
use crate::copies::git::is_hash;
use crate::masking::Masker;

/// Commits of one push.
const MAX_COMMITS: usize = 500;
/// Commits between what the server has and where the branch left it.
const MAX_WALK: usize = 100_000;
/// New files and folders in them.
const MAX_NEW: usize = 100_000;
/// Bytes that are read at once, and the largest file that is looked into.
const AT_ONCE: u64 = 32 << 20;
/// Bytes of all new files.
const MAX_BYTES: u64 = 1 << 30;
/// Entries of folders that are compared, and the time for all of it.
const MAX_ENTRIES: usize = 100_000_000;
const MAX_TIME: Duration = Duration::from_secs(90);
/// Bytes of a path, as no system has longer ones, and of all new ones.
const MAX_PATH: usize = 4096;
const MAX_PATHS: usize = 64 << 20;
/// Bytes of the commits that are read, and commits on the server that new ones may come after.
const MAX_COMMIT_BYTES: usize = 256 << 20;
const MAX_ENDS: usize = 1000;
/// Warnings that are told one by one.
const MAX_WARNINGS: usize = 20;

/// A commit, as its object says.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Commit {
    pub id: String,
    tree: String,
    parents: Vec<String>,
    /// `Name <address>`.
    pub author: String,
    pub message: String,
}

impl Commit {
    fn parse(id: &str, b: &[u8]) -> Option<Commit> {
        let text = String::from_utf8_lossy(b);
        let (head, message) = text.split_once("\n\n").unwrap_or((&text, ""));
        let mut c = Commit { id: id.into(), message: message.trim().into(), ..Default::default() };
        for l in head.lines() {
            match l.split_once(' ') {
                Some(("tree", h)) if is_hash(h) && c.tree.is_empty() => c.tree = h.into(),
                Some(("parent", h)) if is_hash(h) => c.parents.push(h.into()),
                Some(("tree" | "parent", _)) => return None,
                Some(("author", a)) => c.author = a.rfind('>').map_or(a, |n| &a[..=n]).into(),
                // What is signed can look like the lines before it, but begins with a space.
                _ => {}
            }
        }
        Some(c).filter(|c| !c.tree.is_empty())
    }

    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }

    /// What comes after the first line.
    pub fn rest(&self) -> &str {
        self.message.split_once('\n').map_or("", |(_, r)| r.trim())
    }
}

/// The history, with the commits that were read already.
pub(super) struct History<'a, 'r> {
    repo: &'a Repo<'r>,
    seen: HashMap<String, Commit>,
    bytes: usize,
    until: Instant,
}

/// A folder in a commit, and what it was in those before.
struct Folder<'c> {
    commit: &'c str,
    path: String,
    id: String,
    before: Vec<String>,
    /// Its name was looked at.
    named: bool,
}

/// What an entry is for Git. The same ID as another kind says nothing: a submodule's is not even here.
#[derive(Clone, Copy, PartialEq)]
enum Is {
    Folder,
    Submodule,
    File,
}

fn is(i: &Item) -> Is {
    match (i.is_dir(), i.is_repository()) {
        (true, _) => Is::Folder,
        (_, true) => Is::Submodule,
        _ => Is::File,
    }
}

/// How much is still looked at.
struct Work {
    entries: usize,
    paths: usize,
    until: Instant,
}

impl Work {
    fn new(until: Instant) -> Work {
        Work { entries: MAX_ENTRIES, paths: MAX_PATHS, until }
    }

    fn time(&self) -> Result<(), RpcError> {
        in_time(self.until)
    }

    fn entries(&mut self, n: usize) -> Result<(), RpcError> {
        self.entries = self.entries.checked_sub(n).ok_or_else(large)?;
        self.time()
    }

    fn path(&mut self, p: &str) -> Result<(), RpcError> {
        if p.len() > MAX_PATH {
            return Err(failed("these commits have a path that is longer than any system takes; push with Git"));
        }
        self.paths = self.paths.checked_sub(p.len()).ok_or_else(large)?;
        self.time()
    }
}

fn in_time(until: Instant) -> Result<(), RpcError> {
    match Instant::now() < until {
        true => Ok(()),
        false => Err(failed("it takes too long to look through these commits; push with Git")),
    }
}

fn large() -> RpcError {
    failed("too much changed in these commits to look for keys in it; push with Git")
}

fn odd() -> RpcError {
    failed("the history of this repository is not what its commits say; `git fsck` tells more. Do not push before it finds nothing")
}

impl<'a, 'r> History<'a, 'r> {
    /// The time for all that is looked at begins here.
    pub fn new(repo: &'a Repo<'r>) -> Self {
        History { repo, seen: HashMap::new(), bytes: 0, until: Instant::now() + MAX_TIME }
    }

    fn read(&mut self, ids: &[String]) -> Result<(), RpcError> {
        let new: Vec<&str> = ids.iter().map(String::as_str).filter(|i| !self.seen.contains_key(*i)).collect::<HashSet<_>>().into_iter().collect();
        if self.seen.len() + new.len() > 2 * MAX_WALK {
            return Err(large());
        }
        for part in new.chunks(10_000) {
            in_time(self.until)?;
            for (id, b) in self.repo.objects("commit", part)? {
                self.bytes += b.len();
                if self.bytes > MAX_COMMIT_BYTES {
                    return Err(large());
                }
                let c = Commit::parse(&id, &b).ok_or_else(odd)?;
                self.seen.insert(id, c);
            }
        }
        Ok(())
    }

    /// Which of these commits are here.
    pub fn here(&self, ids: &[&str]) -> Result<HashSet<String>, RpcError> {
        let said = self.repo.run(&["cat-file", "--batch-check"], Some((ids.join("\n") + "\n").into_bytes()), &[], &[])?;
        let said = String::from_utf8_lossy(&said).into_owned();
        Ok(said.lines().filter_map(|l| Some(l.split_once(" commit ")?.0.to_string())).collect())
    }

    /// What Git finds from one commit that is not in the others, the newest first.
    fn list(&self, from: &str, not: &[&str], most: usize) -> Result<Vec<String>, RpcError> {
        in_time(self.until)?;
        let ask: String = std::iter::once(format!("{from}\n")).chain(not.iter().map(|n| format!("^{n}\n"))).collect();
        let said = self.repo.run(&["rev-list", "--topo-order", &format!("--max-count={}", most + 1), "--stdin"], Some(ask.into_bytes()), &[], &[])?;
        String::from_utf8_lossy(&said).lines().map(|l| is_hash(l).then(|| l.to_string()).ok_or_else(odd)).collect()
    }

    /// Whether a commit comes after another, by the parents that the commits themselves name.
    pub fn leads(&mut self, from: &str, to: &str) -> Result<bool, RpcError> {
        Ok(self.behind(from, &HashSet::from([to.to_string()]))?.contains(to))
    }

    /// Those of `to` that a commit comes after, or is. One walk for all, however many there are.
    fn behind(&mut self, from: &str, to: &HashSet<String>) -> Result<HashSet<String>, RpcError> {
        let mut found: HashSet<String> = to.iter().filter(|t| *t == from).cloned().collect();
        if found.len() == to.len() {
            return Ok(found);
        }
        // What all of them come after need not be walked through. One can come after another, so to stop at
        // each would hide those behind it. If Git says a wrong one here, some are not found.
        let all: Vec<&str> = to.iter().map(String::as_str).collect();
        in_time(self.until)?;
        let base = match all[..] {
            [one] => one.to_string(),
            _ => String::from_utf8_lossy(&self.repo.ask(&[&["merge-base", "--octopus"][..], &all].concat(), None, &[], &[], &[0, 1])?).lines().next().unwrap_or_default().to_string(),
        };
        let between = self.list(from, &[&base[..]].into_iter().filter(|b| is_hash(b)).collect::<Vec<_>>(), MAX_WALK)?;
        if between.len() > MAX_WALK {
            return Err(failed("the branch is too far from the one on the server to look at everything in between; push with Git"));
        }
        self.read(&between)?;
        let (mut next, mut been) = (vec![from], HashSet::new());
        while let Some(c) = next.pop() {
            for p in self.seen.get(c).map(|c| &c.parents[..]).unwrap_or_default() {
                if been.insert(p.as_str()) {
                    found.extend(to.get(p).cloned());
                    next.push(p);
                }
            }
        }
        Ok(found)
    }

    /// The commits that `head` has and none of `known` has, the newest first.
    pub fn going(&mut self, head: &str, known: &[&str]) -> Result<Vec<Commit>, RpcError> {
        let ids = self.list(head, known, MAX_COMMITS)?;
        if ids.len() > MAX_COMMITS {
            return Err(failed(format!("more than {MAX_COMMITS} commits would go, too many to look at; push with Git")));
        }
        self.read(&ids)?;
        let set: HashSet<&String> = ids.iter().collect();
        // All of them come from `head`, and what comes before them is on the server. A commit that only
        // seems to be there would go without being shown.
        let ends: HashSet<String> = match ids.is_empty() {
            true => HashSet::from([head.to_string()]),
            false => ids.iter().flat_map(|i| self.seen[i].parents.clone()).filter(|p| !set.contains(p)).collect(),
        };
        if !ids.is_empty() && !set.contains(&head.to_string()) {
            return Err(odd());
        }
        if ends.len() > MAX_ENDS {
            return Err(failed(format!("these commits come after more than {MAX_ENDS} others, too many to look at; push with Git")));
        }
        let mut open = ends.clone();
        for k in known {
            if !open.is_empty() {
                let found = self.behind(k, &open)?;
                open.retain(|e| !found.contains(e));
            }
        }
        if !open.is_empty() {
            return Err(odd());
        }
        self.read(&ends.into_iter().collect::<Vec<_>>())?;
        Ok(ids.iter().map(|i| self.seen[i].clone()).collect())
    }

    /// Look through every file that is new in these commits, also in those that a later one changes back,
    /// at the names of what is new, and at everything the commits say. Returns what needs a clear yes.
    pub fn warnings(&self, commits: &[Commit], mask: &Masker) -> Result<Vec<String>, RpcError> {
        const KEY: &str = "holds something that looks like a key or another value that masking hides.";
        let mut work = Work::new(self.until);
        let mut out = vec![];
        // All of a commit goes: who made it, and lines that no program shows.
        let raw = self.repo.objects("commit", &commits.iter().map(|c| c.id.as_str()).collect::<Vec<_>>())?;
        for c in commits {
            work.time()?;
            if mask.holds(&c.message) {
                out.push(format!("The message of the commit {} {KEY}", short(&c.id)));
            } else if mask.holds(&String::from_utf8_lossy(&raw[&c.id])) {
                out.push(format!("The commit {} {KEY} It is not in the message, but in a name, an address or another line of its head.", short(&c.id)));
            }
        }
        // Hidden first, and cut then.
        let shown = |path: &str| file_shown(&mask.at(MaskPlace::Stored).text(path));
        let mut files: BTreeMap<String, (String, &str)> = BTreeMap::new();
        let mut names: BTreeMap<String, &str> = BTreeMap::new();
        let mut folders = 0;
        let tree = |p: &String| self.seen.get(p).map(|p| p.tree.clone()).ok_or_else(odd);
        let mut level = vec![];
        for c in commits {
            level.push(Folder { commit: &c.id, path: String::new(), id: c.tree.clone(), before: c.parents.iter().map(tree).collect::<Result<_, _>>()?, named: false });
        }
        while !level.is_empty() {
            level.retain(|f| !f.before.contains(&f.id));
            folders += level.len();
            let mut next = vec![];
            for part in self.together(&level, &mut work)? {
                let want: HashSet<&str> = part.iter().flat_map(|f| f.before.iter().chain([&f.id])).map(String::as_str).collect();
                let raw = self.repo.objects("tree", &want.into_iter().collect::<Vec<_>>())?;
                let mut trees: HashMap<&str, Vec<Item>> = HashMap::new();
                for (id, b) in &raw {
                    let all = items(b, self.repo.long).ok_or_else(odd)?;
                    work.entries(all.len())?;
                    trees.insert(id, all);
                }
                // By name, as some folders have many thousands.
                let mut was: HashMap<&str, HashMap<&[u8], (Is, &str)>> = HashMap::new();
                for b in part.iter().flat_map(|f| &f.before) {
                    was.entry(b).or_insert_with(|| trees[&b[..]].iter().map(|i| (&i.name[..], (is(i), &i.id[..]))).collect());
                }
                for f in part {
                    let before: Vec<_> = f.before.iter().map(|b| &was[&b[..]]).collect();
                    work.entries(trees[&f.id[..]].len().saturating_mul(1 + before.len()))?;
                    for i in &trees[&f.id[..]] {
                        let was: Vec<(Is, &str)> = before.iter().filter_map(|b| b.get(&i.name[..]).copied()).collect();
                        if was.contains(&(is(i), &i.id)) {
                            continue;
                        }
                        let path = format!("{}{}", f.path, String::from_utf8_lossy(&i.name));
                        work.path(&path)?;
                        let named = f.named || !was.is_empty();
                        if !named && !names.contains_key(&path) && mask.holds(&path) {
                            names.insert(path.clone(), f.commit);
                        }
                        match is(i) {
                            Is::Submodule => {}
                            // With a key in the name of a folder, its files are not named one by one.
                            Is::Folder => next.push(Folder { commit: f.commit, named: names.contains_key(&path), path: path + "/", id: i.id.clone(), before: was.iter().filter(|w| w.0 == Is::Folder).map(|w| w.1.to_string()).collect() }),
                            Is::File => _ = files.entry(i.id.clone()).or_insert((path, f.commit)),
                        }
                        if files.len().max(folders + next.len()) > MAX_NEW {
                            return Err(large());
                        }
                    }
                }
            }
            level = next;
        }
        out.extend(names.iter().map(|(path, commit)| format!("The name of {} in the commit {} {KEY}", shown(path), short(commit))));
        let about = |id: &str, why: &str| {
            let (path, commit) = &files[id];
            format!("{} in the commit {} {why}", shown(path), short(commit))
        };
        let mut found = vec![];
        for part in self.portions(files.keys().map(String::as_str).collect(), |id| found.push(about(id, "is too large to look for keys in it.")))? {
            for (id, b) in self.repo.objects("blob", &part)? {
                work.time()?;
                if b.starts_with(b"version https://git-lfs.github.com/spec/") {
                    return Err(failed(about(&id, "is kept with Git LFS, which a hook of the repository sends; push with Git")));
                }
                if mask.holds(&String::from_utf8_lossy(&b)) {
                    found.push(about(&id, &format!("{KEY} Everyone who gets the repository can read it, also if a later commit takes it out.")));
                }
            }
        }
        found.sort();
        out.extend(found);
        let more = out.len().saturating_sub(MAX_WARNINGS);
        out.truncate(MAX_WARNINGS);
        if more > 0 {
            out.push(format!("The same goes for {more} more."));
        }
        Ok(out)
    }

    fn sizes(&self, ids: &[&str]) -> Result<HashMap<String, u64>, RpcError> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let said = self.repo.run(&["cat-file", "--batch-check=%(objectname) %(objectsize)"], Some((ids.join("\n") + "\n").into_bytes()), &[], &[])?;
        Ok(String::from_utf8_lossy(&said).lines().filter_map(|l| l.split_once(' ').and_then(|(i, n)| Some((i.to_string(), n.parse().ok()?)))).collect())
    }

    /// Folders in portions that fit into memory with those they are compared with.
    fn together<'f, 'c>(&self, level: &'f [Folder<'c>], work: &mut Work) -> Result<Vec<&'f [Folder<'c>]>, RpcError> {
        let ids: HashSet<&str> = level.iter().flat_map(|f| f.before.iter().chain([&f.id])).map(String::as_str).collect();
        let sizes = self.sizes(&ids.into_iter().collect::<Vec<_>>())?;
        let (mut out, mut from, mut room, mut with) = (vec![], 0, AT_ONCE, HashSet::new());
        for (n, f) in level.iter().enumerate() {
            work.time()?;
            // One that is not there is asked for all the same, which says so.
            let size = |with: &HashSet<&str>| f.before.iter().chain([&f.id]).map(String::as_str).filter(|i| !with.contains(i)).collect::<HashSet<_>>().into_iter().map(|i| sizes.get(i).copied().unwrap_or(0)).sum::<u64>();
            let mut more = size(&with);
            if more > room && n > from {
                out.push(&level[from..n]);
                (from, room) = (n, AT_ONCE);
                with.clear();
                more = size(&with);
            }
            room = room.checked_sub(more).ok_or_else(large)?;
            with.extend(f.before.iter().chain([&f.id]).map(String::as_str));
        }
        out.extend(Some(&level[from..]).filter(|l| !l.is_empty()));
        Ok(out)
    }

    /// Files in portions that fit into memory. Those that alone do not are told.
    fn portions<'i>(&self, ids: Vec<&'i str>, mut too_large: impl FnMut(&str)) -> Result<Vec<Vec<&'i str>>, RpcError> {
        let sizes = self.sizes(&ids)?;
        let (mut out, mut room, mut all): (Vec<Vec<&str>>, _, _) = (vec![], 0, 0);
        for id in ids {
            // One that is not there is asked for all the same, which says so.
            let size = sizes.get(id).copied().unwrap_or(0);
            if size > AT_ONCE {
                too_large(id);
                continue;
            }
            all += size;
            if all > MAX_BYTES {
                return Err(large());
            }
            if out.is_empty() || size > room {
                out.push(vec![]);
                room = AT_ONCE;
            }
            room -= size;
            out.last_mut().into_iter().for_each(|l| l.push(id));
        }
        Ok(out)
    }
}

pub(super) fn short(id: &str) -> &str {
    id.get(..10).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looking_has_an_end() {
        let soon = Instant::now() + MAX_TIME;
        let mut w = Work { entries: 10, ..Work::new(soon) };
        assert!(w.entries(10).is_ok() && w.entries(1).unwrap_err().message.contains("too much"));
        let mut w = Work { until: Instant::now(), ..Work::new(soon) };
        assert!(w.entries(0).unwrap_err().message.contains("too long"));
        let mut w = Work { paths: 5, ..Work::new(soon) };
        assert!(w.path("abcde").is_ok() && w.path("f").is_err());
        assert!(Work::new(soon).path(&"x".repeat(MAX_PATH + 1)).is_err());
    }

    #[test]
    fn a_commit_says_what_is_before_it() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let raw = format!("tree {a}\nparent {b}\nauthor Ada <ada@example.org> 1 +0000\ncommitter x <y> 1 +0000\ngpgsig -----\n parent {a}\n x\n\nSubject\n\nparent {a}\nmore\n");
        let c = Commit::parse("x", raw.as_bytes()).unwrap();
        assert_eq!((&c.parents[..], &*c.author, c.subject(), c.rest()), (&[b.clone()][..], "Ada <ada@example.org>", "Subject", &*format!("parent {a}\nmore")));
        for bad in [format!("parent {b}\n\nx"), format!("tree {a}\nparent x\n\n"), "tree x\n\n".into()] {
            assert_eq!(Commit::parse("x", bad.as_bytes()), None, "{bad}");
        }
    }
}
