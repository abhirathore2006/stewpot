//! Deletes sessions that nobody used for as long as the configuration says (TEL-9). Without a setting none goes.

use std::io;
use std::sync::{Arc, Weak};
use std::time::Duration;

use stewpot_protocol::{ParentKind, SessionId};

use crate::dispatch::{clear_after, with_subagents};
use crate::runtime::Runtime;
use crate::session::SessionMeta;

const DAY: Duration = Duration::from_secs(24 * 3600);

/// Look soon, and then every day.
pub(crate) fn start(rt: &Arc<Runtime>) {
    let (Some(keep), Ok(handle)) = (rt.cfg.sessions_retention, tokio::runtime::Handle::try_current()) else { return };
    let (rt, mut wait) = (Arc::downgrade(rt), rt.cfg.sessions_retention_wait);
    handle.spawn(async move {
        while let Some(stopping) = rt.upgrade().map(|rt| rt.stopping.clone()) {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = stopping.cancelled() => return,
            }
            if let Err(e) = sweep(&rt, keep).await {
                tracing::error!("old sessions could not be deleted: {e}");
            }
            wait = DAY;
        }
    });
}

async fn sweep(rt: &Weak<Runtime>, keep: Duration) -> io::Result<()> {
    let old: Vec<Vec<SessionId>> = {
        let Some(rt) = rt.upgrade() else { return Ok(()) };
        // One process at a time.
        let Some(_alone) = rt.store.try_lock("retention")? else { return Ok(()) };
        let all = rt.all_meta();
        let tops = all.iter().filter(|m| m.parent.as_ref().is_none_or(|p| p.kind != ParentKind::Subagent) && is_old(m, keep));
        tops.map(|m| with_subagents(&all, &m.session_id)).collect()
    };
    for ids in old {
        let Some(rt) = rt.upgrade().filter(|rt| !rt.stopping.is_cancelled()) else { return Ok(()) };
        let mut gone = vec![];
        {
            // Nobody opens one of them meanwhile.
            let _g = rt.open_lock.lock().await;
            let metas: Vec<SessionMeta> = ids.iter().filter_map(|i| rt.meta(i)).collect();
            if !metas.iter().all(|m| is_old(m, keep) && rt.live(&m.session_id).is_none()) || needed(&rt, &metas)? {
                continue;
            }
            // Nor has another process one open.
            if metas.iter().any(|m| matches!(rt.store.open_log(&m.session_id), Ok(None))) {
                continue;
            }
            for m in metas.into_iter().rev() {
                // The others are looked at all the same, and what is gone already is cleared.
                match rt.store.delete_session(&m.session_id) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        tracing::error!(session = %m.session_id, "could not delete an old session: {e}");
                        break;
                    }
                }
                tracing::info!(session = %m.session_id, "deleted a session that was not used for {} days", keep.as_secs() / DAY.as_secs());
                gone.push(m);
            }
        }
        for m in gone {
            clear_after(&rt, m).await;
        }
    }
    Ok(())
}

/// Nothing was done in it for that long. One whose time cannot be read stays.
fn is_old(m: &SessionMeta, keep: Duration) -> bool {
    let last = [Some(&m.created_at), m.active_at.as_ref(), m.asked_at.as_ref()].into_iter().flatten().map(|t| crate::ids::parse_time(t)).collect::<Option<Vec<_>>>();
    last.and_then(|l| l.into_iter().max()).is_some_and(|t| time::OffsetDateTime::now_utc() - t > keep)
}

/// Something still goes on with one of them: a turn, a named agent, a timer, a schedule or a task that is not done.
/// An error if that cannot be known.
fn needed(rt: &Runtime, metas: &[SessionMeta]) -> io::Result<bool> {
    let tasks: crate::shared_tasks::File = crate::store::json_if_there(&*rt.store, crate::store::SHARED_TASKS_RECORD)?.unwrap_or_default();
    let (agents, scheduled) = (crate::agents::sessions(rt)?, crate::schedule::go_on_with(rt)?);
    Ok(metas.iter().any(|m| {
        // As the service sees it, which goes on with those only.
        m.unfinished && !m.closed && m.parent.as_ref().is_none_or(|p| p.kind != ParentKind::Subagent)
            || crate::subagent::goes_on(rt, m)
            || agents.contains(&m.session_id)
            || crate::timers::any(rt, &m.session_id)
            || scheduled.iter().any(|(owner, name)| *owner == m.owner && Some(name) == m.name.as_ref())
            || tasks.tasks.iter().any(|t| t.card.session.as_ref() == Some(&m.session_id) && !t.is_done())
    }))
}
