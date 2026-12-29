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

/// So many pieces of output may wait to be looked at. A command can print faster than that is done.
const BEHIND: usize = 256;

/// Output without colours and other codes. They come out before anything is masked: a key with a colour in
/// the middle is still a key.
#[derive(Default)]
enum Codes {
    #[default]
    Text,
    Escape,
    Control,
    /// Text for the terminal itself, such as a title.
    Told,
    ToldEscape,
}

impl Codes {
    fn take(&mut self, piece: &str) -> String {
        let mut out = String::with_capacity(piece.len());
        for c in piece.chars() {
            let (next, keep) = match (&*self, c) {
                (_, '\n' | '\r') => (Codes::Text, Some(c)),
                (Codes::Text, '\x1b') => (Codes::Escape, None),
                (Codes::Text, '\t') => (Codes::Text, Some(' ')),
                (Codes::Text, _) => (Codes::Text, Some(c).filter(|c| !c.is_control())),
                (Codes::Escape, '[') => (Codes::Control, None),
                (Codes::Escape, ']' | 'P' | '_' | '^') => (Codes::Told, None),
                (Codes::Escape, ' '..='/') => (Codes::Escape, None),
                // To the start of a line, or to another one.
                (Codes::Control, 'A' | 'E' | 'F' | 'G' | 'H' | 'f') => (Codes::Text, Some('\r')),
                (Codes::Control, ' '..='?') => (Codes::Control, None),
                (Codes::Told, '\x1b') => (Codes::ToldEscape, None),
                (Codes::Told, c) if c != '\x07' => (Codes::Told, None),
                _ => (Codes::Text, None),
            };
            *self = next;
            out.extend(keep);
        }
        out
    }
}

/// What a command says while it runs. Bars and counters write over their own line, so a carriage return ends one too.
#[derive(Default)]
struct Said {
    line: String,
    last: String,
    /// The last line is one that is written over.
    over: bool,
    /// Something before this was passed over.
    lost: bool,
}

impl Said {
    fn take(&mut self, text: &str) {
        for c in text.chars() {
            if !matches!(c, '\n' | '\r') {
                self.line.push(c);
                // Of a line without an end only the newest part is of interest.
                if self.line.len() > 8 * DOING {
                    self.line = end_of(&self.line, 2 * DOING).to_string();
                }
                continue;
            }
            let line = tidy(&std::mem::take(&mut self.line));
            if !line.is_empty() {
                (self.last, self.over) = (line, c == '\r');
            }
        }
    }

    /// What it said last, and how far it is by that.
    fn now(&self) -> (Option<String>, Option<f64>) {
        let open = tidy(&self.line);
        // The number of a counter comes a moment after the words before it.
        let old = open.is_empty() || self.over && far(&open).is_none() && far(&self.last).is_some();
        let line = if old { &self.last } else { &open };
        // Perhaps a line of a private key whose first one nobody saw.
        if self.lost && line.len() >= 32 && line.chars().all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c)) {
            return (None, None);
        }
        ((!line.is_empty()).then(|| end_of(line, DOING).to_string()), far(line))
    }
}

fn tidy(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The last characters of a line.
fn end_of(line: &str, most: usize) -> &str {
    line.char_indices().rev().nth(most.saturating_sub(1)).map_or(line, |(i, _)| &line[i..])
}

/// A line that is safe to show: no control characters, and not too long.
pub(crate) fn plain(line: &str) -> String {
    tidy(&Codes::default().take(line)).chars().take(DOING).collect()
}

/// How far something is, if the line says so: `42%`, `[12/80]` or `(12/80)`. Nothing is guessed from other numbers.
fn far(line: &str) -> Option<f64> {
    static SHARE: OnceLock<Regex> = OnceLock::new();
    let found = SHARE.get_or_init(|| Regex::new(r"(?:^|[^\w.])(\d{1,3}(?:\.\d+)?) ?%|[\[(] *(\d{1,9}) ?/ ?(\d{1,9}) *[\])]").unwrap()).captures_iter(line).last()?;
    let n = |i| found.get(i).and_then(|m| m.as_str().parse::<f64>().ok());
    let share = n(1).map(|p| p / 100.0).or_else(|| Some(n(2)? / n(3).filter(|all| *all > 0.0)?))?;
    (share <= 1.0).then_some(share)
}

/// Follow the output of a command. `show` hears what it says now.
async fn follow(mut from: mpsc::UnboundedReceiver<String>, mask: &Arc<crate::masking::Masker>, show: impl Fn(&Said)) {
    let said = Mutex::new(Said::default());
    let (mut codes, mut cleaner, mut skip) = (Codes::default(), mask.stream(), false);
    let take = |text: String| {
        let mut said = lock(&said);
        said.take(&text);
        show(&said);
    };
    while let Some(piece) = crate::agent::next_piece(&mut from, &mut cleaner, take).await {
        if from.len() > BEHIND {
            // Nothing is lost by this: the whole output is kept elsewhere. What comes next may start in
            // the middle of a secret, so it counts from the next line on.
            for _ in 0..from.len() {
                let _ = from.try_recv();
            }
            (codes, cleaner, skip) = (Codes::default(), mask.stream(), true);
            *lock(&said) = Said { lost: true, ..Said::default() };
            continue;
        }
        let mut text = codes.take(&piece);
        if skip {
            let Some(end) = text.find(['\n', '\r']) else { continue };
            text.drain(..=end);
            skip = false;
        }
        take(cleaner.push(&text));
    }
}

/// Keep what a background command says last with its task.
fn listen(s: &Arc<Session>, task_id: &str) -> mpsc::UnboundedSender<String> {
    let (to, from) = mpsc::unbounded_channel::<String>();
    let (s, id) = (s.clone(), task_id.to_string());
    tokio::spawn(async move {
        follow(from, &s.mask, |said| {
            let now = said.now();
            if let Some(t) = lock(&s.tasks).get_mut(&id).filter(|t| t.state == TaskState::Working) {
                (t.doing, t.progress) = now;
            }
        })
        .await;
    });
    to
}

/// A task as it is now: with what it does, if it is a subagent that works.
fn now(rt: &Runtime, mut t: TaskInfo) -> TaskInfo {
    if t.kind == TaskKind::Subagent && t.state == TaskState::Working {
        t.doing = crate::subagent::of_task(rt, &t.task_id).and_then(|id| crate::team::doing(rt, &id));
    }
    t
}

pub(crate) fn get(rt: &Runtime, s: &Session, id: &str) -> Option<TaskInfo> {
    let t = lock(&s.tasks).get(id).cloned()?;
    Some(now(rt, t))
}

pub(crate) fn list(rt: &Runtime, s: &Session) -> Vec<TaskInfo> {
    let all: Vec<TaskInfo> = lock(&s.tasks).values().cloned().collect();
    all.into_iter().map(|t| now(rt, t)).collect()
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
        s.take("compiling\n 10%\r 20%");
        assert_eq!(s.now(), (Some("20%".into()), Some(0.2)));
        s.take("\r\n\n");
        assert_eq!(s.now().1, Some(0.2), "an empty line says nothing");
        s.take("linking\n");
        assert_eq!(s.now(), (Some("linking".into()), None));
        // The number of the newest line is still held back.
        s.take("Downloading 43%\rDownloading ");
        assert_eq!(s.now(), (Some("Downloading 43%".into()), Some(0.43)));
        s.take("44%\nunpacking ");
        assert_eq!(s.now(), (Some("unpacking".into()), None));
        s.take(&format!("\n{} 10%{} 90%", "x".repeat(9000), "é.".repeat(2000)));
        assert_eq!((s.now().0.unwrap().chars().count(), s.now().1), (DOING, Some(0.9)), "the end of a long line counts");
        assert!(s.line.len() <= 8 * DOING + 2);
    }

    #[test]
    fn codes_come_out_of_the_output() {
        for (pieces, want) in [
            (vec!["\x1b[1;32mgr", "een\x1b[0m\tx"], "green x"),
            (vec!["a\x1b", "[3", "1mb"], "ab"),
            (vec!["\x1b]0;a title\x07b\x1b]0;other\x1b\\c"], "bc"),
            (vec!["\x1b(Bd\u{8}\u{0}e"], "de"),
            (vec!["10%\x1b[1G20%\x1b[2K"], "10%\r20%"),
            (vec!["\x1b]no end\nnext"], "\nnext"),
        ] {
            let mut codes = Codes::default();
            assert_eq!(pieces.iter().map(|p| codes.take(p)).collect::<String>(), want, "{pieces:?}");
        }
        assert_eq!(plain(" shell\x1b[2J  ls\u{7}\n-la "), "shell ls -la");
    }

    /// A command that prints faster than its output can be looked at fills no memory, and what comes after counts again.
    #[tokio::test]
    async fn output_that_comes_too_fast_is_passed_over() {
        let mask = Arc::new(crate::masking::Masker::new(Arc::new(crate::secrets::EnvSecrets::new()), crate::masking::Rules::none(), [0; 32]));
        let (to, from) = mpsc::unbounded_channel();
        for n in 0..20 * BEHIND {
            to.send(format!("line {n}\n")).unwrap();
        }
        let (looked, last) = (std::sync::atomic::AtomicUsize::new(0), Mutex::new(None));
        let work = follow(from, &mask, |s| {
            looked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *lock(&last) = s.now().0;
        });
        let feed = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            to.send("half of a line".into()).unwrap();
            to.send(" and its end\nthe next one \n".into()).unwrap();
            drop(to);
        };
        tokio::join!(work, feed);
        assert_eq!(lock(&last).as_deref(), Some("the next one"));
        let key = &"Ab1+".repeat(10);
        assert_eq!(Said { lost: true, last: key.into(), ..Default::default() }.now().0, None);
        assert_eq!(Said { last: key.into(), ..Default::default() }.now().0.as_ref(), Some(key));
        assert!(looked.into_inner() < BEHIND);
    }
}
