//! Objects of a repository (REV-9). Git takes what is stored under an ID for what the ID says, without a
//! look, and an agent can write there. So all that is read is hashed again, and the folders of the new
//! commit are made here from those of the last one: only those on the way to a picked file change.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sha1::Digest;

/// An ID as it is written. By hand, as looking through a history does this many million times.
fn hex(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() * 2);
    for n in b.iter().flat_map(|b| [b >> 4, b & 15]) {
        out.push(char::from(b"0123456789abcdef"[usize::from(n)]));
    }
    out
}

/// The ID of an object, as Git makes it.
pub(in crate::review) fn id(kind: &str, bytes: &[u8], long: bool) -> String {
    let head = format!("{kind} {}\0", bytes.len());
    match long {
        true => hex(&sha2::Sha256::new().chain_update(head).chain_update(bytes).finalize()),
        false => hex(&sha1::Sha1::new().chain_update(head).chain_update(bytes).finalize()),
    }
}

/// Something in a folder.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::review) struct Item {
    /// As it is written there: old repositories have some that Git writes no more.
    pub mode: Vec<u8>,
    pub name: Vec<u8>,
    pub id: String,
}

impl Item {
    pub fn is_dir(&self) -> bool {
        self.mode == b"40000" || self.mode == b"040000"
    }

    pub fn is_repository(&self) -> bool {
        self.mode == b"160000"
    }
}

/// What is in a folder. `None` when it cannot be understood.
pub(in crate::review) fn items(mut b: &[u8], long: bool) -> Option<Vec<Item>> {
    let size = if long { 32 } else { 20 };
    let mut out = vec![];
    while !b.is_empty() {
        let end = b.iter().position(|b| *b == 0)?;
        let space = b[..end].iter().position(|b| *b == b' ')?;
        let (mode, name) = (b[..space].to_vec(), b[space + 1..end].to_vec());
        let id = b.get(end + 1..end + 1 + size)?;
        if mode.is_empty() || !mode.iter().all(u8::is_ascii_digit) || name.is_empty() || name.contains(&b'/') {
            return None;
        }
        out.push(Item { mode, name, id: hex(id) });
        b = &b[end + 1 + size..];
    }
    Some(out)
}

fn bytes(items: &[Item]) -> Vec<u8> {
    // A folder is sorted as if its name ended with a slash.
    let key = |i: &Item| [&i.name[..], if i.is_dir() { b"/" } else { b"" }].concat();
    let mut items: Vec<&Item> = items.iter().collect();
    items.sort_by_key(|i| key(i));
    let raw = |id: &str| (0..id.len()).step_by(2).filter_map(|n| u8::from_str_radix(&id[n..n + 2], 16).ok()).collect::<Vec<_>>();
    items.iter().flat_map(|i| [&i.mode[..], b" ", &i.name, b"\0", &raw(&i.id)].concat()).collect()
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The folders above a path, from the top.
pub(in crate::review) fn above(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(n, _)| &path[..n])
}

/// The last commit's folders on the way to some files.
pub(in crate::review) struct Trees {
    dirs: BTreeMap<String, Vec<Item>>,
    long: bool,
}

/// New folders by their ID, those further down first, and the ID of the topmost.
pub(in crate::review) type Built = (Vec<(String, Vec<u8>)>, String);

impl Trees {
    /// `get` gives the content of folders by their ID, and has checked it.
    pub fn load<E>(root: Option<&str>, files: &[String], long: bool, get: impl Fn(&[&str]) -> Result<HashMap<String, Vec<u8>>, E>, odd: impl Fn() -> E) -> Result<Trees, E> {
        let mut t = Trees { dirs: BTreeMap::from([(String::new(), vec![])]), long };
        let mut want: Vec<(String, String)> = root.map(|r| (String::new(), r.to_string())).into_iter().collect();
        let mut deep = 0;
        while deep == 0 || !want.is_empty() {
            let ids: BTreeSet<&str> = want.iter().map(|w| w.1.as_str()).collect();
            let got = get(&ids.into_iter().collect::<Vec<_>>())?;
            for (dir, id) in &want {
                t.dirs.insert(dir.clone(), got.get(id).and_then(|b| items(b, long)).ok_or_else(&odd)?);
            }
            let next: BTreeSet<&str> = files.iter().filter_map(|f| above(f).nth(deep)).collect();
            want = next.into_iter().filter_map(|d| Some((d.to_string(), t.item(d).filter(|i| i.is_dir())?.id.clone()))).collect();
            deep += 1;
            if want.is_empty() && deep > 1 {
                break;
            }
        }
        Ok(t)
    }

    /// What the last commit has at a path.
    pub fn item(&self, path: &str) -> Option<&Item> {
        let (dir, name) = split(path);
        self.dirs.get(dir)?.iter().find(|i| i.name == name.as_bytes())
    }

    /// The folders with these files changed; `None` removes one. An error names the file that cannot be
    /// in it, and why.
    pub fn with(&self, files: &[(&str, Option<(&str, &str)>)], any_case: bool) -> Result<Built, (String, String)> {
        let mut dirs = self.dirs.clone();
        let mut dirty: BTreeSet<String> = BTreeSet::from([String::new()]);
        let mut gone = |dirs: &mut BTreeMap<String, Vec<Item>>, path: &str| {
            let (dir, name) = split(path);
            dirty.extend(above(path).map(String::from));
            if let Some(d) = dirs.get_mut(dir) {
                d.retain(|i| i.name != name.as_bytes());
            }
        };
        for (path, _) in files.iter().filter(|f| f.1.is_none()) {
            gone(&mut dirs, path);
            // Git keeps no empty folders.
            let up: Vec<&str> = above(path).collect();
            for d in up.into_iter().rev() {
                if dirs.get(d).is_some_and(Vec::is_empty) {
                    dirs.remove(d);
                    gone(&mut dirs, d);
                }
            }
        }
        dirty.extend(files.iter().flat_map(|f| above(f.0)).map(String::from));
        let folder = || Item { mode: b"40000".to_vec(), name: vec![], id: String::new() };
        for (path, new) in files {
            let Some((mode, id)) = new else { continue };
            let refuse = |why: &str| Err((path.to_string(), why.to_string()));
            for at in above(path).chain([*path]) {
                let (dir, name) = split(at);
                let new = if at == *path { Item { mode: mode.as_bytes().to_vec(), id: id.to_string(), ..folder() } } else { folder() };
                let here = dirs.entry(dir.to_string()).or_default();
                let other_case = any_case && here.iter().any(|i| i.name != name.as_bytes() && String::from_utf8_lossy(&i.name).to_lowercase() == name.to_lowercase());
                match here.iter_mut().find(|i| i.name == name.as_bytes()) {
                    Some(i) if i.is_dir() != new.is_dir() || i.is_repository() => return refuse("in its place the last commit has something that was not picked"),
                    Some(i) if !new.is_dir() => *i = Item { name: i.name.clone(), ..new },
                    Some(_) => {}
                    None if other_case => {
                        return refuse("the last commit has this name with other upper and lower case letters; rename it with `git mv`");
                    }
                    None => here.push(Item { name: name.as_bytes().to_vec(), ..new }),
                }
            }
        }
        // From the bottom up, so that the ID of a folder is known when it is written into the one above.
        let mut order: Vec<&String> = dirty.iter().filter(|d| dirs.contains_key(*d)).collect();
        order.sort_by_key(|d| std::cmp::Reverse(if d.is_empty() { 0 } else { 1 + d.matches('/').count() }));
        let (mut out, mut top) = (vec![], String::new());
        for d in order {
            let b = bytes(&dirs[d]);
            let id = id("tree", &b, self.long);
            if d.is_empty() {
                top.clone_from(&id);
            } else if let Some(i) = dirs.get_mut(split(d).0).and_then(|up| up.iter_mut().find(|i| i.name == split(d).1.as_bytes())) {
                i.id.clone_from(&id);
            }
            out.push((id, b));
        }
        Ok((out, top))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_folders_are_as_git_makes_them() {
        assert_eq!(id("blob", b"", false), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(id("blob", b"", true), "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813");
        assert_eq!(id("tree", b"", false), "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        let item = |mode: &str, name: &str| Item { mode: mode.into(), name: name.into(), id: "1".repeat(40) };
        // `a.b` is before the folder `a`, and after the file `a`.
        let sorted = bytes(&[item("40000", "a"), item("100644", "a.b")]);
        assert_eq!(items(&sorted, false).unwrap(), [item("100644", "a.b"), item("40000", "a")]);
        assert_eq!(items(&sorted[..sorted.len() - 1], false), None);
        assert_eq!(items(b"100644 a/b\0", false), None);
    }

    #[test]
    fn only_the_way_to_a_file_changes() {
        let x = "1".repeat(40);
        let item = |mode: &str, name: &str| Item { mode: mode.into(), name: name.into(), id: x.clone() };
        let t = Trees { dirs: BTreeMap::from([(String::new(), vec![item("40000", "d"), item("100664", "old"), item("160000", "sub")]), ("d".into(), vec![item("100644", "f")])]), long: false };
        let new = Some(("100644", x.as_str()));
        let (made, top) = t.with(&[("e/g/h", new)], false).unwrap();
        assert_eq!(made.len(), 3);
        let root = items(&made.iter().find(|m| m.0 == top).unwrap().1, false).unwrap();
        assert_eq!(root.iter().map(|i| String::from_utf8_lossy(&i.name).into_owned()).collect::<Vec<_>>(), ["d", "e", "old", "sub"]);
        assert_eq!(root[2], item("100664", "old"));
        // The last file of a folder takes the folder with it, and a file can take its place.
        assert_eq!(items(&t.with(&[("d/f", None)], false).unwrap().0[0].1, false).unwrap().len(), 2);
        assert!(t.with(&[("d", new), ("d/f", None)], false).is_ok());
        for bad in ["d", "old/x", "sub/x", "sub"] {
            assert_eq!(t.with(&[(bad, new)], false).unwrap_err().0, bad);
        }
        assert!(t.with(&[("D/x", new)], true).is_err() && t.with(&[("D/x", new)], false).is_ok());
    }
}
