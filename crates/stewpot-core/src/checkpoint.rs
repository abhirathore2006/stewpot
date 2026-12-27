//! Checkpoints around calls that change files, and rewind (STB-3), and noticing when two sessions
//! change the same file (STB-7).
//!
//! A checkpoint holds the files one call changed: their content from before, and what they looked
//! like after. A tool that names its files is recorded before it writes. A command, a hook or a
//! server's tool names nothing, so the project folder is looked at before and after
//! ([`shared`](crate::shared)).
//!
//! A rewind undoes a checkpoint and every later one. It only touches a file that is still as the
//! agent left it; anything else is a conflict, which it reports and leaves alone.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use stewpot_protocol::{Effect, EventKind, LeftOut, ParentKind, Provenance, RewindAction, RewindChange, SessionId, ToolKind, ToolSpec};

use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::session::{lock, record_key, Session, SessionMeta};
use crate::shared::{self, look, relative, shown, Held, Mark, Note, Picture, Running, Shared, State, MAX_NAMED};
use crate::store::Store;
use crate::tool::CallPlan;
use crate::tree::Root;

/// Most files one event names.
const MAX_LISTED: usize = 200;
/// Size of one record with file contents.
const PART: usize = 16 << 20;
/// Content one session keeps for rewinding. Beyond it the oldest goes.
const MAX_KEPT: u64 = if cfg!(test) { 1000 } else { 512 << 20 };
/// How long to wait for another session that writes the same file.
const PATIENCE: Duration = Duration::from_secs(10);
const SUMMARY: &str = "summary.json";

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    path: String,
    existed: bool,
    /// Record with the content, and where in it. A checkpoint of an older version has the whole record.
    blob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<(u64, u64)>,
    /// What was there before the call, and after it. Older checkpoints have neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<State>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<State>,
    /// Why the change may not be this session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unsure: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Manifest {
    checkpoint_id: String,
    /// Last event before the call.
    seq: u64,
    entries: Vec<Entry>,
    /// Last event when it was over, and the time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<u64>,
    #[serde(default)]
    time: i64,
    /// Changes that were seen but not kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    not_kept: Vec<LeftOut>,
    /// What nobody looked into.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<LeftOut>,
    /// The contents went, to make room for later ones.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dropped: bool,
}

impl Manifest {
    fn order(&self) -> (u64, i64) {
        (self.end.unwrap_or(self.seq), self.time)
    }
}

/// Which checkpoints there are, oldest first, with their size.
#[derive(Default, Serialize, Deserialize)]
struct Summary {
    kept: Vec<(String, u64)>,
}

/// A path that changed: what was there, and what is there now.
struct Change {
    path: String,
    before: State,
    after: Option<State>,
    content: Option<Vec<u8>>,
    unsure: Option<String>,
}

/// Checkpoints for one session, stored under `sessions/<id>/checkpoints/`.
struct Checkpoints<'a> {
    store: &'a dyn Store,
    prefix: String,
}

impl<'a> Checkpoints<'a> {
    fn new(store: &'a dyn Store, id: &SessionId) -> Self {
        Checkpoints { store, prefix: record_key(id, "checkpoints") }
    }

    fn manifest(&self, id: &str) -> Option<Manifest> {
        crate::store::get_json(self.store, &format!("{}/{}/manifest.json", self.prefix, safe(id)?))
    }

    fn save(&self, m: &Manifest) -> io::Result<()> {
        crate::store::put_json(self.store, &format!("{}/{}/manifest.json", self.prefix, m.checkpoint_id), m)
    }

    /// Record changes. The contents come first: a checkpoint that can be found is whole.
    fn create(&self, root: &Path, changes: &[Change], mut m: Manifest) -> io::Result<Manifest> {
        let dir = format!("{}/{}", self.prefix, m.checkpoint_id);
        let (mut part, mut n, mut size) = (vec![], 0, 0);
        for c in changes {
            let mut e = Entry {
                path: shown(root, &c.path),
                existed: c.before != State::Absent,
                blob: None,
                at: None,
                before: Some(c.before.clone()),
                after: c.after.clone(),
                unsure: c.unsure.clone(),
            };
            if let Some(b) = &c.content {
                if !part.is_empty() && part.len() + b.len() > PART {
                    self.store.put(&format!("{dir}/{n}.bin"), &std::mem::take(&mut part))?;
                    n += 1;
                }
                (e.blob, e.at) = (Some(format!("{n}.bin")), Some((part.len() as u64, b.len() as u64)));
                part.extend_from_slice(b);
                size += b.len() as u64;
            }
            m.entries.push(e);
        }
        if !part.is_empty() {
            self.store.put(&format!("{dir}/{n}.bin"), &part)?;
        }
        self.save(&m)?;
        self.make_room(&m.checkpoint_id, size)?;
        Ok(m)
    }

    fn make_room(&self, id: &str, size: u64) -> io::Result<()> {
        let key = format!("{}/{SUMMARY}", self.prefix);
        let mut s: Summary = crate::store::get_json(self.store, &key).unwrap_or_default();
        s.kept.push((id.into(), size));
        let mut sum: u64 = s.kept.iter().map(|k| k.1).sum();
        while sum > MAX_KEPT && s.kept.len() > 1 {
            let (old, size) = s.kept.remove(0);
            if let Some(mut m) = self.manifest(&old) {
                m.dropped = true;
                self.save(&m)?;
                let blobs: std::collections::BTreeSet<_> = m.entries.iter().filter_map(|e| e.blob.clone()).collect();
                for b in blobs {
                    self.store.delete(&format!("{}/{old}/{b}", self.prefix))?;
                }
            }
            sum -= size;
        }
        crate::store::put_json(self.store, &key, &s)
    }

    fn all(&self) -> io::Result<Vec<Manifest>> {
        let ids = self.store.list(&self.prefix)?;
        Ok(ids.iter().filter(|i| *i != SUMMARY).filter_map(|i| self.manifest(i)).collect())
    }

    /// The content an entry had before.
    fn content(&self, id: &str, e: &Entry) -> io::Result<Option<Vec<u8>>> {
        let Some(blob) = e.blob.as_deref().filter(|b| safe(b.trim_end_matches(".bin")).is_some()) else { return Ok(None) };
        let Some(all) = self.store.get(&format!("{}/{id}/{blob}", self.prefix))? else { return Ok(None) };
        let bytes = match e.at {
            Some((at, len)) => all.get(at as usize..(at.saturating_add(len)) as usize).map(<[u8]>::to_vec),
            None => Some(all),
        };
        let whole = |b: &Vec<u8>| match &e.before {
            Some(State::File { hash, .. }) => crate::ids::sha256_hex(b) == *hash,
            _ => true,
        };
        Ok(bytes.filter(whole))
    }
}

fn safe(id: &str) -> Option<&str> {
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(id)
}

fn listed(root: &Path, paths: &[&str]) -> (Vec<String>, u64) {
    (paths.iter().take(MAX_LISTED).map(|p| shown(root, p)).collect(), paths.len().saturating_sub(MAX_LISTED) as u64)
}

/// Whether a deny rule closes a path to every tool.
fn closed(s: &Session) -> impl Fn(&str) -> bool {
    use stewpot_policy::Matcher;
    let rules: Vec<_> = lock(&s.live)
        .deny_rules
        .iter()
        .filter_map(|r| match &r.matcher {
            Matcher::Path(p) | Matcher::Read(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    let root = s.env.workspace.clone();
    move |rel| {
        let p = shown(&root, rel);
        rules.iter().any(|r| r.matches(&p))
    }
}

/// The sessions above a subagent's, the nearest first.
fn family(rt: &Runtime, s: &Session) -> Vec<SessionId> {
    let mut out = vec![];
    let mut parent = lock(&s.meta).parent.clone();
    while let Some(p) = parent.take().filter(|p| p.kind == ParentKind::Subagent && out.len() <= crate::subagent::MAX_DEPTH) {
        parent = rt.meta(&p.session_id).and_then(|m| m.parent);
        out.push(p.session_id);
    }
    out
}

fn on(s: &Session) -> bool {
    stewpot_protocol::flags::is_on(&s.flags, "checkpoints")
}

/// Run something that waits for the disk where waiting is allowed.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| tracing::error!("a checkpoint failed: {e}")).ok()
}

/// A command, hook or server's tool that runs, seen from before it started.
pub(crate) struct Around {
    running: Running,
    before: Arc<Picture>,
    /// What the session knew of the files then.
    seen: HashMap<String, State>,
    overlaps: Option<SessionId>,
    meta: EventMeta,
}

/// A call that runs, and what has to happen after it.
#[derive(Default)]
pub(crate) struct Guard {
    held: Option<Held>,
    named: Option<Manifest>,
    around: Option<Around>,
    /// The file `core.read` reads, as it was before.
    read: Option<(String, State)>,
    writes: Vec<String>,
}

fn failed(s: &Session, meta: &EventMeta, why: &io::Error) {
    // Never silently: the user may count on being able to go back.
    let everything = LeftOut { path: shown(&s.env.workspace, ""), why: format!("no checkpoint could be made: {why}") };
    tracing::warn!(session = %s.id, "no checkpoint: {why}");
    s.emit(EventKind::CheckpointCreated { checkpoint_id: String::new(), files: vec![], more: 0, not_kept: vec![everything] }, meta.clone());
}

/// Look at the project before something runs that does not say what it changes.
fn look_before(rt: &Runtime, s: &Session, meta: &EventMeta, what: &str, waits: bool) -> io::Result<Around> {
    let shared = rt.shared(&s.env.workspace)?;
    let family = family(rt, s);
    let root = Root::open(&s.env.workspace)?;
    let mark = Mark { session: s.id.clone(), family: family.clone(), waits, seq: s.log.last_seq(), started: shared::now_ns(), what: what.into(), picture: None };
    let mut running = shared.start(mark)?;
    let (before, name) = match shared.picture(&root, &closed(s)) {
        Ok(p) => p,
        Err(e) => {
            running.done();
            return Err(e);
        }
    };
    shared.from(&mut running, &name)?;
    Ok(Around { running, before, seen: lock(&s.seen).clone(), overlaps: shared.other_at_work(&s.id, &family), meta: meta.clone() })
}

/// As [`look_before`], for something that is not a tool call.
pub(crate) async fn around(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, what: String) -> Option<Around> {
    if !on(s) {
        return None;
    }
    let (rt, s, meta) = (rt.clone(), s.clone(), meta.clone());
    aside(move || look_before(&rt, &s, &meta, &what, false).map_err(|e| failed(&s, &meta, &e)).ok()).await?
}

impl Around {
    /// What changed is not known to come from what ran here.
    pub(crate) fn without_cause(&mut self) {
        self.meta = self.meta.clone().with_cause(None);
    }
}

/// Whether a command runs in the background that may change files.
pub(crate) fn others_run(s: &Session) -> bool {
    !lock(&s.around_tasks).is_empty()
}

/// Record what changed since [`around`].
pub(crate) async fn over(rt: &Arc<Runtime>, s: &Arc<Session>, a: Option<Around>) {
    let Some(a) = a else { return };
    let (rt, s) = (rt.clone(), s.clone());
    aside(move || {
        let meta = a.meta.clone();
        if let Err(e) = look_after(&rt, &s, a) {
            failed(&s, &meta, &e);
        }
    })
    .await;
}

fn look_after(rt: &Runtime, s: &Session, a: Around) -> io::Result<()> {
    let shared = rt.shared(&s.env.workspace)?;
    let _one_at_a_time = shared.turn_to_record();
    let (now, _) = shared.picture(&Root::open(&s.env.workspace)?, &closed(s))?;
    let overlaps = a.overlaps.clone().or_else(|| shared.other_at_work(&s.id, &a.running.mark.family));
    let unsure = overlaps.map(|o| format!("session {} ran a command at the same time, so this may be its change", name(rt, &o)));
    record(rt, s, &shared, &a.running.mark, (&a.before, &a.seen), &now, unsure, &a.meta)?;
    a.running.done();
    Ok(())
}

fn name(rt: &Runtime, id: &SessionId) -> String {
    match rt.meta(id).and_then(|m| m.name) {
        Some(n) => format!("{n} ({})", id.0),
        None => id.0.clone(),
    }
}

/// Make a checkpoint of what changed between two looks, without what others are known to have done.
#[allow(clippy::too_many_arguments)]
fn record(rt: &Runtime, s: &Session, shared: &Shared, mark: &Mark, (before, known): (&Picture, &HashMap<String, State>), now: &Picture, unsure: Option<String>, meta: &EventMeta) -> io::Result<()> {
    let root = &s.env.workspace;
    let found = before.changes(now);
    if found.is_empty() {
        return Ok(());
    }
    let notes = shared.notes(mark.started.min(s.opened));
    let mut last: BTreeMap<&str, &Note> = BTreeMap::new();
    for n in notes.iter().filter(|n| !n.family.contains(&s.id)) {
        last.insert(&n.path, n);
    }
    let learned = lock(&s.seen).clone();
    let (mut changes, mut not_kept, mut lost) = (vec![], vec![], vec![]);
    for (path, mut was, is) in found {
        let mut unsure = unsure.clone();
        // What it learned since says nothing about the version from before: an external agent can change a file and
        // then have Stewpot write the same.
        let mut seen = known;
        // Someone wrote it down during the call: that part is theirs, or recorded already.
        if let Some(n) = last.get(path.as_str()).filter(|n| n.at_least(mark.started)) {
            if !n.unsure || n.session == s.id {
                if n.state == is {
                    continue;
                }
                was = n.state.clone();
                seen = &learned;
            } else {
                unsure.get_or_insert_with(|| format!("session {} ran a command at the same time, so this may be its change", name(rt, &n.session)));
            }
        }
        if unsure.is_none() && matches!(was, State::File { .. } | State::Link { .. }) {
            let theirs = last.get(path.as_str()).filter(|n| n.session != s.id && n.state == was).map(|n| n.session.clone());
            let changed_since = seen.get(&path).is_some_and(|k| *k != was);
            if theirs.is_some() || changed_since {
                lost.push((path.clone(), theirs));
            }
        }
        let gone = |why: &str| LeftOut { path: shown(root, &path), why: why.into() };
        match (&was, &is) {
            (State::Uncovered { why, .. }, _) | (_, State::Uncovered { why, .. }) => not_kept.push(gone(why)),
            (State::File { hash, .. }, _) => match shared.content(hash) {
                Some(c) => changes.push(Change { path, before: was, after: Some(is), content: Some(c), unsure }),
                None => not_kept.push(gone("its earlier content was not kept")),
            },
            _ => changes.push(Change { path, before: was, after: Some(is), content: None, unsure }),
        }
    }
    if changes.is_empty() && not_kept.is_empty() {
        return Ok(());
    }
    let id = crate::ids::new_id("cp");
    let manifest = Manifest {
        checkpoint_id: id.clone(),
        seq: mark.seq,
        entries: vec![],
        end: Some(s.log.last_seq()),
        time: shared::now_ns(),
        not_kept: not_kept.clone(),
        skipped: before.left_out(root),
        dropped: false,
    };
    {
        let _one_at_a_time = lock(&s.recording);
        Checkpoints::new(&*s.store, &s.id).create(root, &changes, manifest)?;
    }
    let after = |c: &Change| (c.path.clone(), c.after.clone().unwrap_or(State::Absent), c.unsure.is_some());
    crate::untrusted::wrote(s, changes.iter().map(|c| c.path.as_str()));
    shared.note(&s.id, &mark.family, changes.iter().map(after))?;
    {
        let mut seen = lock(&s.seen);
        for (p, state, _) in changes.iter().filter(|c| c.unsure.is_none()).map(after) {
            seen.insert(p, state);
        }
    }
    let (files, more) = listed(root, &changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>());
    not_kept.truncate(MAX_LISTED);
    s.emit(EventKind::CheckpointCreated { checkpoint_id: id.clone(), files, more, not_kept }, meta.clone());
    let mut said = vec![];
    for (path, other) in lost.into_iter().take(20) {
        let (path, who) = (shown(root, &path), who(rt, other.as_ref()));
        let detail = format!("{path} had been changed by {who}, and {} changed it again without knowing. The version before that is in checkpoint {id}.", mark.what);
        s.emit(EventKind::WorkspaceConflict { path, other, prevented: false, detail: detail.clone() }, meta.clone());
        said.push(detail);
    }
    if !said.is_empty() {
        s.queue(format!("[Stewpot: someone else works in this folder too. {} Look at these files before you go on.]", said.join(" ")), Provenance::System, None);
    }
    Ok(())
}

fn who(rt: &Runtime, other: Option<&SessionId>) -> String {
    match other {
        Some(o) => format!("session {}", name(rt, o)),
        None => "someone outside this session".into(),
    }
}

/// Get ready for an approved call: hold the files it names, stop it when someone else changed them
/// since this session saw them, and keep what it is about to change. An error is for the model.
pub(crate) async fn before(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, spec: &ToolSpec, input: &serde_json::Value, plan: &CallPlan, effect: Effect) -> Result<Guard, String> {
    let builtin = spec.kind == ToolKind::Builtin;
    let waits = builtin && matches!(spec.name.as_str(), "core.agent" | "core.team" | "core.answer");
    // Servers and clients say themselves whether a tool only reads.
    let open = waits || matches!(spec.kind, ToolKind::Mcp | ToolKind::Client) || effect != Effect::ReadOnly && (spec.capabilities.exec.allowed || !builtin);
    let reads = builtin && spec.name == "core.read";
    if plan.writes.is_empty() && !open && !reads {
        return Ok(Guard::default());
    }
    // An external agent often has the file changed already when it hands over the same content. That loses nothing.
    let same = input["content"].as_str().filter(|_| spec.name == crate::external_agents::WRITE).map(|c| crate::ids::sha256_hex(c.as_bytes()));
    let (rt, s, meta, spec, plan) = (rt.clone(), s.clone(), meta.clone(), spec.clone(), plan.clone());
    let (s2, meta2) = (s.clone(), meta.clone());
    let done = aside(move || before_now(&rt, &s, &meta, &spec, &plan, same, open, waits, reads)).await;
    done.unwrap_or_else(|| {
        failed(&s2, &meta2, &io::Error::other("an internal error"));
        Ok(Guard::default())
    })
}

#[allow(clippy::too_many_arguments)]
fn before_now(rt: &Runtime, s: &Session, meta: &EventMeta, spec: &ToolSpec, plan: &CallPlan, same: Option<String>, open: bool, waits: bool, reads: bool) -> Result<Guard, String> {
    let ws = &s.env.workspace;
    let mut g = Guard::default();
    let opened = Root::open(ws).and_then(|r| Ok((r, rt.shared(ws)?)));
    let (root, shared) = match opened {
        Ok(o) => o,
        Err(e) => {
            if on(s) && !reads {
                failed(s, meta, &e);
            }
            return Ok(g);
        }
    };
    if reads {
        g.read = plan.reads.first().and_then(|p| relative(ws, p)).map(|p| {
            let state = look(&root, &p, MAX_NAMED).0;
            (p, state)
        });
        return Ok(g);
    }
    // Scratch files are the agent's own and in no checkpoint (SCR-6).
    let scratch = crate::paths::normalize(&s.env.scratch);
    let writes: Vec<&PathBuf> = plan.writes.iter().filter(|p| !p.starts_with(&scratch)).collect();
    g.writes = writes.iter().filter_map(|p| relative(ws, p)).collect();
    let mut not_kept: Vec<LeftOut> = writes
        .iter()
        // The folder itself is only where something runs.
        .filter(|p| relative(ws, p).is_none() && **p != ws && !p.starts_with("/dev"))
        .map(|p| LeftOut { path: crate::paths::to_policy_path(p), why: "outside the project folder".into() })
        .collect();
    if !g.writes.is_empty() {
        if !open {
            match shared.hold(&g.writes, PATIENCE) {
                Ok(Some(h)) => g.held = Some(h),
                Ok(None) => return Err(conflict(s, meta, &shown(ws, &g.writes[0]), None, "another session is writing it. Try again.")),
                Err(e) => tracing::warn!("could not hold files for writing: {e}"),
            }
        }
        let notes = shared.notes(s.opened);
        for p in &g.writes {
            let now = look(&root, p, MAX_NAMED).0;
            let known = lock(&s.seen).get(p).cloned();
            let other = notes.iter().rev().find(|n| n.path == *p).filter(|n| n.session != s.id && n.state == now).map(|n| n.session.clone());
            let changed = match &known {
                Some(k) => *k != now,
                // An edit quotes what it replaces, so it knows the file. Anything else is told.
                None => other.is_some() && spec.name != "core.edit" && now != State::Absent,
            };
            let same = matches!(&now, State::File { hash, .. } if same.as_ref() == Some(hash));
            if changed && !same {
                // Told once; whoever then goes on does so knowingly.
                lock(&s.seen).insert(p.clone(), now);
                let why = format!("{} changed it since you last looked. Nothing was written. Read it again with core.read, then decide.", who(rt, other.as_ref()));
                return Err(conflict(s, meta, &shown(ws, p), other, &why));
            }
        }
    }
    if !on(s) {
        return Ok(g);
    }
    if open {
        match look_before(rt, s, meta, &format!("{} ({})", spec.name, plan.summary.chars().take(80).collect::<String>()), waits) {
            Ok(a) => g.around = Some(a),
            Err(e) => failed(s, meta, &e),
        }
        if !not_kept.is_empty() {
            s.emit(EventKind::CheckpointCreated { checkpoint_id: String::new(), files: vec![], more: 0, not_kept }, meta.clone());
        }
        return Ok(g);
    }
    let mut changes = vec![];
    let shut = closed(s);
    for p in g.writes.iter().filter(|p| !shut(p)) {
        // Folders the tool makes on the way.
        let mut up = p.as_str();
        let mut made = vec![];
        while let Some((dir, _)) = up.rsplit_once('/') {
            if !matches!(root.meta(dir), Ok(None)) {
                break;
            }
            made.push(Change { path: dir.into(), before: State::Absent, after: None, content: None, unsure: None });
            up = dir;
        }
        changes.extend(made.into_iter().rev());
        let (before, content) = look(&root, p, MAX_NAMED);
        match before {
            State::Uncovered { why, .. } => not_kept.push(LeftOut { path: shown(ws, p), why }),
            before => changes.push(Change { path: p.clone(), before, after: None, content, unsure: None }),
        }
    }
    if changes.is_empty() && not_kept.is_empty() {
        return Ok(g);
    }
    let m = Manifest {
        checkpoint_id: crate::ids::new_id("cp"),
        seq: s.log.last_seq(),
        entries: vec![],
        end: None,
        time: shared::now_ns(),
        not_kept: not_kept.clone(),
        skipped: vec![],
        dropped: false,
    };
    let made = {
        let _one_at_a_time = lock(&s.recording);
        Checkpoints::new(&*s.store, &s.id).create(ws, &changes, m)
    };
    match made {
        Ok(m) => {
            let (files, more) = listed(ws, &g.writes.iter().map(String::as_str).collect::<Vec<_>>());
            s.emit(EventKind::CheckpointCreated { checkpoint_id: m.checkpoint_id.clone(), files, more, not_kept }, meta.clone());
            g.named = Some(m);
        }
        Err(e) => failed(s, meta, &e),
    }
    Ok(g)
}

fn conflict(s: &Session, meta: &EventMeta, path: &str, other: Option<SessionId>, why: &str) -> String {
    let detail = format!("{path}: {why}");
    s.emit(EventKind::WorkspaceConflict { path: path.into(), other, prevented: true, detail: detail.clone() }, meta.clone());
    detail
}

/// The call is over: record how it left the files. A background task is only over when it ends.
pub(crate) async fn after(rt: &Arc<Runtime>, s: &Arc<Session>, g: Guard, ok: bool, task: Option<String>) {
    let Guard { held, named, around, read, writes } = g;
    if let (Some((p, state)), true) = (read, ok) {
        lock(&s.seen).insert(p, state);
    }
    if !writes.is_empty() && around.is_none() {
        let (rt, s) = (rt.clone(), s.clone());
        aside(move || {
            if let Err(e) = finish_named(&rt, &s, named, &writes) {
                tracing::warn!(session = %s.id, "could not finish a checkpoint: {e}");
            }
            drop(held);
        })
        .await;
    }
    match (task, around) {
        (Some(id), Some(a)) => {
            lock(&s.around_tasks).insert(id.clone(), a);
            // It may have ended before this.
            if !lock(&s.tasks).get(&id).is_some_and(|t| t.state == stewpot_protocol::TaskState::Working) {
                task_over(rt, s, &id).await;
            }
        }
        (_, a) => over(rt, s, a).await,
    }
}

/// A background task ended.
pub(crate) async fn task_over(rt: &Arc<Runtime>, s: &Arc<Session>, task: &str) {
    let a = lock(&s.around_tasks).remove(task);
    over(rt, s, a).await;
}

fn finish_named(rt: &Runtime, s: &Session, named: Option<Manifest>, writes: &[String]) -> io::Result<()> {
    let (root, shared) = (Root::open(&s.env.workspace)?, rt.shared(&s.env.workspace)?);
    let state = |p: &str| look(&root, p, MAX_NAMED).0;
    let Some(mut m) = named else {
        let states: Vec<_> = writes.iter().map(|p| (p.clone(), state(p), false)).collect();
        lock(&s.seen).extend(states.iter().map(|c| (c.0.clone(), c.1.clone())));
        crate::untrusted::wrote(s, writes.iter().map(String::as_str));
        return shared.note(&s.id, &family(rt, s), states);
    };
    let mut notes = vec![];
    for e in &mut m.entries {
        let Some(rel) = relative(&s.env.workspace, Path::new(&e.path)) else { continue };
        let now = state(&rel);
        if e.before.as_ref() != Some(&now) {
            notes.push((rel.clone(), now.clone(), false));
        }
        lock(&s.seen).insert(rel, now.clone());
        e.after = Some(now);
    }
    (m.end, m.time) = (Some(s.log.last_seq()), shared::now_ns());
    Checkpoints::new(&*s.store, &s.id).save(&m)?;
    crate::untrusted::wrote(s, notes.iter().map(|n| n.0.as_str()));
    shared.note(&s.id, &family(rt, s), notes)
}

/// Hooks may have changed a file the call wrote. Without checkpoints nobody else notes that.
pub(crate) async fn after_hooks(s: &Arc<Session>, writes: Vec<String>) {
    if on(s) || writes.is_empty() || s.cfg.hooks.is_empty() {
        return;
    }
    let s = s.clone();
    aside(move || {
        let Ok(root) = Root::open(&s.env.workspace) else { return };
        for p in writes {
            let now = look(&root, &p, MAX_NAMED).0;
            lock(&s.seen).insert(p, now);
        }
    })
    .await;
}

impl Guard {
    /// The files in the project the call names.
    pub fn writes(&self) -> Vec<String> {
        self.writes.clone()
    }
}

/// Commands that ran when the process died: record what changed since, which may be someone else's.
pub(crate) async fn recover(rt: &Arc<Runtime>, s: &Arc<Session>) {
    if !on(s) {
        return;
    }
    let (rt, s) = (rt.clone(), s.clone());
    aside(move || {
        let Ok(shared) = rt.shared(&s.env.workspace) else { return };
        for (mark, picture) in shared.dead(&s.id) {
            let Some(before) = picture else { continue };
            let why = Some("Stewpot stopped while a command ran, so nobody saw who changed this".to_string());
            let now = Root::open(&s.env.workspace).and_then(|r| shared.picture(&r, &closed(&s)));
            let done = now.and_then(|(now, _)| record(&rt, &s, &shared, &mark, (&before, &HashMap::new()), &now, why, &EventMeta::default()));
            if let Err(e) = done {
                failed(&s, &EventMeta::default(), &e);
            }
        }
    })
    .await;
}

/// What a rewind does, or would do.
pub(crate) struct Rewound {
    /// The session the checkpoint belongs to, and its last event before the call.
    pub owner: SessionId,
    pub seq: u64,
    pub files: Vec<String>,
    pub changes: Vec<RewindChange>,
    pub left_out: Vec<LeftOut>,
    pub undo: Option<String>,
}

struct Step {
    path: String,
    target: State,
    /// Checkpoint and entry with the content.
    from: (SessionId, String, Entry),
    now: State,
    conflict: Option<String>,
}

pub(crate) enum RewindError {
    Unknown,
    Failed(String),
}

impl From<io::Error> for RewindError {
    fn from(e: io::Error) -> Self {
        RewindError::Failed(e.to_string())
    }
}

/// Bring the project's files back to how they were before the call of a checkpoint.
pub(crate) async fn rewind(rt: &Arc<Runtime>, s: &Arc<Session>, id: String, overwrite: Vec<String>, preview: bool) -> Result<Rewound, RewindError> {
    let (rt, s) = (rt.clone(), s.clone());
    aside(move || rewind_now(&rt, &s, &id, &overwrite, preview)).await.unwrap_or_else(|| Err(RewindError::Failed("the rewind failed".into())))
}

/// Checkpoints and the sessions they belong to, oldest first.
type Records = Vec<(SessionId, Manifest)>;

/// The checkpoint, and every later one that belongs to this line of the conversation.
fn chain(rt: &Runtime, s: &Session, id: &str) -> Result<(SessionId, Manifest, Records), RewindError> {
    let mut out = vec![];
    let (mut session, mut upto) = (s.id.clone(), u64::MAX);
    let mut parent = lock(&s.meta).parent.clone();
    // Parents come first in time, so their records go before those of their forks.
    for _ in 0..64 {
        let cps = Checkpoints::new(&*s.store, &session);
        let mut own: Vec<Manifest> = cps.all()?.into_iter().filter(|m| m.checkpoint_id == id || m.order().0 <= upto).collect();
        own.sort_by_key(Manifest::order);
        if let Some(m) = cps.manifest(id) {
            let later = own.into_iter().filter(|o| o.checkpoint_id == id || o.order().0 > m.seq);
            out.splice(0..0, later.map(|o| (session.clone(), o)));
            return Ok((session, m, out));
        }
        out.splice(0..0, own.into_iter().map(|o| (session.clone(), o)));
        let Some(p) = parent.take().filter(|p| p.kind == ParentKind::Fork) else { break };
        let Some(meta) = rt.meta(&p.session_id).filter(|m| m.owner == lock(&s.meta).owner) else { break };
        (session, upto, parent) = (p.session_id, p.seq.unwrap_or(u64::MAX), meta.parent);
    }
    Err(RewindError::Unknown)
}

fn rewind_now(rt: &Runtime, s: &Session, id: &str, overwrite: &[String], preview: bool) -> Result<Rewound, RewindError> {
    let ws = &s.env.workspace;
    let (owner, target, records) = chain(rt, s, id)?;
    let (root, shared) = (Root::open(ws)?, rt.shared(ws)?);
    let _one_at_a_time = shared.turn_to_record();
    let (steps, mut left_out) = plan(s, &root, &records);
    let wanted = |p: &str| overwrite.iter().any(|o| o == p || shown(ws, o.trim_start_matches("./")) == p);
    let mut changes = vec![];
    let mut todo = vec![];
    for mut step in steps {
        let path = shown(ws, &step.path);
        if step.conflict.is_some() && wanted(&path) {
            step.conflict = None;
        }
        let action = match (&step.now, &step.target) {
            (State::Absent, _) => RewindAction::Create,
            (_, State::Absent) => RewindAction::Remove,
            _ => RewindAction::Replace,
        };
        changes.push(RewindChange { path, action, conflict: step.conflict.clone() });
        if step.conflict.is_none() {
            todo.push((changes.len() - 1, step));
        }
    }
    let mut done = Rewound { owner, seq: target.seq, files: vec![], changes, left_out: vec![], undo: None };
    if !preview && !todo.is_empty() {
        // First what is needed: the old contents, and a way back.
        let mut contents = BTreeMap::new();
        let mut undo = vec![];
        todo.retain(|(i, step)| {
            let (session, cp, e) = &step.from;
            if matches!(step.target, State::File { .. }) {
                match Checkpoints::new(&*s.store, session).content(cp, e) {
                    Ok(Some(c)) => contents.insert(step.path.clone(), c),
                    _ => {
                        done.changes[*i].conflict = Some("its earlier content is gone".into());
                        return false;
                    }
                };
            }
            let (now, content) = look(&root, &step.path, MAX_NAMED);
            if now != step.now {
                done.changes[*i].conflict = Some("it changed during the rewind".into());
                return false;
            }
            undo.push(Change { path: step.path.clone(), before: now, after: Some(step.target.clone()), content, unsure: None });
            true
        });
        let undo_id = crate::ids::new_id("cp");
        let at = s.log.last_seq();
        let m = Manifest { checkpoint_id: undo_id.clone(), seq: at, entries: vec![], end: Some(at), time: shared::now_ns(), not_kept: vec![], skipped: vec![], dropped: false };
        {
            let _one_at_a_time = lock(&s.recording);
            Checkpoints::new(&*s.store, &s.id).create(ws, &undo, m)?;
        }
        done.undo = Some(undo_id);
        todo.sort_by(|(_, a), (_, b)| in_order(a, b));
        let mut notes = vec![];
        for (i, step) in &todo {
            match put_back(&root, step, contents.get(&step.path)) {
                Ok(()) => {
                    done.files.push(done.changes[*i].path.clone());
                    notes.push((step.path.clone(), step.target.clone(), false));
                }
                Err(e) => done.changes[*i].conflict = Some(e),
            }
        }
        done.files.sort();
        lock(&s.seen).extend(notes.iter().map(|n| (n.0.clone(), n.1.clone())));
        shared.note(&s.id, &family(rt, s), notes)?;
    }
    left_out.sort_by(|a, b| a.path.cmp(&b.path));
    left_out.dedup_by(|a, b| a.path == b.path);
    left_out.truncate(MAX_LISTED);
    done.left_out = left_out;
    Ok(done)
}

/// In the copy of a replay, put each file back to how it was before the recorded session changed it
/// for the first time. Returns the files, and those for which that is not known.
pub(crate) async fn start_again(rt: &Arc<Runtime>, s: &Arc<Session>, of: &SessionMeta) -> Result<(Vec<String>, Vec<LeftOut>), String> {
    let (rt, s, of) = (rt.clone(), s.clone(), of.clone());
    let done = aside(move || start_again_now(&rt, &s, &of)).await;
    done.unwrap_or_else(|| Err(io::Error::other("it was interrupted"))).map_err(|e| format!("the project could not be put back to how it was: {e}"))
}

/// The folder a session works in.
pub(crate) fn folder(m: &SessionMeta) -> PathBuf {
    crate::paths::normalize(Path::new(m.copy.as_ref().map_or(&m.workspace, |c| &c.path)))
}

/// A session, those it was forked from, and the subagents of all of them that shared its folder, each
/// with the last event that counts.
fn line(rt: &Runtime, of: &SessionMeta) -> io::Result<Vec<(SessionMeta, u64)>> {
    let all_meta = rt.all_meta();
    let mut line = vec![(of.clone(), u64::MAX)];
    while let Some(p) = line.last().and_then(|(m, _)| m.parent.clone()).filter(|p| p.kind == ParentKind::Fork && line.len() < 64) {
        let Some(m) = rt.meta(&p.session_id).filter(|m| m.owner == of.owner) else { break };
        line.push((m, p.seq.unwrap_or(u64::MAX)));
    }
    let mut i = 0;
    while i < line.len() {
        let (above, upto) = line[i].clone();
        // Those that started after the fork are none of its business.
        let later: std::collections::HashSet<SessionId> = match upto {
            u64::MAX => Default::default(),
            _ => rt.events(&above.session_id).map_err(io::Error::other)?.into_iter().filter(|e| e.seq > upto).filter_map(|e| match e.kind {
                EventKind::SubagentStarted { subagent, .. } => Some(subagent),
                _ => None,
            }).collect(),
        };
        let below = |m: &&SessionMeta| {
            m.owner == of.owner && !later.contains(&m.session_id) && m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent && p.session_id == above.session_id) && folder(m) == folder(&above)
        };
        line.extend(all_meta.iter().filter(below).map(|m| (m.clone(), u64::MAX)));
        i += 1;
    }
    Ok(line)
}

/// The checkpoints of these sessions with their folders, oldest first.
fn records(store: &dyn Store, line: &[(SessionMeta, u64)]) -> io::Result<Vec<(SessionId, PathBuf, Manifest)>> {
    let mut records: Vec<(SessionId, PathBuf, Manifest)> = vec![];
    for (m, upto) in line {
        let own = Checkpoints::new(store, &m.session_id).all()?;
        records.extend(own.into_iter().filter(|c| c.order().0 <= *upto).map(|c| (m.session_id.clone(), folder(m), c)));
    }
    records.sort_by_key(|(_, _, m)| (m.time, m.order().0));
    Ok(records)
}

/// How a file was before a session changed it for the first time.
pub(crate) struct Before {
    pub state: State,
    /// Of a file.
    pub content: Option<Vec<u8>>,
    /// Why what differs now may not be this session's alone.
    pub note: Option<String>,
}

/// A file a session changed, by its checkpoints.
pub(crate) struct Began {
    from: (SessionId, String, Entry),
    /// How changes of the session left it.
    left: Vec<State>,
    note: Option<String>,
}

impl Began {
    /// What was there. `now` is what is there now. An error says why it cannot be shown.
    pub fn before(&self, store: &dyn Store, now: &State) -> Result<Before, String> {
        let (session, id, e) = &self.from;
        let content = Checkpoints::new(store, session).content(id, e).map_err(|e| format!("its earlier content could not be read: {e}"))?;
        let state = match (&e.before, e.existed, &content) {
            (Some(b), _, _) => b.clone(),
            (None, false, _) => State::Absent,
            // An older checkpoint says nothing about the permissions.
            (None, true, Some(c)) => {
                let mode = if let State::File { mode, .. } = now { *mode } else { 0o644 };
                State::File { hash: crate::ids::sha256_hex(c), mode, size: c.len() as u64 }
            }
            (None, true, None) => return Err("its earlier content is not kept any more".into()),
        };
        if let State::Uncovered { why, .. } = &state {
            return Err(why.clone());
        }
        if state != *now && content.is_none() && matches!(state, State::File { .. }) {
            return Err("its earlier content went, to make room for later ones".into());
        }
        let note = self.note.clone().or_else(|| match self.left.contains(now) {
            true => None,
            false if self.left.is_empty() => Some("it is not known how the session left it, so some of this may be someone else's".into()),
            false => Some("someone else changed it after the session did, and that is in here too".into()),
        });
        Ok(Before { state, content, note })
    }
}

/// Every file a session changed, by its path in the folder, and what nobody can tell about. The
/// session it was forked from counts too, and subagents that worked in the same folder. Reads no file
/// of the project.
pub(crate) fn began(rt: &Runtime, of: &SessionMeta) -> io::Result<(BTreeMap<String, Began>, Vec<LeftOut>)> {
    let line = line(rt, of)?;
    let ws = folder(of);
    let mut left_out: Vec<LeftOut> = vec![];
    let mut blind: std::collections::BTreeSet<String> = Default::default();
    let mut first: BTreeMap<String, Began> = BTreeMap::new();
    for (session, _, m) in records(&*rt.store, &line)? {
        for l in &m.not_kept {
            match relative(&ws, Path::new(&l.path)) {
                // How it was before this is known.
                Some(rel) if first.contains_key(&rel) => {}
                Some(rel) => {
                    blind.insert(rel);
                    left_out.push(l.clone());
                }
                None => left_out.push(l.clone()),
            }
        }
        left_out.extend(m.skipped.iter().cloned());
        for e in m.entries {
            let Some(rel) = relative(&ws, Path::new(&e.path)) else {
                left_out.push(LeftOut { path: e.path, why: "outside the project folder".into() });
                continue;
            };
            if blind.contains(&rel) {
                continue;
            }
            let (before, after, unsure) = (e.before.clone(), e.after.clone(), e.unsure.clone());
            let b = first.entry(rel).or_insert_with(|| Began { from: (session.clone(), m.checkpoint_id.clone(), e), left: vec![], note: None });
            // The records of a subagent and of the call that waited for it overlap, so it may start
            // from any state that was there before.
            if before.is_some() && before != b.from.2.before && !before.as_ref().is_some_and(|x| b.left.contains(x)) {
                b.note.get_or_insert_with(|| "someone else changed it between two changes of the session, and that is in here too".into());
            }
            if let Some(why) = unsure {
                b.note.get_or_insert(why);
            }
            b.left.extend(after);
        }
    }
    // What the log says and no checkpoint does.
    let mut lost = None;
    for (m, upto) in &line {
        let whole = shown(&folder(m), "");
        for e in rt.events(&m.session_id).map_err(io::Error::other)?.iter().filter(|e| e.seq <= *upto) {
            match &e.kind {
                EventKind::SessionStarted { flags, .. } if !stewpot_protocol::flags::is_on(flags, "checkpoints") => {
                    lost.get_or_insert_with(|| "checkpoints were turned off, so nobody knows what commands changed".to_string());
                }
                EventKind::CheckpointCreated { checkpoint_id, not_kept, .. } if checkpoint_id.is_empty() => {
                    for l in not_kept {
                        if l.path == whole {
                            lost.get_or_insert_with(|| l.why.clone());
                        } else {
                            left_out.push(l.clone());
                        }
                    }
                }
                EventKind::FileChanged { change } => {
                    let p = Path::new(&change.path);
                    let rel = if p.is_absolute() { relative(&ws, p) } else { Some(change.path.trim_start_matches("./").to_string()) };
                    if let Some(rel) = rel.filter(|r| !first.contains_key(r) && blind.insert(r.clone())) {
                        left_out.push(LeftOut { path: shown(&ws, &rel), why: "it was changed, and no checkpoint has it from before".into() });
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(why) = lost {
        for b in first.values_mut() {
            b.note.get_or_insert_with(|| "not every change of the session was recorded, so this may not begin at the first".into());
        }
        left_out.push(LeftOut { path: shown(&ws, ""), why });
    }
    Ok((first, left_out))
}

fn start_again_now(rt: &Runtime, s: &Session, of: &SessionMeta) -> io::Result<(Vec<String>, Vec<LeftOut>)> {
    let records = records(&*s.store, &line(rt, of)?)?;

    let root = Root::open(&s.env.workspace)?;
    let shut = closed(s);
    let mut left_out: Vec<LeftOut> = vec![];
    let mut first: BTreeMap<String, (SessionId, Manifest, Entry)> = BTreeMap::new();
    for (session, ws, m) in &records {
        left_out.extend(m.not_kept.iter().cloned());
        for e in &m.entries {
            match relative(ws, Path::new(&e.path)).filter(|r| !shut(r)) {
                Some(rel) => {
                    first.entry(rel).or_insert_with(|| (session.clone(), m.clone(), e.clone()));
                }
                None => left_out.push(LeftOut { path: e.path.clone(), why: "outside the project folder, or closed by a rule".into() }),
            }
        }
    }
    let mut todo = vec![];
    for (path, (session, m, e)) in first {
        let content = Checkpoints::new(&*s.store, &session).content(&m.checkpoint_id, &e)?;
        let target = match (&e.before, e.existed) {
            (Some(b), _) => b.clone(),
            (None, false) => State::Absent,
            (None, true) => State::File { hash: String::new(), mode: 0o644, size: 0 },
        };
        if matches!(target, State::File { .. }) && content.is_none() {
            left_out.push(LeftOut { path, why: "its earlier content is not kept any more".into() });
            continue;
        }
        let now = look(&root, &path, MAX_NAMED).0;
        if now != target {
            todo.push((Step { path, target, from: (session, m.checkpoint_id.clone(), e), now, conflict: None }, content));
        }
    }
    todo.sort_by(|(a, _), (b, _)| in_order(a, b));
    let mut done = vec![];
    for (step, content) in &todo {
        match put_back(&root, step, content.as_ref()) {
            Ok(()) => done.push(step.path.clone()),
            // A folder that holds something else stays.
            Err(_) if step.now == State::Dir => {}
            Err(why) => left_out.push(LeftOut { path: step.path.clone(), why }),
        }
    }
    done.sort();
    left_out.sort_by(|a, b| a.path.cmp(&b.path));
    left_out.dedup_by(|a, b| a.path == b.path);
    left_out.truncate(MAX_LISTED);
    Ok((done, left_out))
}

/// Files go before the folders they are in, and folders come before their files.
fn in_order(a: &Step, b: &Step) -> std::cmp::Ordering {
    let rank = |s: &Step| match (&s.now, &s.target) {
        (State::Dir, _) => 1,
        (_, State::Absent) => 0,
        (_, State::Dir) => 2,
        _ => 3,
    };
    let (ra, rb) = (rank(a), rank(b));
    ra.cmp(&rb).then_with(|| if ra < 2 { b.path.cmp(&a.path) } else { a.path.cmp(&b.path) })
}

/// What each file has to become, and what stands against it.
fn plan(s: &Session, root: &Root, records: &[(SessionId, Manifest)]) -> (Vec<Step>, Vec<LeftOut>) {
    let ws = root.path();
    let shut = closed(s);
    let mut left_out: Vec<LeftOut> = vec![];
    let mut files: BTreeMap<String, Vec<(&SessionId, &Manifest, &Entry)>> = BTreeMap::new();
    for (session, m) in records {
        left_out.extend(m.not_kept.iter().chain(&m.skipped).cloned());
        for e in &m.entries {
            let rel = relative(ws, Path::new(&e.path)).filter(|r| !shut(r));
            match rel {
                Some(rel) => files.entry(rel).or_default().push((session, m, e)),
                None => left_out.push(LeftOut { path: e.path.clone(), why: "outside the project folder, or closed by a rule".into() }),
            }
        }
    }
    let mut steps = vec![];
    for (path, list) in files {
        let (session, m, first) = list[0];
        let (_, _, last) = list[list.len() - 1];
        let now = look(root, &path, MAX_NAMED).0;
        let target = match (&first.before, first.existed) {
            (Some(b), _) => b.clone(),
            (None, false) => State::Absent,
            // An older checkpoint says nothing about the permissions: the present ones stay.
            (None, true) => {
                let mode = if let State::File { mode, .. } = now { mode } else { 0o644 };
                let content = Checkpoints::new(&*s.store, session).content(&m.checkpoint_id, first).ok().flatten().unwrap_or_default();
                State::File { hash: crate::ids::sha256_hex(&content), mode, size: content.len() as u64 }
            }
        };
        if now == target {
            continue;
        }
        let out = |why: &str| LeftOut { path: shown(ws, &path), why: why.into() };
        if m.dropped && matches!(target, State::File { .. }) {
            left_out.push(out("its earlier content went, to make room for later ones"));
            continue;
        }
        if let State::Uncovered { why, .. } = &now {
            // It could not be brought back.
            left_out.push(out(why));
            continue;
        }
        let broken = list.windows(2).any(|w| matches!((&w[0].2.after, &w[1].2.before), (Some(a), Some(b)) if a != b));
        let conflict = if let Some(why) = list.iter().find_map(|(_, _, e)| e.unsure.clone()) {
            Some(why)
        } else if last.after.is_none() {
            Some("it is not known how the agent left it".to_string())
        } else if last.after.as_ref() != Some(&now) {
            Some("someone else changed it after the agent did".to_string())
        } else if broken {
            Some("someone else changed it between two changes of the agent".to_string())
        } else {
            None
        };
        steps.push(Step { path, target, from: (session.clone(), m.checkpoint_id.clone(), first.clone()), now, conflict });
    }
    // A new folder that holds something else stays, which is no conflict by itself.
    let removed: std::collections::HashSet<String> = steps.iter().filter(|s| s.target == State::Absent && s.conflict.is_none()).map(|s| s.path.clone()).collect();
    for step in steps.iter_mut().filter(|s| s.now == State::Dir && s.target != State::Dir && s.conflict.is_none()) {
        let inside = root.list(&step.path).unwrap_or_default();
        let stays = |n: &Option<String>| n.as_ref().is_none_or(|n| !removed.contains(&format!("{}/{n}", step.path)));
        if inside.iter().any(|(n, _)| stays(n)) {
            step.conflict = Some("it holds files that are not the agent's, or that stay".into());
        }
    }
    (steps, left_out)
}

fn put_back(root: &Root, step: &Step, content: Option<&Vec<u8>>) -> Result<(), String> {
    // Once more, right before: the look above may be a while ago.
    if look(root, &step.path, MAX_NAMED).0 != step.now {
        return Err("it changed during the rewind".into());
    }
    let p = step.path.as_str();
    let done = (|| {
        match (&step.now, &step.target) {
            (State::Dir, _) => root.remove_dir(p)?,
            (State::File { .. } | State::Link { .. }, State::Absent | State::Dir) => root.remove(p)?,
            _ => {}
        }
        if !matches!(step.target, State::Absent) {
            let mut at = 0;
            while let Some(i) = p[at..].find('/') {
                if root.meta(&p[..at + i])?.is_none() {
                    root.make_dir(&p[..at + i])?;
                }
                at += i + 1;
            }
        }
        match &step.target {
            State::File { mode, .. } => root.write(p, content.map_or(&[][..], |c| c), *mode),
            State::Link { to } => root.put_link(p, to),
            State::Dir => root.make_dir(p),
            State::Absent => Ok(()),
            State::Uncovered { why, .. } => Err(io::Error::other(why.clone())),
        }
    })();
    done.map_err(|e: io::Error| format!("it could not be restored: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_contents_make_room() {
        let store = crate::store::MemStore::new();
        let cps = Checkpoints::new(&store, &crate::ids::new_session_id());
        let empty = |id: &str| Manifest { checkpoint_id: id.into(), seq: 1, entries: vec![], end: Some(1), time: 0, not_kept: vec![], skipped: vec![], dropped: false };
        let content = vec![b'x'; 400];
        let before = State::File { hash: crate::ids::sha256_hex(&content), mode: 0o644, size: 400 };
        for id in ["cp_1", "cp_2", "cp_3"] {
            let c = Change { path: "a".into(), before: before.clone(), after: Some(State::Absent), content: Some(content.clone()), unsure: None };
            cps.create(Path::new("/w"), &[c], empty(id)).unwrap();
        }
        let kept = |id: &str| {
            let m = cps.manifest(id).unwrap();
            (m.dropped, cps.content(id, &m.entries[0]).unwrap().is_some())
        };
        assert_eq!((kept("cp_1"), kept("cp_2"), kept("cp_3")), ((true, false), (false, true), (false, true)));
        assert!(cps.manifest("../../etc").is_none());
    }
}
