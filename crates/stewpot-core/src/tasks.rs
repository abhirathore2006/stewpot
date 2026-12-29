//! Background tasks (TASK-1 to TASK-5): one task record for long shell commands
//! and background subagents. A task is tracked in the session's task map, every
//! state change is a `task.updated` event, and completion is queued for the next
//! step boundary and wakes an idle session.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use stewpot_protocol::{EventKind, GuardMoment, OwnHookEvent, Provenance, TaskAtServer, TaskInfo, TaskKind, TaskState};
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
    register_at(rt, s, kind, title, token, None).task_id
}

fn register_at(rt: &Arc<Runtime>, s: &Arc<Session>, kind: TaskKind, title: String, token: CancellationToken, at_server: Option<TaskAtServer>) -> TaskInfo {
    let info = TaskInfo { task_id: new_id("task"), kind, state: TaskState::Working, title, progress: None, doing: None, result_ref: None, summary: None, at_server };
    lock(&rt.longrun.tasks).insert(info.task_id.clone(), (s.id.clone(), token));
    update(rt, s, info.clone());
    info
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
    let id = info.task_id.clone();
    end(rt, s, info, notice, false);
    crate::extras::wake(rt, s, format!("task:{id}"), format!("[Stewpot: background task {id} finished. Its result is shown below.]"));
}

/// `passing`: the agent hears of it when it works anyway.
fn end(rt: &Arc<Runtime>, s: &Arc<Session>, info: TaskInfo, notice: String, passing: bool) {
    lock(&rt.longrun.tasks).remove(&info.task_id);
    let id = info.task_id.clone();
    let from = if info.kind == TaskKind::Mcp { Provenance::McpServer } else { Provenance::Tool };
    update(rt, s, info);
    if passing {
        s.queue_passing(notice, from);
    } else {
        s.queue(notice, from, None);
    }
    let (rt, s) = (rt.clone(), s.clone());
    tokio::spawn(async move { crate::checkpoint::task_over(&rt, &s, &id).await });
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

/// Keep what came out of a task, finish it, and wake the agent.
fn over(rt: &Arc<Runtime>, s: &Arc<Session>, mut info: TaskInfo, output: &str) {
    let notice = keep(s, &mut info, output);
    finish(rt, s, info, notice);
}

/// The same for one that the user or a program started: the agent is not woken for it.
pub(crate) fn over_for_user(rt: &Arc<Runtime>, s: &Arc<Session>, mut info: TaskInfo, output: &str) {
    let notice = keep(s, &mut info, output);
    end(rt, s, info, notice, true);
}

/// Keep what came out of a task, and give what the agent is told.
fn keep(s: &Session, info: &mut TaskInfo, output: &str) -> String {
    let tid = info.task_id.clone();
    let stored = s.pad.store(".tasks", &format!("{tid}.log"), output.as_bytes());
    info.result_ref = stored.then(|| format!("scratch:.tasks/{tid}.log"));
    let shown = if output.trim().is_empty() { "(no output)" } else { tail(output, NOTICE_TAIL) };
    format!(
        "Background task {tid} ({}) finished: {}.\nOutput{}:\n{shown}{}",
        info.title,
        info.summary.as_deref().unwrap_or_default(),
        if output.len() > NOTICE_TAIL { " (last part)" } else { "" },
        info.result_ref.as_ref().map(|r| format!("\nFull output: {r} (read it with core.read)")).unwrap_or_default()
    )
}

// ------------------------------------------------------------------ tasks of MCP servers

/// What a server says about a task.
pub struct Look {
    /// Its state.
    pub state: TaskState,
    /// What the server says it does.
    pub says: Option<String>,
    /// When to look again.
    pub again: Option<Duration>,
    /// What the server wants to know before it goes on.
    pub questions: Option<serde_json::Value>,
    /// The result, or why there is none.
    pub result: Option<String>,
}

/// Why nothing is known about a task.
pub enum LookError {
    /// There is no such task any more.
    Gone(String),
    /// The server does not answer now.
    Later(String),
}

/// Work that goes on at an MCP server after the call that started it (MCP-11 to MCP-14).
#[async_trait::async_trait]
pub trait ServerTask: Send + Sync {
    /// The server's ID for it.
    fn id(&self) -> &str;
    /// Ask the server how it stands.
    async fn look(&self) -> Result<Look, LookError>;
    /// Put the server's questions to the user, and send the answers.
    async fn answer(&self, questions: serde_json::Value, ask: &dyn crate::questions::AskUser) -> Result<(), LookError>;
    /// Ask the server to stop it.
    async fn cancel(&self) -> Result<(), LookError>;
}

/// Between two looks: without a word from the server, and whatever it says.
const LOOK: Duration = Duration::from_secs(5);
const LOOK_RANGE: (Duration, Duration) = (Duration::from_millis(200), Duration::from_secs(300));
/// So long a server may not answer before its task counts as lost.
const SILENT: Duration = Duration::from_secs(3600);

/// So long a server is asked to stop a task, if it does not answer.
const STOPPING: Duration = Duration::from_secs(10);
/// Said of a task that is looked for again when the session is next opened.
pub(crate) const AWAY: &str = "its server is not connected; when this session is opened again with it, it is asked again";

/// How a task at a server ended.
struct Ended {
    state: TaskState,
    summary: String,
    output: String,
}

/// Ask the server to stop a task, and say what became of it.
async fn stopped(task: &dyn ServerTask, stop: &CancellationToken) -> Ended {
    let ended = |state, summary: String, output| Ended { state, summary, output };
    let mut why = "it does not answer".to_string();
    let asking = async {
        let refused = loop {
            match task.cancel().await {
                Ok(()) => break None,
                // Also said of one that is over by now, or that is not the caller's to stop.
                Err(LookError::Gone(e)) => break Some(e),
                Err(LookError::Later(e)) => why = e,
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        // It may have ended before it heard of this.
        match (task.look().await, refused) {
            (Ok(Look { state: TaskState::Completed, result, .. }), _) => ended(TaskState::Completed, "done".into(), result.unwrap_or_default()),
            (Err(LookError::Gone(_)), _) => ended(TaskState::Cancelled, "cancelled; the server does not know it any more".into(), String::new()),
            (l, Some(e)) if !l.as_ref().is_ok_and(|l| l.state.is_terminal()) => ended(TaskState::Cancelled, format!("cancelled here, but the server refused to stop, so its work may go on: {}", plain(&e)), String::new()),
            _ => ended(TaskState::Cancelled, "cancelled; the server was asked to stop".into(), String::new()),
        }
    };
    let asked = tokio::select! { e = asking => Some(e), _ = tokio::time::sleep(STOPPING) => None, _ = stop.cancelled() => None };
    asked.unwrap_or_else(|| ended(TaskState::Cancelled, format!("cancelled here, but the server could not be told, so its work may go on: {}", plain(&why)), String::new()))
}

/// Look at a task until it has ended. `None` when `stop` came first.
async fn until_over(task: &dyn ServerTask, ask: Option<&dyn crate::questions::AskUser>, cancel: &CancellationToken, stop: &CancellationToken, mut show: impl FnMut(&Look)) -> Option<Ended> {
    let end = |state, summary: &str, output: Option<String>| Some(Ended { state, summary: summary.into(), output: output.unwrap_or_default() });
    let lost = |why: String| end(TaskState::Lost, "the server does not know it any more", Some(why));
    let (mut heard, mut wait) = (tokio::time::Instant::now(), LOOK_RANGE.0);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return None,
            _ = cancel.cancelled() => return Some(stopped(task, stop).await),
            _ = tokio::time::sleep(wait) => {}
        }
        // A server that does not answer holds up neither the user nor the end of Stewpot.
        let looked = tokio::select! { l = task.look() => l, _ = stop.cancelled() => return None, _ = cancel.cancelled() => continue };
        let mut look = match looked {
            Ok(l) => l,
            Err(LookError::Gone(why)) => return lost(why),
            Err(LookError::Later(why)) if heard.elapsed() > SILENT => return end(TaskState::Lost, "the server does not answer any more", Some(why)),
            Err(LookError::Later(_)) => {
                wait = (wait * 2).clamp(LOOK_RANGE.0, LOOK_RANGE.1);
                continue;
            }
        };
        heard = tokio::time::Instant::now();
        show(&look);
        match (look.state, look.questions.take()) {
            (TaskState::Completed, _) => return end(TaskState::Completed, "done", look.result),
            (TaskState::Failed, _) => return end(TaskState::Failed, "the server says that it failed", look.result),
            (s, _) if s.is_terminal() => return end(s, "ended by the server", look.result),
            (_, Some(q)) => {
                let none = crate::questions::Nobody;
                match task.answer(q, ask.unwrap_or(&none)).await {
                    Err(LookError::Gone(_)) if cancel.is_cancelled() || stop.is_cancelled() => {}
                    // It waits for something nobody can give it.
                    Err(LookError::Gone(why)) => {
                        let _ = task.cancel().await;
                        return end(TaskState::Failed, "it asked for something that Stewpot does not pass on", Some(why));
                    }
                    _ => {}
                }
                heard = tokio::time::Instant::now();
                wait = LOOK_RANGE.0;
            }
            _ => wait = look.again.unwrap_or(LOOK).clamp(LOOK_RANGE.0, LOOK_RANGE.1),
        }
    }
}

/// Asks the server to stop a task that nobody waits for any more, as the call was cut off.
struct Waiting(Option<Arc<dyn ServerTask>>);

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            tokio::spawn(async move { stopped(&*task, &CancellationToken::new()).await });
        }
    }
}

/// A call became a task at its server. It is followed in the background, except for the call of a page, which waits for it.
pub async fn follow_server(ctx: ToolContext, task: Arc<dyn ServerTask>, tool: &str, title: String) -> Result<ToolResult, ToolError> {
    let here = crate::extras::current().filter(|h| h.meta.cause.as_deref() != Some(crate::mcp_pages::CAUSE));
    let Some(h) = here else {
        let never = CancellationToken::new();
        let mut waiting = Waiting(Some(task.clone()));
        let done = until_over(&*task, ctx.ask.as_deref(), &ctx.cancel, &never, |_| {}).await;
        waiting.0 = None;
        return match done {
            Some(e) if e.state == TaskState::Cancelled => Err(ToolError::Cancelled),
            Some(e) => Ok(ToolResult { is_error: e.state != TaskState::Completed, output: if e.output.is_empty() { e.summary } else { e.output }, ..Default::default() }),
            None => Err(ToolError::Cancelled),
        };
    };
    let title = plain(&h.session.mask.at(stewpot_protocol::MaskPlace::Stored).text(&title));
    let token = CancellationToken::new();
    let info = register_at(&h.rt, &h.session, TaskKind::Mcp, title, token.clone(), Some(TaskAtServer { tool: tool.into(), handle: task.id().into() }));
    let id = info.task_id.clone();
    follow_on(&h.rt, &h.session, info, task, token);
    Ok(ToolResult {
        output: format!("The server works on this in the background, as task {id}. You will be told when it is done; it can be cancelled with task/cancel."),
        task_id: Some(id),
        ..Default::default()
    })
}

fn follow_on(rt: &Arc<Runtime>, s: &Arc<Session>, mut info: TaskInfo, task: Arc<dyn ServerTask>, token: CancellationToken) {
    let (rt, s) = (rt.clone(), s.clone());
    tokio::spawn(async move {
        let asker = crate::questions::Asker { rt: rt.clone(), s: s.clone(), meta: EventMeta::default(), cancel: token.clone(), clock: Default::default() };
        // It has no more time than its session.
        let left = s.age_left().map(|(left, _)| left);
        let late = token.clone();
        let clock = left.map(|left| {
            tokio::spawn(async move {
                tokio::time::sleep(left).await;
                late.cancel();
            })
        });
        let tool = info.at_server.as_ref().map(|a| a.tool.clone()).unwrap_or_default();
        let of = Some((tool.as_str(), true));
        // What a guardrail may hide is not shown before it has looked.
        let holds = s.cfg.guardrails.holds(GuardMoment::Result, of);
        let mut state = info.state;
        let show = |l: &Look| {
            // While it waits for the user, everybody sees it.
            if !l.state.is_terminal() && l.state != state {
                state = l.state;
                update(&rt, &s, TaskInfo { state, ..info.clone() });
            }
            let says = l.says.as_deref().map(|t| plain(&s.clean(t))).filter(|t| !t.is_empty() && !holds);
            if let Some(t) = lock(&s.tasks).get_mut(&info.task_id).filter(|t| !t.state.is_terminal()) {
                t.progress = says.as_deref().and_then(far);
                t.doing = says;
            }
        };
        // When Stewpot ends the task goes on, and so does this when the session is opened again.
        let end = until_over(&*task, Some(&asker), &token, &rt.stopping, show).await;
        if let Some(c) = clock {
            c.abort();
        }
        let Some(mut end) = end else { return };
        if end.state == TaskState::Cancelled && s.age_left().is_some_and(|(left, _)| left.is_zero()) {
            end.summary = format!("the time of this session is over: {}", end.summary);
        }
        // All of it, before any is written down. One may ask the user, which nobody answers while Stewpot ends.
        let meta = EventMeta::default();
        let text = crate::guardrails::text(&rt, &s, &meta, &rt.stopping, GuardMoment::Result, of, s.clean(&end.output), true).await.text;
        if rt.stopping.is_cancelled() && end.state != TaskState::Cancelled {
            return;
        }
        (info.state, info.summary) = (end.state, Some(end.summary));
        over(&rt, &s, info, &text);
    });
}

/// Stop a session's tasks at servers, while it is still connected to them.
pub(crate) async fn stop_at_servers(rt: &Arc<Runtime>, s: &Arc<Session>) {
    let open = || lock(&s.tasks).values().filter(|t| t.at_server.is_some() && !t.state.is_terminal()).map(|t| t.task_id.clone()).collect::<Vec<_>>();
    let ids = open();
    // Nobody follows them any more when Stewpot ends.
    if rt.stopping.is_cancelled() {
        let one = |id: &String| {
            let info = lock(&s.tasks).get(id).cloned();
            let task = info.as_ref().and_then(|i| i.at_server.as_ref()).and_then(|a| lock(&s.live).tools.get(&a.tool).cloned()?.server_task(&a.handle));
            async move {
                let (mut info, never) = (info?, CancellationToken::new());
                let told = tokio::time::timeout(Duration::from_secs(2), stopped(&*task?, &never)).await;
                (info.state, info.summary) = match told {
                    Ok(e) if e.state == TaskState::Completed => (e.state, Some("done, but Stewpot ended before it took the result".into())),
                    Ok(e) => (e.state, Some(e.summary)),
                    Err(_) => (TaskState::Cancelled, Some("cancelled as Stewpot ended; the server did not answer, so its work may go on".into())),
                };
                info.doing = None;
                Some(info)
            }
        };
        for info in futures::future::join_all(ids.iter().map(one)).await.into_iter().flatten() {
            update(rt, s, info);
        }
        return;
    }
    for (_, token) in ids.iter().filter_map(|id| lock(&rt.longrun.tasks).get(id).cloned()) {
        token.cancel();
    }
    let until = tokio::time::Instant::now() + STOPPING + Duration::from_secs(1);
    while !open().is_empty() && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub(crate) fn is_away(t: &TaskInfo) -> bool {
    t.state == TaskState::Lost && t.summary.as_deref() == Some(AWAY)
}

/// Follow the tasks again that servers went on with while Stewpot did not run (MCP-11).
pub(crate) fn resume(rt: &Arc<Runtime>, s: &Arc<Session>) {
    let open: Vec<TaskInfo> = lock(&s.tasks).values().filter(|t| t.at_server.is_some() && (!t.state.is_terminal() || is_away(t))).cloned().collect();
    for mut info in open {
        let Some(at) = &info.at_server else { continue };
        let tool = lock(&s.live).tools.get(&at.tool).cloned();
        match tool.and_then(|t| t.server_task(&at.handle)) {
            Some(task) => {
                let token = CancellationToken::new();
                lock(&rt.longrun.tasks).insert(info.task_id.clone(), (s.id.clone(), token.clone()));
                if is_away(&info) {
                    (info.state, info.summary, info.result_ref) = (TaskState::Working, None, None);
                    update(rt, s, info.clone());
                }
                follow_on(rt, s, info, task, token);
            }
            // That was said already.
            None if is_away(&info) => {}
            None => {
                (info.state, info.summary) = (TaskState::Lost, Some(AWAY.into()));
                over(rt, s, info, "");
            }
        }
    }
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
        over(&rt, &s, TaskInfo { task_id: tid, kind: TaskKind::Shell, state, title, progress: None, doing: None, result_ref: None, summary: Some(summary), at_server: None }, &output);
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
