//! Path resolution: the host side of the policy crate's "resolved, absolute,
//! clean paths only" contract.

use std::path::{Component, Path, PathBuf};

/// Lexically clean a path (drop `.`, apply `..`), then resolve symlinks in the
/// longest prefix that exists, so a link cannot move a path outside a checked root. A link to
/// something that is not there yet leads there too: a write would make it. One that begins nowhere, such as `.` or
/// `../x`, begins in the current folder.
pub fn normalize(p: &Path) -> PathBuf {
    // Before anything is cleaned: `.` would be nothing then, and `../x` would be `x`.
    match (p.has_root(), std::env::current_dir()) {
        (false, Ok(here)) => follow(&here.join(p), 0),
        _ => follow(p, 0),
    }
}

/// As many links in a row as systems follow.
const MOST_LINKS: u32 = 40;

fn follow(p: &Path, links: u32) -> PathBuf {
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    // Find the longest existing ancestor and canonicalize it.
    let mut existing = clean.clone();
    let mut tail: Vec<std::ffi::OsString> = vec![];
    loop {
        if let Ok(canon) = std::fs::canonicalize(&existing) {
            let mut out = canon;
            for t in tail.iter().rev() {
                out.push(t);
            }
            return usual_name(strip_verbatim(out));
        }
        if let Some((to, at)) = std::fs::read_link(&existing).ok().zip(existing.parent()).filter(|_| links < MOST_LINKS) {
            // Its folder first: `..` in the link starts from where that really is.
            let mut out = follow(&follow(at, links + 1).join(to), links + 1);
            out.extend(tail.iter().rev());
            return out;
        }
        match (existing.file_name().map(|s| s.to_os_string()), existing.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                existing = parent.to_path_buf();
            }
            _ => return clean,
        }
    }
}

/// A Mac shows the disk with the user's files in a second place too, and `canonicalize` leaves that as it is. Where both
/// names lead to the same file, the usual one counts.
#[cfg(target_os = "macos")]
fn usual_name(p: PathBuf) -> PathBuf {
    let Ok(rest) = p.strip_prefix("/System/Volumes/Data") else { return p };
    let usual = Path::new("/").join(rest);
    let there = |p: &Path| p.ancestors().find_map(file_id);
    // Of what is not there yet, its folder decides. At the top the two are different folders.
    match rest.components().next().is_some() && there(&p) == there(&usual) {
        true => usual,
        false => p,
    }
}

#[cfg(not(target_os = "macos"))]
fn usual_name(p: PathBuf) -> PathBuf {
    p
}

#[cfg(windows)]
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

#[cfg(not(windows))]
fn strip_verbatim(p: PathBuf) -> PathBuf {
    p
}

/// The built-in deny rules: folders with credentials, and Stewpot's own. Those that could count as its own
/// one day are closed too, or an agent could write settings there that then count.
pub fn closed(home: &Path, data_dir: &Path) -> Vec<stewpot_policy::Rule> {
    use stewpot_policy::{Layer, Matcher, PathPattern, Rule};
    let mut out = stewpot_policy::default_deny(&to_policy_path(home), &to_policy_path(data_dir));
    for d in stewpot_protocol::folders::Folders::mine(home).all().map(normalize).iter().filter(|d| !d.starts_with(normalize(data_dir))) {
        out.push(Rule::new(format!("default.state.{}", d.display()), Layer::System, Matcher::Path(PathPattern::Under(to_policy_path(d)))));
    }
    out
}

/// What a file is on its disk, whatever name leads to it.
#[cfg(unix)]
pub(crate) fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
pub(crate) fn file_id(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// The forward-slash string form the policy crate matches on.
pub fn to_policy_path(p: &Path) -> String {
    #[allow(unused_mut)]
    let mut s = p.to_string_lossy().replace('\\', "/");
    // A backslash next to a slash, as in the search pattern `/\.git/`. Not on Windows, where two
    // slashes at the start name another machine.
    #[cfg(unix)]
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    if s.len() > 1 {
        s.trim_end_matches('/').to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_link_to_what_is_not_there_leads_there() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let ws = top.join("ws/deep");
        std::fs::create_dir_all(&ws).unwrap();
        symlink(top.join("out"), ws.join("file")).unwrap();
        symlink("../../up", ws.join("near")).unwrap();
        symlink("file", ws.join("twice")).unwrap();
        symlink("round", ws.join("round")).unwrap();
        for (at, to) in [("file", "out"), ("file/x/y", "out/x/y"), ("near", "up"), ("twice", "out"), ("new/x", "ws/deep/new/x")] {
            assert_eq!(normalize(&ws.join(at)), top.join(to), "{at}");
        }
        normalize(&ws.join("round/x"));
    }

    #[cfg(unix)]
    #[test]
    fn backslashes_give_clean_policy_paths() {
        assert_eq!(to_policy_path(Path::new("/\\.git")), "/.git");
        assert_eq!(to_policy_path(Path::new("/w/\\\\x/")), "/w/x");
        // Still refused by the policy, which accepts no dot-dot.
        assert_eq!(to_policy_path(Path::new("/w/\\../x")), "/w/../x");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_second_place_of_the_disk_is_the_usual_one() {
        let dir = tempfile::tempdir().unwrap();
        let ws = normalize(dir.path());
        let second = |p: &str| normalize(Path::new(&format!("/System/Volumes/Data{}/{p}", ws.display())));
        std::fs::write(ws.join("a"), "").unwrap();
        assert_eq!((second("a"), second("new/b")), (ws.join("a"), ws.join("new/b")));
        // Not the same folder as `/`.
        assert_eq!(normalize(Path::new("/System/Volumes/Data")), Path::new("/System/Volumes/Data"));
    }

    #[test]
    fn dot_dot_cannot_escape() {
        let dir = tempfile::tempdir().unwrap();
        let ws = normalize(dir.path());
        let p = normalize(&ws.join("a/../../etc/passwd"));
        assert!(!p.starts_with(&ws));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let ws = normalize(dir.path());
        std::os::unix::fs::symlink("/etc", ws.join("link")).unwrap();
        let p = normalize(&ws.join("link/hosts"));
        assert!(!p.starts_with(&ws), "{p:?}");
        let new = normalize(&ws.join("new/dir/file.txt"));
        assert!(new.starts_with(&ws));
    }
}
