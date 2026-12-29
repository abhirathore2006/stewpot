//! Open approval requests, also those of the service when another Stewpot process asks (CLD-9).
//!
//! A request lives in the process that runs its session. The service's own sessions can be answered
//! from any process that shares the store: the answer is left next to the session's log, and the
//! service picks it up. Only an engine writes there, for a client that may answer approvals; tools
//! can neither read nor write the store.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_protocol::{
    ApprovalDecision, ApprovalInfo, ApprovalPreviewParams, ApprovalPreviewResult, ApprovalRespondParams, Event, EventKind, MaskPlace, RpcError, Scope, SessionId,
};

use crate::difference::{lines, unified_as};
use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::{lock, record_key, ApprovalAnswer, Session, SessionMeta};
use crate::store;
use crate::tool::Tool;

/// How often the service looks for an answer from another process.
pub(crate) const LOOK: Duration = Duration::from_millis(500);
/// How long an answer waits to be picked up.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct Left {
    request_id: String,
    decision: ApprovalDecision,
    at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unanswered: bool,
}

/// Most characters of a reason.
const MAX_REASON: usize = 2000;

fn key(session: &SessionId, request: &str) -> String {
    record_key(session, &format!("answer-{request}.json"))
}

fn info(meta: &SessionMeta, e: Event) -> Option<ApprovalInfo> {
    let EventKind::ApprovalRequested { request_id, tool, summary, input, reason, timeout_ms, lead } = e.kind else { return None };
    Some(ApprovalInfo { session_id: meta.session_id.clone(), agent: meta.agent.clone(), request_id, tool, summary, input, reason, requested_at: e.ts, timeout_ms, lead })
}

/// The requests a log leaves open. Asked again after a restart, one is in the log twice: the last
/// one counts.
fn open_in(meta: &SessionMeta, events: Vec<Event>) -> Vec<ApprovalInfo> {
    let mut open: Vec<(Option<String>, ApprovalInfo)> = vec![];
    for e in events {
        match &e.kind {
            EventKind::ApprovalRequested { request_id, .. } => {
                open.retain(|(_, a)| a.request_id != *request_id);
                let call = e.call_id.clone();
                open.extend(info(meta, e).map(|a| (call, a)));
            }
            EventKind::ApprovalResolved { request_id, .. } => open.retain(|(_, a)| a.request_id != *request_id),
            EventKind::ToolFinished { .. } => open.retain(|(call, _)| call.is_none() || *call != e.call_id),
            EventKind::TurnFinished { .. } => open.clear(),
            _ => {}
        }
    }
    let now = time::OffsetDateTime::now_utc();
    let in_time = |a: &ApprovalInfo| crate::ids::parse_time(&a.requested_at).is_none_or(|t| t + Duration::from_millis(a.timeout_ms) > now);
    open.into_iter().map(|(_, a)| a).filter(in_time).collect()
}

/// Open requests of a session that another process runs and takes answers for: the service, or one
/// that works for a program.
fn elsewhere(rt: &Runtime, meta: &SessionMeta, held: fn(&Runtime, &SessionMeta) -> bool) -> Vec<ApprovalInfo> {
    if !running(rt, meta) {
        return vec![];
    }
    let open = open_in(meta, rt.events(&meta.session_id).unwrap_or_default());
    if open.is_empty() || !held(rt, meta) {
        return vec![];
    }
    open
}

/// Whether a session that is not open here has a turn that did not end.
fn running(rt: &Runtime, meta: &SessionMeta) -> bool {
    (meta.unfinished || meta.answerable) && !meta.closed && rt.live(&meta.session_id).is_none()
}

/// Whether the service runs it. Nobody has the log when that was killed, and then nobody would take
/// an answer.
fn held_elsewhere(rt: &Runtime, meta: &SessionMeta) -> bool {
    running(rt, meta) && matches!(rt.store.open_log(&meta.session_id), Ok(None))
}

/// The same for what is only shown: it does not wait to be sure.
pub(crate) fn seen_elsewhere(rt: &Runtime, meta: &SessionMeta) -> bool {
    running(rt, meta) && rt.store.log_is_held(&meta.session_id).unwrap_or(false)
}

/// Whether a session asks for permission, open here or in another process.
pub(crate) fn asks(rt: &Runtime, meta: &SessionMeta) -> bool {
    rt.live(&meta.session_id).map_or_else(|| !elsewhere(rt, meta, seen_elsewhere).is_empty(), |s| !lock(&s.approvals).is_empty())
}

/// Every open request the client may see, oldest first.
pub(crate) fn list(rt: &Arc<Runtime>, client: &ClientCtx) -> Result<Vec<ApprovalInfo>, RpcError> {
    let live: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    let mut all = vec![];
    for s in live {
        let meta = lock(&s.meta).clone();
        if lock(&s.approvals).is_empty() || !client.may_see(&meta.owner, &s.id) {
            continue;
        }
        let events = s.log.read_from(1).map_err(|e| RpcError::internal(e.to_string()))?;
        let open = lock(&s.approvals);
        let mut seen = HashSet::new();
        let asked = events.into_iter().rev().filter_map(|e| info(&meta, e));
        all.extend(asked.filter(|a| open.contains_key(&a.request_id) && seen.insert(a.request_id.clone())));
    }
    for m in rt.all_meta().iter().filter(|m| client.may_see(&m.owner, &m.session_id)) {
        all.extend(elsewhere(rt, m, seen_elsewhere));
    }
    all.sort_by(|a, b| a.requested_at.cmp(&b.requested_at));
    Ok(all)
}

/// Answer a request. Single-use, and it must match an open one (CSEC-8).
pub(crate) async fn respond(rt: &Arc<Runtime>, client: &ClientCtx, r: ApprovalRespondParams) -> Result<(), RpcError> {
    let gone = || RpcError::not_found("no open approval request with that ID");
    let mut r = r;
    r.reason = r.reason.map(|w| w.trim().to_string()).filter(|w| !w.is_empty());
    if (r.reason.is_some() || r.unanswered) && r.decision != ApprovalDecision::Reject {
        return Err(RpcError::invalid_params("reason and unanswered go with reject"));
    }
    if r.reason.as_ref().is_some_and(|w| w.chars().count() > MAX_REASON) {
        return Err(RpcError::invalid_params(format!("a reason has at most {MAX_REASON} characters")));
    }
    let meta = rt.meta(&r.session_id).filter(|m| client.may_see(&m.owner, &m.session_id));
    if meta.as_ref().is_some_and(|m| elsewhere(rt, m, held_elsewhere).iter().any(|a| a.request_id == r.request_id)) {
        return leave(rt, r).await;
    }
    // Answered already, or too late. Going on would only say that the service has the session.
    if meta.is_some_and(|m| held_elsewhere(rt, &m)) {
        return Err(gone());
    }
    let s = crate::dispatch::live_session(rt, client, &r.session_id).await?;
    // An answer to something that is not there any more is none. The call itself looks again.
    if let Some(seen) = r.seen.as_ref().filter(|_| r.decision != ApprovalDecision::Reject) {
        if look(&s, &r.request_id, |s, f| Ok(s.mask.state(&f.path, f.bytes.as_deref(), &f.input))).await? != *seen {
            return Err(RpcError::conflict("the file changed after this was shown; look at the change again"));
        }
    }
    let open = lock(&s.approvals).remove(&r.request_id).ok_or_else(gone)?;
    // Whoever waits takes an answer that never comes for what it is.
    if !r.unanswered {
        let _ = open.answer.send(ApprovalAnswer { decision: r.decision, by: None, reason: r.reason, seen: r.seen });
    }
    Ok(())
}

/// Largest file that is compared for a preview, and largest difference that is sent.
const MAX_COMPARED: usize = 8 << 20;
/// How long the shortest difference is looked for. After that, a longer one is as right.
const COMPARE: Duration = Duration::from_millis(500);

/// A file that a call waits to write, as it is now.
struct Found {
    tool: Arc<dyn Tool>,
    input: Value,
    path: PathBuf,
    /// `None` when there is no file.
    bytes: Option<Vec<u8>>,
}

/// Read the file that the call of an open request would write, held to the rules the call itself is
/// held to, and do something with it.
async fn look<T: Send + 'static>(s: &Arc<Session>, request: &str, then: impl FnOnce(&Session, Found) -> Result<T, RpcError> + Send + 'static) -> Result<T, RpcError> {
    let (action, (tool, input)) = {
        let open = lock(&s.approvals);
        let a = open.get(request).ok_or_else(|| RpcError::not_found("no open approval request with that ID"))?;
        (a.action.clone(), a.call.clone().ok_or_else(|| RpcError::invalid_params("this request is not about a file"))?)
    };
    let (s, hide) = (s.clone(), s.clone());
    let work = move || {
        let plan = tool.plan(&input, &s.env).map_err(|e| RpcError::conflict(e.to_string()))?;
        let [path] = plan.writes.as_slice() else { return Err(RpcError::invalid_params("this request is not about one file")) };
        // Before anything is read: whether the tool can say what it would write.
        if tool.would_write(&input, None, Some(&s.mask)).is_none() {
            return Err(RpcError::invalid_params(format!("{} does not say what it would write", tool.spec().name)));
        }
        // A link may lead elsewhere by now, and a rule may have come.
        crate::tool::may_read(&s.profile_for(&tool.spec()), &action, path).map_err(|e| RpcError::forbidden(e.to_string()))?;
        let failed = |e: std::io::Error| RpcError::conflict(format!("{}: {e}", path.display()));
        let bytes = match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(failed(e)),
            Ok(m) if !m.is_file() => return Err(RpcError::conflict(format!("{} is not a file", path.display()))),
            Ok(m) if m.len() > MAX_COMPARED as u64 => return Err(RpcError::conflict(format!("{} is too large to be compared", path.display()))),
            Ok(_) => Some(std::fs::read(path).map_err(failed)?),
        };
        let path = path.clone();
        then(&s, Found { tool, input, path, bytes })
    };
    let done = tokio::task::spawn_blocking(work).await.map_err(|e| RpcError::internal(e.to_string()))?;
    // A name can hold something that is hidden elsewhere.
    done.map_err(|e| RpcError { message: hide.clean(&e.message), ..e })
}

/// What the call of an open request would do to its file. For clients that may answer the request and
/// read what a session did, as this shows a part of the file.
pub(crate) async fn preview(rt: &Arc<Runtime>, client: &ClientCtx, r: ApprovalPreviewParams) -> Result<ApprovalPreviewResult, RpcError> {
    if !client.has(Scope::ReadEvents) {
        return Err(RpcError::forbidden("approval/preview shows a part of a file, so it needs the read_events scope too"));
    }
    crate::dispatch::check_visible(rt, client, &r.session_id)?;
    // Not opened for this: a session with an open request is open, here or in another process.
    let s = rt.live(&r.session_id).ok_or_else(|| RpcError::not_found("another process runs this session, and only that one can compare"))?;
    look(&s, &r.request_id, |s, f| {
        let was = f.bytes.as_deref().map(String::from_utf8_lossy);
        let mut out = ApprovalPreviewResult {
            path: s.clean(&crate::paths::to_policy_path(&f.path)),
            exists: f.bytes.is_some(),
            diff: String::new(),
            problem: None,
            hidden: false,
            not_text: matches!(was, Some(Cow::Owned(_))),
            state: s.mask.state(&f.path, f.bytes.as_deref(), &f.input),
        };
        let was = was.unwrap_or_default();
        let is = match f.tool.would_write(&f.input, out.exists.then_some(&*was), Some(&s.mask)) {
            Some(Ok(is)) => is,
            Some(Err(why)) => {
                out.problem = Some(s.clean(&why));
                return Ok(out);
            }
            None => return Err(RpcError::invalid_params("this tool does not say what it would write")),
        };
        if is.len() > MAX_COMPARED {
            return Err(RpcError::conflict("the file would be too large to be compared"));
        }
        let (a, b) = (lines(&was), lines(&is));
        let bare = |l: &str| l.strip_suffix('\n').unwrap_or(l).to_string();
        let (shown_a, shown_b) = (s.mask.seen_lines(&was), s.mask.seen_lines(&is));
        out.hidden = shown_a.iter().zip(&a).chain(shown_b.iter().zip(&b)).any(|(shown, raw)| *shown != bare(raw));
        // Looking is slow, and what is refused is also hidden.
        if let Some(why) = out.hidden.then(|| s.mask.refuses(MaskPlace::Stored, &was).or_else(|| s.mask.refuses(MaskPlace::Stored, &is))).flatten() {
            return Err(RpcError::forbidden(format!("the change is not shown: {why}")));
        }
        let names = (&*format!("a{}", out.path), &*format!("b{}", out.path));
        let written = |show: &dyn Fn(&str) -> String| unified_as(names, (&a, &b), Some(COMPARE), |i| show(&shown_a[i]), |i| show(&shown_b[i]));
        out.diff = written(&str::to_string);
        // The rules for a text by itself find what they would find in any other text that is shown. Line
        // by line then, so that every line stays one.
        let at = s.mask.at(MaskPlace::Stored);
        if at.text(&out.diff) != out.diff {
            out.hidden = true;
            out.diff = written(&|l| at.text(l).replace('\n', " "));
            if at.text(&out.diff) != out.diff {
                return Err(RpcError::forbidden("the change is not shown: it holds a value that cannot be hidden line by line"));
            }
        }
        out.hidden &= crate::masking::has_mark(&out.diff) || out.diff.contains(crate::secrets::HIDDEN);
        if out.diff.len() > 2 * MAX_COMPARED {
            return Err(RpcError::conflict("the change is too large to be shown"));
        }
        Ok(out)
    })
    .await
}

/// Leave an answer for the service, and wait until it took it.
async fn leave(rt: &Arc<Runtime>, r: ApprovalRespondParams) -> Result<(), RpcError> {
    let key = key(&r.session_id, &r.request_id);
    let failed = |e: std::io::Error| RpcError::internal(format!("could not leave the answer: {e}"));
    {
        let _g = store::wait_lock(&*rt.store, "answers").map_err(failed)?;
        // An older one is from a command that was stopped before it could take it back.
        let fresh = |a: &Left| crate::ids::parse_time(&a.at).is_some_and(|t| time::OffsetDateTime::now_utc() - t < PATIENCE * 2);
        if store::get_json::<Left>(&*rt.store, &key).as_ref().is_some_and(fresh) {
            return Err(RpcError::conflict("this request is being answered already"));
        }
        store::put_json(&*rt.store, &key, &Left { request_id: r.request_id.clone(), decision: r.decision, at: crate::ids::now(), seen: r.seen.clone(), reason: r.reason.clone(), unanswered: r.unanswered }).map_err(failed)?;
    }
    let settled = || {
        rt.events(&r.session_id).unwrap_or_default().into_iter().rev().find_map(|e| match e.kind {
            EventKind::ApprovalResolved { request_id, decision, timed_out, by, .. } if request_id == r.request_id => Some((decision, timed_out, by)),
            _ => None,
        })
    };
    let until = tokio::time::Instant::now() + PATIENCE;
    let mut taken = false;
    loop {
        if let Some((decision, timed_out, by)) = settled() {
            // Taking the answer removes it. One that is still there lost to another.
            let unused = rt.store.delete(&key).unwrap_or(false);
            if unused && (decision != r.decision || timed_out != r.unanswered || by.is_some()) {
                return Err(RpcError::conflict("it was answered otherwise before this answer arrived"));
            }
            return Ok(());
        }
        if tokio::time::Instant::now() > until {
            // Taken this very moment, it will be in the log soon.
            if taken || rt.store.delete(&key).map_err(failed)? {
                return Err(RpcError::new(stewpot_protocol::ErrorCode::Unavailable, "the service did not take the answer. Check whether it is still running"));
            }
            taken = true;
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// An answer that another process left for this request, or `None` when it had nobody to ask. Resolves only when there is one.
pub(crate) async fn left(rt: &Runtime, session: &SessionId, request: &str) -> Option<ApprovalAnswer> {
    let key = key(session, request);
    loop {
        if let Some(a) = store::get_json::<Left>(&*rt.store, &key) {
            let _ = rt.store.delete(&key);
            if a.request_id == request {
                return (!a.unanswered).then_some(ApprovalAnswer { decision: a.decision, by: None, reason: a.reason, seen: a.seen });
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}
