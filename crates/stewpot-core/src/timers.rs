//! Agent timers (TMR-4 to TMR-8). A timer is one-shot and belongs to a session.
//! Pending timers are kept in the store with the session, so a resumed
//! session re-arms them and one that expired meanwhile fires once (TMR-6).
//! Waiting uses tokio's monotonic clock (TMR-7).

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, EventKind, Provenance, RpcError, SessionId, TimerInfo, ToolKind, ToolSpec};
use time::OffsetDateTime;

use crate::eventlog::EventMeta;
use crate::ids::{new_id, parse_time};
use crate::runtime::Runtime;
use crate::session::{lock, record_key, Session};
use crate::store;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Pending timers a session may hold (TMR-8).
pub const MAX_TIMERS: usize = 20;
/// Longest a timer may be set for (TMR-8).
pub const MAX_DELAY: Duration = Duration::from_secs(7 * 24 * 3600);

/// A timer waiting to fire.
pub struct Armed {
    /// Its description.
    pub info: TimerInfo,
    handle: tokio::task::AbortHandle,
}

fn load(rt: &Runtime, id: &SessionId) -> Vec<TimerInfo> {
    store::get_json(&*rt.store, &record_key(id, "timers.json")).unwrap_or_default()
}

/// Whether the session has a timer, or may have one.
pub(crate) fn any(rt: &Runtime, id: &SessionId) -> bool {
    crate::store::json_if_there::<Vec<TimerInfo>>(&*rt.store, &record_key(id, "timers.json")).map_or(true, |t| t.is_some_and(|t| !t.is_empty()))
}

fn save(rt: &Runtime, id: &SessionId, timers: &[TimerInfo]) {
    let key = record_key(id, "timers.json");
    let done = if timers.is_empty() { rt.store.delete(&key).map(|_| ()) } else { store::put_json(&*rt.store, &key, timers) };
    if let Err(e) = done {
        tracing::error!(session = %id, "could not save timers: {e}");
    }
}

/// Persist the armed timers of a session.
fn persist(rt: &Runtime, id: &SessionId) {
    let timers: Vec<TimerInfo> = lock(&rt.longrun.timers).get(id).map(|m| m.values().map(|a| a.info.clone()).collect()).unwrap_or_default();
    save(rt, id, &timers);
}

pub(crate) fn fmt_time(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339).unwrap_or_else(|_| t.unix_timestamp().to_string())
}

fn arm(rt: &Arc<Runtime>, s: &Arc<Session>, info: TimerInfo) {
    let due = parse_time(&info.fires_at).unwrap_or_else(OffsetDateTime::now_utc);
    let delay = (due - OffsetDateTime::now_utc()).max(time::Duration::ZERO);
    let delay = Duration::try_from(delay).unwrap_or(Duration::ZERO);
    let (wrt, ws): (Weak<Runtime>, Weak<Session>) = (Arc::downgrade(rt), Arc::downgrade(s));
    let timer_id = info.timer_id.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        if let (Some(rt), Some(s)) = (wrt.upgrade(), ws.upgrade()) {
            fire(&rt, &s, &timer_id);
        }
    });
    lock(&rt.longrun.timers).entry(s.id.clone()).or_default().insert(info.timer_id.clone(), Armed { info, handle: task.abort_handle() });
}

fn fire(rt: &Arc<Runtime>, s: &Arc<Session>, timer_id: &str) {
    if lock(&s.meta).closed {
        return;
    }
    let Some(armed) = lock(&rt.longrun.timers).get_mut(&s.id).and_then(|m| m.remove(timer_id)) else { return };
    persist(rt, &s.id);
    let note = armed.info.note.clone();
    s.emit(EventKind::TimerFired { timer_id: timer_id.into(), note: note.clone() }, EventMeta::default().with_provenance(Provenance::Trigger));
    let _ = s.log.sync();
    s.queue(format!("Timer {timer_id} fired. Its note: {note}"), Provenance::Trigger, None);
    crate::extras::wake(rt, s, format!("timer:{timer_id}"), format!("[Stewpot: timer {timer_id} that you set has fired. Its note is shown below.]"));
}

/// Set a timer on a session.
pub(crate) fn set(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, fires_at: OffsetDateTime, note: String) -> Result<TimerInfo, String> {
    let count = lock(&rt.longrun.timers).get(&s.id).map(|m| m.len()).unwrap_or(0);
    if count >= MAX_TIMERS {
        return Err(format!("this session already has {MAX_TIMERS} pending timers; cancel one first"));
    }
    let info = TimerInfo { timer_id: new_id("tmr"), fires_at: fmt_time(fires_at), note };
    arm(rt, s, info.clone());
    persist(rt, &s.id);
    s.emit(EventKind::TimerSet { timer_id: info.timer_id.clone(), fires_at: info.fires_at.clone(), note: info.note.clone() }, meta.clone());
    Ok(info)
}

/// Re-arm a session's saved timers when it opens (TMR-6). Expired ones fire at once.
pub(crate) fn restore(rt: &Arc<Runtime>, s: &Arc<Session>) {
    if lock(&rt.longrun.timers).get(&s.id).is_some_and(|m| !m.is_empty()) {
        return;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    for t in load(rt, &s.id) {
        arm(rt, s, t);
    }
}

/// Stop a session's timers without forgetting them.
pub(crate) fn disarm(rt: &Runtime, id: &SessionId) {
    if let Some(m) = lock(&rt.longrun.timers).remove(id) {
        for a in m.values() {
            a.handle.abort();
        }
    }
}

/// Pending timers of a session, armed or saved.
pub(crate) fn list(rt: &Runtime, id: &SessionId) -> Vec<TimerInfo> {
    if rt.live(id).is_some() {
        lock(&rt.longrun.timers).get(id).map(|m| m.values().map(|a| a.info.clone()).collect()).unwrap_or_default()
    } else {
        load(rt, id)
    }
}

/// Cancel a timer (TMR-8).
pub(crate) fn cancel(rt: &Runtime, id: &SessionId, timer_id: &str) -> Result<(), RpcError> {
    let removed = lock(&rt.longrun.timers).get_mut(id).and_then(|m| m.remove(timer_id));
    if let Some(a) = removed {
        a.handle.abort();
        persist(rt, id);
        return Ok(());
    }
    let mut saved = load(rt, id);
    let before = saved.len();
    saved.retain(|t| t.timer_id != timer_id);
    if saved.len() == before {
        return Err(RpcError::not_found("no such timer"));
    }
    save(rt, id, &saved);
    Ok(())
}

/// Sessions with saved timers that are not closed, for the service to resume at start.
pub(crate) fn sessions_with_timers(rt: &Runtime) -> Vec<crate::session::SessionMeta> {
    rt.all_meta().into_iter().filter(|m| !m.closed && !load(rt, &m.session_id).is_empty()).collect()
}

/// `core.timer`: ask to be woken later (TMR-4).
pub struct TimerTool;

fn when(input: &Value) -> Result<OffsetDateTime, ToolError> {
    let now = OffsetDateTime::now_utc();
    let at = match (input.get("delay_seconds").and_then(Value::as_u64), input.get("at").and_then(Value::as_str)) {
        (Some(d), None) => now + time::Duration::seconds(d.min(i64::MAX as u64) as i64),
        (None, Some(a)) => parse_time(a).ok_or_else(|| ToolError::InvalidInput("at must be an RFC 3339 time".into()))?,
        _ => return Err(ToolError::InvalidInput("give exactly one of delay_seconds or at".into())),
    };
    if at - now > time::Duration::try_from(MAX_DELAY).unwrap_or(time::Duration::MAX) {
        return Err(ToolError::InvalidInput(format!("a timer may be set at most {} days ahead", MAX_DELAY.as_secs() / 86_400)));
    }
    Ok(at)
}

#[async_trait]
impl Tool for TimerTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.timer".into(),
            description: "Ask to be woken later. Sets a one-shot timer; when it fires you get its note back as input, \
                          and an idle session starts a new turn. Give delay_seconds or at (an RFC 3339 time), and a \
                          note saying what to do then."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "delay_seconds": {"type": "integer", "minimum": 1, "description": "Fire after this many seconds"},
                    "at": {"type": "string", "description": "Fire at this RFC 3339 time"},
                    "note": {"type": "string", "description": "What to do when it fires"}
                },
                "required": ["note"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl { timeout_ms: Some(10_000), ..CapabilityDecl::read_only() },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let at = when(input)?;
        let note: String = input.get("note").and_then(Value::as_str).unwrap_or_default().chars().take(100).collect();
        Ok(CallPlan { summary: format!("set a timer for {}: {note}", fmt_time(at)), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("timers are not available here".into()))?;
        let at = when(&input)?;
        let note = input.get("note").and_then(Value::as_str).unwrap_or_default().to_string();
        match set(&h.rt, &h.session, &h.meta, at, note) {
            Ok(t) => Ok(ToolResult::ok(format!("Timer {} set; it fires at {}.", t.timer_id, t.fires_at))),
            Err(e) => Ok(ToolResult::error(e)),
        }
    }
}
