//! Harness tools beyond the four roles (subagents, timers, memory), background
//! tasks, cross-session messages and schedules.

use std::sync::Arc;

use stewpot_protocol::{
    EventKind, FlagState, Provenance, RpcError, ScheduleInfo, ScheduleListResult, ScheduleSpec, SessionId, SessionInfo,
    TimerListResult, ErrorCode,
};

use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::session::{lock, Session};
use crate::tool::Tool;

/// Harness tools enabled by the session's flags.
pub fn harness_tools(_flags: &[FlagState]) -> Vec<Arc<dyn Tool>> {
    vec![]
}

/// Deliver a message to a session's mailbox (MSG-1 to MSG-5). Duplicates are
/// dropped by message ID; the content is labelled untrusted and delivered at the
/// next step boundary.
pub fn deliver_message(to: &Session, message_id: &str, from: &str, text: &str, hops: u32) -> bool {
    if !lock(&to.seen_messages).insert(message_id.to_string()) {
        return false;
    }
    to.emit(
        EventKind::MessageReceived { message_id: message_id.into(), from: from.into(), text: text.into(), hops },
        EventMeta::default().with_provenance(Provenance::OtherSession),
    );
    lock(&to.inbox).push_back((format!("Message from {from}:\n{text}"), Provenance::OtherSession));
    true
}

/// Cancel a background task.
pub async fn cancel_task(_rt: &Arc<Runtime>, s: &Arc<Session>, task_id: &str) -> Result<(), RpcError> {
    if lock(&s.tasks).contains_key(task_id) {
        Err(RpcError::conflict("this task cannot be cancelled"))
    } else {
        Err(RpcError::not_found("no such task"))
    }
}

/// Timers of a session.
pub fn list_timers(_rt: &Arc<Runtime>, _id: &SessionId) -> TimerListResult {
    TimerListResult { timers: vec![] }
}

/// Cancel a timer.
pub fn cancel_timer(_rt: &Arc<Runtime>, _id: &SessionId, _timer: &str) -> Result<(), RpcError> {
    Err(RpcError::not_found("no such timer"))
}

fn no_service() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "schedules need the service: start it with `stewpot service run` (SCH-8)")
}

/// Create or update a schedule.
pub fn schedule_put(_rt: &Arc<Runtime>, _c: &ClientCtx, _spec: ScheduleSpec, _create: bool) -> Result<ScheduleInfo, RpcError> {
    Err(no_service())
}

/// List schedules.
pub fn schedule_list(_rt: &Arc<Runtime>, _c: &ClientCtx) -> ScheduleListResult {
    ScheduleListResult { schedules: vec![] }
}

/// Delete a schedule.
pub fn schedule_delete(_rt: &Arc<Runtime>, _c: &ClientCtx, _name: &str) -> Result<(), RpcError> {
    Err(no_service())
}

/// Run a schedule now.
pub async fn schedule_run_now(_rt: &Arc<Runtime>, _c: &ClientCtx, _name: &str) -> Result<SessionInfo, RpcError> {
    Err(no_service())
}

/// Called when a session closes.
pub fn on_close(_rt: &Arc<Runtime>, _id: &SessionId) {}
