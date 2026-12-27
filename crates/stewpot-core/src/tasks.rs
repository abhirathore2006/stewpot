//! Background tasks (TASK-1 to TASK-5): one task record for long shell commands
//! and background subagents. A task is tracked in the session's task map, every
//! state change is a `task.updated` event, and completion is queued for the next
//! step boundary and wakes an idle session.

use std::sync::Arc;
use std::time::Duration;

use stewpot_protocol::{EventKind, Provenance, TaskInfo, TaskKind, TaskState};
use tokio_util::sync::CancellationToken;

use crate::eventlog::EventMeta;
use crate::ids::new_id;
use crate::runtime::Runtime;
use crate::sandbox::CommandSpec;
use crate::session::{lock, Session};
use crate::tool::{ToolContext, ToolError, ToolResult};

/// Default wall-clock limit for a background shell command.
pub const BACKGROUND_DEFAULT: Duration = Duration::from_secs(30 * 60);
/// Longest wall-clock limit a background shell command may ask for (TMR-1).
pub const BACKGROUND_MAX: Duration = Duration::from_secs(4 * 3600);
/// Output kept in the completion notice.
const NOTICE_TAIL: usize = 4000;

/// Record a new working task and return its ID and cancellation token.
pub(crate) fn register(rt: &Arc<Runtime>, s: &Arc<Session>, kind: TaskKind, title: String) -> (String, CancellationToken) {
    let task_id = new_id("task");
    let token = CancellationToken::new();
    lock(&rt.longrun.tasks).insert(task_id.clone(), (s.id.clone(), token.clone()));
    update(s, TaskInfo { task_id: task_id.clone(), kind, state: TaskState::Working, title, progress: None, result_ref: None, summary: None });
    (task_id, token)
}

/// Store a task's new state and emit `task.updated`.
pub(crate) fn update(s: &Session, info: TaskInfo) {
    lock(&s.tasks).insert(info.task_id.clone(), info.clone());
    s.emit(EventKind::TaskUpdated { task: info }, EventMeta::default());
    let _ = s.log.sync();
}

/// Finish a task: record its final state, queue the notice for the next step
/// boundary and wake the session if it is idle (TASK-4).
pub(crate) fn finish(rt: &Arc<Runtime>, s: &Arc<Session>, info: TaskInfo, notice: String) {
    lock(&rt.longrun.tasks).remove(&info.task_id);
    let id = info.task_id.clone();
    update(s, info);
    s.queue(notice, Provenance::Tool, None);
    let (rt2, s2, task) = (rt.clone(), s.clone(), id.clone());
    tokio::spawn(async move { crate::checkpoint::task_over(&rt2, &s2, &task).await });
    crate::extras::wake(rt, s, format!("task:{id}"), format!("[Stewpot: background task {id} finished. Its result is shown below.]"));
}

fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut cut = text.len() - max;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    &text[cut..]
}

/// Start an approved shell command as a background task. The call returns at once
/// with the task ID; the command runs in the same sandbox profile the call was
/// approved for.
pub(crate) fn spawn_shell(mut ctx: ToolContext, spec: CommandSpec, command: &str, timeout_ms: Option<u64>) -> Result<ToolResult, ToolError> {
    let Some(h) = crate::extras::current() else {
        return Err(ToolError::Failed("background tasks are not available here".into()));
    };
    let (rt, s) = (h.rt.clone(), h.session.clone());
    let short: String = crate::secrets::redact(command, &rt.cfg.secrets.known_values()).chars().take(80).collect();
    let (task_id, token) = register(&rt, &s, TaskKind::Shell, format!("$ {short}"));
    // The task outlives the call: it gets its own cancellation (task/cancel), no
    // streamed output, and the background time limit.
    ctx.output = None;
    ctx.cancel = token;
    ctx.profile.limits.wall = timeout_ms.map(Duration::from_millis).unwrap_or(BACKGROUND_DEFAULT).min(BACKGROUND_MAX);
    let tid = task_id.clone();
    let title = format!("$ {short}");
    tokio::spawn(async move {
        let res = ctx.run(spec).await;
        // Before the result, or a file it changed, is written down.
        let (reached, text) = (ctx.profile.reached.clone(), res.as_ref().map_or("", |o| o.output.as_str()));
        crate::outside::after_command(&rt, &s, &ctx.approved, reached.as_ref(), &ctx.profile.network, text);
        if let Some(r) = reached {
            r.release();
        }
        let secrets = rt.cfg.secrets.known_values();
        let (state, summary, output) = match res {
            Ok(out) => {
                let mut text = out.output.clone();
                if out.truncated {
                    text.push_str(&format!("\n… output truncated ({} bytes total)", out.total_bytes));
                }
                let (state, summary) = if out.cancelled {
                    (TaskState::Cancelled, "cancelled".to_string())
                } else if let Some(over) = out.over {
                    (TaskState::Failed, over.to_string())
                } else if out.timed_out {
                    (TaskState::Failed, "timed out; the process tree was killed".to_string())
                } else if out.status == Some(0) {
                    (TaskState::Completed, "exit 0".to_string())
                } else {
                    (TaskState::Failed, format!("exit {}", out.status.map(|c| c.to_string()).unwrap_or_else(|| "killed".into())))
                };
                (state, summary, crate::secrets::redact(&text, &secrets))
            }
            Err(e) => (TaskState::Failed, e.to_string(), String::new()),
        };
        let dir = ctx.env.scratch.join(".tasks");
        let _ = std::fs::create_dir_all(&dir);
        let stored = std::fs::write(dir.join(format!("{tid}.log")), &output).is_ok();
        let result_ref = stored.then(|| format!("scratch:.tasks/{tid}.log"));
        let shown = if output.trim().is_empty() { "(no output)" } else { tail(&output, NOTICE_TAIL) };
        let notice = format!(
            "Background task {tid} ({title}) finished: {summary}.\nOutput{}:\n{shown}{}",
            if output.len() > NOTICE_TAIL { " (last part)" } else { "" },
            result_ref.as_ref().map(|r| format!("\nFull output: {r} (read it with core.read)")).unwrap_or_default()
        );
        let info = TaskInfo { task_id: tid, kind: TaskKind::Shell, state, title, progress: None, result_ref, summary: Some(summary) };
        finish(&rt, &s, info, notice);
    });
    Ok(ToolResult {
        output: format!("Started background task {task_id}. You will be told when it finishes; it can be cancelled with task/cancel."),
        task_id: Some(task_id),
        ..Default::default()
    })
}
