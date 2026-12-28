//! Closes a session that nobody uses any more (TMR-3).

use std::sync::Arc;
use std::time::{Duration, Instant};

use stewpot_protocol::{ParentKind, Scope, TaskState};

use crate::runtime::Runtime;
use crate::session::{lock, Session};

/// How often a session that works is looked at again, at most.
const AGAIN: Duration = Duration::from_secs(30);

/// Whether there is something the session does or waits for.
fn busy(rt: &Runtime, s: &Session) -> bool {
    lock(&s.turn).is_some()
        || lock(&s.aside).is_some()
        || !lock(&s.inbox).is_empty()
        || lock(&s.tasks).values().any(|t| matches!(t.state, TaskState::Working | TaskState::InputRequired))
        || !crate::timers::list(rt, &s.id).is_empty()
}

/// Close the session once it did nothing for as long as its budget says.
pub(crate) fn watch(rt: &Arc<Runtime>, s: &Arc<Session>) {
    let (max, subagent, owner) = {
        let m = lock(&s.meta);
        (m.params.budgets.max_idle_secs, m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent), m.owner.clone())
    };
    let Some(max) = max.map(Duration::from_secs) else { return };
    // Its lead agent closes it.
    if subagent {
        return;
    }
    let (mut since, mut seen) = (Instant::now(), s.log.last_seq());
    let (rt, s) = (Arc::downgrade(rt), Arc::downgrade(s));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(max.saturating_sub(since.elapsed()).clamp(Duration::from_millis(50), AGAIN)).await;
            let (Some(rt), Some(s)) = (rt.upgrade(), s.upgrade()) else { return };
            if lock(&s.meta).closed || rt.stopping.is_cancelled() {
                return;
            }
            // Work that began and ended between two looks shows in the log.
            let last = s.log.last_seq();
            if busy(&rt, &s) || last != seen {
                (since, seen) = (Instant::now(), last);
            } else if since.elapsed() >= max {
                // It waits for messages. Not known when its session is opened for the first time.
                if crate::agents::name_of_session(&rt, &s.id).is_some() {
                    return;
                }
                let client = crate::extras::system_client(&owner, "idle", vec![Scope::SendTurns]);
                if let Err(e) = crate::dispatch::session_close(&rt, &client, &s.id).await {
                    tracing::warn!(session = %s.id, "could not close an unused session: {}", e.message);
                }
                return;
            }
        }
    });
}
