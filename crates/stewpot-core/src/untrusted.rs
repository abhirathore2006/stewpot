//! Untrusted content, and what it changes (SEC-5).
//!
//! A web page, an issue or the result of an MCP server can hold words that try to steer the agent.
//! Nothing can tell those words from harmless ones, so this module does not try. It writes down that
//! such text entered a session's context, and from then on asks more before a call that could do
//! harm with it: one that can send data out, run a command that reaches the network, or write
//! outside the project. `docs/untrusted-content.md` has the rules in words.
//!
//! - A **mark** says where untrusted content came from. It is an event in the log, written before the
//!   text, so it holds after a restart, after compaction and in a fork that has the text. Nothing
//!   takes it back.
//! - A marked session passes it on: to its subagents and back, to sessions it writes to, to memory,
//!   tasks and artifacts, and to the files it changes. Those are kept in the store, because the next
//!   session that reads such a file reads the same words.
//! - [`risk`] says which calls need more care, and [`care`] what the policy is told.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use stewpot_policy as policy;
use stewpot_protocol::{AfterUntrusted, Effect, Event, EventKind, UntrustedKind, UntrustedSource, Provenance, ToolKind, ToolSpec};

use crate::eventlog::EventMeta;
use crate::paths::to_policy_path;
use crate::runtime::Runtime;
use crate::sandbox::{NetworkAccess, Reached, SandboxProfile};
use crate::session::{lock, Session, SessionMeta};
use crate::store::{self, Store};
use crate::tool::{ToolError, ToolResult};

/// Sources kept for one session. More of them change nothing.
const MAX_SOURCES: usize = 50;
/// Longest name of one.
const MAX_NAME: usize = 120;
/// Files kept for one owner. A folder with more counts as a whole.
const MAX_FILES: usize = 5000;
/// The record with the files.
pub(crate) const FILES: &str = "untrusted.json";
/// Starts the signature of a call that a person approved for the session knowing that untrusted content
/// had been read. One approved before that does not count for a risky call.
const APPROVED: &str = "after_untrusted:";
/// What memory's origin says when the entry was written with untrusted content in the context, and when
/// it was not although another untrusted kind was.
pub(crate) const IN_MEMORY: &str = "untrusted content";
const NOT_IN_MEMORY: &str = "no untrusted content";
/// The same two in entries that earlier versions wrote.
const OLD_IN_MEMORY: &str = "outside text";
const OLD_NOT_IN_MEMORY: &str = "no outside text";

// ------------------------------------------------------------------ marks

impl Session {
    /// Untrusted content is about to enter the context. Call it before the text is written anywhere.
    pub(crate) fn mark(&self, kind: UntrustedKind, name: &str) {
        let name = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
        self.mark_as(UntrustedSource { kind, name });
    }

    fn mark_as(&self, source: UntrustedSource) {
        let first = {
            let mut live = lock(&self.live);
            if live.untrusted.len() >= MAX_SOURCES || live.untrusted.contains(&source) {
                return;
            }
            live.untrusted.push(source.clone());
            live.untrusted.len() == 1
        };
        self.emit(EventKind::ContextUntrusted { source, after_untrusted: self.cfg.after_untrusted }, EventMeta::default().with_provenance(Provenance::System));
        if first {
            // From now on it can write that text into its folder, where servers of others read it too.
            crate::lsp::untrusted_in(std::slice::from_ref(&self.env.workspace));
            // Its scratch files can hold the text too, and commands write there unseen.
            let owner = lock(&self.meta).owner.clone();
            for pad in self.env.scratchpads() {
                add_files(&*self.store, &owner, &pad, [pad.clone()]);
            }
        }
    }

    /// Whether untrusted content is in the context.
    pub(crate) fn has_untrusted(&self) -> bool {
        !lock(&self.live).untrusted.is_empty()
    }

    /// Take over the marks of a session whose words this one gets.
    pub(crate) fn inherit(&self, from: &Session) {
        let marks = lock(&from.live).untrusted.clone();
        marks.into_iter().for_each(|m| self.mark_as(m));
    }

    /// Words of another session enter the context.
    pub(crate) fn heard(&self, from: &Session) {
        if from.has_untrusted() {
            self.mark(UntrustedKind::Session, &name_of(&lock(&from.meta)));
        }
    }
}

pub(crate) fn name_of(m: &SessionMeta) -> String {
    m.name.clone().or_else(|| m.agent.clone()).unwrap_or_else(|| m.session_id.0.clone())
}

/// The marks in a log. One written before there were marks says less: then results of MCP servers
/// and clients' tools, events and messages count.
pub(crate) fn marks_in(events: &[Event]) -> Vec<UntrustedSource> {
    let mut out: Vec<UntrustedSource> = vec![];
    let mut kept = false;
    for e in events {
        let found = match &e.kind {
            EventKind::SessionStarted { after_untrusted, .. } => {
                kept |= after_untrusted.is_some();
                None
            }
            EventKind::ContextUntrusted { source, .. } => Some(source.clone()),
            _ if kept => None,
            EventKind::ToolFinished { tool, .. } => match e.provenance {
                Provenance::McpServer => Some((UntrustedKind::McpServer, tool)),
                Provenance::ClientTool => Some((UntrustedKind::ClientTool, tool)),
                Provenance::Web => Some((UntrustedKind::Tool, tool)),
                _ => None,
            }
            .map(|(kind, name)| UntrustedSource { kind, name: name.clone() }),
            EventKind::MessageReceived { from, .. } => {
                let kind = if e.provenance == Provenance::Trigger { UntrustedKind::Event } else { UntrustedKind::Message };
                Some(UntrustedSource { kind, name: from.clone() })
            }
            _ => None,
        };
        out.extend(found.filter(|f| out.len() < MAX_SOURCES && !out.contains(f)));
    }
    out
}

/// Restore the marks of a session from its log, and write down those the log only implies.
pub(crate) fn restore(s: &Session, events: &[Event]) {
    let written = events.iter().filter_map(|e| match &e.kind {
        EventKind::ContextUntrusted { source, .. } => Some(source.clone()),
        _ => None,
    });
    {
        let mut live = lock(&s.live);
        for w in written {
            if !live.untrusted.contains(&w) {
                live.untrusted.push(w);
            }
        }
    }
    marks_in(events).into_iter().for_each(|m| s.mark_as(m));
    if s.has_untrusted() {
        crate::lsp::untrusted_in(std::slice::from_ref(&s.env.workspace));
    }
}

/// Whether untrusted content had entered a session that need not be open.
pub(crate) fn was_marked(rt: &Runtime, m: &SessionMeta) -> bool {
    match rt.live(&m.session_id) {
        Some(s) => s.has_untrusted(),
        // A log that cannot be read says nothing good.
        None => rt.events(&m.session_id).map_or(true, |e| !marks_in(&e).is_empty()),
    }
}

/// Whether a session with untrusted content changed this file.
pub(crate) fn changed_file(s: &Session, file: &Path) -> bool {
    Files::load(&*s.store).cover(file)
}

/// What a new session has in its context from the start.
pub(crate) fn at_start(s: &Session) {
    let meta = lock(&s.meta).clone();
    if meta.params.untrusted_input {
        s.mark(UntrustedKind::Input, meta.agent.as_deref().unwrap_or("somebody other than the user"));
    }
    for m in s.cfg.memory.iter().filter(|m| in_memory(&m.origin)) {
        s.mark(UntrustedKind::Memory, &format!("{}/{}", m.scope, m.id));
    }
    if !s.cfg.instruction_files.is_empty() || !s.cfg.skills.is_empty() {
        let files = Files::load(&*s.store);
        for f in s.cfg.instruction_files.iter().filter(|f| files.cover(f)) {
            s.mark(UntrustedKind::File, &f.display().to_string());
        }
        // The prompt has the names and descriptions of skills. Those of others are said to be so there.
        for k in s.cfg.skills.iter().filter(|k| !k.user_only && files.cover(&k.file)) {
            s.mark(UntrustedKind::File, &k.file.display().to_string());
        }
    }
}

// ------------------------------------------------------------------ memory

/// What to add to the origin of a memory entry.
pub(crate) fn for_memory(s: &Session, kinds: &[String]) -> Option<&'static str> {
    match s.has_untrusted() {
        true => Some(IN_MEMORY),
        false => kinds.iter().any(|k| !matches!(k.as_str(), "tool" | "hook")).then_some(NOT_IN_MEMORY),
    }
}

/// Whether a memory entry was written with untrusted content in the context. Entries from before that was
/// kept name the kinds of untrusted content, and count if any of them may be of others.
pub(crate) fn in_memory(origin: &str) -> bool {
    origin.split("; updated by ").any(|part| {
        if part.contains(NOT_IN_MEMORY) || part.contains(OLD_NOT_IN_MEMORY) {
            return false;
        }
        let kinds = part.split_once("untrusted context: ").map_or("", |(_, k)| k.split(';').next().unwrap_or(k));
        part.contains(IN_MEMORY) || part.contains(OLD_IN_MEMORY) || kinds.split(',').map(str::trim).any(|k| !matches!(k, "" | "tool" | "hook"))
    })
}

// ------------------------------------------------------------------ files

/// Files that sessions with untrusted content changed, by owner. A folder stands for all that is in it.
#[derive(Debug, Default)]
pub(crate) struct Files {
    /// By their name in small letters, with the name as it is.
    all: BTreeMap<String, String>,
    /// The record cannot be read. Then any file may be on it.
    lost: bool,
}

pub(crate) fn key(p: &Path) -> String {
    // On some disks two spellings are one file.
    to_policy_path(p).to_lowercase()
}

impl Files {
    pub(crate) fn load(store: &dyn Store) -> Files {
        let read: io::Result<BTreeMap<String, BTreeSet<String>>> = store::read_json(store, FILES);
        let lost = read.is_err();
        Files { all: read.unwrap_or_default().into_values().flatten().map(|p| (p.to_lowercase(), p)).collect(), lost }
    }

    /// Whether this file, or a folder it is in, is among them.
    pub(crate) fn cover(&self, p: &Path) -> bool {
        self.holds(&key(p))
    }

    fn holds(&self, p: &str) -> bool {
        if self.lost {
            return true;
        }
        let mut at = p;
        loop {
            if self.all.contains_key(at) {
                return true;
            }
            match at.rfind('/') {
                Some(0) | None => return false,
                Some(i) => at = &at[..i],
            }
        }
    }
}

fn change(store: &dyn Store, f: impl FnOnce(&mut BTreeMap<String, BTreeSet<String>>)) -> io::Result<()> {
    let _g = store::wait_lock(store, "untrusted")?;
    let mut all: BTreeMap<String, BTreeSet<String>> = store::read_json(store, FILES)?;
    f(&mut all);
    all.retain(|_, f| !f.is_empty());
    store::put_json(store, FILES, &all)
}

pub(crate) fn under(p: &str, root: &str) -> bool {
    p.strip_prefix(root).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// Write down files below `root` that hold, or may hold, untrusted content.
pub(crate) fn add_files(store: &dyn Store, owner: &str, root: &Path, files: impl IntoIterator<Item = PathBuf>) {
    if let Err(e) = try_add_files(store, owner, root, files) {
        tracing::error!("could not write down which files hold untrusted content: {e}");
    }
}

pub(crate) fn try_add_files(store: &dyn Store, owner: &str, root: &Path, files: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
    let files: Vec<PathBuf> = files.into_iter().collect();
    let new: Vec<String> = files.iter().map(|p| to_policy_path(p)).collect();
    let known = Files::load(store);
    if new.iter().all(|p| known.holds(&p.to_lowercase())) {
        return Ok(());
    }
    let done = change(store, |all| {
        let mine = all.entry(owner.to_string()).or_default();
        mine.extend(new);
        if mine.len() > MAX_FILES {
            mine.retain(|p| Path::new(p).symlink_metadata().is_ok());
        }
        if mine.len() > MAX_FILES {
            let root = to_policy_path(root);
            mine.retain(|p| !under(p, &root));
            mine.insert(root);
        }
    });
    // Afterwards, so that one that starts meanwhile finds them on the list.
    crate::lsp::untrusted_in(&files);
    done
}

/// The session changed these files, by their path in its folder.
pub(crate) fn wrote<'a>(s: &Session, files: impl IntoIterator<Item = &'a str>) {
    if !s.has_untrusted() {
        return;
    }
    let owner = lock(&s.meta).owner.clone();
    let root = &s.env.workspace;
    let files: Vec<PathBuf> = files.into_iter().map(|f| root.join(f)).collect();
    if !files.is_empty() {
        add_files(&*s.store, &owner, root, files);
    }
}

/// Files were brought from one folder to another.
pub(crate) fn brought<'a>(rt: &Runtime, owner: &str, from: &Path, to: &Path, files: impl IntoIterator<Item = &'a str>) {
    let known = Files::load(&*rt.store);
    let files: Vec<PathBuf> = files.into_iter().filter(|f| known.cover(&from.join(f))).map(|f| to.join(f)).collect();
    if !files.is_empty() {
        add_files(&*rt.store, owner, to, files);
    }
}

/// The files of an owner, in one folder or in all.
pub(crate) fn list(rt: &Runtime, owner: &str, workspace: Option<&Path>) -> Vec<String> {
    let mut all: BTreeMap<String, BTreeSet<String>> = store::get_json(&*rt.store, FILES).unwrap_or_default();
    let root = workspace.map(to_policy_path);
    all.remove(owner).unwrap_or_default().into_iter().filter(|p| root.as_ref().is_none_or(|r| under(p, r))).collect()
}

/// The user looked at these files, or at all in the folder. Returns those that were on the list.
pub(crate) fn forget(rt: &Runtime, owner: &str, workspace: &Path, files: &[String]) -> io::Result<Vec<String>> {
    let named: Vec<String> = match files {
        [] => vec![key(workspace)],
        some => some.iter().map(|f| key(&crate::paths::normalize(&workspace.join(f)))).collect(),
    };
    let mut gone = vec![];
    change(&*rt.store, |all| {
        if let Some(mine) = all.get_mut(owner) {
            mine.retain(|p| {
                let go = named.iter().any(|n| under(&p.to_lowercase(), n));
                if go {
                    gone.push(p.clone());
                }
                !go
            });
        }
    })?;
    Ok(gone)
}

/// The folders whose files a session sees at its workspace: that itself, and what it is a copy of.
pub(crate) fn roots(s: &Session) -> Vec<String> {
    let of = lock(&s.meta).copy.as_ref().map(|c| c.of.clone()).unwrap_or_default();
    [key(&s.env.workspace)].into_iter().chain(of.iter().map(|p| key(Path::new(p)))).collect()
}

/// Whether `name` stands alone in `text`: `main.rs` is not in `domain.rs`.
fn stands_in(text: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    !name.is_empty()
        && text.match_indices(name).any(|(i, _)| {
            !text[..i].chars().next_back().is_some_and(part) && !text[i + name.len()..].chars().next().is_some_and(part)
        })
}

/// A shell pattern with only `*` and `?`, matching at least what the shell would.
fn pattern(word: &str) -> Option<String> {
    if !word.contains(['*', '?', '[', '{']) || word.starts_with('-') {
        return None;
    }
    let (mut out, mut end) = (String::new(), None);
    for c in word.trim_start_matches("./").chars() {
        match (end, c) {
            (Some(e), c) if c == e => end = None,
            (Some(_), _) => {}
            (None, '[' | '{') => {
                end = Some(if c == '[' { ']' } else { '}' });
                out.push('*');
            }
            (None, c) => out.push(c),
        }
    }
    Some(out)
}

/// The file on the list that a command names, if any. A command can also open files that it does not
/// name; when it shows them, [`shown`] may find them.
fn named(s: &Session, files: &Files, words: &[Vec<String>], text: &str) -> Option<String> {
    let roots = roots(s);
    let text = text.to_lowercase();
    let argvs: Vec<Vec<String>> = words.iter().map(|w| w.iter().map(|x| x.to_lowercase()).collect()).collect();
    let patterns: Vec<String> = argvs.iter().flat_map(|w| w.iter().skip(1)).filter_map(|w| pattern(w)).collect();
    // These take a folder with all that is in it.
    let moved: Vec<&str> = argvs
        .iter()
        .filter(|w| w.first().is_some_and(|p| w.len() > 1 && matches!(p.rsplit('/').next(), Some("cp" | "mv" | "ln" | "rsync" | "tar" | "zip"))))
        // The last word is where it goes, unless it makes an archive.
        .flat_map(|w| w[1..].iter().take(w.len() - 1 - usize::from(!w[0].ends_with("tar") && !w[0].ends_with("zip"))))
        .filter(|w| !w.starts_with('-'))
        .map(|w| w.trim_start_matches("./").trim_end_matches('/'))
        .collect();
    files
        .all
        .iter()
        .find(|(p, _)| {
            // The folder of a shared scratchpad has a name like no other, and to a command that names it nowhere it is
            // closed.
            let shared = s.env.shared.joined.iter().any(|(_, at)| key(at) == **p && stands_in(&text, p.rsplit('/').next().unwrap_or(p)));
            if shared || stands_in(&text, p) {
                return true;
            }
            let Some(rel) = roots.iter().find_map(|r| p.strip_prefix(r.as_str())) else { return false };
            let Some(rel) = rel.strip_prefix('/') else {
                // The folder as a whole.
                return rel.is_empty();
            };
            let name = rel.rsplit('/').next().unwrap_or(rel);
            stands_in(&text, name)
                || patterns.iter().any(|g| [rel, name].iter().any(|t| policy::glob_match(g, t)) || policy::glob_match(&format!("*/{g}"), rel))
                || moved.iter().any(|m| matches!(*m, "" | ".") || rel.strip_prefix(m).is_some_and(|r| r.starts_with('/')))
        })
        .map(|(_, name)| name.clone())
}

/// A file of the session's folder, or of the project it is a copy of, that is on the list.
pub(crate) fn held_here(s: &Session) -> Option<String> {
    let files = Files::load(&*s.store);
    if files.lost {
        return Some("a file, as the list of them cannot be read,".into());
    }
    let roots = roots(s);
    if roots.iter().any(|r| files.holds(r)) {
        return Some("a file of the project".into());
    }
    // One that is gone does no harm, but it can be gone in the project and still be in the copy.
    let there = |p: &str| Path::new(p).symlink_metadata().is_ok();
    // As they are written, for a disk where that matters.
    let folders: Vec<PathBuf> = std::iter::once(s.env.workspace.clone()).chain(lock(&s.meta).copy.iter().flat_map(|c| c.of.iter().map(PathBuf::from))).collect();
    let in_any = |k: &str, p: &str| roots.iter().filter(|r| under(k, r)).any(|r| there(p) || p.get(r.len() + 1..).is_some_and(|rel| folders.iter().any(|f| f.join(rel).symlink_metadata().is_ok())));
    let mut here = files.all.iter().filter(|(k, p)| in_any(k, p));
    here.find_map(|(k, p)| roots.iter().find(|r| under(k, r)).map(|r| p.get(r.len() + 1..).unwrap_or(p)).map(stewpot_protocol::file_shown))
}

/// The file on the list that an output refers to by its path, as a search or a diff does.
fn shown(s: &Session, files: &Files, output: &str) -> Option<String> {
    let (roots, output) = (roots(s), output.to_lowercase());
    let refers = |(p, _): &(&String, &String)| {
        let rel = roots.iter().find_map(|r| p.strip_prefix(r.as_str())).and_then(|r| r.strip_prefix('/'));
        rel.is_some_and(|r| stands_in(&output, r)) || stands_in(&output, p)
    };
    files.all.iter().find(refers).map(|(_, name)| name.clone())
}

// ------------------------------------------------------------------ calls

/// Whether a tool runs programs in the sandbox.
fn runs(spec: &ToolSpec) -> bool {
    spec.kind == ToolKind::Command || !matches!(spec.kind, ToolKind::Mcp | ToolKind::Client | ToolKind::Program) && spec.capabilities.exec.allowed
}

/// Programs that say names of files, not what is in them.
fn only_names(argv: &[String]) -> bool {
    let name = argv.first().map(|p| p.rsplit('/').next().unwrap_or(p)).unwrap_or_default();
    match name {
        "ls" | "find" | "tree" | "stat" | "du" | "wc" | "rm" | "touch" | "mkdir" | "cd" | "pwd" | "echo" => true,
        "git" => argv.get(1).is_some_and(|a| matches!(a.as_str(), "status" | "ls-files" | "add" | "rm" | "commit" | "branch" | "checkout" | "restore" | "switch")),
        _ => false,
    }
}

/// Watch which hosts a call reaches, where the sandbox can tell. `s` is marked as soon as it reaches
/// one, or before it starts where nobody can tell: what it brings is on the disk long before it ends,
/// and other programs read it there.
pub(crate) fn watch(rt: &Runtime, s: Option<&Arc<Session>>, spec: &ToolSpec, action: &policy::Action, p: &SandboxProfile) -> Option<Reached> {
    if !runs(spec) {
        return None;
    }
    let seen = (p.credentials.is_some() || matches!(p.network, NetworkAccess::Hosts(_)) || p.network == NetworkAccess::Any && !p.open_network()).then(Reached::default);
    if let Some(s) = s {
        unseen(rt, s, action, &p.network);
        if let Some(r) = &seen {
            let s = Arc::downgrade(s);
            r.tell(move |host| _ = s.upgrade().map(|s| s.mark(UntrustedKind::Command, host)));
        }
    }
    seen
}

/// Mark a session for a command when nothing sees where it goes. Programs that are known to stay on
/// this computer do not count.
fn unseen(rt: &Runtime, s: &Session, action: &policy::Action, network: &NetworkAccess) {
    if *network == NetworkAccess::Any || !rt.cfg.sandbox.is_enforcing() {
        if let Some(p) = action.commands().find(|c| !crate::tools::shell::is_local(c)) {
            let name = p.first().map_or("a command", |p| p.rsplit('/').next().unwrap_or(p));
            s.mark(UntrustedKind::Command, &format!("{name}, which may have reached the network"));
        } else if crate::tools::shell::runs_the_projects(&action.commands().collect::<Vec<_>>(), &s.env) {
            s.mark(UntrustedKind::Command, "a program of the project, which may have reached the network");
        }
    }
}

/// The untrusted content that a call would bring into a session without any: a file on the list that it
/// reads, or that is named to a program or to somebody else's tool. This changes nothing, so it can
/// be asked before the call is decided, and also about a call that is never made.
pub(crate) fn taken(s: &Session, spec: &ToolSpec, action: &policy::Action, input: &Value) -> Option<UntrustedSource> {
    if s.has_untrusted() {
        return None;
    }
    let source = |name: &str| Some(UntrustedSource { kind: UntrustedKind::File, name: name.into() });
    let files = Files::load(&*s.store);
    if files.lost {
        return source("unknown, because the list of such files cannot be read");
    }
    if files.all.is_empty() {
        return None;
    }
    let of = roots(s);
    // In a copy, also under the name the file has in the project.
    let held = |p: &String| {
        let p = p.to_lowercase();
        let rel = p.strip_prefix(of[0].as_str()).map(String::from);
        files.holds(&p) || rel.is_some_and(|r| of[1..].iter().any(|o| files.holds(&format!("{o}{r}"))))
    };
    let mut hit = action.reads.iter().find(|p| held(p)).cloned();
    if hit.is_none() && (runs(spec) || spec.kind != ToolKind::Builtin) {
        let mut text = String::new();
        strings(input, &mut text);
        for at in s.opened(spec, input, Some(action)) {
            text.extend(["\n", &*at.to_string_lossy()]);
        }
        let words: Vec<Vec<String>> = action.commands().cloned().collect();
        hit = named(s, &files, &words, &text);
    }
    hit.and_then(|p| source(&p))
}

/// Before a call runs: what it takes with it is in the context from here on. What an MCP server or a
/// connected program brings can be in the folder before it answers.
pub(crate) fn before(s: &Session, spec: &ToolSpec, action: &policy::Action, input: &Value) {
    match spec.kind {
        ToolKind::Mcp => s.mark(UntrustedKind::McpServer, action.mcp.as_ref().map_or(&spec.name, |m| &m.server)),
        ToolKind::Client => s.mark(UntrustedKind::ClientTool, &spec.name),
        ToolKind::Program => s.mark(UntrustedKind::Plugin, crate::programs::plugin_of(&spec.name)),
        _ => {}
    }
    if let Some(t) = taken(s, spec, action, input) {
        s.mark(t.kind, &t.name);
    }
}

pub(crate) fn strings(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// After a call ran, before its result or the files it changed are written down anywhere.
pub(crate) fn after(rt: &Runtime, s: &Session, spec: &ToolSpec, action: &policy::Action, reached: Option<&Reached>, network: &NetworkAccess, result: &Result<ToolResult, ToolError>) {
    // Those were marked before.
    if matches!(spec.kind, ToolKind::Mcp | ToolKind::Client | ToolKind::Program) {
        return;
    }
    // Sending words brings none back: what the agent answers is marked where it comes in.
    let own = spec.kind == ToolKind::Builtin && (spec.name.starts_with("core.") || spec.name == crate::external_agents::SEND);
    if runs(spec) {
        let output = result.as_ref().map_or("", |r| r.output.as_str());
        after_command(rt, s, action, reached, network, output);
    } else if matches!(spec.name.as_str(), "core.search" | "core.lsp") && !s.has_untrusted() {
        if let Some(p) = result.as_ref().ok().and_then(|r| shown(s, &Files::load(&*s.store), &r.output)) {
            s.mark(UntrustedKind::File, &p);
        }
    }
    let says = result.as_ref().ok().and_then(|r| r.provenance);
    if !own && (!spec.capabilities.network.is_empty() || matches!(says, Some(Provenance::Web | Provenance::McpServer | Provenance::ClientTool))) {
        s.mark(UntrustedKind::Tool, &spec.name);
    }
}

/// Take a session among the open ones. Before that [`beside`] knows nothing of it, so a server that
/// started meanwhile can have network.
pub(crate) fn enter(rt: &Runtime, s: &Arc<Session>) {
    lock(&rt.sessions).insert(s.id.clone(), s.clone());
    if s.has_untrusted() {
        crate::lsp::untrusted_in(std::slice::from_ref(&s.env.workspace));
    }
}

/// Whether an open session with untrusted content works in one of these folders, and may write it there.
pub(crate) fn beside(rt: &Runtime, here: &[String]) -> bool {
    let all: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    all.iter().any(|o| {
        let at = key(&o.env.workspace);
        o.has_untrusted() && here.iter().any(|r| under(&at, r) || under(r, &at))
    })
}

/// A file of a folder that holds untrusted content, for a program that reads the whole folder. `roots`: that
/// first, and what it is a copy of.
pub(crate) fn in_project(store: &dyn Store, roots: &[String]) -> Option<String> {
    let files = Files::load(store);
    if files.lost || roots.first().is_some_and(|r| files.holds(r)) {
        return roots.first().cloned();
    }
    files.all.iter().find(|(p, _)| roots.iter().any(|r| under(p, r))).map(|(_, name)| name.clone())
}

/// Words of a language server enter the context. It can have brought them from hosts, and it reads all
/// of the project without saying which file its words are from. `known`: they name their files.
pub(crate) fn from_server(s: &Session, name: &str, network: &NetworkAccess, reached: Option<&Reached>, known: Option<&str>) {
    for h in reached.map(|r| r.hosts()).unwrap_or_default() {
        s.mark(UntrustedKind::Command, &h);
    }
    // Nothing saw where it went.
    if *network == NetworkAccess::Any {
        s.mark(UntrustedKind::Command, &format!("the language server {name}, which may have reached the network"));
    }
    if !s.has_untrusted() {
        let file = match known {
            Some(text) => shown(s, &Files::load(&*s.store), text),
            None => in_project(&*s.store, &roots(s)),
        };
        if let Some(f) = file {
            s.mark(UntrustedKind::File, &f);
        }
    }
}

/// [`after`], for a command, which can end long after the call.
pub(crate) fn after_command(rt: &Runtime, s: &Session, action: &policy::Action, reached: Option<&Reached>, network: &NetworkAccess, output: &str) {
    for (host, rule) in reached.map(|r| r.refusals()).unwrap_or_default() {
        s.emit(EventKind::NetworkRefused { host, rule }, EventMeta::default().with_provenance(Provenance::System));
    }
    for h in reached.map(|r| r.hosts()).unwrap_or_default() {
        s.mark(UntrustedKind::Command, &h);
    }
    unseen(rt, s, action, network);
    if !s.has_untrusted() && !action.commands().all(|c| only_names(c)) {
        let files = Files::load(&*s.store);
        if let Some(p) = shown(s, &files, output) {
            s.mark(UntrustedKind::File, &p);
        }
    }
}

/// What a call could do with untrusted content that a person or the reviewer should look at first, for
/// people. `None` for the rest: reading, and changing files of the project without network.
pub(crate) fn risk(rt: &Runtime, s: &Session, spec: &ToolSpec, action: &policy::Action, effect: Effect) -> Option<String> {
    let reads = effect == Effect::ReadOnly;
    match spec.kind {
        // Only a server the user marked trusted is believed that a tool just reads (TOOL-7).
        ToolKind::Mcp if reads => return None,
        ToolKind::Mcp => {
            let server = action.mcp.as_ref().map_or(&spec.name, |m| &m.server);
            return Some(format!("it can send data out through the MCP server {server}"));
        }
        ToolKind::Client if reads && spec.capabilities.network.is_empty() => return None,
        // It goes on after the call, and what it does then nobody looks at.
        ToolKind::Program if reads && spec.capabilities.network.is_empty() => return None,
        ToolKind::Program => {
            let to = if spec.capabilities.network.is_empty() { String::new() } else { format!(", which can send data to {}", spec.capabilities.network.join(", ")) };
            return Some(format!("it goes to the program of the plugin {}{to}", crate::programs::plugin_of(&spec.name)));
        }
        ToolKind::Client => return Some("it runs in the connected program, where no sandbox holds it".into()),
        _ => {}
    }
    if spec.kind == ToolKind::Builtin && spec.name == crate::external_agents::SEND {
        let to = action.hosts.first().map_or("another computer", String::as_str);
        return (!crate::external_agents::only_answers(s)).then(|| format!("it sends words to {to}"));
    }
    if spec.kind == ToolKind::Builtin && spec.name == crate::schedule::TOOL {
        return Some("its runs start later by themselves, when nobody may be there".into());
    }
    if runs(spec) {
        // A command tool's own word that it only reads does not count, for what runs is not looked at.
        if reads && spec.kind == ToolKind::Builtin {
            return None;
        }
        let mut profile = s.profile_for(spec);
        if !rt.cfg.sandbox.is_enforcing() {
            return Some("the command can send data out, because no sandbox holds it".into());
        }
        if spec.capabilities.exec.allowed && !lock(&s.meta).params.credentials.is_empty() {
            return Some("the command can use your credentials".into());
        }
        match &mut profile.network {
            NetworkAccess::Any => return Some("the command can send data to any host".into()),
            NetworkAccess::Hosts(h) if !h.is_empty() => {
                let more = h.len().saturating_sub(5);
                h.truncate(5);
                return Some(format!("the command can send data to {}{}", h.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
            }
            _ => {}
        }
    } else if !spec.capabilities.network.is_empty() {
        return Some(format!("it can send data to {}", spec.capabilities.network.join(", ")));
    }
    let inside: Vec<String> = s.env.scratchpads().iter().chain([&s.env.workspace]).map(|p| to_policy_path(p)).collect();
    let gone = |p: &str| p.starts_with("/dev/");
    action.writes.iter().find(|w| !gone(w) && !inside.iter().any(|r| under(w, r))).map(|w| format!("it writes outside the project, to {w}"))
}

/// What the policy is told about a call. `taken` is what the call itself would bring in.
pub(crate) fn care(s: &Session, risk: Option<&str>, taken: Option<&UntrustedSource>) -> Option<policy::Care> {
    let level = s.cfg.after_untrusted;
    let risk = risk.filter(|_| level != AfterUntrusted::Off)?;
    let marks = lock(&s.live).untrusted.clone();
    let reason = match taken {
        _ if !marks.is_empty() => format!("{risk}, and this session has read untrusted content that may be behind it: {}", say(&marks)),
        Some(t) => format!("{risk}, and it takes untrusted content with it: {t}"),
        None => return None,
    };
    Some(policy::Care { reason, always_ask: level == AfterUntrusted::Ask })
}

/// Whether a lead agent may not decide on another agent's call, because one of the two has read untrusted content.
pub(crate) fn barred(lead: &Session, member: &Session, risk: Option<&str>) -> bool {
    let level = lead.cfg.after_untrusted.max(member.cfg.after_untrusted);
    risk.is_some() && level != AfterUntrusted::Off && (lead.has_untrusted() || member.has_untrusted())
}

/// The signature under which an approval for the session is kept.
pub(crate) fn approved_as(care: bool, signature: &str) -> String {
    if care { format!("{APPROVED}{signature}") } else { signature.to_string() }
}

/// The untrusted content of a session in words, if there is any.
pub(crate) fn described(s: &Session) -> Option<String> {
    let marks = lock(&s.live).untrusted.clone();
    (!marks.is_empty()).then(|| say(&marks))
}

/// The first sources in words, and how many more there are.
fn say(all: &[UntrustedSource]) -> String {
    let first: Vec<String> = all.iter().take(3).map(|s| s.to_string()).collect();
    let more = all.len() - first.len();
    first.join("; ") + &if more > 0 { format!("; and {more} more") } else { String::new() }
}

/// The kinds of untrusted content behind a call, for the reviewer. It gets no names, which outsiders can
/// choose (POL-12).
pub(crate) fn kinds(s: &Session, taken: Option<&UntrustedSource>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for m in lock(&s.live).untrusted.iter().chain(taken) {
        let k = serde_json::to_value(m.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stand_alone() {
        assert!(stands_in("cat src/main.rs | head", "main.rs"));
        assert!(stands_in("src/main.rs:12: x", "src/main.rs"));
        assert!(!stands_in("cat domain.rs", "main.rs"));
        assert!(!stands_in("cat main.rsx", "main.rs"));
        assert!(!stands_in("anything", ""));
    }

    #[test]
    fn patterns_match_at_least_what_the_shell_would() {
        let hit = |w: &str, t: &str| pattern(w).is_some_and(|p| policy::glob_match(&p, t));
        assert!(hit("*.md", "notes.md") && hit("./n?tes.md", "notes.md") && hit("[a-n]*.md", "notes.md") && hit("{notes,x}.md", "notes.md"));
        assert!(!hit("*.rs", "notes.md") && !hit("notes.md", "notes.md") && !hit("--glob=*", "x"));
    }

    #[test]
    fn memory_says_whether_untrusted_content_was_there() {
        for yes in ["agent; untrusted context: mcp_server", "agent; untrusted context: tool,web", "agent; untrusted context: tool; untrusted content", "user; updated by agent; untrusted content"] {
            assert!(in_memory(yes), "{yes}");
        }
        for no in ["user", "agent", "agent; untrusted context: tool", "agent; untrusted context: tool,hook", "agent; untrusted context: other_session; no untrusted content"] {
            assert!(!in_memory(no), "{no}");
        }
        // What earlier versions wrote.
        assert!(in_memory("agent; untrusted context: tool; outside text") && !in_memory("agent; untrusted context: other_session; no outside text"));
        assert!(in_memory("agent; outside text; updated by agent; untrusted context: other_session; no untrusted content"));
        // An update by a session that is clean does not wash an entry.
        assert!(in_memory("agent; untrusted content; updated by agent; untrusted context: other_session; no untrusted content"));
    }

    #[test]
    fn files_and_folders() {
        let f = Files { all: ["/p/a.md", "/q"].map(|p| (p.to_string(), p.to_string())).into(), lost: false };
        assert!(f.cover(Path::new("/p/a.md")) && f.cover(Path::new("/P/A.md")) && f.cover(Path::new("/q/x/y")) && f.cover(Path::new("/q")));
        assert!(!f.cover(Path::new("/p/b.md")) && !f.cover(Path::new("/p")) && !f.cover(Path::new("/qq")));
    }
}
