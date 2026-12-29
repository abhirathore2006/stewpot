//! Where agents can write, and what of the user's settings lies there or leads there (REV-12). Git and ssh
//! run outside the sandbox for a push, so neither a setting nor a program may come from such a place.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use stewpot_policy::{Matcher, PathPattern};
use stewpot_protocol::file_shown;

use crate::paths::normalize;
use crate::runtime::Runtime;
use crate::tool::{expand_path_scope, PlanEnv};

/// The places, each with what opens it.
pub(in crate::review) struct Theirs(Vec<(PathBuf, String)>);

impl Theirs {
    /// All that any agent, command, hook or server of the user can write: `own` are the folders of this
    /// project. One that runs outside the sandbox can write everywhere, and is not counted.
    pub fn of(rt: &Runtime, workspace: &Path, own: &[&Path]) -> Theirs {
        let mut all: Vec<(PathBuf, String)> = own.iter().map(|p| (p.to_path_buf(), "it is part of the project".to_string())).collect();
        all.push((rt.cfg.scratch_dir.clone(), "scratchpads are there".into()));
        all.push((rt.cfg.copies_dir.clone(), "copies of projects are there".into()));
        // Servers, hooks and plugins have folders of their own there.
        all.push((rt.cfg.data_dir.clone(), "Stewpot keeps its files there".into()));
        let cfg = rt.config_for(Some(&workspace.display().to_string()));
        if cfg.broken.is_some() {
            all.push(("/".into(), "your settings of Stewpot cannot be read, so it is not known where that is".into()));
        }
        let env = PlanEnv { workspace: workspace.into(), scratch: rt.cfg.scratch_dir.clone(), shared: Default::default(), home: rt.cfg.home.clone(), project: None };
        let mut open = |scope: &str, why: &str| {
            // Some take `~` for the home folder and some do not.
            let p = match scope {
                "~" => PathPattern::Under(rt.cfg.home.display().to_string()),
                s => expand_path_scope(s, &env),
            };
            all.extend(under(&p).map(|p| (p, format!("{why} opens it for writing"))));
        };
        cfg.write_roots.iter().for_each(|w| open(w, "[sandbox] write"));
        cfg.sandbox_allow.iter().flat_map(|a| &a.write).for_each(|w| open(w, "[[sandbox.allow]]"));
        cfg.hooks.iter().filter_map(|h| h.sandbox.as_ref()).flat_map(|g| &g.write).for_each(|w| open(w, "a hook in your settings"));
        cfg.setup.grants().flat_map(|g| &g.write).for_each(|w| open(w, "[setup]"));
        cfg.lsp_servers.grants().flat_map(|g| &g.write).for_each(|w| open(w, "[lsp_servers]"));
        cfg.external_agents.agents.values().flat_map(|a| a.writes()).for_each(|w| open(&w, "[external_agents]"));
        cfg.command_tools.iter().flat_map(|t| &t.def.capabilities.fs_write).for_each(|w| open(w, "a tool in your settings"));
        cfg.mcp_servers.iter().filter_map(|s| s.spec.sandbox.as_ref()).flat_map(|g| &g.write).for_each(|w| open(w, "[mcp_servers]"));
        let sessions = rt.all_meta();
        sessions.iter().flat_map(|m| &m.params.mcp_servers).filter_map(|s| s.sandbox.as_ref()).flat_map(|g| &g.write).for_each(|w| open(w, "a server of a session"));
        let rules = sessions.iter().flat_map(|m| &m.params.allow).map(|r| crate::config::rule_from_spec(r, stewpot_policy::Layer::Session, &env));
        for r in cfg.allow.iter().cloned().chain(rules) {
            if let Matcher::Path(p) | Matcher::Write(p) = &r.matcher {
                all.extend(under(p).map(|p| (p, "a rule allows to write there".to_string())));
            }
        }
        // What an agent wrote in another project counts here too.
        all.extend(sessions.iter().filter(|m| !m.workspace.is_empty()).map(|m| (PathBuf::from(&m.workspace), "it is the project of a session".to_string())));
        Theirs(all.into_iter().map(|(p, why)| (fs::canonicalize(&p).unwrap_or_else(|_| normalize(&p)), why)).filter(|p| p.0.is_absolute()).collect())
    }

    /// Whether one of these places decides what is at a path, and why it is one: the path is there, or a
    /// link on the way to it is.
    pub fn has(&self, path: &Path) -> Option<&str> {
        let (mut at, mut links) = (PathBuf::new(), 0);
        let mut rest: Vec<OsString> = path.components().rev().map(|c| c.as_os_str().into()).collect();
        while let Some(c) = rest.pop() {
            let next = if c == ".." { at.parent().unwrap_or(&at).to_path_buf() } else { at.join(&c) };
            match fs::read_link(&next) {
                Ok(to) => {
                    links += 1;
                    if links > 40 {
                        return Some("its links do not end");
                    }
                    rest.extend(to.components().rev().map(|c| OsString::from(c.as_os_str())));
                }
                // In the letter case that the disk has.
                Err(_) => at = fs::canonicalize(&next).unwrap_or(next),
            }
            if let Some(p) = self.0.iter().find(|p| at.starts_with(&p.0)) {
                return Some(&p.1);
            }
        }
        None
    }

    /// The folders of the user's `PATH` that are in none of these places.
    pub fn folders(&self, rt: &Runtime) -> OsString {
        let path = rt.cfg.path.clone().or_else(|| std::env::var_os("PATH")).unwrap_or_default();
        let fine = |d: &PathBuf| d.is_absolute() && self.has(d).is_none();
        std::env::join_paths(std::env::split_paths(&path).filter(fine)).unwrap_or_default()
    }

    /// The Git of these folders.
    pub fn git(&self, rt: &Runtime) -> Result<PathBuf, String> {
        let name = format!("git{}", std::env::consts::EXE_SUFFIX);
        if let Some(p) = self.program(&name, &self.folders(rt))? {
            return Ok(p);
        }
        // A session that was once open in `/` makes every folder one of theirs. What belongs to the system is still
        // nothing that an agent can write.
        let path = rt.cfg.path.clone().or_else(|| std::env::var_os("PATH")).unwrap_or_default();
        std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(&name)).find(|p| runs(p) && of_system(p)).ok_or_else(|| "Git is not installed, or only in folders where an agent can write, such as those that `[sandbox] write` opens".into())
    }

    /// The program that a shell starts for a name: the first in these folders. When that one is in such a
    /// place, or a link there leads to one, it is refused, as a later one is not what would run. That counts
    /// also for one that is not there yet, or cannot be started now.
    pub fn program(&self, name: &str, path: &OsStr) -> Result<Option<PathBuf>, String> {
        for p in std::env::split_paths(path).map(|d| d.join(name)) {
            if fs::symlink_metadata(&p).is_err() {
                continue;
            }
            if let Some(why) = self.has(&p) {
                return Err(format!("the first {} on the PATH is, or leads to a place, {}", file_shown(name), self.says(&p, why)));
            }
            if runs(&p) {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    /// What a command line starts by its name alone that comes from these places. It is not known which of
    /// the words is a program, so all are looked for.
    pub fn started(&self, command: &str, path: &OsStr) -> Option<String> {
        names(command).iter().find_map(|n| self.program(n, path).err())
    }

    /// What a command line names of these places by a path. What a script does in its turn, or a variable
    /// holds, is not known.
    pub fn named(&self, command: &str, home: &Path) -> Option<String> {
        paths(command, home).into_iter().find_map(|p| Some(self.says(&p, self.has(&p)?)))
    }

    /// Said about such a file.
    pub fn says(&self, file: &Path, why: &str) -> String {
        format!("{}, where an agent can write ({why})", file_shown(&file.display().to_string()))
    }
}

/// The folder that a pattern opens, or the one that all it fits are in.
fn under(p: &PathPattern) -> Option<PathBuf> {
    let p = match p {
        PathPattern::Exact(p) | PathPattern::Under(p) => p.as_str(),
        PathPattern::Glob(p) => match p[..p.find(['*', '?']).unwrap_or(p.len())].rfind('/') {
            Some(0) => "/",
            Some(n) => &p[..n],
            None => return None,
        },
    };
    Path::new(p).is_absolute().then(|| p.into())
}

/// The words of a line as a shell splits it, without quotes.
pub(crate) fn words(line: &str) -> Vec<String> {
    let (mut out, mut word, mut some, mut quote) = (vec![], String::new(), false, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', None | Some('"')) => word.extend(chars.next()),
            (c, Some(q)) if c == q => quote = None,
            (c, Some(_)) => word.push(c),
            ('"' | '\'', None) => (quote, some) = (Some(c), true),
            (c, None) if c.is_whitespace() || ";|&()<>`".contains(c) => {
                if some || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                some = false;
            }
            (c, None) => word.push(c),
        }
    }
    if some || !word.is_empty() {
        out.push(word);
    }
    out
}

/// Whether only the system's administrator can change what is at a path, on the whole way to it. When Stewpot runs
/// as that one, so do its agents, and nothing is.
#[cfg(unix)]
fn of_system(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return false;
    }
    let (mut at, mut links) = (PathBuf::from("/"), 0);
    let mut rest: Vec<OsString> = path.components().rev().map(|c| c.as_os_str().into()).collect();
    while let Some(c) = rest.pop() {
        at = if c == ".." { at.parent().unwrap_or(&at).into() } else { at.join(&c) };
        let Ok(m) = fs::symlink_metadata(&at) else { return false };
        if m.uid() != 0 || !m.is_symlink() && m.mode() & 0o022 != 0 {
            return false;
        }
        if m.is_symlink() {
            links += 1;
            let Some(to) = fs::read_link(&at).ok().filter(|_| links <= 40) else { return false };
            at.pop();
            rest.extend(to.components().rev().map(|c| OsString::from(c.as_os_str())));
        }
    }
    true
}

#[cfg(not(unix))]
fn of_system(_: &Path) -> bool {
    false
}

fn runs(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    p.is_file()
}

/// The words of a command line, and of each command that is one word of it.
fn all_words(line: &str) -> Vec<String> {
    let (mut out, mut lines) = (vec![], vec![line.to_string()]);
    while let Some(line) = lines.pop() {
        for w in words(&line) {
            // Shorter each time, as the quotes or the other words are gone.
            if w.len() < line.len() && w.contains(char::is_whitespace) {
                lines.push(w.clone());
            }
            out.push(w);
        }
    }
    out
}

/// What can be the name of a program in a command line, as in `x`, `!x` and `ProxyCommand=x`.
fn names(line: &str) -> Vec<String> {
    let is = |n: &&str| !n.is_empty() && *n != "." && *n != ".." && !n.starts_with('-') && !n.contains(|c: char| c == '/' || c == '$' || c.is_whitespace());
    all_words(line).iter().flat_map(|w| w.split(['=', '!', ':', ',']).filter(is).map(String::from).collect::<Vec<_>>()).collect()
}

/// Every path from the root or the home folder that a command line names, also inside a command that is
/// one word of it. Rather one too many than one too few.
fn paths(line: &str, home: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for w in all_words(line) {
        // As in `-F/a`, `--file=/a`, `!/a` and `PATH=/a:/b`.
        let starts = w.char_indices().filter(|(n, c)| *n == 0 || matches!(c, '/' | '~' | '$' | '%') && (w[..*n].ends_with(['=', ':', ',', '!']) || w.starts_with('-') && !w[..*n].contains(['/', '~', '$', '%'])));
        for (n, _) in starts {
            let from = &w[n..];
            for p in [from, from.split([':', ',']).next().unwrap_or_default()] {
                let at = ["~", "$HOME", "${HOME}", "%d"].iter().find_map(|h| p.strip_prefix(h)).filter(|r| r.is_empty() || r.starts_with('/'));
                match at {
                    Some(rest) => out.push(home.join(rest.trim_start_matches('/'))),
                    None if p.starts_with('/') => out.push(p.into()),
                    None => {}
                }
            }
        }
    }
    out
}

// With the paths of Unix. Elsewhere no push starts, as `git` is not found by that name.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Also when a session was once open in `/`, so that every folder counts as one of an agent.
    #[cfg(unix)]
    #[test]
    fn what_belongs_to_the_system_is_nobody_elses() {
        // SAFETY: as above.
        assert_eq!(of_system(Path::new("/bin/sh")), unsafe { libc::geteuid() } != 0);
        let t = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/bin/sh", t.path().join("sh")).unwrap();
        assert!(!of_system(&t.path().join("sh")) && !of_system(Path::new("/tmp")) && !of_system(Path::new("/bin/none")));
    }

    #[test]
    fn paths_are_found_in_command_lines() {
        let all = |l: &str| paths(l, Path::new("/h")).iter().map(|p| p.display().to_string()).collect::<std::collections::BTreeSet<_>>();
        for (line, path) in [
            ("ssh -i ~/k", "/h/k"),
            ("ssh -F/a/b x", "/a/b"),
            ("ssh -F\"$HOME/b\"", "/h/b"),
            ("!/a/helper get", "/a/helper"),
            ("!f() { cat ${HOME}/x; }; f", "/h/x"),
            ("sh -c \"exec '/a/with space' y\"", "/a/with space"),
            ("/a/with\\ space", "/a/with space"),
            ("PATH=/a:$HOME/b:$PATH helper", "/h/b"),
            ("PATH=/a:$HOME/b:$PATH helper", "/a"),
            ("nc -o ProxyCommand=/a/p", "/a/p"),
            ("%d/bin/x %h", "/h/bin/x"),
        ] {
            assert!(all(line).contains(path), "{line}: {:?}", all(line));
        }
        let line = "!sh -c 'a -o ProxyCommand=b x/y' | c; $(d) -e";
        assert!(["sh", "a", "b", "c", "d"].iter().all(|n| names(line).contains(&n.to_string())) && !names(line).iter().any(|n| n.starts_with('-') || n.contains('/')), "{:?}", names(line));
        assert!(all("osxkeychain a/b user@host:x/y ~ada/x").is_empty());
        assert_eq!(words("a 'b c'\"d\" ''"), ["a", "b cd", ""]);
    }

    #[test]
    fn a_pattern_opens_the_folder_before_it() {
        assert_eq!(under(&PathPattern::Glob("/a/b/*.x".into())), Some("/a/b".into()));
        assert_eq!(under(&PathPattern::Glob("/*".into())), Some("/".into()));
        assert_eq!(under(&PathPattern::Under("a".into())), None);
    }
}
