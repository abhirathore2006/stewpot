//! Several attempts at one task by different models or agents, side by side (ATM-1 to ATM-8).
//!
//! An attempt is a session like any other, in its own copy of the project. All that ties attempts together
//! is written down in each session: an ID they share. So they are deleted, backed up, limited and shown to
//! their owner as sessions are, and nothing has to be kept in step with them. What they did is brought back
//! and thrown away through their copies. Nothing here chooses between them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use stewpot_protocol::{
    AttemptDiffParams, AttemptDiffResult, AttemptFile, AttemptGetParams, AttemptInfo, AttemptListParams, AttemptListResult, AttemptRef, AttemptResult, AttemptSpec, AttemptStartParams, AttemptsInfo,
    Event, EventKind, MaskPlace, RewindAction, RpcError, SessionId, TurnSendParams, MAX_ATTEMPTS,
};

use crate::copies::start::{look_at, same, Attempt, Places};
use crate::copies::{MAX_ALL_TEXT, MAX_TEXT};
use crate::dispatch::{approved, check_visible, info, session_create, session_delete, start_turn};
use crate::engine::ClientCtx;
use crate::ids::{new_id, now, parse_time, sha256_hex};
use crate::runtime::Runtime;
use crate::session::{lock, SessionMeta};
use crate::shared::State;
use crate::tree::Root;

/// Tasks in a list.
const TASKS: usize = 200;
/// Files of one attempt in an overview, and differences in one answer.
const FILES: usize = 200;
/// Files that differ, by name.
const NAMES: usize = 1000;
/// Longest name of a model.
const MODEL: usize = 200;
/// The end of what a check printed.
const OUTPUT: usize = 1000;
/// Time for counting the lines of one attempt. What is left then has no count.
const COUNTING: Duration = Duration::from_secs(1);

/// What a session knows about being an attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptOf {
    /// Which one, of which attempts.
    #[serde(flatten)]
    pub of: AttemptRef,
    /// When its copy was made. A copy that is made anew has not started like the others.
    #[serde(default)]
    pub made: String,
    /// Why it never began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Run something that waits for the disk where waiting is allowed.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| RpcError::internal(e.to_string()))
}

fn cut(t: &str, most: usize) -> String {
    t.char_indices().nth(most).map_or(t.into(), |(i, _)| format!("{}…", &t[..i]))
}

/// Attempts that work now, or wait for the user.
fn working(rt: &Runtime, owner: &str) -> usize {
    // Not under the lock of all sessions: others take that while they hold one of these.
    let open: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    open.iter().filter(|s| lock(&s.turn).is_some() && { let m = lock(&s.meta); m.attempt.is_some() && m.owner == owner }).count()
}

/// What is wrong with a request, before anything is made.
fn check(rt: &Runtime, p: &AttemptStartParams) -> Result<(), RpcError> {
    let no = |why: &str| Err(RpcError::invalid_params(why.to_string()));
    let (n, s) = (p.attempts.len(), &p.session);
    if !(2..=MAX_ATTEMPTS).contains(&n) {
        return no(&format!("a task can have 2 to {MAX_ATTEMPTS} attempts, not {n}"));
    }
    // Left out silently, somebody could count on them.
    if s.name.is_some() || s.agent.is_some() || s.model.is_some() || s.idempotency_key.is_some() {
        return no("`session` is for all attempts, so it cannot have a name, an agent, a model or an idempotency key");
    }
    if s.own_copy == Some(false) {
        return no("each attempt works in its own copy, so `own_copy` cannot be false");
    }
    if p.text.trim().is_empty() && p.attachments.is_empty() {
        return no("attempts need a task");
    }
    for (i, a) in p.attempts.iter().enumerate() {
        let unknown = rt.cfg.providers.resolve(&a.model).is_none_or(|(_, m)| m.trim().is_empty());
        if a.model.chars().count() > MODEL || a.model.trim().is_empty() || unknown && crate::external_agents::name_in(&a.model).is_none() {
            return no(&format!("attempt {}: no provider for model {}", i + 1, cut(&a.model, MODEL)));
        }
        approved(rt, &a.model).map_err(|e| named(i, a, e))?;
    }
    Ok(())
}

fn named(i: usize, a: &AttemptSpec, e: RpcError) -> RpcError {
    RpcError { message: format!("attempt {} ({}): {}", i + 1, cut(&a.model, MODEL), e.message), ..e }
}

pub(crate) async fn start(rt: &Arc<Runtime>, client: &ClientCtx, p: AttemptStartParams) -> Result<AttemptsInfo, RpcError> {
    let (rt, client) = (rt.clone(), client.clone());
    // To its end, also when the client is gone: half of the attempts would compare nothing.
    tokio::spawn(async move { begin(&rt, &client, p).await }).await.unwrap_or_else(|_| Err(RpcError::internal("the attempts could not be started")))
}

async fn begin(rt: &Arc<Runtime>, client: &ClientCtx, p: AttemptStartParams) -> Result<AttemptsInfo, RpcError> {
    check(rt, &p)?;
    let _one = rt.longrun.attempts.lock().await;
    let (n, busy) = (p.attempts.len(), working(rt, &client.owner));
    if busy + n > MAX_ATTEMPTS {
        return Err(RpcError::conflict(format!("{busy} attempts are at work already, and at most {MAX_ATTEMPTS} may be at the same time; wait for them or stop some")));
    }
    let id = new_id("att");
    let mut made: Vec<SessionId> = vec![];
    // All or none before the first one costs anything.
    if let Err(e) = prepare(rt, client, &p, &id, &mut made).await {
        undo(rt, client, &made).await;
        return Err(e);
    }
    let mut failed: Vec<RpcError> = vec![];
    for (i, s) in made.iter().enumerate() {
        let turn = TurnSendParams { session_id: s.clone(), text: p.text.clone(), output_schema: None, idempotency_key: None, attachments: p.attachments.clone(), command: None };
        if let Err(e) = start_turn(rt, client, turn, None).await {
            if let Some(s) = rt.live(s) {
                if let Some(a) = &mut lock(&s.meta).attempt {
                    a.problem = Some(rt.mask().at(MaskPlace::Stored).text(&cut(&e.message, OUTPUT)).into_owned());
                }
                s.save_meta();
            }
            failed.push(named(i, &p.attempts[i], e));
        }
    }
    if failed.len() == n {
        undo(rt, client, &made).await;
        return Err(failed.remove(0));
    }
    let metas = made.iter().filter_map(|s| rt.meta(s)).collect();
    Ok(described(rt, client, metas))
}

/// Make the sessions, all with the same files.
async fn prepare(rt: &Arc<Runtime>, client: &ClientCtx, p: &AttemptStartParams, id: &str, made: &mut Vec<SessionId>) -> Result<(), RpcError> {
    let mut copies = vec![];
    for (i, a) in p.attempts.iter().enumerate() {
        let mut budgets = a.budgets.clone();
        budgets.fill_from(&p.session.budgets);
        let q = stewpot_protocol::SessionCreateParams { model: Some(a.model.clone()), own_copy: Some(true), budgets, ..p.session.clone() };
        let of = AttemptRef { attempts_id: id.into(), nth: i as u32 + 1, count: p.attempts.len() as u32 };
        // The same way as any session, so that nobody gets more by asking for several.
        let s = session_create(rt, client, q, Some(AttemptOf { of, made: String::new(), problem: None })).await.map_err(|e| named(i, a, e))?;
        made.push(s.session_id);
        copies.push(s.copy.ok_or_else(|| RpcError::internal("an attempt has no copy"))?.copy_id);
    }
    let times = same(rt, copies).await.map_err(RpcError::conflict)?;
    for (s, t) in made.iter().zip(times) {
        let s = rt.live(s).ok_or_else(|| RpcError::conflict("a session was closed before it began"))?;
        if let Some(a) = &mut lock(&s.meta).attempt {
            a.made = t;
        }
        s.save_meta();
    }
    Ok(())
}

async fn undo(rt: &Arc<Runtime>, client: &ClientCtx, made: &[SessionId]) {
    for s in made {
        if let Err(e) = session_delete(rt, client, s).await {
            tracing::error!(session = %s, "could not delete an attempt that never began: {}", e.message);
        }
    }
}

/// Sessions of one ID, without what they did.
fn described(rt: &Arc<Runtime>, client: &ClientCtx, mut metas: Vec<SessionMeta>) -> AttemptsInfo {
    metas.sort_by_key(|m| m.attempt.as_ref().map(|a| a.of.nth));
    let first = metas.first().and_then(|m| m.attempt.as_ref()).map(|a| a.of.clone());
    AttemptsInfo {
        attempts_id: first.as_ref().map(|f| f.attempts_id.clone()).unwrap_or_default(),
        workspace: metas.first().map(|m| m.workspace.clone()).unwrap_or_default(),
        task: metas.iter().find_map(|m| m.title.clone()),
        created_at: metas.iter().map(|m| m.created_at.clone()).min().unwrap_or_else(now),
        count: first.map_or(0, |f| f.count),
        attempts: metas
            .iter()
            .filter_map(|m| {
                let a = m.attempt.as_ref()?;
                let model = m.params.model.clone().unwrap_or_else(|| m.model.clone());
                Some(AttemptInfo { nth: a.of.nth, model, session: info(rt, client, &m.session_id).ok()?, problem: a.problem.clone(), result: None })
            })
            .collect(),
    }
}

/// The attempts this client may see, by ID.
fn visible(rt: &Runtime, client: &ClientCtx) -> BTreeMap<String, Vec<SessionMeta>> {
    let mut all: BTreeMap<String, Vec<SessionMeta>> = BTreeMap::new();
    for m in rt.all_meta().into_iter().filter(|m| client.may_see(&m.owner, &m.session_id)) {
        if let Some(a) = &m.attempt {
            all.entry(a.of.attempts_id.clone()).or_default().push(m);
        }
    }
    all
}

/// Some of the attempts of one ID. Unknown and invisible look the same.
fn of(rt: &Runtime, client: &ClientCtx, id: &str) -> Result<Vec<SessionMeta>, RpcError> {
    visible(rt, client).remove(id).ok_or_else(|| RpcError::not_found("no such attempts"))
}

pub(crate) fn list(rt: &Arc<Runtime>, client: &ClientCtx, p: AttemptListParams) -> AttemptListResult {
    let of = p.workspace.map(|w| crate::paths::normalize(std::path::Path::new(&w)).display().to_string());
    // Their IDs go by time.
    let all = visible(rt, client).into_values().rev().filter(|l| of.as_ref().is_none_or(|w| l.iter().any(|m| m.workspace == *w)));
    AttemptListResult { tasks: all.take(TASKS).map(|l| described(rt, client, l)).collect() }
}

pub(crate) async fn get(rt: &Arc<Runtime>, client: &ClientCtx, p: AttemptGetParams) -> Result<AttemptsInfo, RpcError> {
    let metas = of(rt, client, &p.attempts_id)?;
    let mut out = described(rt, client, metas.clone());
    // Each reads its log and compares its folder, so at the same time.
    let places = Arc::new(known_places(rt, &metas));
    let all = out.attempts.iter().map(|a| {
        let (rt, id, places) = (rt.clone(), a.session.session_id.clone(), places.clone());
        aside(move || result(&rt, &id, &places))
    });
    for (a, r) in futures::future::join_all(all).await.into_iter().enumerate() {
        let (task, r) = r??;
        out.attempts[a].result = Some(r);
        out.task = task.filter(|_| a == 0).or(out.task);
    }
    Ok(out)
}

/// Where the contents of the start can still be: also with the attempts this client may not see, as a
/// content counts only with the hash that its own attempt started with.
fn known_places(rt: &Runtime, metas: &[SessionMeta]) -> Places {
    let id = |m: &SessionMeta| m.attempt.as_ref().map(|a| a.of.attempts_id.clone());
    let Some(these) = metas.first().and_then(id) else { return Places::default() };
    let mut out = Places::default();
    for c in rt.all_meta().iter().filter(|m| id(m).as_ref() == Some(&these)).filter_map(|m| m.copy.as_ref()) {
        out.add(rt, c);
    }
    out
}

/// What an attempt did: the task it was given, and the result.
fn result(rt: &Runtime, id: &SessionId, places: &Places) -> Result<(Option<String>, AttemptResult), RpcError> {
    let gone = || RpcError::not_found("no such session");
    let m = rt.meta(id).ok_or_else(gone)?;
    // One that is open writes the end of each turn down. Its state would be from another moment than the log.
    let open = rt.live(id).is_some();
    let events = rt.events(id).map_err(|e| RpcError::internal(e.to_string()))?;
    let open = open || rt.live(id).is_some();
    let model = m.params.model.clone().unwrap_or_else(|| m.model.clone());
    let task = events.iter().find_map(|e| match &e.kind {
        EventKind::TurnStarted { text, .. } => Some(text.clone()),
        _ => None,
    });
    let mut r = told(&events, &model, open);
    match opened(rt, &m) {
        Ok(a) => {
            (r.changed, r.commits) = (a.changed.len() as u64, a.commits);
            let until = Instant::now() + COUNTING;
            let mut room = MAX_ALL_TEXT;
            let from = Starts::new(&a, places);
            r.files = a.changed.iter().take(FILES).map(|p| file(p, &from.version(p), &version(&a, p), until, &mut room)).collect();
        }
        Err(e) => r.files_problem = Some(e.to_string()),
    }
    Ok((task, r))
}

/// What the log of an attempt says.
fn told(events: &[Event], model: &str, works: bool) -> AttemptResult {
    let mut r = AttemptResult { figures: crate::replay::figures(events, model), ..Default::default() };
    let mut back = BTreeSet::new();
    let mut began = None;
    for e in events {
        match &e.kind {
            EventKind::TurnStarted { .. } => {
                began = parse_time(&e.ts);
                (r.ended, r.checks, r.not_checked, r.check_definitions) = Default::default();
            }
            EventKind::TurnFinished { reason, .. } => (r.ended, began) = (Some(reason.clone()), None),
            EventKind::UsageUpdated { call, .. } => r.unpriced += u32::from(crate::agents::unpriced(call)),
            EventKind::ChecksFinished { when: stewpot_protocol::CheckMoment::Done, results, not_checked, definitions, .. } => {
                (r.checks, r.not_checked, r.check_definitions) = (results.clone(), not_checked.clone(), definitions.clone());
            }
            EventKind::CopyApplied { files, .. } => back.extend(files.iter().cloned()),
            _ => {}
        }
    }
    match began {
        Some(b) if works => r.figures.duration_ms += (time::OffsetDateTime::now_utc() - b).whole_milliseconds().max(0) as u64,
        // Its process died, and nobody opened it since. That would write the end of the turn down.
        Some(_) => r.ended = Some("shutdown".into()),
        None => {}
    }
    for c in &mut r.checks {
        let long = c.output.chars().count().saturating_sub(OUTPUT);
        c.output = c.output.chars().skip(long).collect();
    }
    r.check_definitions.truncate(FILES);
    r.brought_back = back.len() as u64;
    r
}

fn opened(rt: &Runtime, m: &SessionMeta) -> std::io::Result<Attempt> {
    let (Some(c), Some(a)) = (&m.copy, &m.attempt) else { return Err(std::io::Error::other("it has no copy of the project")) };
    look_at(rt, &c.id, &a.made)
}

/// What is at a path, with its content where it is a file that is not too large.
type Version = (State, Option<Vec<u8>>);

fn version(a: &Attempt, p: &str) -> Version {
    let has = a.has(p);
    match Root::open(&a.folder) {
        // It may have changed since somebody looked. Then this is the newer one.
        Ok(root) if matches!(has, State::File { .. }) => crate::shared::look(&root, p, MAX_TEXT),
        _ => (has, None),
    }
}

/// How the files of an attempt were at the start.
struct Starts<'a> {
    of: &'a Attempt,
    roots: Vec<Root>,
    kept: &'a BTreeSet<PathBuf>,
}

impl<'a> Starts<'a> {
    fn new(of: &'a Attempt, places: &'a Places) -> Self {
        Starts { of, roots: places.folders.iter().filter_map(|p| Root::open(p).ok()).collect(), kept: &places.kept }
    }

    fn version(&self, p: &str) -> Version {
        let was = self.of.started(p);
        let content = match &was {
            State::File { hash, size, .. } if *size <= MAX_TEXT => {
                let held = |r: &Root| r.read(p, MAX_TEXT).ok().flatten().map(|(b, _)| b).filter(|b| sha256_hex(b) == *hash);
                // There is one of these for each file that was brought back, so never all open at once.
                let kept = || self.kept.iter().filter(|k| std::fs::symlink_metadata(k.join(p)).is_ok()).find_map(|k| held(&Root::open(k).ok()?));
                self.roots.iter().find_map(held).or_else(kept)
            }
            _ => None,
        };
        (was, content)
    }
}

fn action(before: &State, after: &State) -> RewindAction {
    match (before, after) {
        (_, State::Absent) => RewindAction::Remove,
        (State::Absent, _) => RewindAction::Create,
        _ => RewindAction::Replace,
    }
}

/// A file for a list, with its lines counted while there is `room` and time.
fn file(path: &str, before: &Version, after: &Version, until: Instant, room: &mut usize) -> AttemptFile {
    let text = |v: &Version| match v {
        (State::Absent, _) => Some(String::new()),
        (_, Some(b)) => String::from_utf8(b.clone()).ok().filter(|t| !t.contains('\0')),
        _ => None,
    };
    let left = until.saturating_duration_since(Instant::now());
    let lines = text(before).zip(text(after)).filter(|(a, b)| !left.is_zero() && a.len() + b.len() <= *room).map(|(a, b)| {
        *room -= a.len() + b.len();
        crate::difference::count(&a, &b, left)
    });
    AttemptFile { path: path.into(), action: action(&before.0, &after.0), added: lines.map(|l| l.0), removed: lines.map(|l| l.1), diff: None }
}

pub(crate) async fn diff(rt: &Arc<Runtime>, client: &ClientCtx, p: AttemptDiffParams) -> Result<AttemptDiffResult, RpcError> {
    if p.files.len() > FILES {
        return Err(RpcError::invalid_params(format!("at most {FILES} files at a time")));
    }
    let metas = of(rt, client, &p.attempts_id)?;
    let find = |id: &SessionId| {
        check_visible(rt, client, id)?;
        metas.iter().find(|m| m.session_id == *id).cloned().ok_or_else(|| RpcError::not_found("this session is not one of these attempts"))
    };
    let mine = find(&p.session_id)?;
    let other = p.against.as_ref().map(find).transpose()?;
    let places = known_places(rt, &metas);
    let rt = rt.clone();
    aside(move || compare(&rt, &mine, other.as_ref(), &p.files, &places)).await?.map_err(|e| RpcError::conflict(e.to_string()))
}

fn compare(rt: &Runtime, mine: &SessionMeta, other: Option<&SessionMeta>, files: &[String], places: &Places) -> std::io::Result<AttemptDiffResult> {
    let a = opened(rt, mine)?;
    let b = other.map(|m| opened(rt, m)).transpose()?;
    let paths: BTreeSet<&String> = match &b {
        None => a.changed.iter().collect(),
        // What neither changed is the same in both, and what a setup made is nobody's work.
        Some(b) => a.changed.iter().chain(&b.changed).filter(|p| a.covers(p) && b.covers(p) && a.has(p) != b.has(p)).collect(),
    };
    let paths: Vec<&String> = paths.into_iter().filter(|p| !a.closes(p) && !b.as_ref().is_some_and(|b| b.closes(p))).collect();
    let from = Starts::new(&a, places);
    let before = |p: &str| b.as_ref().map_or_else(|| from.version(p), |b| version(b, p));
    let mut left_out = a.left_out();
    left_out.extend(b.iter().flat_map(Attempt::left_out).filter(|l| !left_out.contains(l)).collect::<Vec<_>>());
    let (until, mut room) = (Instant::now() + COUNTING, MAX_ALL_TEXT);
    if files.is_empty() {
        let names = paths.iter().take(NAMES).map(|p| file(p, &before(p), &version(&a, p), until, &mut room)).collect();
        return Ok(AttemptDiffResult { files: names, more: paths.len().saturating_sub(NAMES) as u64, left_out });
    }
    let masks: Vec<_> = [Some(mine), other].into_iter().flatten().map(|m| crate::review::masker(rt, m)).collect();
    let mut shown = 0;
    let mut out = vec![];
    for f in files {
        let Some(p) = paths.iter().find(|p| **p == f) else { return Err(std::io::Error::other(format!("{} does not differ", stewpot_protocol::file_shown(f)))) };
        let (was, is) = (before(p), version(&a, p));
        let mut one = file(p, &was, &is, until, &mut room);
        let lost = matches!(&was, (State::File { size, .. }, None) if *size <= MAX_TEXT) && b.is_none();
        let text = if shown >= MAX_ALL_TEXT {
            "not shown: too much for one answer; ask for this file\n".into()
        } else if lost {
            "not shown: what this file held at the start is not kept anywhere any more\n".into()
        } else {
            let first = crate::review::difference(p, was, is, &masks[0]);
            masks[1..].iter().fold(first, |d, m| m.at(MaskPlace::Stored).text(&d).into_owned())
        };
        shown += text.len();
        one.diff = Some(text);
        out.push(one);
    }
    Ok(AttemptDiffResult { files: out, more: 0, left_out })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list stays quick with large changes: lines are counted only while there is room and time (ATM-8).
    #[test]
    fn lines_are_counted_only_while_there_is_room_and_time() {
        let is = |t: &str| (State::File { hash: String::new(), mode: 0o644, size: t.len() as u64 }, Some(t.as_bytes().to_vec()));
        let gone = (State::Absent, None);
        let (later, mut room) = (Instant::now() + Duration::from_secs(60), 10);
        assert_eq!(file("a", &gone, &is("1\n2\n3\n"), later, &mut room).added, Some(3));
        assert_eq!(file("b", &gone, &is("1\n2\n3\n"), later, &mut room).added, None, "no room is left for it");
        assert_eq!(file("c", &gone, &is("1\n2\n"), later, &mut room).added, Some(2));
        assert_eq!(file("d", &gone, &is("1\n"), Instant::now(), &mut 10).added, None, "no time is left");
    }
}
