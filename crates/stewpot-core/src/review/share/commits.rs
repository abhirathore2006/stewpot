//! Which commits a push sends, and what is in them (REV-12). Git walks through the history, and what it
//! says is believed only as far as the commits themselves say so, each hashed again: an agent can write
//! into the project's objects, and could make a commit look like one that the server has.

use std::collections::{BTreeMap, HashMap, HashSet};

use stewpot_protocol::RpcError;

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
}

/// What a file is in a commit, and what it was in those before.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Folder {
    path: String,
    id: String,
    before: Vec<String>,
}

fn odd() -> RpcError {
    failed("the history of this repository is not what its commits say; `git fsck` tells more. Do not push before it finds nothing")
}

impl<'a, 'r> History<'a, 'r> {
    pub fn new(repo: &'a Repo<'r>) -> Self {
        History { repo, seen: HashMap::new() }
    }

    fn read(&mut self, ids: &[String]) -> Result<(), RpcError> {
        let new: Vec<&str> = ids.iter().map(String::as_str).filter(|i| !self.seen.contains_key(*i)).collect::<HashSet<_>>().into_iter().collect();
        for part in new.chunks(10_000) {
            for (id, b) in self.repo.objects("commit", part)? {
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
        let ask: String = std::iter::once(format!("{from}\n")).chain(not.iter().map(|n| format!("^{n}\n"))).collect();
        let said = self.repo.run(&["rev-list", "--topo-order", &format!("--max-count={}", most + 1), "--stdin"], Some(ask.into_bytes()), &[], &[])?;
        String::from_utf8_lossy(&said).lines().map(|l| is_hash(l).then(|| l.to_string()).ok_or_else(odd)).collect()
    }

    /// Whether a commit comes after another, by the parents that the commits themselves name.
    pub fn leads(&mut self, from: &str, to: &str) -> Result<bool, RpcError> {
        if from == to {
            return Ok(true);
        }
        let between = self.list(from, &[to], MAX_WALK)?;
        if between.len() > MAX_WALK {
            return Err(failed("the branch is too far from the one on the server to look at everything in between; push with Git"));
        }
        self.read(&between)?;
        let (mut next, mut been) = (vec![from], HashSet::new());
        while let Some(c) = next.pop() {
            for p in self.seen.get(c).map(|c| &c.parents[..]).unwrap_or_default() {
                if p == to {
                    return Ok(true);
                }
                if been.insert(p.as_str()) {
                    next.push(p);
                }
            }
        }
        Ok(false)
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
        for e in &ends {
            let mut there = false;
            for k in known {
                there = there || self.leads(k, e)?;
            }
            if !there {
                return Err(odd());
            }
        }
        self.read(&ends.into_iter().collect::<Vec<_>>())?;
        Ok(ids.iter().map(|i| self.seen[i].clone()).collect())
    }

    /// Look through every file that is new in these commits, also in those that a later one changes back,
    /// and at what the commits say. Returns what needs a clear yes.
    pub fn warnings(&self, commits: &[Commit], mask: &Masker) -> Result<Vec<String>, RpcError> {
        let mut out: Vec<String> = commits.iter().filter(|c| mask.holds(&c.message) || mask.holds(&c.author)).map(|c| format!("The message or the author of the commit {} holds something that looks like a key or another value that masking hides.", short(&c.id))).collect();
        let mut files: BTreeMap<String, (String, &str)> = BTreeMap::new();
        let mut trees: HashMap<String, Vec<Item>> = HashMap::new();
        for c in commits {
            let tree = |p: &String| self.seen.get(p).map(|p| p.tree.clone()).ok_or_else(odd);
            let mut level = vec![Folder { path: String::new(), id: c.tree.clone(), before: c.parents.iter().map(tree).collect::<Result<_, _>>()? }];
            while !level.is_empty() {
                level.retain(|f| !f.before.contains(&f.id));
                let want: HashSet<&str> = level.iter().flat_map(|f| f.before.iter().chain([&f.id])).map(String::as_str).filter(|i| !trees.contains_key(*i)).collect();
                for (id, b) in self.repo.objects("tree", &want.into_iter().collect::<Vec<_>>())? {
                    trees.insert(id, items(&b, self.repo.long).ok_or_else(odd)?);
                }
                if trees.len() > MAX_NEW || files.len() > MAX_NEW {
                    return Err(failed("too many files changed in these commits to look for keys in them; push with Git"));
                }
                let mut next = vec![];
                for f in &level {
                    for i in &trees[&f.id] {
                        let was: Vec<&Item> = f.before.iter().filter_map(|b| trees[b].iter().find(|w| w.name == i.name)).collect();
                        if i.is_repository() || was.iter().any(|w| w.id == i.id) {
                            continue;
                        }
                        let path = format!("{}{}", f.path, String::from_utf8_lossy(&i.name));
                        match i.is_dir() {
                            true => next.push(Folder { path: path + "/", id: i.id.clone(), before: was.iter().filter(|w| w.is_dir()).map(|w| w.id.clone()).collect() }),
                            false => _ = files.entry(i.id.clone()).or_insert((path, &c.id)),
                        }
                    }
                }
                level = next;
            }
        }
        let about = |id: &str, why: &str| {
            let (path, commit) = &files[id];
            format!("{} in the commit {} {why}", stewpot_protocol::file_shown(path), short(commit))
        };
        let mut found = vec![];
        for part in self.portions(files.keys().map(String::as_str).collect(), |id| found.push(about(id, "is too large to look for keys in it.")))? {
            for (id, b) in self.repo.objects("blob", &part)? {
                if b.starts_with(b"version https://git-lfs.github.com/spec/") {
                    return Err(failed(about(&id, "is kept with Git LFS, which a hook of the repository sends; push with Git")));
                }
                if mask.holds(&String::from_utf8_lossy(&b)) {
                    found.push(about(&id, "holds something that looks like a key or another value that masking hides. Everyone who gets the repository can read it, also if a later commit takes it out."));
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

    /// Files in portions that fit into memory. Those that alone do not are told.
    fn portions<'i>(&self, ids: Vec<&'i str>, mut large: impl FnMut(&str)) -> Result<Vec<Vec<&'i str>>, RpcError> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let said = self.repo.run(&["cat-file", "--batch-check=%(objectname) %(objectsize)"], Some((ids.join("\n") + "\n").into_bytes()), &[], &[])?;
        let said = String::from_utf8_lossy(&said).into_owned();
        let sizes: HashMap<&str, u64> = said.lines().filter_map(|l| l.split_once(' ').and_then(|(i, n)| Some((i, n.parse().ok()?)))).collect();
        let (mut out, mut room, mut all) = (vec![], 0, 0);
        for id in ids {
            // One that is not there is asked for all the same, which says so.
            let size = sizes.get(id).copied().unwrap_or(0);
            if size > AT_ONCE {
                large(id);
                continue;
            }
            all += size;
            if all > MAX_BYTES {
                return Err(failed("too much changed in these commits to look for keys in it; push with Git"));
            }
            if out.is_empty() || size > room {
                out.push(vec![]);
                room = AT_ONCE;
            }
            room -= size;
            out.last_mut().into_iter().for_each(|l: &mut Vec<&str>| l.push(id));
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
