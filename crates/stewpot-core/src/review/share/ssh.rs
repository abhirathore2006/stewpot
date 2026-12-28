//! What ssh reads and starts by the user's own settings (REV-12): the files with all they include, and the
//! programs that these name. It reads them itself again, so none may be where an agent can write.

use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use stewpot_protocol::file_shown;

use super::super::theirs::{words, Theirs};

/// As deep as ssh goes itself.
const MAX_DEEP: usize = 16;
const MAX_FILES: usize = 256;
const MAX_BYTES: u64 = 1 << 20;
/// Entries of the folders that a pattern looks into.
const MAX_ENTRIES: usize = 10_000;
/// Settings that start a program, load a library, or decide who the server is.
const STARTS: &[&str] = &["proxycommand", "localcommand", "knownhostscommand", "match", "pkcs11provider", "securitykeyprovider", "xauthlocation", "smartcarddevice", "userknownhostsfile", "globalknownhostsfile"];

/// Whether a command starts ssh itself, perhaps with `NAME=value` before it. Then it knows our options.
pub(super) fn is_ssh(command: &str) -> bool {
    let name = |w: &str| w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && !n.starts_with(|c: char| c.is_ascii_digit()) && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    words(command).iter().find(|w| !name(w)).is_some_and(|w| Path::new(w).file_name().is_some_and(|n| n == "ssh"))
}

/// Whether options at the end of a command are certain to reach ssh: with more for the shell in it, or with a
/// host in it already, what is at the end can belong to something else.
fn sure(command: &str) -> bool {
    let all = words(command);
    let mut rest = all.iter().skip_while(|w| Path::new(w).file_name().is_none_or(|n| n != "ssh")).skip(1);
    let mut only_options = true;
    while let Some(w) = rest.next() {
        let Some(letters) = w.strip_prefix('-').filter(|l| !l.is_empty()) else {
            only_options = false;
            break;
        };
        // Of those with a value, it is the rest of the word or else the next one.
        if let Some(n) = letters.find(|c| "BbcDEeFIiJLlmOoPpQRSWw".contains(c)) {
            if n + 1 == letters.len() {
                only_options &= rest.next().is_some();
            }
        }
        only_options &= !letters.starts_with('-');
    }
    only_options && is_ssh(command) && !command.contains([';', '|', '&', '(', ')', '<', '>', '`', '#', '$', '\\', '\n'])
}

/// What is wrong with the settings that ssh reads. `command` is the user's own command for it.
pub(super) fn wrong(command: Option<&str>, home: &Path, theirs: &Theirs, path: &OsStr) -> Option<String> {
    let mut r = Reader { home, theirs, path, sockets: command.is_some_and(|c| !sure(c)), files: 0, entries: 0 };
    let own = home.join(".ssh");
    let given = words(command.unwrap_or_default());
    // Such a file stands in for the usual ones.
    let files: Vec<&str> = given.iter().enumerate().filter_map(|(n, w)| w.strip_prefix("-F").and_then(|f| if f.is_empty() { given.get(n + 1).map(String::as_str) } else { Some(f) })).collect();
    let done = match files.is_empty() {
        true => r.read(&own.join("config"), &own, 0).and_then(|()| r.read(Path::new("/etc/ssh/ssh_config"), Path::new("/etc/ssh"), 0)),
        false => files.iter().filter(|f| **f != "none").try_for_each(|f| r.follow(&f.replace("${HOME}", "~").replace("$HOME", "~"), &own, 0)),
    };
    done.err()
}

struct Reader<'a> {
    home: &'a Path,
    theirs: &'a Theirs,
    path: &'a OsStr,
    /// It may use a connection that is open, so where the sockets are counts.
    sockets: bool,
    files: usize,
    entries: usize,
}

fn lost(p: &Path, why: &str) -> String {
    format!("what your ssh settings include cannot be followed: {} {why}", file_shown(&p.display().to_string()))
}

impl Reader<'_> {
    fn clear(&self, p: &Path) -> Result<(), String> {
        self.theirs.has(p).map_or(Ok(()), |why| Err(format!("your ssh settings are, or can be, in {}", self.theirs.says(p, why))))
    }

    /// Look through one file. `base` is where names in it start.
    fn read(&mut self, file: &Path, base: &Path, deep: usize) -> Result<(), String> {
        self.clear(file)?;
        self.files += 1;
        if self.files > MAX_FILES || deep > MAX_DEEP {
            return Err(lost(file, "is one too many"));
        }
        let m = match fs::metadata(file) {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(()),
            Err(e) => return Err(lost(file, &format!("cannot be read: {e}"))),
            Ok(m) => m,
        };
        if file == Path::new("/dev/null") {
            return Ok(());
        }
        // A pipe would be waited for.
        if !m.is_file() || m.len() > MAX_BYTES {
            return Err(lost(file, "is no file, or a large one"));
        }
        let mut b = vec![];
        fs::File::open(file).and_then(|f| f.take(MAX_BYTES).read_to_end(&mut b)).map_err(|e| lost(file, &format!("cannot be read: {e}")))?;
        for line in String::from_utf8_lossy(&b).lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
            let (key, rest) = (line[..end].replace('"', "").to_lowercase(), line[end..].trim_start_matches(|c: char| c.is_whitespace() || c == '='));
            if key == "include" {
                // Also below a `Host` or `Match` that does not fit now.
                for p in words(rest) {
                    self.follow(&p, base, deep + 1)?;
                }
            } else if key == "controlpath" && self.sockets {
                self.socket(&words(rest).into_iter().next().unwrap_or_default(), file)?;
            } else if STARTS.contains(&key.as_str()) {
                if let Some(at) = self.theirs.named(rest, self.home).or_else(|| self.theirs.started(rest, self.path)) {
                    return Err(format!("{} in {} leads to a program or file of an agent: {at}", file_shown(&key), file_shown(&file.display().to_string())));
                }
            }
        }
        Ok(())
    }

    /// Who can make the socket can play the server. Signs such as `%h` are fine in the name of the socket
    /// itself; before that they could lead anywhere.
    fn socket(&self, given: &str, file: &Path) -> Result<(), String> {
        if given.is_empty() || given.eq_ignore_ascii_case("none") {
            return Ok(());
        }
        let no = |why: String| Err(format!("ControlPath in {} {why}, and your core.sshCommand is none that Stewpot can keep from using it. With one that begins with ssh, or with `ControlPath none`, it works", file_shown(&file.display().to_string())));
        let at = ["~/", "%d/", "${HOME}/"].iter().find_map(|h| given.strip_prefix(h)).map_or_else(|| PathBuf::from(given), |rest| self.home.join(rest));
        let folder = at.parent().unwrap_or(&at).to_string_lossy().into_owned();
        if !at.is_absolute() || at.to_string_lossy().contains("${") || folder.contains('%') {
            return no(format!("is {}, and it is not known where that is", file_shown(given)));
        }
        self.theirs.has(&at).map_or(Ok(()), |why| no(format!("is {}", self.theirs.says(&at, why))))
    }

    /// Look through all files that a name in an `Include` stands for.
    fn follow(&mut self, name: &str, base: &Path, deep: usize) -> Result<(), String> {
        let from = match name.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => base.join(name),
        };
        if name.contains(['$', '%', '\\', '{']) || name.starts_with('~') && !name.starts_with("~/") {
            return Err(lost(Path::new(name), "has signs that only ssh understands"));
        }
        let mut found = vec![PathBuf::new()];
        for c in from.components() {
            let part = c.as_os_str().to_string_lossy();
            if !matches!(c, Component::Normal(_)) || !part.contains(['*', '?', '[']) {
                found.iter_mut().for_each(|f| f.push(c));
                continue;
            }
            // For a set of letters any: rather a file too many.
            let fits = match (part.find('['), part.rfind(']')) {
                (Some(a), Some(b)) if a < b => format!("{}*{}", &part[..a], &part[b + 1..]),
                _ => part.to_string(),
            };
            let mut next = vec![];
            for dir in found {
                // One that is not there yet would count when it is.
                self.clear(&dir)?;
                let all = match fs::read_dir(&dir) {
                    Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => continue,
                    r => r.map_err(|e| lost(&dir, &format!("cannot be read: {e}")))?,
                };
                for e in all {
                    let e = e.map_err(|e| lost(&dir, &format!("cannot be read: {e}")))?;
                    self.entries += 1;
                    if self.entries > MAX_ENTRIES || next.len() > MAX_FILES {
                        return Err(lost(&dir, "holds too much"));
                    }
                    let n = e.file_name();
                    let n = n.to_string_lossy();
                    if stewpot_policy::glob_match(&fits, &n) && (!n.starts_with('.') || part.starts_with('.')) {
                        next.push(e.path());
                    }
                }
            }
            found = next;
        }
        found.iter().try_for_each(|f| self.read(f, base, deep))
    }
}
