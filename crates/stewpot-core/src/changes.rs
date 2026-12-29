//! The record of what was done to plugins and hooks (TEL-5). That happens outside of any session, so
//! no session log has it. It is one file that only grows, in Stewpot's own folder, which no tool and no
//! sandboxed command of an agent can write.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use stewpot_protocol::{Change, ChangeAction, ChangeCapabilities, ChangeKind, ChangeListParams, ChangeListResult};

use crate::import::{Approvals, FoundHook, FoundServer};
use crate::plugins::{err, PluginError};

const FILE: &str = "changes.jsonl";
/// How much of the end of the file is read.
const MAX_READ: u64 = 8 << 20;
/// Entries of a list in one change, and characters of a text. A manifest can hold anything.
const MAX_ITEMS: usize = 100;
const MAX_TEXT: usize = 300;

fn cut(s: &str) -> String {
    s.chars().take(MAX_TEXT).collect()
}

/// A change by the user at the command line, unless [`crate::Engine::recorded`] is told of a client.
pub(crate) fn new(kind: ChangeKind, action: ChangeAction, name: &str, hash: &str, source: &str, can: ChangeCapabilities) -> Change {
    let some = |l: Vec<String>| l.iter().take(MAX_ITEMS).map(|s| cut(s)).collect();
    let capabilities = ChangeCapabilities { fs_read: some(can.fs_read), fs_write: some(can.fs_write), network: some(can.network), exec: some(can.exec), effect: can.effect };
    Change { ts: crate::ids::now(), by: "user".into(), user: user(), kind, action, name: cut(name), version: None, hash: hash.into(), source: cut(source), capabilities }
}

/// Name of the user of this process, from the system and not from a variable that a caller can set.
fn user() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0 as libc::c_char; 4096];
        // SAFETY: `pw` is plain pointers and numbers, for which zero is valid. What it points to is in
        // `buf`, which outlives the reading.
        unsafe {
            let (mut pw, mut found): (libc::passwd, *mut libc::passwd) = (std::mem::zeroed(), std::ptr::null_mut());
            if libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut found) == 0 && !found.is_null() {
                return std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned();
            }
            format!("uid {}", libc::getuid())
        }
    }
    #[cfg(not(unix))]
    std::env::var("USERNAME").unwrap_or_default()
}

fn open(data_dir: &Path) -> std::io::Result<File> {
    std::fs::create_dir_all(data_dir)?;
    let mut o = OpenOptions::new();
    o.create(true).append(true).read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(data_dir.join(FILE))
}

fn write(f: &mut File, changes: &[Change]) -> std::io::Result<()> {
    let mut lines = String::new();
    // A line that was cut off by a crash must not take the next one with it.
    if f.seek(SeekFrom::End(-1)).is_ok() {
        let mut last = [0];
        f.read_exact(&mut last)?;
        if last != *b"\n" {
            lines.push('\n');
        }
    }
    for c in changes {
        lines += &serde_json::to_string(c)?;
        lines.push('\n');
    }
    // In one piece, so that two processes do not mix theirs.
    f.write_all(lines.as_bytes())?;
    f.sync_data()
}

/// The newest changes first.
pub(crate) fn list(data_dir: &Path, p: &ChangeListParams) -> std::io::Result<ChangeListResult> {
    let limit = p.limit.unwrap_or(100).clamp(1, 1000) as usize;
    let mut f = match File::open(data_dir.join(FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        f => f?,
    };
    let start = f.metadata()?.len().saturating_sub(MAX_READ);
    f.seek(SeekFrom::Start(start))?;
    // One that this version does not know is left out, and so is half a line at the start.
    let lines = BufReader::new(f).split(b'\n').collect::<Result<Vec<_>, _>>()?;
    let mut changes: Vec<Change> = lines.iter().rev().filter_map(|l| serde_json::from_slice(l).ok()).take(limit + 1).collect();
    let more = changes.len() > limit || start > 0;
    changes.truncate(limit);
    Ok(ChangeListResult { changes, more })
}

impl crate::Engine {
    /// Do something that has to be recorded. It is not done when the record cannot be opened.
    pub(crate) fn recorded<T>(&self, by: Option<&str>, run: impl FnOnce(&Path) -> Result<(T, Vec<Change>), PluginError>) -> Result<T, PluginError> {
        let dir = &self.config().data_dir;
        let mut f = open(dir).map_err(|e| err(format!("nothing was changed, because the record of changes cannot be written: {e}")))?;
        let (out, mut changes) = run(dir)?;
        if let Some(by) = by {
            changes.iter_mut().for_each(|c| c.by = cut(by));
        }
        if !changes.is_empty() {
            write(&mut f, &changes).map_err(|e| err(format!("it was done, but could not be recorded: {e}")))?;
        }
        for t in &self.config().telemetry {
            changes.iter().for_each(|c| t.change(c));
        }
        Ok(out)
    }

    /// Approve hooks as they are now, or with `on` false take the approval back (XH-9). `found` are all that were found.
    pub fn hooks_approve(&self, hooks: &[FoundHook], found: &[FoundHook], on: bool) -> Result<(), PluginError> {
        // Looked up first: afterwards it is not known any more which of them had changed.
        let before = if on { vec![] } else { Approvals::new(&self.config().data_dir).before(hooks, found) };
        self.approve(hooks.iter().map(|h| (&h.id, new_hook(action(on), h))).collect(), on)?;
        self.recorded(None, |dir| {
            let approvals = Approvals::new(dir);
            approvals.set(&before, false).and_then(|_| approvals.stand(found)).map(|_| ((), vec![])).map_err(|e| err(e.to_string()))
        })
    }

    /// The same for MCP servers of other harnesses.
    pub fn servers_approve(&self, servers: &[FoundServer], on: bool) -> Result<(), PluginError> {
        self.approve(servers.iter().map(|s| (&s.id, new_server(action(on), s))).collect(), on)
    }

    fn approve(&self, all: Vec<(&String, Change)>, on: bool) -> Result<(), PluginError> {
        self.recorded(None, |dir| {
            let approvals = Approvals::new(dir);
            let had = approvals.list();
            let new: Vec<_> = all.into_iter().filter(|(id, _)| had.contains(*id) != on).collect();
            approvals.set(&new.iter().map(|(id, _)| (*id).clone()).collect::<Vec<_>>(), on).map_err(|e| err(e.to_string()))?;
            Ok(((), new.into_iter().map(|(_, c)| c).collect()))
        })
    }
}

fn action(on: bool) -> ChangeAction {
    if on { ChangeAction::Approved } else { ChangeAction::Revoked }
}

/// No arguments, and of an address only the host: the rest can hold a key.
fn new_server(action: ChangeAction, s: &FoundServer) -> Change {
    let files = s.pinned.iter().map(|(f, _)| f.display().to_string());
    let exec = s.spec.command.iter().map(|c| program(&format!("'{c}'"))).chain(files).collect();
    let network = s.spec.url.iter().map(|u| url::Url::parse(u).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_else(|| "(an address)".into())).collect();
    new(ChangeKind::McpServer, action, &s.spec.name, &s.id, &s.file.display().to_string(), ChangeCapabilities { exec, network, ..Default::default() })
}

fn new_hook(action: ChangeAction, h: &FoundHook) -> Change {
    let exec = std::iter::once(program(&h.def.command)).chain(h.def.extra.pinned.iter().map(|(f, _)| f.display().to_string())).collect();
    new(ChangeKind::Hook, action, &h.def.event, &h.id, &h.file.display().to_string(), ChangeCapabilities { exec, ..Default::default() })
}

/// Only the program: arguments and variables set before it can hold a key. What cannot be told apart for
/// certain is left out.
fn program(command: &str) -> String {
    const UNSURE: &str = "(a command line)";
    let plain = |w: &&String| !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "/._-+~:@ ".contains(c));
    let mut rest = command.trim_start_matches([' ', '\t']);
    // Like a shell: a name right at the start of a word, `=`, and a value to the next space outside quotes.
    while let Some((name, value)) = rest.split_once('=').filter(|(n, _)| n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
        let mut quote = None;
        let end = value.char_indices().find(|(_, c)| match quote {
            Some(q) => {
                quote = Some(q).filter(|q| q != c);
                false
            }
            None => {
                quote = Some(*c).filter(|c| matches!(c, '"' | '\''));
                matches!(c, ' ' | '\t')
            }
        });
        // Here a value can go on in ways that this does not follow.
        let Some((end, _)) = end.filter(|(end, _)| !value[..*end].contains(['\\', '`', '$', '(', ')', ';', '&', '|', '<', '>', '\n'])) else { return UNSURE.into() };
        rest = rest[name.len() + 1 + end..].trim_start_matches([' ', '\t']);
    }
    crate::review::shell_words(rest).first().filter(plain).cloned().unwrap_or_else(|| UNSURE.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_part_of_a_key_is_taken_for_the_program() {
        for (command, shown) in [
            ("node hook.js --key sk-1", "node"),
            ("A=b node hook.js", "node"),
            ("AUTH=\"Bearer sk-1\" node hook.js", "node"),
            ("AUTH='x sk-1' '/my tools/run' x", "/my tools/run"),
            ("~/bin/check | tee log", "~/bin/check"),
            ("AUTH=x\\ sk-1 node", "(a command line)"),
            ("AUTH=$(echo sk-1 x) node", "(a command line)"),
            ("AUTH=x; sk-1", "(a command line)"),
            ("AUTH=Bearer\u{a0}sk-1 node hook.js", "node"),
            ("AUTH='x sk-1", "(a command line)"),
            ("/opt/v=2/check sk-1", "(a command line)"),
            ("\"A=b\" sk-1", "(a command line)"),
            ("A= B=c\tnode x", "node"),
            ("node\\ x sk-1", "node x"),
            ("", "(a command line)"),
        ] {
            assert_eq!(program(command), shown, "{command}");
        }
    }

    #[test]
    fn it_only_grows_and_survives_half_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let list = |limit| super::list(dir.path(), &ChangeListParams { limit }).unwrap();
        assert_eq!(list(None), Default::default());
        let one = |name: &str| new(ChangeKind::Plugin, ChangeAction::Installed, name, "h", "/x", Default::default());
        write(&mut open(dir.path()).unwrap(), &[one("a"), one("b")]).unwrap();
        let file = dir.path().join(FILE);
        let before = std::fs::read_to_string(&file).unwrap() + r#"{"ts": "cut"#;
        std::fs::write(&file, &before).unwrap();
        write(&mut open(dir.path()).unwrap(), &[one("c")]).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().starts_with(&before));
        let names = |r: &ChangeListResult| r.changes.iter().map(|c| c.name.clone()).collect::<String>();
        assert_eq!((names(&list(None)).as_str(), list(None).more), ("cba", false));
        assert_eq!((names(&list(Some(2))).as_str(), list(Some(2)).more), ("cb", true));
        assert_eq!(list(Some(0)).changes.len(), 1);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions()) & 0o777, 0o600);
    }

    #[test]
    fn what_a_manifest_holds_is_limited() {
        let can = ChangeCapabilities { network: vec!["x".repeat(5000); 500], ..Default::default() };
        let c = new(ChangeKind::Plugin, ChangeAction::Installed, "a", "h", "/x", can);
        assert_eq!((c.capabilities.network.len(), c.capabilities.network[0].len(), c.by.as_str()), (100, 300, "user"));
        assert!(!c.user.is_empty());
    }
}
