//! Open approval requests, also those of the service when another Stewpot process asks (CLD-9).
//!
//! A request lives in the process that runs its session. The service's own sessions can be answered
//! from any process that shares the store: the answer is left next to the session's log, and the
//! service picks it up. Only an engine writes there, for a client that may answer approvals; tools
//! can neither read nor write the store.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use stewpot_protocol::{ApprovalDecision, ApprovalInfo, ApprovalRespondParams, Event, EventKind, RpcError, SessionId};

use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::{lock, record_key, ApprovalAnswer, SessionMeta};
use crate::store;

/// How often the service looks for an answer from another process.
pub(crate) const LOOK: Duration = Duration::from_millis(500);
/// How long an answer waits to be picked up.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct Left {
    request_id: String,
    decision: ApprovalDecision,
    at: String,
}

fn key(session: &SessionId, request: &str) -> String {
    record_key(session, &format!("answer-{request}.json"))
}

fn info(meta: &SessionMeta, e: Event) -> Option<ApprovalInfo> {
    let EventKind::ApprovalRequested { request_id, tool, summary, input, reason, timeout_ms, leader } = e.kind else { return None };
    Some(ApprovalInfo { session_id: meta.session_id.clone(), agent: meta.agent.clone(), request_id, tool, summary, input, reason, requested_at: e.ts, timeout_ms, leader })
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
fn elsewhere(rt: &Runtime, meta: &SessionMeta) -> Vec<ApprovalInfo> {
    if !running(rt, meta) {
        return vec![];
    }
    let open = open_in(meta, rt.events(&meta.session_id).unwrap_or_default());
    if open.is_empty() || !held_elsewhere(rt, meta) {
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
        all.extend(elsewhere(rt, m));
    }
    all.sort_by(|a, b| a.requested_at.cmp(&b.requested_at));
    Ok(all)
}

/// Answer a request. Single-use, and it must match an open one (CSEC-8).
pub(crate) async fn respond(rt: &Arc<Runtime>, client: &ClientCtx, r: ApprovalRespondParams) -> Result<(), RpcError> {
    let gone = || RpcError::not_found("no open approval request with that ID");
    let meta = rt.meta(&r.session_id).filter(|m| client.may_see(&m.owner, &m.session_id));
    if meta.as_ref().is_some_and(|m| elsewhere(rt, m).iter().any(|a| a.request_id == r.request_id)) {
        return leave(rt, r).await;
    }
    // Answered already, or too late. Going on would only say that the service has the session.
    if meta.is_some_and(|m| held_elsewhere(rt, &m)) {
        return Err(gone());
    }
    let s = crate::dispatch::live_session(rt, client, &r.session_id).await?;
    let open = lock(&s.approvals).remove(&r.request_id).ok_or_else(gone)?;
    let _ = open.answer.send(ApprovalAnswer { decision: r.decision, by: None, reason: None });
    Ok(())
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
        store::put_json(&*rt.store, &key, &Left { request_id: r.request_id.clone(), decision: r.decision, at: crate::ids::now() }).map_err(failed)?;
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
            if unused && (decision != r.decision || timed_out || by.is_some()) {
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

/// An answer that another process left for this request. Resolves only when there is one.
pub(crate) async fn left(rt: &Runtime, session: &SessionId, request: &str) -> ApprovalAnswer {
    let key = key(session, request);
    loop {
        if let Some(a) = store::get_json::<Left>(&*rt.store, &key) {
            let _ = rt.store.delete(&key);
            if a.request_id == request {
                return ApprovalAnswer { decision: a.decision, by: None, reason: None };
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}
