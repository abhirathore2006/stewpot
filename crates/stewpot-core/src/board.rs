//! The work board (WBD-1 to WBD-12): the shared task list in columns, and a queue that starts the next task when
//! there is room.
//!
//! What a person decides is written down with the task: its place in the queue, and that it is accepted. Where a task
//! stands otherwise is worked out from its session each time somebody asks, so nothing can say that work goes on when
//! it does not. A task that starts is a session like any other, in a copy of its own, made under a key that is
//! written down first. So a start that was cut short is done again and gives the same session.
//!
//! Only [`run`], of which there is one for each store, starts anything.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_protocol::{
    BoardEditParams, BoardInfo, BoardListResult, BoardMoveParams, BoardSetParams, BoardSummary, Budgets, CheckMoment, CheckOutcome, ErrorCode, Event, EventKind, MaskPlace, Mode, ParentKind,
    RpcError, Scope, SessionId, SessionInfo, SharedTask, SharedTaskState, TaskCheck, TaskColumn, Usage,
};

use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::{lock, SessionMeta};
use crate::shared_tasks::{change, find, read, File, Stored};

/// Whom a task is claimed by that the queue started.
const NAME: &str = "board";
const EVERY: Duration = Duration::from_secs(1);
/// After which time a board is looked at again where nothing of it changed: files, a provider or the day can have.
const LOOK_AGAIN: Duration = Duration::from_secs(10);
/// How long nothing starts with a provider that said it gets too many requests.
const REST: Duration = Duration::from_secs(300);
/// Tasks in a row that may not work before the queue pauses.
const MAX_FAILED: u32 = 3;
const MAX_SLOTS: u32 = 16;
const MAX_REVIEW: u32 = 50;
/// Limits where nobody set any. Tokens, because their number is always known.
const TASK_TOKENS: u64 = 5_000_000;
const DAY_TOKENS: u64 = 25_000_000;
/// Room on the disk that another copy has to leave.
const ROOM: u64 = 5 << 30;
/// Files a task can name, and files of a session that are listed.
const FILES: usize = 50;
const CHANGED: usize = 200;
/// Sessions whose copy is compared for one look at a board.
const COMPARED: usize = 20;
/// A title without details that is no longer than this says very little.
const SHORT: usize = 60;
const WHY: usize = 300;
const PERMISSION: &str = "it asks for your permission";

/// The board of a project, once a person used it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Board {
    pub owner: String,
    pub workspace: String,
    #[serde(default)]
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    pub slots: u32,
    pub review_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub mode: Mode,
    #[serde(default)]
    pub budgets: Budgets,
    pub day_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_cost_usd: Option<f64>,
    /// Tasks in a row that did not work.
    #[serde(default)]
    pub failed: u32,
    /// The project's settings as the person knew them when they turned it on.
    #[serde(default)]
    pub rules: String,
}

impl Board {
    fn new(owner: &str, workspace: &str) -> Board {
        Board {
            owner: owner.into(), workspace: workspace.into(), on: false, paused: None, slots: 2, review_limit: 3, model: None, mode: Mode::Manual, budgets: Budgets::default(),
            day_tokens: DAY_TOKENS, day_cost_usd: None, failed: 0, rules: String::new(),
        }
    }

    /// The limits a task gets. One in tokens is always there, as a price is not always known.
    fn limits(&self, of: Option<&Budgets>) -> Budgets {
        let mut b = of.cloned().unwrap_or_default();
        b.fill_from(&self.budgets);
        b.max_tokens = b.max_tokens.or(Some(TASK_TOKENS));
        b
    }
}

/// What the board keeps about a task.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Card {
    /// Place in the queue, from 1. 0: a person did not put it there.
    pub place: u32,
    /// Finished, and nobody accepted it yet.
    pub review: bool,
    /// The queue started it.
    pub taken: bool,
    /// The start it is in. Written down first, so that a start which was cut short gives the same session. Not made of
    /// the task's number, which comes again when the list is lost or taken from a backup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// The session has its text.
    pub sent: bool,
    /// Why it could not start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
    /// The one more try after a fault was used.
    pub again: bool,
    /// What it was suggested with, so that the same is not added twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// How the last turn of its session ended.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Ended {
    /// When, as the session says it. Another time means that there was another turn.
    at: Option<String>,
    how: How,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    /// Its last answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checks: Vec<TaskCheck>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum How {
    Done,
    /// A fault that may be gone the next time.
    Again,
    Failed,
    /// It waits for the person, and nothing went wrong.
    Stopped,
}

fn cut(t: &str) -> String {
    let line = t.split_whitespace().collect::<Vec<_>>().join(" ");
    line.char_indices().nth(WHY).map_or(line.clone(), |(i, _)| format!("{}…", &line[..i]))
}

/// Whether a task can have these. Files are kept as they are compared.
pub(crate) fn fits(rt: &Runtime, model: Option<&str>, mode: Option<Mode>, files: &mut [String]) -> Result<(), RpcError> {
    let no = |why: String| Err(RpcError::invalid_params(why));
    if mode == Some(Mode::Dangerous) {
        return no("a task from the queue cannot work in dangerous mode".into());
    }
    if let Some(m) = model {
        let unknown = rt.cfg.providers.resolve(m).is_none_or(|(_, m)| m.trim().is_empty());
        if m.len() > 200 || unknown && crate::external_agents::name_in(m).is_none() {
            return no(format!("no provider for model {}", cut(m)));
        }
        crate::dispatch::approved(rt, m)?;
    }
    if files.len() > FILES {
        return no(format!("a task can name at most {FILES} files and folders"));
    }
    for f in files {
        let clean: Vec<&str> = f.split(['/', '\\']).filter(|p| !matches!(*p, "" | ".")).collect();
        if f.len() > 500 || f.starts_with(['/', '\\']) || f.chars().any(char::is_control) || clean.iter().any(|p| *p == ".." || p.contains(':')) {
            return no("files are named from the project's root, such as src/main.rs or docs".into());
        }
        *f = clean.join("/");
    }
    Ok(())
}

/// Two paths where one is the other or a folder around it. An empty one is the whole project.
fn touch(a: &str, b: &str) -> bool {
    let within = |a: &str, b: &str| b.is_empty() || a == b || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
    within(a, b) || within(b, a)
}

/// The project's settings that decide what a session may do.
fn rules(rt: &Runtime, workspace: &str) -> String {
    let dir = Path::new(workspace);
    let trusted = crate::config::Trust::new(&rt.cfg.data_dir).is_trusted(dir);
    let text = std::fs::read(dir.join(".stewpot").join("config.toml")).unwrap_or_default();
    // Those of a project that is not trusted are not loaded.
    crate::ids::sha256_hex(&if trusted { [b"trusted\n".as_slice(), &text].concat() } else { b"not trusted".to_vec() })
}

// ------------------------------------------------------------------ where a task stands

/// What tasks are judged by. What takes a look at files is looked at once.
struct World<'a> {
    rt: &'a Arc<Runtime>,
    owner: &'a str,
    changed: std::cell::RefCell<HashMap<SessionId, Left>>,
    /// The description of every session, where the service is another process.
    saved: std::cell::OnceCell<Vec<SessionMeta>>,
}

/// A session with its subagents and theirs: a task is at work while one of them is, and asks when one of them does.
fn family(rt: &Runtime, m: &SessionMeta, saved: impl FnOnce() -> Vec<SessionMeta>) -> Vec<SessionMeta> {
    let all: Vec<SessionMeta> = if rt.live(&m.session_id).is_some() || rt.cfg.service {
        let open: Vec<_> = lock(&rt.sessions).values().cloned().collect();
        open.iter().map(|s| lock(&s.meta).clone()).filter(|m| m.parent.is_some()).collect()
    } else {
        // The service has them open, and this process does not see that.
        saved()
    };
    let mut found = vec![m.clone()];
    let mut at = 0;
    while let Some(id) = found.get(at).map(|m| m.session_id.clone()) {
        found.extend(all.iter().filter(|m| m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent && p.session_id == id)).cloned());
        at += 1;
    }
    found
}

/// Whether a turn runs, here or in another process. One that was cut off, and that nobody could go on with, does not.
fn turns(rt: &Runtime, m: &SessionMeta) -> bool {
    // Between the end of a subagent and the turn in which its lead hears of it, no turn runs.
    if lock(&rt.longrun.working).values().any(|w| w.parent == m.session_id) {
        return true;
    }
    rt.live(&m.session_id).map_or_else(|| m.unfinished && crate::approvals::seen_elsewhere(rt, m), |s| lock(&s.turn).is_some())
}

fn is_working(rt: &Runtime, m: &SessionMeta) -> bool {
    family(rt, m, || rt.all_meta()).iter().any(|m| turns(rt, m))
}

/// Whether a question to the person is open. One that a lead agent may answer first is not theirs yet.
fn questions(rt: &Runtime, m: &SessionMeta) -> bool {
    let live = rt.live(&m.session_id);
    if live.as_ref().map_or(!m.unfinished, |s| lock(&s.questions).is_empty()) {
        return false;
    }
    let mut open = HashMap::new();
    for e in rt.events(&m.session_id).unwrap_or_default() {
        match e.kind {
            EventKind::QuestionRequested { request_id, lead, .. } => _ = open.insert(request_id, lead.is_none()),
            EventKind::QuestionResolved { request_id, .. } => _ = open.remove(&request_id),
            EventKind::TurnFinished { .. } => open.clear(),
            _ => {}
        }
    }
    open.values().any(|theirs| *theirs) && (live.is_some() || crate::approvals::seen_elsewhere(rt, m))
}

/// Whether a session works on the task that the queue gave it.
pub(crate) fn at_work(rt: &Runtime, t: &Stored) -> bool {
    let c = &t.card;
    // One that could not start can have a session all the same, and a person can have it work there.
    let starts = !c.sent && c.problem.is_none();
    c.taken && t.task.state == SharedTaskState::Claimed && c.session.as_ref().map_or(starts, |id| rt.meta(id).is_some_and(|m| starts || is_working(rt, &m)))
}

impl<'a> World<'a> {
    fn new(rt: &'a Arc<Runtime>, owner: &'a str) -> Self {
        World { rt, owner, changed: Default::default(), saved: Default::default() }
    }

    fn family(&self, m: &SessionMeta) -> Vec<SessionMeta> {
        family(self.rt, m, || self.saved.get_or_init(|| self.rt.all_meta().into_iter().filter(|m| m.parent.is_some()).collect()).clone())
    }

    fn is_working(&self, m: &SessionMeta) -> bool {
        self.family(m).iter().any(|m| turns(self.rt, m))
    }

    fn changed(&self, id: &SessionId) -> Left {
        self.changed.borrow_mut().entry(id.clone()).or_insert_with(|| changed(self.rt, id)).clone()
    }

    fn stands(&self, s: &Stored) -> (TaskColumn, Option<String>) {
        use TaskColumn::*;
        let (t, c) = (&s.task, &s.card);
        let to = |who: &str| Some(format!("for {who}"));
        match t.state {
            SharedTaskState::Done if c.review => return (Review, t.claimed_by.as_ref().filter(|_| !c.taken).map(|a| format!("{a} finished it"))),
            SharedTaskState::Done => return (Done, None),
            SharedTaskState::Open if c.place > 0 => return (Queue, None),
            // The person gave it to an agent, which takes it when it is free.
            SharedTaskState::Open if t.created_by == "user" && t.assignee.is_some() => return (Queue, t.assignee.as_deref().and_then(to)),
            SharedTaskState::Open => return (Ideas, t.assignee.as_deref().and_then(to)),
            SharedTaskState::Claimed => {}
        }
        if !c.taken {
            let who = t.claimed_by.as_deref().unwrap_or("nobody");
            let at_it = crate::messaging::resolve(self.rt, self.owner, who).is_some_and(|m| self.is_working(&m));
            return if at_it { (Working, Some(format!("{who} works on it"))) } else { (NeedsYou, Some(format!("{who} has it, and is not working at the moment"))) };
        }
        let works = || c.session.as_ref().and_then(|id| self.rt.meta(id)).is_some_and(|m| self.is_working(&m));
        if let Some(p) = c.problem.as_ref().filter(|_| !works()) {
            return (NeedsYou, Some(p.clone()));
        }
        let Some(id) = &c.session else { return (Working, Some("its session is being made".into())) };
        let Some(m) = self.rt.meta(id) else { return (NeedsYou, Some("its session was deleted".into())) };
        let family = self.family(&m);
        if family.iter().any(|m| crate::approvals::asks(self.rt, m)) {
            return (NeedsYou, Some(PERMISSION.into()));
        }
        if family.iter().any(|m| questions(self.rt, m)) {
            return (NeedsYou, Some("it asked you something".into()));
        }
        if !c.sent || self.is_working(&m) {
            return (Working, None);
        }
        let (how, why) = self.end(c, &m).map_or((How::Stopped, None), |e| (e.how, e.why));
        match how {
            How::Done => (Review, None),
            How::Again => (Queue, why),
            How::Failed | How::Stopped => (NeedsYou, why),
        }
    }

    /// How its session ended, if it did. The service writes that down within a second. Until then, and without a
    /// service, the log says it.
    fn end(&self, c: &Card, m: &SessionMeta) -> Option<Ended> {
        match &c.ended {
            _ if !c.sent || self.is_working(m) => None,
            Some(e) if e.at == m.active_at => Some(e.clone()),
            _ => self.rt.events(&m.session_id).ok().map(|l| outcome(self.rt, &l, m, c.again).0),
        }
    }

    /// The task as clients see it, without what takes a look at files.
    fn shown(&self, s: &Stored) -> SharedTask {
        let (column, why) = self.stands(s);
        let mut t = s.task.clone();
        (t.column, t.why) = (column, why);
        t.untrusted = s.untrusted;
        t.session_id = s.card.session.clone();
        if let Some(e) = s.card.session.as_ref().and_then(|id| self.rt.meta(id)).and_then(|m| self.end(&s.card, &m)) {
            (t.checks, t.result) = (e.checks, e.result.or(t.result));
        }
        t.short = matches!(column, TaskColumn::Ideas | TaskColumn::Queue) && t.details.trim().is_empty() && t.title.chars().count() <= SHORT;
        t
    }
}

/// Say what is asked, as that is what decides whether a person gets up. Reads the logs of those that ask.
fn name_asks<'a>(rt: &Arc<Runtime>, owner: &str, tasks: impl Iterator<Item = &'a mut SharedTask>) {
    let mut asked: Option<Vec<stewpot_protocol::ApprovalInfo>> = None;
    for t in tasks.filter(|t| t.why.as_deref() == Some(PERMISSION)) {
        let all = asked.get_or_insert_with(|| crate::approvals::list(rt, &crate::extras::system_client(owner, NAME, vec![Scope::ReadEvents])).unwrap_or_default());
        let of = t.session_id.as_ref().and_then(|id| rt.meta(id)).map(|m| family(rt, &m, || rt.all_meta())).unwrap_or_default();
        if let Some(a) = all.iter().find(|a| of.iter().any(|m| m.session_id == a.session_id)) {
            t.why = Some(cut(&format!("{PERMISSION}: {}", a.summary)));
        }
    }
}

/// Tasks of an owner with where they stand, in one workspace or in all, oldest first.
pub(crate) fn listed(rt: &Arc<Runtime>, owner: &str, workspace: Option<&str>) -> Vec<SharedTask> {
    let w = World::new(rt, owner);
    let mut all: Vec<SharedTask> = read(rt).tasks.iter().filter(|t| t.owner == owner && workspace.is_none_or(|w| t.task.workspace == w)).map(|t| w.shown(t)).collect();
    name_asks(rt, owner, all.iter_mut());
    all
}

pub(crate) fn one(rt: &Arc<Runtime>, owner: &str, id: &str) -> Result<SharedTask, RpcError> {
    let f = read(rt);
    let t = f.tasks.iter().find(|t| t.owner == owner && t.task.id == id).ok_or_else(|| RpcError::not_found(format!("there is no task {id}")))?;
    Ok(World::new(rt, owner).shown(t))
}

pub(crate) fn summaries(rt: &Arc<Runtime>, owner: &str) -> BoardListResult {
    let (f, w) = (read(rt), World::new(rt, owner));
    let mut all: std::collections::BTreeMap<String, BoardSummary> = Default::default();
    let new = |ws: &str| BoardSummary { workspace: ws.into(), on: false, paused: None, ideas: 0, queue: 0, working: 0, needs_you: 0, review: 0, done: 0 };
    for b in f.boards.iter().filter(|b| b.owner == owner) {
        all.insert(b.workspace.clone(), BoardSummary { on: b.on, paused: b.paused.clone(), ..new(&b.workspace) });
    }
    for t in f.tasks.iter().filter(|t| t.owner == owner) {
        let s = all.entry(t.task.workspace.clone()).or_insert_with(|| new(&t.task.workspace));
        *match w.stands(t).0 {
            TaskColumn::Ideas => &mut s.ideas,
            TaskColumn::Queue => &mut s.queue,
            TaskColumn::Working => &mut s.working,
            TaskColumn::NeedsYou => &mut s.needs_you,
            TaskColumn::Review => &mut s.review,
            TaskColumn::Done => &mut s.done,
        } += 1;
    }
    BoardListResult { boards: all.into_values().collect() }
}

// ------------------------------------------------------------------ what may start

/// What the board's sessions and their subagents used since midnight.
fn used(rt: &Arc<Runtime>, owner: &str, workspace: &str) -> (Usage, u32) {
    let all: HashMap<SessionId, SessionMeta> = rt.all_meta().into_iter().filter(|m| m.owner == owner).map(|m| (m.session_id.clone(), m)).collect();
    let ours = |m: &SessionMeta| {
        let mut m = m;
        // A subagent of a subagent counts too.
        for _ in 0..16 {
            match m.parent.as_ref().filter(|p| p.kind == ParentKind::Subagent).and_then(|p| all.get(&p.session_id)) {
                Some(up) => m = up,
                None => break,
            }
        }
        m.workspace == workspace && m.agent.as_deref().is_some_and(|a| a.starts_with("board:"))
    };
    let now = jiff::Zoned::now();
    let offset = time::UtcOffset::from_whole_seconds(now.offset().seconds()).unwrap_or(time::UtcOffset::UTC);
    let midnight = now.start_of_day().ok().and_then(|d| time::OffsetDateTime::from_unix_timestamp(d.timestamp().as_second()).ok()).unwrap_or_else(time::OffsetDateTime::now_utc);
    let recent = |m: &&SessionMeta| rt.live(&m.session_id).is_some() || m.active_at.as_deref().and_then(crate::ids::parse_time).is_none_or(|t| t + time::Duration::hours(1) >= midnight);
    let mine: Vec<SessionMeta> = all.values().filter(|m| ours(m)).filter(recent).cloned().collect();
    let known = rt.all_meta().into_iter().map(|m| m.session_id).collect();
    let mut sum = (Usage::default(), 0);
    for r in crate::usage::sum(rt, mine, &known, midnight, None, offset).rows {
        sum.0.add(&r.usage);
        sum.1 += r.unpriced;
    }
    sum
}

/// What is next, and why the others wait.
#[derive(Default)]
struct Plan {
    /// Why nothing starts, whatever it is.
    stop: Option<String>,
    why: HashMap<String, String>,
    next: Option<String>,
}

fn millions(n: u64) -> String {
    format!("{:.1} million", n as f64 / 1e6)
}

/// What a session changed and that is not in the project.
#[derive(Clone, Default)]
struct Left {
    files: Vec<String>,
    /// Why there may be more.
    unsure: Option<String>,
    /// What else it left. Nothing waits for that, as it stays when the files are brought back.
    kept: Option<&'static str>,
}

/// Reads both folders. Nothing is left of a copy that somebody threw away.
fn changed(rt: &Runtime, id: &SessionId) -> Left {
    let Some(copy) = rt.meta(id).and_then(|m| m.copy) else { return Left::default() };
    let found = match crate::copies::is_gone(rt, &copy.id) {
        Ok(true) => return Left::default(),
        gone => gone.and_then(|_| crate::copies::differs(rt, &copy.id)),
    };
    match found {
        Ok(d) => Left { files: d.files.into_iter().map(|f| f.0).collect(), unsure: d.hidden.then(|| "some of the copy it worked in could not be looked at".into()), kept: d.kept },
        Err(e) => Left { files: vec![], unsure: Some(format!("the copy it worked in could not be compared: {e}")), kept: None },
    }
}

/// Why nothing starts, whatever it is. Reads no files.
fn stops(w: &World, stands: &[TaskColumn], b: &Board, used: &Usage) -> Option<String> {
    let count = |c: TaskColumn| stands.iter().filter(|s| **s == c).count() as u32;
    let (working, review) = (count(TaskColumn::Working), count(TaskColumn::Review));
    let cost = used.cost_usd.unwrap_or(0.0);
    match () {
        _ if !b.on => Some("picking up is off".into()),
        _ if b.paused.is_some() => Some(format!("paused: {}", b.paused.as_deref().unwrap_or_default())),
        _ if working >= b.slots => Some(format!("{working} of {} work already", b.slots)),
        _ if review >= b.review_limit => Some(format!("Review is full ({review} of {})", b.review_limit)),
        _ if used.total_tokens() >= b.day_tokens => Some(format!("the tokens for today are used up ({} of {})", millions(used.total_tokens()), millions(b.day_tokens))),
        _ if b.day_cost_usd.is_some_and(|m| cost >= m) => Some(format!("the budget for today is used up (${cost:.2} of ${:.2})", b.day_cost_usd.unwrap_or(0.0))),
        _ if crate::tree::free_space(&w.rt.cfg.data_dir).is_some_and(|n| n < ROOM) => Some(format!("less than {} GB are free on the disk", ROOM >> 30)),
        _ => None,
    }
}

/// Reads files, so not where others wait.
fn plan(w: &World, all: &[Stored], b: &Board, used: &Usage) -> Plan {
    let stands: Vec<TaskColumn> = all.iter().map(|t| w.stands(t).0).collect();
    let mut out = Plan {
        stop: stops(w, &stands, b, used),
        ..Default::default()
    };
    // Those that were cut off come first, as a part of them is done.
    let mut waiting: Vec<&Stored> = all.iter().zip(&stands).filter(|(t, s)| **s == TaskColumn::Queue && (t.card.place > 0 || t.card.taken)).map(|(t, _)| t).collect();
    waiting.sort_by_key(|t| (!t.card.taken, t.card.place));
    // One that waits for an answer goes on with its files after that. Of one that ended, what is not in the project yet
    // counts: whoever starts now would not see it.
    let goes_on = |t: &Stored| t.card.session.as_ref().and_then(|id| w.rt.meta(id)).is_some_and(|m| w.is_working(&m));
    let others: Vec<(&Stored, bool)> = all.iter().zip(&stands).filter_map(|(t, s)| match s {
        TaskColumn::Working => Some((t, true)),
        TaskColumn::NeedsYou | TaskColumn::Review => Some((t, goes_on(t))),
        _ => None,
    }).collect();
    // Task, file, and whether it works on it.
    let mut theirs: Option<Vec<(String, String, bool)>> = None;
    for t in waiting {
        let id = t.task.id.clone();
        let open: Vec<&str> = t.task.after.iter().filter(|a| all.iter().any(|x| x.task.id == **a && !x.is_done())).map(String::as_str).collect();
        let why = if !open.is_empty() {
            Some(format!("after {}", open.join(", ")))
        } else if resting(w.rt, &rest_of(b, t, w.rt)) {
            Some("the provider of its model refuses requests for now".into())
        } else if t.task.files.is_empty() {
            None
        } else {
            let unknown = others.iter().filter(|(x, _)| x.task.id != id).find_map(|(x, _)| w.changed(x.card.session.as_ref()?).unsure.map(|e| format!("{}: {e}", x.task.id)));
            let theirs = theirs.get_or_insert_with(|| {
                let of = |(x, on): &(&Stored, bool)| {
                    let named = x.task.files.iter().filter(|_| *on).cloned();
                    let on = *on;
                    named.chain(x.card.session.iter().flat_map(|id| w.changed(id).files)).map(move |f| (x.task.id.clone(), f, on)).collect::<Vec<_>>()
                };
                others.iter().flat_map(of).collect()
            });
            unknown.or_else(|| theirs.iter().filter(|(x, f, _)| *x != id && t.task.files.iter().any(|m| touch(m, f))).map(|(x, f, on)| match (f.as_str(), on) {
                ("", _) => format!("{x} works on the whole project"),
                (f, true) => format!("{x} works on {f}"),
                (f, false) => format!("{x} changed {f}, and that is not in the project yet"),
            }).next())
        };
        match why {
            Some(why) => _ = out.why.insert(id, why),
            None => {
                out.why.insert(id.clone(), out.stop.clone().unwrap_or_else(|| if out.next.is_none() { "it is next".into() } else { "it starts when there is room".into() }));
                if out.stop.is_none() && out.next.is_none() {
                    out.next = Some(id);
                }
            }
        }
    }
    out
}

/// The provider in the name of a model.
fn provider(model: &str) -> &str {
    model.split_once('/').map_or("", |(p, _)| p)
}

/// What a task has to wait for when it was refused: the provider of its model, or what the board's sessions get when
/// nobody names a model. The configuration decides that one, so it is known only from a session that had it.
fn rest_of(b: &Board, t: &Stored, rt: &Runtime) -> String {
    match (t.card.session.as_ref().and_then(|id| rt.meta(id)), t.task.model.as_deref().or(b.model.as_deref())) {
        (Some(m), _) => provider(&m.model).into(),
        (None, Some(m)) => provider(m).into(),
        (None, None) => usual(b),
    }
}

fn usual(b: &Board) -> String {
    format!("{} {}", b.owner, b.workspace)
}

fn resting(rt: &Runtime, what: &str) -> bool {
    lock(&rt.longrun.resting).get(what).is_some_and(|until| *until > Instant::now())
}

/// Look at files and logs where waiting is allowed.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| RpcError::internal(e.to_string()))
}

fn of_board(f: &File, owner: &str, workspace: &str) -> Vec<Stored> {
    f.tasks.iter().filter(|t| t.owner == owner && t.task.workspace == workspace).cloned().collect()
}

pub(crate) async fn get(rt: &Arc<Runtime>, owner: &str, workspace: &str) -> Result<BoardInfo, RpcError> {
    let (rt, owner, workspace) = (rt.clone(), owner.to_string(), workspace.to_string());
    aside(move || {
        let f = read(&rt);
        let b = f.board(&owner, &workspace).cloned().unwrap_or_else(|| Board::new(&owner, &workspace));
        let (all, w) = (of_board(&f, &owner, &workspace), World::new(&rt, &owner));
        let (used, unpriced) = used(&rt, &owner, &workspace);
        let mut p = plan(&w, &all, &b, &used);
        let mut tasks: Vec<(u32, SharedTask)> = all.iter().map(|t| (if t.card.taken { 0 } else { t.card.place }, w.shown(t))).collect();
        for (_, t) in &mut tasks {
            t.why = p.why.remove(&t.id).or(t.why.take());
        }
        name_asks(&rt, &owner, tasks.iter_mut().map(|t| &mut t.1));
        let ended = |t: &SharedTask| matches!(t.column, TaskColumn::Review | TaskColumn::NeedsYou);
        for (_, t) in tasks.iter_mut().filter(|(_, t)| ended(t)).take(COMPARED) {
            let left = t.session_id.as_ref().map(|id| w.changed(id)).unwrap_or_default();
            t.changed = left.files;
            t.why = t.why.take().or(left.unsure).or(left.kept.map(Into::into));
            t.changed.truncate(CHANGED);
        }
        let files: Vec<(String, Vec<String>)> = tasks.iter().filter(|(_, t)| !t.changed.is_empty()).map(|(_, t)| (t.id.clone(), t.changed.clone())).collect();
        for (_, t) in &mut tasks {
            t.overlaps = files.iter().filter(|(id, l)| *id != t.id && l.iter().any(|f| t.changed.contains(f))).map(|(id, _)| id.clone()).collect();
        }
        tasks.sort_by_key(|(place, _)| *place);
        BoardInfo {
            workspace, on: b.on, paused: b.paused.clone(), waits: p.stop, service: crate::schedule::service_running(&rt), slots: b.slots, review_limit: b.review_limit, model: b.model.clone(), mode: b.mode,
            budgets: b.limits(None), day_tokens: b.day_tokens, day_cost_usd: b.day_cost_usd, used, unpriced, tasks: tasks.into_iter().map(|t| t.1).collect(),
        }
    })
    .await
}

// ------------------------------------------------------------------ what a person decides

fn board_in<'a>(f: &'a mut File, owner: &str, workspace: &str) -> &'a mut Board {
    let at = f.boards.iter().position(|b| b.owner == owner && b.workspace == workspace).unwrap_or_else(|| {
        f.boards.push(Board::new(owner, workspace));
        f.boards.len() - 1
    });
    &mut f.boards[at]
}

fn loose(m: Mode) -> bool {
    m.strictness() < Mode::Manual.strictness()
}

/// What a client that may not choose the mode auto puts in the queue does not run in it, whatever the board has.
pub(crate) fn held(c: &ClientCtx, mode: Option<Mode>) -> Option<Mode> {
    if c.has(Scope::ChangeMode) { mode } else { Some(mode.filter(|m| !loose(*m)).unwrap_or(Mode::Manual)) }
}

pub(crate) async fn set(rt: &Arc<Runtime>, c: &ClientCtx, p: BoardSetParams) -> Result<BoardInfo, RpcError> {
    let no = |why: String| Err(RpcError::invalid_params(why));
    if !c.has(Scope::SendTurns) {
        return Err(RpcError::forbidden("a board starts work, which needs the send_turns scope too"));
    }
    if !Path::new(&p.workspace).is_absolute() || !Path::new(&p.workspace).is_dir() {
        return no("the workspace must be the absolute path of a folder".into());
    }
    if p.slots.is_some_and(|n| !(1..=MAX_SLOTS).contains(&n)) {
        return no(format!("1 to {MAX_SLOTS} tasks can work at once"));
    }
    if p.review_limit.is_some_and(|n| !(1..=MAX_REVIEW).contains(&n)) {
        return no(format!("1 to {MAX_REVIEW} tasks can wait for review"));
    }
    if p.day_tokens == Some(0) || p.day_cost_usd.is_some_and(|n| !n.is_finite() || n < 0.0) {
        return no("a limit for the day must be more than nothing".into());
    }
    let model = p.model.as_deref().map(str::trim);
    fits(rt, model.filter(|m| !m.is_empty()), p.mode, &mut [])?;
    let now = rules(rt, &p.workspace);
    let allowed = change(rt, |f| {
        let b = board_in(f, &c.owner, &p.workspace);
        // Also when only turned on: that starts tasks in the mode it has.
        if (p.mode.is_some() || p.on == Some(true)) && loose(p.mode.unwrap_or(b.mode)) && !c.has(Scope::ChangeMode) {
            return Ok(false);
        }
        b.slots = p.slots.unwrap_or(b.slots);
        b.review_limit = p.review_limit.unwrap_or(b.review_limit);
        b.mode = p.mode.unwrap_or(b.mode);
        b.day_tokens = p.day_tokens.unwrap_or(b.day_tokens);
        if let Some(m) = model {
            b.model = (!m.is_empty()).then(|| m.to_string());
        }
        if let Some(l) = p.budgets {
            b.budgets = l;
        }
        if let Some(n) = p.day_cost_usd {
            b.day_cost_usd = (n > 0.0).then_some(n);
        }
        if let Some(on) = p.on {
            b.on = on;
            if on {
                (b.paused, b.failed, b.rules) = (None, 0, now);
            }
        }
        Ok(true)
    })?;
    if !allowed {
        return Err(RpcError::forbidden("auto mode needs the change_mode scope"));
    }
    get(rt, &c.owner, &p.workspace).await
}

/// Put a task in the queue: before another, or last.
pub(crate) fn put_in_queue(f: &mut File, owner: &str, id: &str, before: Option<&str>) -> Result<(), String> {
    let workspace = find(f, owner, None, id)?.workspace.clone();
    board_in(f, owner, &workspace);
    let mut line: Vec<(u32, String)> = f.tasks.iter().filter(|t| t.owner == owner && t.task.workspace == workspace && t.card.place > 0 && t.task.id != id).map(|t| (t.card.place, t.task.id.clone())).collect();
    line.sort();
    let at = match before {
        Some(b) => line.iter().position(|(_, x)| x == b).ok_or_else(|| format!("{b} is not in the queue"))?,
        None => line.len(),
    };
    line.insert(at, (0, id.into()));
    for t in f.tasks.iter_mut().filter(|t| t.owner == owner && t.task.workspace == workspace) {
        t.card.place = line.iter().position(|(_, x)| *x == t.task.id).map_or(0, |n| n as u32 + 1);
    }
    Ok(())
}

/// Before a task leaves its session: one that was cut off, and that nobody has open, would go on after the next start
/// of the service, beside the new one.
pub(crate) async fn let_go(rt: &Arc<Runtime>, owner: &str, id: &str) -> Result<(), RpcError> {
    let Some(s) = read(rt).tasks.into_iter().find(|t| t.owner == owner && t.task.id == id && t.card.taken) else { return Ok(()) };
    let Some(m) = s.card.session.as_ref().and_then(|id| rt.meta(id)).filter(|m| m.unfinished && !m.closed && rt.live(&m.session_id).is_none()) else { return Ok(()) };
    if at_work(rt, &s) {
        return Err(RpcError::conflict(format!("a session works on {id}; stop that first")));
    }
    close(rt, owner, &m.session_id).await
}

async fn close(rt: &Arc<Runtime>, owner: &str, id: &SessionId) -> Result<(), RpcError> {
    let client = crate::extras::system_client(owner, NAME, vec![Scope::SendTurns]);
    crate::extras::call(rt, &client, "session/close", json!({ "session_id": id })).await.map(|_| ())
}

/// `board/move_task`.
pub(crate) async fn put(rt: &Arc<Runtime>, c: &ClientCtx, p: BoardMoveParams) -> Result<SharedTask, RpcError> {
    if !matches!(p.to, TaskColumn::Ideas | TaskColumn::Queue | TaskColumn::Done) {
        return Err(RpcError::invalid_params("a task gets to that column by what its session does; it can be moved to ideas, queue or done"));
    }
    if p.before.is_some() && p.to != TaskColumn::Queue {
        return Err(RpcError::invalid_params("only the queue has an order"));
    }
    let had = one(rt, &c.owner, &p.id)?;
    if p.to == TaskColumn::Done && !p.unmerged {
        if let Some(id) = had.session_id.clone() {
            let rt = rt.clone();
            let left = aside(move || changed(&rt, &id)).await?;
            if let Some(why) = left.unsure {
                return Err(RpcError::conflict(format!("{why}; look at it, or say that you do without its changes")));
            }
            let n = left.files.len();
            if n > 0 {
                return Err(RpcError::conflict(format!("its session changed {} that the project does not have; bring this back first, or say that you do without it", crate::plural(n, "file"))));
            }
            if let Some(what) = left.kept {
                return Err(RpcError::conflict(format!("{what}; look at it, or say that you do without its changes")));
            }
        }
    }
    // It can be accepted before the service wrote down what came of it, and others are told of that.
    let (of, owner, id) = (rt.clone(), c.owner.clone(), p.id.clone());
    let end = aside(move || {
        let s = read(&of).tasks.into_iter().find(|t| t.owner == owner && t.task.id == id)?;
        let m = of.meta(s.card.session.as_ref()?)?;
        Some((World::new(&of, &owner).end(&s.card, &m)?, dirty(&of, &m), m.session_id))
    })
    .await?;
    let_go(rt, &c.owner, &p.id).await?;
    let w = World::new(rt, &c.owner);
    let next = change(rt, |f| {
        let s = f.tasks.iter().find(|t| t.owner == c.owner && t.task.id == p.id).ok_or_else(|| format!("there is no task {}", p.id))?;
        // Also while it waits for an answer, as it goes on after that.
        if at_work(rt, s) {
            return Err(format!("a session works on {}; stop that first", p.id));
        }
        let (column, workspace) = (w.stands(s).0, s.task.workspace.clone());
        if column == TaskColumn::Working {
            return Err(format!("an agent works on {}", p.id));
        }
        let s = f.tasks.iter_mut().find(|t| t.owner == c.owner && t.task.id == p.id).ok_or_else(|| format!("there is no task {}", p.id))?;
        if p.to == TaskColumn::Done {
            if let Some((e, dirty, _)) = end.filter(|e| s.card.taken && s.card.session.as_ref() == Some(&e.2)) {
                s.ended(e, dirty);
            }
            (s.task.state, s.card.review, s.card.place) = (SharedTaskState::Done, false, 0);
            let next = f.next_after(&c.owner, &p.id);
            f.prune(&c.owner, &workspace);
            return Ok(next);
        }
        if column == TaskColumn::Done {
            return Err(format!("{} is done; add a new task", p.id));
        }
        let kept = Card { place: s.card.place, key: s.card.key.take(), ..Default::default() };
        s.card = kept;
        (s.task.state, s.task.claimed_by, s.task.result) = (SharedTaskState::Open, None, None);
        if p.to == TaskColumn::Queue {
            // The queue does it now, and not the agent it was meant for.
            s.task.assignee = None;
            s.task.mode = held(c, s.task.mode);
            return put_in_queue(f, &c.owner, &p.id, p.before.as_deref()).map(|()| vec![]);
        }
        s.card.place = 0;
        Ok(vec![])
    })?;
    for n in &next {
        crate::shared_tasks::tell(rt, &c.owner, "user", 0, n).await;
    }
    if let Some(id) = had.session_id.filter(|id| p.to == TaskColumn::Done && rt.live(id).is_some()) {
        if let Err(e) = close(rt, &c.owner, &id).await {
            tracing::warn!("the session of {} stays open: {}", p.id, e.message);
        }
    }
    one(rt, &c.owner, &p.id)
}

/// `board/edit_task`.
pub(crate) fn edit(rt: &Arc<Runtime>, c: &ClientCtx, mut p: BoardEditParams) -> Result<SharedTask, RpcError> {
    if p.title.as_ref().is_some_and(|t| t.trim().is_empty()) || p.title.iter().chain(&p.details).map(String::len).sum::<usize>() > crate::shared_tasks::MAX_TEXT {
        return Err(RpcError::invalid_params("a task needs a title, and at most 16 KB of text"));
    }
    let model = p.model.take().map(|m| m.trim().to_string());
    fits(rt, model.as_deref().filter(|m| !m.is_empty()), p.mode, p.files.as_deref_mut().unwrap_or_default())?;
    crate::shared_tasks::keep(rt, p.title.iter_mut().chain(&mut p.details))?;
    change(rt, |f| {
        let here = find(f, &c.owner, None, &p.id)?.clone();
        if here.state != SharedTaskState::Open {
            return Err(format!("{} was started; write to its session instead", p.id));
        }
        // Only older ones, so that tasks never wait for each other.
        let number = |id: &str| id.trim_start_matches('t').parse::<u64>().unwrap_or(u64::MAX);
        if let Some(id) = p.after.iter().flatten().find(|id| number(id) >= number(&p.id) || !f.tasks.iter().any(|t| t.owner == c.owner && t.task.workspace == here.workspace && t.task.id == **id)) {
            return Err(format!("{} cannot wait for {id}: there is no such older task", p.id));
        }
        let t = find(f, &c.owner, None, &p.id)?;
        t.title = p.title.unwrap_or(std::mem::take(&mut t.title));
        t.details = p.details.unwrap_or(std::mem::take(&mut t.details));
        t.after = p.after.unwrap_or(std::mem::take(&mut t.after));
        t.files = p.files.unwrap_or(std::mem::take(&mut t.files));
        t.mode = held(c, p.mode.or(t.mode));
        if let Some(m) = model {
            t.model = (!m.is_empty()).then_some(m);
        }
        if let Some(b) = p.budgets {
            t.budgets = (b != Budgets::default()).then_some(b);
        }
        Ok(())
    })?;
    one(rt, &c.owner, &p.id)
}

// ------------------------------------------------------------------ the queue

/// How the last turn in a log ended, and whether the provider said that it gets too many requests.
fn outcome(rt: &Runtime, events: &[Event], m: &SessionMeta, again: bool) -> (Ended, bool) {
    let (mut end, mut error, mut checks) = (None, None, vec![]);
    for e in events {
        match &e.kind {
            EventKind::TurnStarted { .. } => (end, error, checks) = (None, None, vec![]),
            EventKind::TurnFinished { reason, result, .. } => end = Some((reason.clone(), result.clone())),
            EventKind::Error { code, message, retryable } => error = Some((*code, message.clone(), *retryable)),
            EventKind::ChecksFinished { when: CheckMoment::Done, results, .. } => checks = results.iter().map(|r| TaskCheck { name: r.name.clone(), passed: r.outcome == CheckOutcome::Passed }).collect(),
            _ => {}
        }
    }
    let busy = error.as_ref().is_some_and(|e| e.0 == ErrorCode::RateLimited);
    let failed: Vec<&str> = checks.iter().filter(|c| !c.passed).map(|c| c.name.as_str()).collect();
    let (reason, result) = end.unwrap_or(("shutdown".into(), None));
    let (how, why) = match reason.as_str() {
        "end_turn" if failed.is_empty() => (How::Done, None),
        "end_turn" => (How::Failed, Some(format!("these checks did not pass: {}", failed.join(", ")))),
        "interrupted" => (How::Stopped, Some("it was stopped".into())),
        "paused" => (How::Stopped, Some("it stopped after calls that were not allowed".into())),
        "budget" => (How::Failed, Some("it used up its budget".into())),
        "stuck" => (How::Failed, Some("it did the same again and again".into())),
        "shutdown" => (How::Failed, Some("Stewpot stopped during it".into())),
        _ => {
            let why = error.as_ref().map_or_else(|| format!("it ended with {reason}"), |e| e.1.clone());
            match error.is_some_and(|e| e.2) && !again {
                true => (How::Again, Some(format!("it is tried once more: {why}"))),
                false => (How::Failed, Some(why)),
            }
        }
    };
    let mask = rt.mask();
    let kept = |t: String| mask.at(MaskPlace::Stored).text(&t).into_owned();
    let result = result.map(|r| kept(r).chars().take(crate::shared_tasks::MAX_TEXT).collect());
    (Ended { at: m.active_at.clone(), how, why: why.map(|w| kept(cut(&w))), result, checks }, busy)
}

/// Whether the session read untrusted content, so that what it says is that too.
fn dirty(rt: &Runtime, m: &SessionMeta) -> bool {
    rt.live(&m.session_id).map_or(!m.untrusted.is_empty(), |s| s.has_untrusted())
}

impl Stored {
    fn ended(&mut self, e: Ended, dirty: bool) {
        self.task.result = e.result.clone();
        self.card.ended = Some(e);
        self.untrusted |= dirty;
    }
}

/// A task did not work. After some in a row nothing more is started.
fn failed(b: &mut Board) -> bool {
    b.failed += 1;
    let pause = b.on && b.paused.is_none() && b.failed >= MAX_FAILED;
    if pause {
        b.paused = Some(format!("{MAX_FAILED} tasks in a row did not work"));
    }
    pause
}

fn project(workspace: &str) -> &str {
    Path::new(workspace).file_name().and_then(|n| n.to_str()).unwrap_or("a project")
}

fn tell_paused(rt: &Runtime, owner: &str, workspace: &str, why: &str) {
    tracing::warn!(workspace, "the queue of the work board is paused: {why}");
    crate::notifications::board_says(rt, owner, format!("The queue of {} is paused: {why}", project(workspace)), None);
}

/// Write down how sessions ended that work no more.
async fn settle(rt: &Arc<Runtime>, f: &File) {
    for s in f.tasks.iter().filter(|s| s.task.state == SharedTaskState::Claimed && s.card.taken && s.card.sent && s.card.problem.is_none()) {
        let Some(m) = s.card.session.as_ref().and_then(|id| rt.meta(id)) else { continue };
        if s.card.ended.as_ref().is_some_and(|e| e.at == m.active_at) || is_working(rt, &m) {
            continue;
        }
        let (of, id, again) = (rt.clone(), m.session_id.clone(), s.card.again);
        let Ok(Ok(events)) = aside(move || of.events(&id)).await else { continue };
        let (ended, busy) = outcome(rt, &events, &m, again);
        let how = ended.how;
        // It can have begun again meanwhile.
        if rt.meta(&m.session_id).is_none_or(|now| now.active_at != m.active_at || is_working(rt, &now)) {
            continue;
        }
        if busy {
            let mut resting = lock(&rt.longrun.resting);
            resting.insert(provider(&m.model).to_string(), Instant::now() + REST);
            if let Some(b) = f.board(&s.owner, &s.task.workspace).filter(|b| s.task.model.is_none() && b.model.is_none()) {
                resting.insert(usual(b), Instant::now() + REST);
            }
        }
        let dirty = dirty(rt, &m);
        let done = change(rt, |f| {
            let Some(t) = f.tasks.iter_mut().find(|t| t.owner == s.owner && t.task.id == s.task.id && t.card.session == s.card.session && t.task.state == SharedTaskState::Claimed) else { return Ok(false) };
            t.ended(ended, dirty);
            let b = board_in(f, &s.owner, &s.task.workspace);
            match how {
                How::Done => b.failed = 0,
                How::Failed => return Ok(failed(b)),
                How::Again | How::Stopped => {}
            }
            Ok(false)
        });
        if how == How::Failed {
            crate::notifications::board_says(rt, &s.owner, format!("Task {} of {} needs you", s.task.id, project(&s.task.workspace)), Some(m.session_id.clone()));
        }
        match done {
            Ok(true) => tell_paused(rt, &s.owner, &s.task.workspace, &format!("{MAX_FAILED} tasks in a row did not work")),
            Ok(false) => {}
            Err(e) => tracing::error!("the end of {} was not written down: {}", s.task.id, e.message),
        }
    }
}

/// Change a task that the queue has, if it still has it for the same try.
fn with(rt: &Runtime, s: &Stored, f: impl FnOnce(&mut Stored)) -> Result<(), RpcError> {
    change(rt, |all| {
        let t = all.tasks.iter_mut().find(|t| t.owner == s.owner && t.task.id == s.task.id && t.card.taken && t.card.start == s.card.start);
        t.map(f).ok_or_else(|| format!("{} was taken back", s.task.id))
    })
}

/// Make the session of a task and give it the text. Everything here can be done twice.
async fn begin(rt: &Arc<Runtime>, b: &Board, s: &Stored) -> Result<(), RpcError> {
    let mut scopes = vec![Scope::SendTurns, Scope::ReadEvents];
    // Whoever chose the mode of the board was allowed to.
    if loose(b.mode) {
        scopes.push(Scope::ChangeMode);
    }
    let client = crate::extras::system_client(&s.owner, NAME, scopes);
    let mode = s.task.mode.filter(|m| m.strictness() > b.mode.strictness()).unwrap_or(b.mode);
    let key = format!("board:{}:{}", s.task.id, s.card.start.as_deref().unwrap_or_default());
    let mut p = json!({
        "workspace": s.task.workspace, "mode": mode, "agent": format!("board:{}", s.task.id), "budgets": b.limits(s.task.budgets.as_ref()), "own_copy": true,
        "config_sources": [{"kind": "user"}, {"kind": "project"}], "idempotency_key": key,
    });
    if let Some(m) = s.task.model.as_ref().or(b.model.as_ref()) {
        p["model"] = json!(m);
    }
    let id = match &s.card.session {
        Some(id) => id.clone(),
        None => {
            let made: SessionInfo = serde_json::from_value(crate::extras::call(rt, &client, "session/create", p).await?).map_err(|e| RpcError::internal(e.to_string()))?;
            with(rt, s, |t| t.card.session = Some(made.session_id.clone()))?;
            made.session_id
        }
    };
    let live = crate::dispatch::live_session(rt, &client, &id).await?;
    let text = crate::shared_tasks::all_of(rt, &live, &s.owner, &s.task);
    crate::extras::call(rt, &client, "turn/send", json!({"session_id": id, "text": text.trim(), "idempotency_key": key})).await?;
    with(rt, s, |t| t.card.sent = true)
}

async fn begun(rt: &Arc<Runtime>, b: &Board, s: &Stored) {
    let Err(e) = begin(rt, b, s).await else { return };
    // The next service does it.
    if rt.stopping.is_cancelled() {
        return;
    }
    tracing::warn!(task = %s.task.id, "a task of the work board could not start: {}", e.message);
    let why = rt.mask().at(MaskPlace::Stored).text(&cut(&format!("it could not start: {}", e.message))).into_owned();
    let _ = with(rt, s, |t| t.card.problem = Some(why));
    crate::notifications::board_says(rt, &s.owner, format!("Task {} of {} could not start", s.task.id, project(&s.task.workspace)), None);
    if change(rt, |f| Ok(failed(board_in(f, &s.owner, &s.task.workspace)))).unwrap_or(false) {
        tell_paused(rt, &s.owner, &s.task.workspace, &format!("{MAX_FAILED} tasks in a row did not work"));
    }
}

/// Go on with a task that a fault cut off.
async fn go_on(rt: &Arc<Runtime>, s: &Stored) {
    let Some(id) = &s.card.session else { return };
    // Written down first: if this is cut short, it is not tried a third time.
    let done = change(rt, |f| {
        let on = f.board(&s.owner, &s.task.workspace).is_some_and(|b| b.on && b.paused.is_none());
        let t = f.tasks.iter_mut().find(|t| t.owner == s.owner && t.task.id == s.task.id && t.task.state == SharedTaskState::Claimed && t.card.start == s.card.start);
        let t = t.filter(|_| on).ok_or("a person stopped it")?;
        (t.card.again, t.card.ended) = (true, None);
        Ok(())
    });
    let client = crate::extras::system_client(&s.owner, NAME, vec![Scope::SendTurns]);
    match (done, crate::dispatch::live_session(rt, &client, id).await) {
        (Ok(()), Ok(live)) => crate::extras::wake(rt, &live, NAME.into(), "[A fault ended your last turn before you were done. Continue from where you stopped. Check before you repeat anything that has side effects.]".into()),
        (Err(e), _) | (_, Err(e)) => tracing::warn!(task = %s.task.id, "could not go on: {}", e.message),
    }
}

/// The task that can start now.
fn first_of(rt: &Arc<Runtime>, w: &World, b: &Board, all: Vec<Stored>) -> Option<Stored> {
    // From what costs little to what costs much: adding up the day, then comparing files.
    let stands: Vec<TaskColumn> = all.iter().map(|t| w.stands(t).0).collect();
    if stops(w, &stands, b, &Usage::default()).is_some() {
        return None;
    }
    let used = used(rt, &b.owner, &b.workspace).0;
    if stops(w, &stands, b, &used).is_some() {
        return None;
    }
    let id = plan(w, &all, b, &used).next?;
    all.into_iter().find(|t| t.task.id == id)
}

/// How a board was when it was last looked at, and when that was.
type Looked = HashMap<(String, String), (String, Instant)>;

/// Look at one board, and start one task if one can.
async fn pick(rt: &Arc<Runtime>, key: (String, String), looked: &mut Looked) -> Result<(), RpcError> {
    let (of, (owner, workspace), before) = (rt.clone(), key.clone(), looked.get(&key).cloned());
    let (now, next) = aside(move || {
        // As it is now: starting a task of another board can have taken long.
        let f = read(&of);
        let Some(board) = f.board(&owner, &workspace).filter(|b| b.on && b.paused.is_none()).cloned() else { return (None, None) };
        let all = of_board(&f, &owner, &workspace);
        let waits = |t: &Stored| match t.task.state {
            SharedTaskState::Open => t.card.place > 0,
            SharedTaskState::Claimed => t.card.ended.as_ref().is_some_and(|e| e.how == How::Again),
            SharedTaskState::Done => false,
        };
        if !all.iter().any(waits) {
            return (None, None);
        }
        let w = World::new(&of, &board.owner);
        // Files and use are looked at when something changed, and now and then.
        let now = all.iter().map(|t| format!("{} {} {:?};", t.task.id, t.card.place, w.stands(t).0)).collect::<String>() + &serde_json::to_string(&(&board, all.iter().map(|t| &t.task.files).collect::<Vec<_>>())).unwrap_or_default();
        if before.is_some_and(|(was, at)| was == now && at.elapsed() < LOOK_AGAIN) {
            return (None, None);
        }
        let next = first_of(&of, &w, &board, all);
        (Some(now), next.map(|t| (t, rules(&of, &workspace) != board.rules, board)))
    })
    .await?;
    if let Some(now) = now {
        looked.insert(key, (now, Instant::now()));
    }
    let Some((next, other, b)) = next else { return Ok(()) };
    if other {
        let why = "the settings or the trust of the project changed; look at them and turn it on again";
        let paused = change(rt, |f| {
            let now = board_in(f, &b.owner, &b.workspace);
            // A person can have looked at them just now.
            let same = now.on && now.paused.is_none() && now.rules == b.rules;
            if same {
                now.paused = Some(why.into());
            }
            Ok(same)
        })?;
        if paused {
            tell_paused(rt, &b.owner, &b.workspace, why);
        }
        return Ok(());
    }
    if next.card.taken {
        go_on(rt, &next).await;
        return Ok(());
    }
    let taken = change(rt, |f| {
        // A person can have turned it off or taken the task back just now.
        let Some(b) = f.board(&b.owner, &b.workspace).filter(|b| b.on && b.paused.is_none()).cloned() else { return Ok(None) };
        let Some(t) = f.tasks.iter_mut().find(|t| t.owner == b.owner && t.task.id == next.task.id && t.task.state == SharedTaskState::Open && t.card.place > 0) else { return Ok(None) };
        t.card = Card { taken: true, start: Some(crate::ids::new_id("start")), key: t.card.key.take(), ..Default::default() };
        (t.task.state, t.task.claimed_by) = (SharedTaskState::Claimed, Some(NAME.into()));
        Ok(Some((b, t.clone())))
    })?;
    if let Some((b, t)) = taken {
        begun(rt, &b, &t).await;
    }
    Ok(())
}

/// One pass over all boards.
async fn pass(rt: &Arc<Runtime>, looked: &mut Looked) {
    let f = read(rt);
    if f.boards.is_empty() {
        return;
    }
    settle(rt, &f).await;
    // Only this starts tasks, so what is half started was cut short.
    for s in f.tasks.iter().filter(|s| s.card.taken && !s.card.sent && s.card.problem.is_none() && s.task.state == SharedTaskState::Claimed) {
        if let Some(b) = read(rt).board(&s.owner, &s.task.workspace) {
            begun(rt, b, s).await;
        }
    }
    for b in f.boards.iter().filter(|b| b.on && b.paused.is_none()) {
        if let Err(e) = pick(rt, (b.owner.clone(), b.workspace.clone()), looked).await {
            tracing::warn!(workspace = %b.workspace, "the work board: {}", e.message);
        }
    }
}

/// Start tasks for as long as the service runs.
pub(crate) async fn run(weak: Weak<Runtime>) {
    let mut looked = Looked::new();
    loop {
        match weak.upgrade() {
            Some(rt) if rt.stopping.is_cancelled() => return,
            Some(rt) => pass(&rt, &mut looked).await,
            None => return,
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_touch_when_one_holds_the_other() {
        for (a, b, is) in [("src/a.rs", "src/a.rs", true), ("src", "src/a.rs", true), ("src/a.rs", "src", true), ("src", "srcs/a", false), ("docs", "src", false), ("", "src", true)] {
            assert_eq!(touch(a, b), is, "{a} {b}");
        }
    }
}
