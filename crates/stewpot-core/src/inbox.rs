//! What is waiting for the user, in one list: requests, and what ended without anybody looking.

use std::sync::Arc;

use stewpot_protocol::{InboxItem, InboxKind, InboxListResult, InboxSeenParams, ParentKind, RpcError, SessionId, SessionState};

use crate::engine::ClientCtx;
use crate::ids::{now, parse_time};
use crate::runtime::Runtime;
use crate::session::{lock, record_key, SessionMeta};
use crate::store;

/// Longest list. What waits for an answer comes first.
const MOST: usize = 200;

/// What to keep about a turn that ended: how, if the user has not seen it. Whoever started it from a
/// program of its own has it before them; the service works for people who may be elsewhere.
pub(crate) fn news(rt: &Runtime, meta: &SessionMeta, reason: &str) -> Option<String> {
    let subagent = meta.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent);
    let known = matches!(reason, "interrupted" | "shutdown") || crate::notifications::is_watched(rt, &meta.session_id);
    (crate::schedule::is_service(rt) && !subagent && !known).then(|| reason.to_string())
}

/// Where it says when the user last looked at a session. By itself, because another program than the one
/// that works in the session may write it.
fn seen_key(id: &SessionId) -> String {
    record_key(id, "seen.json")
}

/// Whether nobody has looked since the last turn ended.
fn is_new(rt: &Runtime, m: &SessionMeta) -> bool {
    let time = |t: Option<String>| t.as_deref().and_then(parse_time);
    m.unseen.is_some() && time(store::get_json(&*rt.store, &seen_key(&m.session_id))).is_none_or(|seen| time(m.active_at.clone()).is_some_and(|ended| ended > seen))
}

pub(crate) fn list(rt: &Arc<Runtime>, client: &ClientCtx) -> InboxListResult {
    // Another program can hold a request too. Only the list of approvals knows of those.
    let elsewhere = crate::approvals::list(rt, client).unwrap_or_default();
    let mut items: Vec<InboxItem> = vec![];
    for m in rt.all_meta().into_iter().filter(|m| client.may_see(&m.owner, &m.session_id)) {
        let live = rt.live(&m.session_id);
        let mine: Vec<_> = elsewhere.iter().filter(|a| a.session_id == m.session_id).collect();
        let (approvals, questions) = (mine.len() as u32, live.as_ref().map_or(0, |s| lock(&s.questions).len() as u32));
        let session = live.as_ref().map_or_else(|| m.info(if m.closed { SessionState::Closed } else { SessionState::Idle }, m.last_seq), |s| s.info());
        let at = m.active_at.clone().unwrap_or_else(|| m.created_at.clone());
        if approvals + questions > 0 {
            let at = mine.iter().map(|a| a.requested_at.clone()).min().unwrap_or(at);
            items.push(InboxItem { kind: InboxKind::Waiting, session, approvals, questions, reason: None, at });
        } else if let Some(reason) = m.unseen.clone().filter(|_| !matches!(session.state, SessionState::Running | SessionState::Waiting) && is_new(rt, &m)) {
            let kind = if reason == "end_turn" { InboxKind::Finished } else { InboxKind::Failed };
            items.push(InboxItem { kind, session, approvals, questions, reason: Some(reason), at });
        }
    }
    items.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| b.at.cmp(&a.at)));
    items.truncate(MOST);
    InboxListResult { items }
}

pub(crate) fn seen(rt: &Arc<Runtime>, client: &ClientCtx, p: InboxSeenParams) -> Result<(), RpcError> {
    if p.sessions.len() > MOST {
        return Err(RpcError::invalid_params(format!("at most {MOST} sessions at a time")));
    }
    for id in &p.sessions {
        crate::dispatch::check_visible(rt, client, id)?;
    }
    for id in &p.sessions {
        if rt.meta(id).is_some_and(|m| is_new(rt, &m)) {
            store::put_json(&*rt.store, &seen_key(id), &now()).map_err(|e| RpcError::internal(e.to_string()))?;
        }
    }
    Ok(())
}
