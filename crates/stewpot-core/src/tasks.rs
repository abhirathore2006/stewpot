//! Background tasks (TASK-1 to TASK-5): one task record for long shell commands
//! and background subagents. A task is tracked in the session's task map, every
//! state change is a `task.updated` event, and completion is queued for the next
//! step boundary and wakes an idle session.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use stewpot_protocol::{EventKind, GuardMoment, OwnHookEvent, Provenance, TaskInfo, TaskKind, TaskState};
use tokio::sync::mpsc;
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

/// Record a new working task, which `token` cancels, and return its ID.
pub(crate) fn register(rt: &Arc<Runtime>, s: &Arc<Session>, kind: TaskKind, title: String, token: CancellationToken) -> String {
    let task_id = new_id("task");
    lock(&rt.longrun.tasks).insert(task_id.clone(), (s.id.clone(), token));
    update(rt, s, TaskInfo { task_id: task_id.clone(), kind, state: TaskState::Working, title, progress: None, doing: None, result_ref: None, summary: None });
    task_id
}

/// Store a task's new state and emit `task.updated`.
pub(crate) fn update(rt: &Arc<Runtime>, s: &Arc<Session>, info: TaskInfo) {
    lock(&s.tasks).insert(info.task_id.clone(), info.clone());
    s.emit(EventKind::TaskUpdated { task: info.clone() }, EventMeta::default());
    let _ = s.log.sync();
    crate::hooks::told(rt, s, OwnHookEvent::TaskUpdated { task: info });
}

/// Finish a task: record its final state, queue the notice for the next step
/// boundary and wake the session if it is idle (TASK-4).
pub(crate) fn finish(rt: &Arc<Runtime>, s: &Arc<Session>, info: TaskInfo, notice: String) {
    lock(&rt.longrun.tasks).remove(&info.task_id);
    let id = info.task_id.clone();
    update(rt, s, info);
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

/// Longest line of output that is shown as what a command does now.
const DOING: usize = 200;

/// What a command says while it runs. Bars and counters write over their own line, so a carriage return ends one too.
#[derive(Default)]
struct Said {
    line: String,
    last: String,
}

impl Said {
    fn take(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '\n' | '\r' => self.end(),
                // A line without an end is not kept whole.
                _ if self.line.len() < 4 * DOING => self.line.push(c),
                _ => {}
            }
        }
    }

    fn end(&mut self) {
        let line = std::mem::take(&mut self.line);
        if let Some(l) = plain(&line) {
            self.last = l;
        }
    }

    /// What it said last, and how far it is by that.
    fn now(&self) -> (Option<String>, Option<f64>) {
        let last = plain(&self.line).unwrap_or_else(|| self.last.clone());
        let far = far(&last);
        ((!last.is_empty()).then_some(last), far)
    }
}

/// A line without colours and other control characters, unless nothing is left.
fn plain(line: &str) -> Option<String> {
    static CODES: OnceLock<Regex> = OnceLock::new();
    let line = CODES.get_or_init(|| Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|.)").unwrap()).replace_all(line, "");
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(DOING).collect::<String>();
    (!line.is_empty()).then_some(line)
}

/// How far something is, if the line says so: `42%`, `[12/80]` or `(12/80)`. Nothing is guessed from other numbers.
fn far(line: &str) -> Option<f64> {
    static SHARE: OnceLock<Regex> = OnceLock::new();
    let found = SHARE.get_or_init(|| Regex::new(r"(?:^|[^\w.])(\d{1,3}(?:\.\d+)?) ?%|[\[(] *(\d{1,9}) ?/ ?(\d{1,9}) *[\])]").unwrap()).captures_iter(line).last()?;
    let n = |i| found.get(i).and_then(|m| m.as_str().parse::<f64>().ok());
    let share = n(1).map(|p| p / 100.0).or_else(|| Some(n(2)? / n(3).filter(|all| *all > 0.0)?))?;
    (share <= 1.0).then_some(share)
}

/// Keep what a background command says last with its task.
fn listen(s: &Arc<Session>, task_id: &str) -> mpsc::UnboundedSender<String> {
    let (to, mut from) = mpsc::unbounded_channel::<String>();
    let (s, id) = (s.clone(), task_id.to_string());
    tokio::spawn(async move {
        let said = Mutex::new(Said::default());
        let show = |text: String| {
            let (doing, progress) = {
                let mut said = lock(&said);
                said.take(&text);
                said.now()
            };
            if let Some(t) = lock(&s.tasks).get_mut(&id).filter(|t| t.state == TaskState::Working) {
                (t.doing, t.progress) = (doing, progress);
            }
        };
        let mut cleaner = s.mask.stream();
        while let Some(piece) = crate::agent::next_piece(&mut from, &mut cleaner, show).await {
            show(cleaner.push(&piece));
        }
    });
    to
}

/// The session's tasks, with what those that work do now.
pub(crate) fn list(rt: &Runtime, s: &Session) -> Vec<TaskInfo> {
    let mut all: Vec<TaskInfo> = lock(&s.tasks).values().cloned().collect();
    for t in all.iter_mut().filter(|t| t.kind == TaskKind::Subagent && t.state == TaskState::Working) {
        t.doing = crate::subagent::of_task(rt, &t.task_id).and_then(|id| crate::team::doing(rt, &id));
    }
    all
}

/// Start an approved shell command as a background task. The call returns at once
/// with the task ID; the command runs in the same sandbox profile the call was
/// approved for.
pub(crate) fn spawn_shell(mut ctx: ToolContext, spec: CommandSpec, command: &str, timeout_ms: Option<u64>) -> Result<ToolResult, ToolError> {
    let Some(h) = crate::extras::current() else {
        return Err(ToolError::Failed("background tasks are not available here".into()));
    };
    let (rt, s) = (h.rt.clone(), h.session.clone());
    let short: String = s.mask.at(stewpot_protocol::MaskPlace::Stored).text(command).chars().take(80).collect();
    let token = CancellationToken::new();
    let task_id = register(&rt, &s, TaskKind::Shell, format!("$ {short}"), token.clone());
    // The task outlives the call: it gets its own cancellation (task/cancel), its output goes to who asks
    // how far it is, and it has the background time limit.
    let holds = s.cfg.guardrails.holds(GuardMoment::Result, Some(("core.shell", false)));
    ctx.output = (!holds).then(|| listen(&s, &task_id));
    ctx.cancel = token;
    ctx.profile.limits.wall = timeout_ms.map(Duration::from_millis).unwrap_or(BACKGROUND_DEFAULT).min(BACKGROUND_MAX).min(s.age_left().map_or(BACKGROUND_MAX, |(left, _)| left));
    let tid = task_id.clone();
    let title = format!("$ {short}");
    tokio::spawn(async move {
        let res = ctx.run(spec).await;
        // Before the result, or a file it changed, is written down.
        let (reached, text) = (ctx.profile.reached.clone(), res.as_ref().map_or("", |o| o.output.as_str()));
        crate::untrusted::after_command(&rt, &s, &ctx.approved, reached.as_ref(), &ctx.profile.network, text);
        if let Some(r) = reached {
            r.release();
        }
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
                (state, summary, s.clean(&text))
            }
            Err(e) => (TaskState::Failed, e.to_string(), String::new()),
        };
        let stored = s.pad.store(".tasks", &format!("{tid}.log"), output.as_bytes());
        let result_ref = stored.then(|| format!("scratch:.tasks/{tid}.log"));
        let shown = if output.trim().is_empty() { "(no output)" } else { tail(&output, NOTICE_TAIL) };
        let notice = format!(
            "Background task {tid} ({title}) finished: {summary}.\nOutput{}:\n{shown}{}",
            if output.len() > NOTICE_TAIL { " (last part)" } else { "" },
            result_ref.as_ref().map(|r| format!("\nFull output: {r} (read it with core.read)")).unwrap_or_default()
        );
        let info = TaskInfo { task_id: tid, kind: TaskKind::Shell, state, title, progress: None, doing: None, result_ref, summary: Some(summary) };
        finish(&rt, &s, info, notice);
    });
    Ok(ToolResult {
        output: format!("Started background task {task_id}. You will be told when it finishes; it can be cancelled with task/cancel."),
        task_id: Some(task_id),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_far_a_command_is_comes_from_its_last_line_only() {
        for (line, want) in [
            ("Downloading 42%", Some(0.42)),
            ("[12/80] cc main.o", Some(0.15)),
            ("one 10 % two (1/4)", Some(0.25)),
            ("99.5% |####|", Some(0.995)),
            ("test 12/29/2026 passed", None),
            ("120% of the budget", None),
            ("[3/0]", None),
            ("v1.50%", None),
            ("done", None),
        ] {
            assert_eq!(far(line), want, "{line}");
        }
        let mut s = Said::default();
        s.take("compiling\n 10%\r \x1b[32m20%\x1b[0m");
        assert_eq!(s.now(), (Some("20%".into()), Some(0.2)));
        s.take("\r\n\n");
        assert_eq!(s.now().1, Some(0.2), "an empty line says nothing");
        s.take("linking\n");
        assert_eq!(s.now(), (Some("linking".into()), None));
        s.take(&"x".repeat(9000));
        assert_eq!(s.now().0.unwrap().len(), DOING);
        assert!(s.line.len() <= 4 * DOING);
    }
}
