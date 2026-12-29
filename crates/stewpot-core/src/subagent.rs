//! Subagents (SUB-1 to SUB-6): `core.agent` starts a subagent, a session of its own that works on
//! one task and returns its final answer to the parent.
//!
//! The subagent's policy is derived from the parent's and can never be looser
//! (SUB-2): it inherits the deny list, its mode is at most as permissive, and its
//! tools are a subset of the parent's. Depth and fan-out are limited (SUB-4).
//!
//! It is closed when it has answered, and can be gone on with: by its parent, whose answer it then
//! gives, or by the user, who has the answer to themselves (SUB-8). Its limits are worked out again each time.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{
    Budgets, CapabilityDecl, Effect, EventKind, Mode, Origin, ParentKind, ParentRef, Provenance, Scope, SessionId, TaskInfo, TaskKind, TaskState,
    ToolKind, ToolSpec, Usage,
};
use stewpot_policy as policy;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::agent::TurnOrigin;
use crate::copies::InCopy;
use crate::eventlog::EventMeta;
use crate::ids::{new_id, new_session_id, now};
use crate::runtime::Runtime;
use crate::session::{lock, mode_to_policy, open_session, IntoProtocol, OpenKind, Session, SessionMeta, TurnHandle};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Deepest nesting of subagents below a top-level session that a setting can allow (SUB-4). What walks up or down a tree
/// stops there.
pub const MAX_DEPTH: usize = 8;
/// How deep they may nest without a setting.
pub const USUAL_DEPTH: usize = 3;
/// How many of them a session may start while it is open, without a setting.
pub const USUAL: u32 = 16;

/// The `core.agent` tool.
pub struct AgentTool;

/// How deep a session is in a subagent tree: 0 for a top-level session.
pub fn depth(rt: &Runtime, meta: &SessionMeta) -> usize {
    // What a session starts has its parameters, so this holds below it too.
    let mut d = rt.cfg.depth.max(meta.params.depth as usize);
    let mut parent = meta.parent.clone();
    while let Some(p) = parent {
        if p.kind != ParentKind::Subagent || d > MAX_DEPTH + 1 {
            break;
        }
        d += 1;
        parent = rt.meta(&p.session_id).and_then(|m| m.parent);
    }
    d
}

fn stricter(a: Mode, b: Mode) -> Mode {
    if a.strictness() >= b.strictness() {
        a
    } else {
        b
    }
}

/// The shared scratchpads that a subagent is to have. Its parent names them, as it gets none by itself.
fn shared_asked(input: &Value) -> Result<Vec<String>, String> {
    let names: Vec<String> = match input.get("shared_scratch") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| "shared_scratch is a list of names")?,
        None => vec![],
    };
    crate::scratch::check_shared(&names).map(|()| names)
}

fn parse_mode(v: &Value) -> Option<Mode> {
    serde_json::from_value(v.clone()).ok()
}

/// A started subagent and what the parent needs to report on it.
struct Started {
    session: Arc<Session>,
    name: String,
    /// It has a copy of its own, about which the parent is told at the end.
    copy: Option<InCopy>,
    /// Until its work is known.
    coming: Option<Coming>,
}

/// Nobody else opens this subagent to have it work, as long as this is held.
struct Coming(Arc<Runtime>, SessionId);

impl Coming {
    fn new(rt: &Arc<Runtime>, id: &SessionId) -> Option<Coming> {
        lock(&rt.longrun.coming).insert(id.clone()).then(|| Coming(rt.clone(), id.clone()))
    }
}

impl Drop for Coming {
    fn drop(&mut self) {
        lock(&self.0.longrun.coming).remove(&self.1);
    }
}

// ------------------------------------------------------------------ limits

/// The sessions above a subagent, the nearest first.
fn above(rt: &Runtime, meta: &SessionMeta) -> Vec<SessionMeta> {
    let mut out: Vec<SessionMeta> = vec![];
    let mut parent = meta.parent.clone();
    while let Some(m) = parent.take().filter(|p| p.kind == ParentKind::Subagent && out.len() <= MAX_DEPTH).and_then(|p| rt.meta(&p.session_id)) {
        parent = m.parent.clone();
        out.push(m);
    }
    out
}

/// The modes of the sessions above a subagent, as they are now.
fn modes_above(rt: &Runtime, meta: &SessionMeta) -> Vec<Mode> {
    let now = |m: SessionMeta| rt.live(&m.session_id).map_or(m.mode, |s| lock(&s.live).policy.mode().into_protocol());
    above(rt, meta).into_iter().map(now).collect()
}

/// The strictest of them.
fn mode_above(rt: &Runtime, meta: &SessionMeta) -> Option<Mode> {
    modes_above(rt, meta).into_iter().reduce(stricter)
}

/// Whether a session may have this mode: a subagent none that is looser than those above it have (SUB-2).
pub(crate) fn may_have(rt: &Runtime, s: &Session, mode: Mode) -> Result<(), String> {
    let meta = lock(&s.meta).clone();
    match mode_above(rt, &meta) {
        Some(most) if stricter(most, mode) != mode => Err("a subagent may not do more than the session that started it: change the mode there first".into()),
        _ => Ok(()),
    }
}

/// Who has to answer a question need not be asked whether it may be asked. Deny rules and hooks still count.
pub(crate) fn may_ask(policy: &mut policy::Policy) {
    let _ = policy.add_allow(policy::Rule::new("subagents-may-ask", policy::Layer::Session, policy::Matcher::Tool(crate::leads::ASK.into())));
}

/// Give a subagent what its parent may do now, and no more (SUB-2).
fn limit(rt: &Runtime, parent: &Session, sub: &Session) {
    let (mut ppol, mut pdeny) = {
        let live = lock(&parent.live);
        (live.policy.clone(), live.deny_rules.clone())
    };
    // Before `live` is locked: whoever saves a session takes the two the other way round.
    let meta = lock(&sub.meta).clone();
    let (own_mode, most) = (meta.mode, mode_above(rt, &meta));
    let mode = most.map_or(own_mode, |m| stricter(m, own_mode));
    let mut live = lock(&sub.live);
    if sub.env.workspace != parent.env.workspace {
        // What the parent may do in its folder, the subagent may do in its copy of that.
        let (from, to) = (&parent.env.workspace, &sub.env.workspace);
        pdeny.extend(crate::copies::also(&pdeny, from, to));
        pdeny.iter().for_each(|r| ppol.add_deny(r.clone()));
        ppol = ppol.in_folder(crate::paths::to_policy_path(to), |r| crate::copies::instead(r, to, from));
    }
    let own: Vec<_> = live.deny_rules.iter().filter(|r| !pdeny.iter().any(|d| d.id == r.id)).cloned().collect();
    live.policy = ppol.derive_subagent(mode_to_policy(mode), own.clone());
    may_ask(&mut live.policy);
    crate::external_agents::may_ask(&sub.cfg, &meta, &mut live.policy);
    pdeny.extend(own);
    live.deny_rules = pdeny;
}

/// The subagents of a session and theirs, open or not, from the top down, with the rules it has now.
pub(crate) fn below(rt: &Runtime, id: &SessionId, now: &stewpot_protocol::SessionCreateParams) -> Vec<SessionMeta> {
    let mut all: Vec<_> = rt.all_meta().into_iter().filter(is_subagent).map(|m| (ids_above(rt, &m), m)).filter(|(above, _)| above.contains(id)).collect();
    all.sort_by_key(|(above, _)| above.len());
    let with = |(_, mut m): (_, SessionMeta)| {
        // One that works keeps what was denied when it began.
        let new: Vec<_> = now.deny.iter().filter(|r| !m.params.deny.contains(r)).cloned().collect();
        m.params.deny.extend(new);
        m.params.allow.clone_from(&now.allow);
        m
    };
    all.into_iter().map(with).collect()
}

/// The rules of a session changed. All below it get them too: what is written down, and what counts now.
pub(crate) async fn hold_below(rt: &Runtime, s: &Session, first: Vec<SessionMeta>) {
    let live = |m: &SessionMeta| {
        let Some(s) = rt.live(&m.session_id) else { return false };
        {
            let mut now = lock(&s.meta);
            (now.params.deny, now.params.allow) = (m.params.deny.clone(), m.params.allow.clone());
        }
        if let Some(parent) = m.parent.as_ref().and_then(|p| rt.live(&p.session_id)) {
            limit(rt, &parent, &s);
        }
        s.save_meta();
        true
    };
    if first.is_empty() {
        return;
    }
    // Those at work do not wait for anything.
    first.iter().for_each(|m| {
        live(m);
    });
    // Nobody opens or deletes one meanwhile. The rules can have changed again since, and then the last ones count.
    let _g = rt.open_lock.lock().await;
    let now = lock(&s.meta).params.clone();
    for m in below(rt, &s.id, &now).into_iter().filter(|m| !live(m)) {
        if let Err(e) = m.save(&*rt.store) {
            tracing::error!(session = %m.session_id, "a subagent could not be given the new rules: {e}");
        }
    }
}

/// A subagent was opened again. Its rules, mode and tools are not those it had, but what it may have now.
pub(crate) fn hold(rt: &Runtime, s: &Session) {
    let meta = lock(&s.meta).clone();
    let Some(p) = meta.parent.as_ref().filter(|p| p.kind == ParentKind::Subagent) else { return };
    match rt.live(&p.session_id) {
        Some(parent) => limit(rt, &parent, s),
        // It was opened with the rules of its parent's settings. Only the mode can have changed there.
        None => {
            may_ask(&mut lock(&s.live).policy);
            tighten(rt, s);
        }
    }
    // Servers and plugins bring their tools to every session.
    let had = meta.params.tools.unwrap_or_default();
    lock(&s.live).tools.retain(|n, _| had.iter().any(|t| crate::renamed::tool(t) == *n));
    let used = lock(&s.live).usage;
    // From before this was written down: then its parent was charged when it ended.
    lock(&s.meta).billed.get_or_insert(used);
    s.save_meta();
    // What it did before a crash, perhaps.
    charge(rt, s);
}

fn tighten(rt: &Runtime, s: &Session) {
    let now = lock(&s.live).policy.mode().into_protocol();
    let meta = lock(&s.meta).clone();
    let theirs = modes_above(rt, &meta);
    // Without any, what is above it is gone, and what held last still does.
    if !theirs.is_empty() {
        lock(&s.live).policy.hold_to_only(theirs.iter().map(|m| mode_to_policy(*m)));
    }
    if let Some(most) = theirs.into_iter().reduce(stricter).filter(|m| stricter(*m, now) != now) {
        if let Err(e) = s.set_mode(most, Origin::Config, None) {
            tracing::error!(session = %s.id, "could not hold a subagent to the mode of its parent: {}", e.message);
        }
    }
}

/// The mode of a session changed: what is open below it follows at once.
pub(crate) fn mode_changed(rt: &Runtime, s: &Session) {
    let open: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    for sub in open {
        let meta = lock(&sub.meta).clone();
        if above(rt, &meta).iter().any(|m| m.session_id == s.id) {
            tighten(rt, &sub);
        }
    }
}

/// Before the user has a subagent do more: what holds above it holds here too.
pub(crate) fn may_start(rt: &Runtime, s: &Session) -> Result<(), String> {
    tighten(rt, s);
    // Another process may have written some down.
    lock(&rt.longrun.owed).read = None;
    match over_shared(rt, s) {
        Some((LEADS_TOKENS | LEADS_COST, ..)) => Err("the budget of the session that started this subagent is used up".into()),
        _ => Ok(()),
    }
}

/// What is known of sessions that are not open here, so that a step need not read all of them. Its lock is taken
/// before those of sessions, never while one of these is held.
#[derive(Default)]
pub(crate) struct Owed {
    read: Option<Instant>,
    /// What subagents used and nobody was charged with yet, with the sessions above each.
    owes: HashMap<SessionId, (Vec<SessionId>, Owes)>,
    /// What the ones above used themselves.
    own: HashMap<SessionId, Usage>,
}

enum Owes {
    Known(Usage),
    /// It was not closed in order, so only its log says what it used. This much was charged, and this much written
    /// down before. Logs can be long: one is read only for somebody above it who has a budget.
    More(Usage, Option<Usage>),
}

/// Other processes can have sessions work as well, so it is read again after this time.
const OWED_FOR: Duration = Duration::from_secs(10);

impl Owed {
    fn fresh(&mut self, rt: &Runtime) {
        if self.read.is_some_and(|t| t.elapsed() < OWED_FOR) {
            return;
        }
        let owes = |m: &SessionMeta| if m.closed { m.owes.map(Owes::Known) } else { m.billed.map(|b| Owes::More(b, m.owes)) };
        let subagents = rt.all_meta().into_iter().filter(is_subagent);
        self.owes = subagents.filter_map(|m| owes(&m).map(|o| (m.session_id.clone(), (ids_above(rt, &m), o)))).collect();
        self.own.clear();
        self.read = Some(Instant::now());
    }
}

fn is_subagent(m: &SessionMeta) -> bool {
    m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent)
}

fn ids_above(rt: &Runtime, meta: &SessionMeta) -> Vec<SessionId> {
    above(rt, meta).into_iter().map(|m| m.session_id).collect()
}

/// What a log says that was not charged. One that cannot be read says nothing, and what was written down stays.
fn unpaid(rt: &Runtime, id: &SessionId, billed: &Usage, written: Option<Usage>) -> Option<Usage> {
    match rt.events(id) {
        Ok(_) => Some(less(&crate::agents::usage_of(rt, id), billed)),
        Err(_) => written,
    }
}

/// One that is not open is about to be closed, perhaps after a crash: only its log says what it used.
pub(crate) fn write_down(rt: &Runtime, m: &mut SessionMeta) {
    if let Some(billed) = m.billed.filter(|_| !m.closed && is_subagent(m)) {
        m.owes = unpaid(rt, &m.session_id, &billed, m.owes).filter(|o| o.total_tokens() > 0);
    }
}

/// A session was closed. What is known of it from an earlier time is no longer true.
pub(crate) fn closed(rt: &Runtime, m: &SessionMeta) {
    note_owed(rt, m);
    lock(&rt.longrun.owed).own.remove(&m.session_id);
}

/// Its description was saved: keep what is known of what it owes the same.
fn note_owed(rt: &Runtime, meta: &SessionMeta) {
    let of = meta.owes.map(|o| (ids_above(rt, meta), o));
    let mut all = lock(&rt.longrun.owed);
    match of {
        Some(o) => all.owes.insert(meta.session_id.clone(), (o.0, Owes::Known(o.1))),
        None => all.owes.remove(&meta.session_id),
    };
}

/// What a session used, with all that is below it and was not charged to anybody yet: of subagents that are open,
/// whoever has them work, and of those that are not.
fn with_all_below(rt: &Runtime, id: &SessionId) -> Usage {
    let live = rt.live(id).map(|s| lock(&s.live).usage);
    let open: Vec<Arc<Session>> = lock(&rt.sessions).values().cloned().collect();
    let mut used = Usage::default();
    for s in open.iter().filter(|s| s.id != *id) {
        let Some(meta) = Some(lock(&s.meta)).filter(|m| is_subagent(m)).map(|m| m.clone()) else { continue };
        if ids_above(rt, &meta).contains(id) {
            used.add(&less(&lock(&s.live).usage, &meta.billed.unwrap_or_default()));
        }
    }
    let mut known = lock(&rt.longrun.owed);
    known.fresh(rt);
    used.add(&live.unwrap_or_else(|| *known.own.entry(id.clone()).or_insert_with(|| crate::agents::usage_of(rt, id))));
    for (sub, (above, owes)) in &mut known.owes {
        if above.contains(id) && !open.iter().any(|s| s.id == *sub) {
            if let Owes::More(billed, written) = owes {
                *owes = Owes::Known(unpaid(rt, sub, billed, *written).unwrap_or_default());
            }
            if let Owes::Known(o) = owes {
                used.add(o);
            }
        }
    }
    used
}

const LEADS_TOKENS: &str = "lead agent's tokens";
const LEADS_COST: &str = "lead agent's cost";

/// The budget of this session, or of one above it, that is used up by it and all below it together, though perhaps by
/// none of them alone.
pub(crate) fn over_shared(rt: &Runtime, s: &Session) -> Option<(&'static str, f64, f64)> {
    let meta = lock(&s.meta).clone();
    let all = above(rt, &meta);
    std::iter::once(meta).chain(all).enumerate().find_map(|(n, m)| {
        let b = &m.params.budgets;
        if b.max_tokens.is_none() && b.max_cost_usd.is_none() {
            return None;
        }
        let (tokens, cost) = if n == 0 { ("tokens", "cost") } else { (LEADS_TOKENS, LEADS_COST) };
        let used = with_all_below(rt, &m.session_id);
        let over = b.max_tokens.filter(|max| used.total_tokens() >= *max).map(|max| (tokens, max as f64, used.total_tokens() as f64));
        over.or_else(|| b.max_cost_usd.zip(used.cost_usd).filter(|(max, c)| c >= max).map(|(max, c)| (cost, max, c)))
    })
}

/// The budget of a subagent: at most what its parent has, and of tokens and cost what is left there now.
/// `had` is what it used before, which its parent was charged for already, and `age` how many seconds it exists.
fn budgets_below(rt: &Runtime, parent: &Session, mut own: Budgets, had: &Usage, age: u64) -> Result<Budgets, String> {
    let mut left = lock(&parent.meta).params.budgets.clone();
    let used = with_all_below(rt, &parent.id);
    left.max_tokens = left.max_tokens.map(|m| m.saturating_sub(used.total_tokens()));
    // It ends with its lead agent, and its own time counts from when it was created. Its lead agent closes it.
    left.max_age_secs = parent.age_left().map(|(t, _)| t.as_secs().saturating_add(age));
    left.max_idle_secs = None;
    left.max_cost_usd = left.max_cost_usd.map(|m| (m - used.cost_usd.unwrap_or(0.0)).max(0.0));
    if left.max_tokens == Some(0) || left.max_cost_usd == Some(0.0) {
        return Err("The budget of this session is used up, so no subagent can work.".into());
    }
    left.max_tokens = left.max_tokens.map(|m| m.saturating_add(had.total_tokens()));
    left.max_cost_usd = left.max_cost_usd.map(|m| m + had.cost_usd.unwrap_or(0.0));
    own.tighten(&left);
    Ok(own)
}

/// What a call says about the budget of the subagent it starts.
fn asked_budgets(input: &Value) -> Result<Budgets, String> {
    let Some(b) = input.get("budgets").filter(|b| !b.is_null()) else { return Ok(Budgets::default()) };
    let known = ["max_tokens", "max_cost_usd", "max_wall_secs", "max_steps_per_turn"];
    let fits = b.as_object().is_some_and(|o| o.iter().all(|(k, v)| known.contains(&k.as_str()) && v.as_f64().is_some_and(|v| v > 0.0)));
    let read = serde_json::from_value(b.clone()).ok().filter(|_| fits);
    read.ok_or_else(|| format!("budgets takes numbers above 0 for {}", known.join(", ")))
}

fn less(all: &Usage, before: &Usage) -> Usage {
    Usage {
        input_tokens: all.input_tokens.saturating_sub(before.input_tokens),
        output_tokens: all.output_tokens.saturating_sub(before.output_tokens),
        cache_read_tokens: all.cache_read_tokens.saturating_sub(before.cache_read_tokens),
        cache_write_tokens: all.cache_write_tokens.saturating_sub(before.cache_write_tokens),
        cost_usd: all.cost_usd.map(|c| (c - before.cost_usd.unwrap_or(0.0)).max(0.0)),
    }
}

/// A subagent's use counts toward its parent's budget, once.
fn bill(rt: &Runtime, parent: &Session, sub: &Session, meta: EventMeta) {
    let used = lock(&sub.live).usage;
    let spent = {
        let mut m = lock(&sub.meta);
        m.owes = None;
        less(&used, &m.billed.replace(used).unwrap_or_default())
    };
    // First, so that a crash does not charge it twice.
    sub.save_meta();
    let now = lock(&sub.meta).clone();
    note_owed(rt, &now);
    add_use(parent, &sub.id, spent, meta);
}

fn add_use(parent: &Session, sub: &SessionId, spent: Usage, meta: EventMeta) {
    if spent.total_tokens() == 0 {
        return;
    }
    let total = {
        let mut live = lock(&parent.live);
        live.usage.add(&spent);
        live.usage
    };
    parent.emit(EventKind::UsageUpdated { call: spent, total, cache_broken: false, model_call: None, subagent: Some(sub.clone()) }, meta);
}

/// Charge what a subagent did for the user. Its parent may not be open: then it is written down, counts
/// toward the budget all the same, and is charged when the parent opens.
pub(crate) fn charge(rt: &Runtime, s: &Session) {
    // What it does for its parent is charged at the end of that.
    if working(rt, &s.id).is_some() {
        return;
    }
    let Some(parent) = lock(&s.meta).parent.clone().filter(|p| p.kind == ParentKind::Subagent) else { return };
    if let Some(parent) = rt.live(&parent.session_id) {
        return bill(rt, &parent, s, EventMeta::default());
    }
    let used = lock(&s.live).usage;
    {
        let mut m = lock(&s.meta);
        m.owes = Some(less(&used, &m.billed.unwrap_or_default())).filter(|o| o.total_tokens() > 0);
    }
    s.save_meta();
    let now = lock(&s.meta).clone();
    note_owed(rt, &now);
}

/// A session is open again: charge it with what its subagents used meanwhile.
pub(crate) fn collect(rt: &Runtime, s: &Session) {
    let mut any = false;
    for mut m in rt.all_meta() {
        if !m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent && p.session_id == s.id) {
            continue;
        }
        let Some(owes) = m.owes.take() else { continue };
        any = true;
        if let Some(sub) = rt.live(&m.session_id) {
            bill(rt, s, &sub, EventMeta::default());
            continue;
        }
        m.billed.get_or_insert_default().add(&owes);
        match m.save(&*rt.store) {
            Ok(_) => {
                note_owed(rt, &m);
                add_use(s, &m.session_id, owes, EventMeta::default());
            }
            Err(e) => tracing::error!(session = %m.session_id, "could not write down what a subagent was charged for: {e}"),
        }
    }
    if any {
        charge(rt, s);
    }
}

/// A turn is about to end. What the user had a subagent do is charged like all it does, and questions
/// that this session was asked and did not answer are left to the user.
pub(crate) fn turn_over(rt: &Runtime, s: &Session) {
    charge(rt, s);
    let of_mine: Vec<Arc<Work>> = lock(&rt.longrun.working).values().filter(|w| w.parent == s.id).cloned().collect();
    for w in of_mine {
        let asks = w.now.borrow().asks.clone();
        if let Some(sub) = rt.live(&w.id) {
            asks.iter().filter(|a| a.told).for_each(|a| crate::questions::left_to_user(&sub, &a.request));
        }
    }
}

// ------------------------------------------------------------------ work

/// Something a session gave to a subagent to do, until that has answered.
pub(crate) struct Work {
    /// The subagent.
    pub(crate) id: SessionId,
    pub(crate) name: String,
    pub(crate) parent: SessionId,
    /// The parent takes questions while it lasts.
    pub(crate) leads: bool,
    /// The parent's call waits for the answer, instead of hearing of it later.
    pub(crate) waits: bool,
    cancel: CancellationToken,
    now: watch::Sender<Now>,
}

#[derive(Clone, Default)]
struct Now {
    /// A call of the parent waits for what comes.
    followed: bool,
    /// The background task it is, once no call waited for it.
    task: Option<String>,
    asks: Vec<Asked>,
    over: Option<(bool, String)>,
    /// Stewpot stops, and it goes on when it runs again. There is no result to tell the parent of.
    goes_on: bool,
}

#[derive(Clone)]
struct Asked {
    request: String,
    /// What the parent is told.
    text: String,
    told: bool,
}

/// What a parent hears from a subagent.
pub(crate) enum News {
    /// Whether it finished, and its answer.
    Over(bool, String),
    /// Questions, and the task that it is now, as nobody waits for it meanwhile.
    Asks(String, String),
}

/// The work a subagent does for its parent, if it does any.
pub(crate) fn working(rt: &Runtime, id: &SessionId) -> Option<Arc<Work>> {
    lock(&rt.longrun.working).get(id).cloned()
}

/// The work of a subagent of `parent` that asked this.
pub(crate) fn asked_by(rt: &Runtime, parent: &SessionId, request: &str) -> Option<Arc<Work>> {
    lock(&rt.longrun.working).values().find(|w| w.parent == *parent && w.now.borrow().asks.iter().any(|a| a.request == request)).cloned()
}

/// The session that does a background task.
pub(crate) fn of_task(rt: &Runtime, task_id: &str) -> Option<SessionId> {
    lock(&rt.longrun.working).values().find(|w| w.now.borrow().task.as_deref() == Some(task_id)).map(|w| w.id.clone())
}

impl Work {
    fn title(&self) -> String {
        format!("subagent {}", self.name)
    }

    /// Tell the parent about a question: in the call that waits, or as it hears of background tasks.
    pub(crate) fn ask(&self, rt: &Arc<Runtime>, parent: &Arc<Session>, request: &str, text: String) {
        let mut followed = false;
        self.now.send_modify(|n| {
            followed = n.followed;
            n.asks.push(Asked { request: request.into(), text: text.clone(), told: !followed });
        });
        if !followed {
            parent.queue(text, Provenance::Tool, None);
            crate::extras::wake(rt, parent, format!("question:{request}"), "[Stewpot: a subagent has a question. It is shown below.]".into());
        }
    }

    fn over(&self, rt: &Arc<Runtime>, parent: &Arc<Session>, ok: bool, summary: String) {
        lock(&rt.longrun.working).retain(|_, w| !std::ptr::eq(&**w, self));
        let (mut task, mut quiet) = (None, false);
        self.now.send_modify(|n| {
            n.over = Some((ok, summary.clone()));
            (task, quiet) = (n.task.take(), n.followed || n.goes_on);
        });
        let Some(task_id) = task else { return };
        let state = match (self.cancel.is_cancelled(), ok) {
            (true, _) => TaskState::Cancelled,
            (_, true) => TaskState::Completed,
            _ => TaskState::Failed,
        };
        let short: String = summary.chars().take(200).collect();
        let info = TaskInfo { task_id: task_id.clone(), kind: TaskKind::Subagent, state, title: self.title(), progress: None, doing: None, result_ref: None, summary: Some(short), at_server: None };
        if quiet {
            lock(&rt.longrun.tasks).remove(&task_id);
            crate::tasks::update(rt, parent, info);
        } else {
            crate::tasks::finish(rt, parent, info, format!("Background subagent task {task_id} (session {}) finished:\n{summary}", self.id.0));
        }
    }
}

/// Whether a session has the tool to answer its subagents.
pub(crate) fn may_answer(s: &Session) -> bool {
    crate::external_agents::name_in(&lock(&s.meta).model).is_none() && lock(&s.live).tools.contains_key(crate::leads::ANSWER)
}

/// Have a subagent do a task. `call` is the call that gave it, unless it runs in the background.
fn begin(rt: &Arc<Runtime>, parent: &Arc<Session>, sub: Started, task: String, call: Option<EventMeta>, leads: bool) -> Arc<Work> {
    let first = (task, TurnOrigin::caused(Provenance::OtherSession, format!("session:{}", parent.id)));
    work_on(rt, parent, sub, first, vec![], call, leads)
}

/// The same for a turn that begins in another way, with what goes on `below` it.
fn work_on(rt: &Arc<Runtime>, parent: &Arc<Session>, mut sub: Started, first: (String, TurnOrigin), below: Vec<Back>, call: Option<EventMeta>, leads: bool) -> Arc<Work> {
    let cancel = CancellationToken::new();
    let work = Arc::new(Work {
        id: sub.session.id.clone(),
        name: sub.name.clone(),
        parent: parent.id.clone(),
        leads,
        waits: call.is_some(),
        cancel: cancel.clone(),
        now: watch::Sender::new(Now { followed: call.is_some(), ..Default::default() }),
    });
    if call.is_none() {
        let id = crate::tasks::register(rt, parent, TaskKind::Subagent, work.title(), cancel.clone());
        work.now.send_modify(|n| n.task = Some(id));
    }
    // Of two calls at once for the same one, the first has it. The other hears that it is busy.
    lock(&rt.longrun.working).entry(work.id.clone()).or_insert_with(|| work.clone());
    sub.coming = None;
    // In its own task, so an interrupt of the parent still lets the subagent stop cleanly, report and close.
    let (rt, above, w) = (rt.clone(), parent.clone(), work.clone());
    let told = tokio::spawn(async move {
        let (rt2, parent2, w2) = (rt.clone(), above.clone(), w.clone());
        let done = tokio::spawn(async move { run(&rt2, &parent2, &sub, first, below, &w2, call.unwrap_or_default()).await }).await;
        let (ok, summary) = done.unwrap_or_else(|e| (false, format!("The subagent failed: {e}")));
        w.over(&rt, &above, ok, summary);
    });
    parent.works_below();
    lock(&parent.below).push(told);
    work
}

/// The work of a subagent is over when that of its own ones is: were it to end first, they would end with it. It holds
/// its turn until all are over, or there is something for it to read.
async fn wait_below(rt: &Runtime, c: &Session, cancel: &CancellationToken) {
    if c.waits_for_work() {
        // Its last turn may have ended, and its work has not.
        let mut m = lock(&c.meta);
        (m.unfinished, m.crashes) = (rt.cfg.service, 0);
        drop(m);
        c.save_meta();
    }
    while c.waits_for_work() && !lock(&c.inbox).iter().any(|i| i.lasting()) {
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            _ = cancel.cancelled() => return,
            _ = rt.stopping.cancelled() => return,
        }
    }
}

/// Stops the work when the call that waits for it is cut off.
struct Following<'a>(Option<&'a Work>);

impl Drop for Following<'_> {
    fn drop(&mut self) {
        if let Some(w) = self.0 {
            w.cancel.cancel();
        }
    }
}

/// Wait in a call of the parent until the subagent is done, or has a question for the parent.
pub(crate) async fn follow(rt: &Arc<Runtime>, parent: &Arc<Session>, work: &Work) -> News {
    let mut changes = work.now.subscribe();
    let mut following = Following(Some(work));
    work.now.send_if_modified(|n| {
        n.followed = true;
        false
    });
    loop {
        changes.borrow_and_update();
        let mut news = None;
        work.now.send_if_modified(|n| {
            if let Some((ok, summary)) = &n.over {
                news = Some(News::Over(*ok, summary.clone()));
                return false;
            }
            let new: Vec<String> = n.asks.iter_mut().filter_map(|a| (!std::mem::replace(&mut a.told, true)).then(|| a.text.clone())).collect();
            if !new.is_empty() {
                // Nobody waits for it until the parent answers, so it is a background task meanwhile.
                n.followed = false;
                let task = n.task.get_or_insert_with(|| crate::tasks::register(rt, parent, TaskKind::Subagent, work.title(), work.cancel.clone()));
                news = Some(News::Asks(new.join("\n\n"), task.clone()));
            }
            false
        });
        if let Some(news) = news {
            following.0 = None;
            return news;
        }
        if changes.changed().await.is_err() {
            return News::Over(false, "The subagent failed.".into());
        }
    }
}

/// What a call says that waited for a subagent.
pub(crate) fn told(work: &Work, news: News) -> ToolResult {
    match news {
        News::Over(ok, summary) => ToolResult { output: format!("Subagent {} (session {}) {}:\n{summary}", work.name, work.id.0, if ok { "finished" } else { "stopped" }), is_error: !ok, ..Default::default() },
        News::Asks(text, task) => ToolResult { output: text, task_id: Some(task), ..Default::default() },
    }
}

/// Whether a subagent works in an own copy: the call decides, then its configuration (SUB-5).
pub(crate) fn wants_copy(s: &Session, input: &Value) -> bool {
    let def = input["agent"].as_str().and_then(|a| s.cfg.agents.get(a));
    // Nobody sees what an external agent does before it happens, so only the user lets it work in the
    // project itself (ADP-12).
    let external = def.and_then(|d| d.model.as_deref()).and_then(crate::external_agents::name_in).and_then(|n| s.cfg.external_agents.agents.get(n));
    // What one that is external starts works beside it, and it could change the files under its hands.
    if external.is_some_and(|a| a.own_copy) || crate::external_agents::name_in(&lock(&s.meta).model).is_some() {
        return true;
    }
    let configured = || def.is_some_and(|a| a.own_copy);
    input["own_copy"].as_bool().unwrap_or_else(configured)
}

/// Where a new copy of the folder that `s` works in goes.
pub(crate) fn new_copy(rt: &Runtime, s: &Session) -> InCopy {
    rt.copies.place(&s.env.workspace, lock(&s.meta).copy.as_ref())
}

/// `shared`: a copy that several subagents work in, one after the other.
async fn start(rt: &Arc<Runtime>, parent: &Arc<Session>, input: &Value, shared: Option<&InCopy>) -> Result<Started, String> {
    let pmeta = lock(&parent.meta).clone();
    let (most, deepest) = parent.cfg.subagent_limits();
    if depth(rt, &pmeta) >= deepest {
        return Err(format!("Subagents may nest at most {deepest} deep; do this task yourself."));
    }
    let agent = input.get("agent").and_then(Value::as_str).filter(|a| !a.is_empty());
    let def = match agent {
        Some(a) => Some(parent.cfg.agents.get(a).cloned().ok_or_else(|| {
            let known: Vec<&str> = parent.cfg.agents.keys().map(String::as_str).collect();
            format!("No subagent named {a}. Configured: {}.", if known.is_empty() { "none".to_string() } else { known.join(", ") })
        })?),
        None => None,
    };
    let mut budgets = def.as_ref().map(|d| d.budgets.clone()).unwrap_or_default();
    budgets.tighten(&asked_budgets(input)?);
    let budgets = budgets_below(rt, parent, budgets, &Usage::default(), 0)?;
    {
        let mut started = lock(&rt.longrun.subagents);
        let n = started.entry(parent.id.clone()).or_insert(0);
        if u64::from(*n) >= most {
            return Err(format!("This session has already started {most} subagents."));
        }
        *n += 1;
    }

    let (pmode, ptools) = {
        let live = lock(&parent.live);
        let tools: Vec<(String, ToolSpec)> = live.tools.iter().map(|(n, t)| (n.clone(), t.spec())).collect();
        (live.policy.mode().into_protocol(), tools)
    };
    // Mode: never looser than the parent's (SUB-2).
    let mut mode = pmode;
    for m in [def.as_ref().and_then(|d| d.mode), input.get("mode").and_then(parse_mode)].into_iter().flatten() {
        mode = stricter(mode, m);
    }
    // Tools: a subset of the parent's; client tools stay with the parent's client.
    let mut allowed: Vec<String> = ptools
        .iter()
        .filter(|(_, spec)| spec.kind != ToolKind::Client)
        .filter(|(name, spec)| match &def {
            Some(d) if d.tools.is_empty() => spec.capabilities.effect == Effect::ReadOnly,
            Some(d) => d.tools.iter().any(|t| t == name || t == "*"),
            None => true,
        })
        .map(|(n, _)| n.clone())
        .collect();
    // Its parent has no such tool. A list in the configuration is kept to.
    if def.as_ref().is_none_or(|d| d.tools.is_empty() || d.tools.iter().any(|t| t == "*" || t == crate::leads::ASK)) {
        allowed.push(crate::leads::ASK.into());
    }
    let model = def.as_ref().and_then(|d| d.model.clone()).unwrap_or_else(|| pmeta.model.clone());
    let name = agent.unwrap_or("subagent").to_string();

    let mut params = pmeta.params.clone();
    params.name = None;
    params.idempotency_key = None;
    params.budgets = budgets;
    let own = (shared.is_none() && wants_copy(parent, input)).then(|| new_copy(rt, parent));
    let place = own.as_ref().or(shared).cloned();
    params.own_copy = Some(place.is_some());
    // The user gave them to the parent, not to what it starts.
    params.credentials = vec![];
    params.shared_scratch = shared_asked(input)?;
    if let Some(n) = params.shared_scratch.iter().find(|n| !pmeta.params.shared_scratch.contains(n)) {
        return Err(format!("You have no shared scratchpad {n}, so you cannot give it to a subagent."));
    }
    params.tools = Some(allowed.clone());
    params.mode = Some(mode);
    params.model = Some(model.clone());
    params.agent = Some(name.clone());
    params.after_untrusted = Some(parent.cfg.after_untrusted);
    params.system_prompt = def.as_ref().map(|d| d.prompt.clone()).filter(|p| !p.trim().is_empty()).or_else(|| {
        Some("You are a subagent working on one task for another agent. Do the task, then reply with a short, complete \
              summary of the result; that reply is all the other agent will see."
            .into())
    });
    let meta = SessionMeta {
        by_plugin: None,
        session_id: new_session_id(),
        owner: pmeta.owner.clone(),
        name: None,
        agent: Some(name.clone()),
        workspace: pmeta.workspace.clone(),
        created_at: now(),
        model,
        mode,
        parent: Some(ParentRef { session_id: parent.id.clone(), seq: None, kind: ParentKind::Subagent }),
        params,
        session_approved: vec![],
        client_tools: vec![],
        client_hooks: vec![],
        closed: false,
        scratch: None,
        unfinished: false,
        goes_on: false,
        answerable: false,
        crashes: 0,
        last_seq: 0,
        // Without an own one, it works where its parent does.
        copy: place.clone().or(pmeta.copy),
        replay: None,
        untrusted: vec![],
        external_agent: None,
        title: None,
        active_at: None,
        unseen: None,
        copied: None,
        billed: Some(Usage::default()),
        attempt: None,
        owes: None,
        kept_closed: false,
        asked_at: None,
        settings_seen: None,
        new_prompt: false,
    };
    let failed = |e: String| format!("Could not start the subagent: {e}");
    let prepared = crate::copies::prepare(rt, &meta).await.map_err(failed)?;
    let sub = {
        let _g = rt.open_lock.lock().await;
        open_session(rt, meta, OpenKind::Create, None).await.map_err(|e| failed(e.message))?
    };
    prepared.taken();
    limit(rt, parent, &sub);
    lock(&sub.live).tools.retain(|n, _| allowed.contains(n));
    sub.emit(
        EventKind::ConfigChanged { what: format!("subagent policy derived from {}; tools: {}", parent.id, allowed.join(", ")), origin: stewpot_protocol::Origin::Config },
        EventMeta::default(),
    );
    // Its task is written by a session that has read untrusted content, and so may be what that text wants.
    sub.inherit(parent);
    sub.save_meta();
    crate::untrusted::enter(rt, &sub);
    Ok(Started { session: sub, name, copy: own, coming: None })
}

/// The subagents of a session that a stop of Stewpot cut short.
fn cut_short(rt: &Runtime, id: &SessionId) -> Vec<SessionMeta> {
    let of_it = |m: &SessionMeta| is_cut_short(m) && m.parent.as_ref().is_some_and(|p| p.session_id == *id);
    rt.all_meta().into_iter().filter(of_it).collect()
}

fn is_cut_short(m: &SessionMeta) -> bool {
    m.unfinished && !m.closed && is_subagent(m)
}

/// Whether a session that was cut short waits for an answer of the user, or one below it does or goes on anyway.
fn waits_for_user(rt: &Runtime, id: &SessionId) -> bool {
    let calls = crate::context::waiting_calls(&rt.events(id).unwrap_or_default());
    calls.iter().any(|c| c.waiting) || cut_short(rt, id).iter().any(|m| m.goes_on || waits_for_user(rt, &m.session_id))
}

/// Whether a restart goes on with this subagent: it waits for the user, or its parent counts on it since the last one.
pub(crate) fn goes_on(rt: &Runtime, m: &SessionMeta) -> bool {
    is_cut_short(m) && (m.goes_on || waits_for_user(rt, &m.session_id))
}

/// A subagent that goes on after a restart, open and not at work yet, with those below it.
pub(crate) struct Back {
    sub: Started,
    first: (String, TurnOrigin),
    below: Vec<Back>,
    /// The user had it do something last. The end of that is not for its parent.
    by_user: bool,
}

/// Stewpot runs again. Open the subagents that go on, from the top down: those that waited for the user, as background
/// tasks of the session that started them, since the call that waited for them is over. Others are left alone,
/// and that session starts new ones if it still needs them. None works before `let_work`, because one that is
/// done or has a question must not wake a session above it that does not have its own turn yet.
pub(crate) async fn reopen(rt: &Arc<Runtime>, parent: &Arc<Session>) -> Vec<Back> {
    let mut all = vec![];
    let client = crate::extras::system_client(&lock(&parent.meta).owner.clone(), DONE, vec![Scope::SendTurns]);
    for m in cut_short(rt, &parent.id).into_iter().filter(|m| goes_on(rt, m)) {
        let what = format!("Subagent {} (session {})", m.agent.as_deref().unwrap_or("subagent"), m.session_id);
        let dangerous = lock(&parent.live).policy.mode() == stewpot_policy::Mode::Dangerous;
        let tell = |why: String| parent.queue(format!("[Stewpot restarted. {what} {why}]"), Provenance::Tool, None);
        let Some(mut back) = again(rt, &client, m, dangerous, &tell).await else { continue };
        *lock(&rt.longrun.subagents).entry(parent.id.clone()).or_insert(0) += 1;
        if !back.by_user {
            parent.queue_passing(format!("[Stewpot restarted. {what} was not done, and goes on as a background task. You hear its answer when it has one, so do not give its work to another.]"), Provenance::System);
        }
        let theirs = lock(&parent.meta).copy.clone().map(|c| c.id);
        back.sub.copy = lock(&back.sub.session.meta).copy.clone().filter(|c| Some(&c.id) != theirs.as_ref());
        all.push(back);
    }
    all
}

/// Open one that goes on, and those below it that do. `tell` is given why it does not.
async fn again(rt: &Arc<Runtime>, client: &crate::ClientCtx, m: SessionMeta, dangerous: bool, tell: &(dyn Fn(String) + Send + Sync)) -> Option<Back> {
    let (id, name) = (m.session_id.clone(), m.agent.clone().unwrap_or_else(|| "subagent".into()));
    let coming = Coming::new(rt, &id)?;
    // It may have ended since it was looked up.
    let m = rt.meta(&id).filter(|m| goes_on(rt, m))?;
    // Started since Stewpot runs again.
    if working(rt, &id).is_some() || rt.live(&id).is_some_and(|s| lock(&s.turn).is_some()) {
        return None;
    }
    let sub = match crate::dispatch::resume_inner(rt, client, m, dangerous).await {
        Ok(s) => s,
        Err(e) if e.message == crate::session::ELSEWHERE => {
            tell("is open in another process, where the user can go on with it. You do not hear of it by itself.".into());
            return None;
        }
        Err(e) => {
            tracing::error!(session = %id, "a subagent does not go on after the restart: {}", e.message);
            end(rt, client, &id).await;
            tell(format!("does not go on: {}", e.message));
            return None;
        }
    };
    tighten(rt, &sub);
    let crashes = {
        let mut m = lock(&sub.meta);
        m.crashes += 1;
        m.unfinished = m.crashes < crate::schedule::MAX_CRASHES;
        m.goes_on = true;
        m.crashes
    };
    sub.save_meta();
    if crashes >= crate::schedule::MAX_CRASHES {
        tracing::error!(session = %id, "a subagent is given up on after {crashes} crashes");
        end(rt, client, &id).await;
        tell(format!("does not go on: Stewpot stopped {crashes} times in a row while it worked."));
        return None;
    }
    let below = Box::pin(reopen(rt, &sub)).await;
    let events = sub.log.read_from(1).unwrap_or_default();
    let first = match crate::context::waiting_calls(&events).iter().any(|c| c.waiting) {
        true => (String::new(), TurnOrigin::caused(Provenance::System, crate::context::WAITED.into())),
        false => (crate::schedule::GO_ON.into(), TurnOrigin::caused(Provenance::System, "restart".into())),
    };
    Some(Back { by_user: is_by_user(&events), sub: Started { session: sub, name, copy: None, coming: Some(coming) }, first, below })
}

/// Whether the user had a subagent do what it did last, and not whoever started it. What woke it since then, such as a
/// restart or the end of a command, belongs to that.
fn is_by_user(events: &[stewpot_protocol::Event]) -> bool {
    let last = events.iter().rfind(|e| matches!(e.kind, EventKind::TurnStarted { .. }) && e.provenance != Provenance::System);
    last.is_some_and(|e| e.provenance == Provenance::User)
}

/// One that goes on although the session that started it is closed: for the user, if they had it work. Otherwise nobody
/// waits for it.
pub(crate) async fn go_on_alone(rt: &Arc<Runtime>, m: SessionMeta) {
    let client = crate::extras::system_client(&m.owner, DONE, vec![Scope::SendTurns]);
    // It may have ended since it was looked up.
    let Some(m) = rt.meta(&m.session_id).filter(|m| goes_on(rt, m)) else { return };
    if !is_by_user(&rt.events(&m.session_id).unwrap_or_default()) {
        return end(rt, &client, &m.session_id).await;
    }
    if let Some(b) = again(rt, &client, m, false, &|_| ()).await {
        by_itself(rt, b);
    }
}

/// Let one work for the user, and those below it for that one.
fn by_itself(rt: &Arc<Runtime>, b: Back) {
    crate::extras::wake(rt, &b.sub.session, b.first.1.cause.unwrap_or_default(), b.first.0);
    let_work(rt, &b.sub.session, b.below);
}

/// Close a subagent that does not go on, and before it all below it, which nobody would open again. What the user had
/// one of those do goes on.
async fn end(rt: &Arc<Runtime>, client: &crate::ClientCtx, id: &SessionId) {
    let all = rt.all_meta();
    let ids = crate::dispatch::with_subagents(&all, id);
    let mut stay = std::collections::HashSet::new();
    let mut theirs = vec![];
    // From the top down, so one below another of them goes on with that one.
    for id in ids.iter().skip(1) {
        let Some(m) = all.iter().find(|m| m.session_id == *id).filter(|_| !stay.contains(id)) else { continue };
        if goes_on(rt, m) && is_by_user(&rt.events(id).unwrap_or_default()) {
            stay.extend(crate::dispatch::with_subagents(&all, id));
            theirs.push(m.clone());
        }
    }
    for id in ids.into_iter().rev().filter(|id| !stay.contains(id)) {
        // The user goes on with that one, here or in another process.
        if rt.live(&id).map_or_else(|| rt.store.log_is_held(&id).unwrap_or(true), |s| lock(&s.turn).is_some()) {
            continue;
        }
        if let Err(e) = crate::extras::call(rt, client, "session/close", json!({"session_id": id})).await {
            tracing::error!(session = %id, "could not close a subagent: {}", e.message);
        }
    }
    for m in theirs {
        Box::pin(go_on_alone(rt, m)).await;
    }
}

/// Let those that were opened again work. `parent` has its own turn by now, if it gets one.
pub(crate) fn let_work(rt: &Arc<Runtime>, parent: &Arc<Session>, backs: Vec<Back>) {
    for b in backs {
        if b.by_user {
            by_itself(rt, b);
        } else {
            work_on(rt, parent, b.sub, b.first, b.below, None, may_answer(parent));
        }
    }
}

/// What came of asking a subagent for more.
enum More {
    /// It has ended before, and is open again for another task.
    Again(Started),
    /// It still works, and reads the words at its next step.
    Reads(String),
}

/// The label of the client that closes a subagent when its work is done.
const DONE: &str = "subagent";

/// Whether this client is a lead agent, and not the user or a program of theirs.
pub(crate) fn is_lead(client: &crate::ClientCtx) -> bool {
    client.client_id == format!("harness:{DONE}")
}

/// Go on with a subagent that `parent` started, with all it remembers (SUB-8).
async fn go_on(rt: &Arc<Runtime>, parent: &Arc<Session>, id: &str, task: &str) -> Result<More, String> {
    let owner = lock(&parent.meta).owner.clone();
    let mine = |m: &SessionMeta| m.owner == owner && m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent && p.session_id == parent.id);
    let meta = rt.meta(&SessionId(id.into())).filter(mine).ok_or_else(|| format!("This session started no subagent {id}. Start a new one without resume."))?;
    let client = crate::extras::system_client(&owner, DONE, vec![Scope::SendTurns]);
    // Before looking whether it works, so that it cannot begin to in between.
    let coming = Coming::new(rt, &meta.session_id);
    if let Some(work) = working(rt, &meta.session_id) {
        const JUST: &str = "The subagent has just finished. Go on with it when you have its answer.";
        // It is closed already, and what is reported about it is still being made.
        let sub = rt.live(&meta.session_id).ok_or(JUST)?;
        let hops = crate::messaging::next_hop(parent)?;
        let _turn = lock(&sub.turn);
        if lock(&sub.meta).closed {
            return Err(JUST.into());
        }
        crate::messaging::count(rt, parent)?;
        crate::extras::deliver_message(rt, &sub, &new_id("msg"), &parent.id.0, task, hops, parent.has_untrusted());
        return Ok(More::Reads(format!("Subagent {} still works and reads this at its next step. Its answer comes as it would have.", work.name)));
    }
    let coming = coming.ok_or("The subagent is just being opened, and goes on. Write to it when it works.")?;
    // What the user closed stays closed, until they open it. Before it was written down, only the log said so.
    let closed_by = rt.events(&meta.session_id).unwrap_or_default().into_iter().rev().find(|e| matches!(e.kind, EventKind::SessionClosed {})).and_then(|e| e.client_id);
    if meta.closed && (meta.kept_closed || closed_by.is_some_and(|c| c != client.client_id)) {
        return Err("The user closed this subagent. Do not go on with it, unless they ask for that.".into());
    }
    let had = crate::agents::usage_of(rt, &meta.session_id);
    let age = crate::session::age(&meta).unwrap_or(0);
    let (own, first) = (meta.params.budgets.clone(), budgets_below(rt, parent, meta.params.budgets.clone(), &had, age)?);
    // The user confirmed that mode for this session, and what it starts may have it.
    let dangerous = lock(&parent.live).policy.mode() == stewpot_policy::Mode::Dangerous;
    let name = meta.agent.clone().unwrap_or_else(|| "subagent".into());
    let sub = crate::dispatch::resume_inner(rt, &client, meta, dangerous).await.map_err(|e| format!("Could not go on with the subagent: {}", e.message))?;
    tighten(rt, &sub);
    // It was charged just now with what those below it owed, so that is a part of what it had.
    let had = lock(&sub.live).usage;
    let budgets = budgets_below(rt, parent, own, &had, age).unwrap_or(first);
    {
        let mut m = lock(&sub.meta);
        // A new task, and nothing was said about a restart during that.
        (m.params.budgets, m.goes_on) = (budgets, false);
    }
    // The new task can be what untrusted content wants, like the first one.
    sub.inherit(parent);
    sub.save_meta();
    let theirs = lock(&parent.meta).copy.clone().map(|c| c.id);
    let copy = lock(&sub.meta).copy.clone().filter(|c| Some(&c.id) != theirs.as_ref());
    Ok(More::Again(Started { session: sub, name, copy, coming: Some(coming) }))
}

/// A subagent stays open and goes on after the restart, so it has not finished.
fn stays_open(rt: &Arc<Runtime>, parent: &Arc<Session>, c: &Arc<Session>, work: &Work) -> (bool, String) {
    {
        let mut m = lock(&c.meta);
        (m.unfinished, m.crashes) = (true, 0);
    }
    c.save_meta();
    bill(rt, parent, c, EventMeta::default());
    work.now.send_modify(|n| n.goes_on = true);
    (false, "Stewpot stops. This subagent goes on when Stewpot runs again.".into())
}

/// What a subagent is told that has waited for its own ones.
const BELOW: &str = "[Stewpot: a subagent or a task that you started is done or has a question, or somebody wrote to you. It is shown below. When you have all you need, give the answer to your whole task.]";

/// Run a subagent until it has done its task, and report back to the parent. Returns (ok, summary).
async fn run(rt: &Arc<Runtime>, parent: &Arc<Session>, sub: &Started, first: (String, TurnOrigin), mut backs: Vec<Back>, work: &Work, call: EventMeta) -> (bool, String) {
    let (c, cancel) = (&sub.session, &work.cancel);
    let from = c.log.last_seq() + 1;
    let mut next = Some(first);
    let mut ended = None;
    while let Some((text, origin)) = next.take() {
        let turn_id = new_id("turn");
        // The user has it do something. Its answer to that is not for the parent.
        let busy = {
            let mut turn = lock(&c.turn);
            let busy = turn.is_some();
            turn.get_or_insert_with(|| TurnHandle::new(turn_id.clone(), cancel.clone()));
            busy
        };
        let_work(rt, c, std::mem::take(&mut backs));
        if busy {
            break;
        }
        // A new task does not wait for the others, and neither does what it has to ask the user itself.
        if matches!(origin.cause.as_deref(), Some("restart" | "below")) {
            wait_below(rt, c, cancel).await;
        }
        if rt.stopping.is_cancelled() && (lock(&c.meta).goes_on || waits_for_user(rt, &c.id)) {
            *lock(&c.turn) = None;
            return stays_open(rt, parent, c, work);
        }
        crate::agent::run_turn(rt.clone(), c.clone(), turn_id.clone(), text, None, origin, cancel.clone()).await;
        ended = c.log.read_from(from).unwrap_or_default().into_iter().rev().find_map(|e| match e.kind {
            EventKind::TurnFinished { reason, result, .. } if e.turn_id.as_ref() == Some(&turn_id) => Some((reason, result)),
            _ => None,
        });
        let done = ended.as_ref().is_some_and(|(reason, _)| reason == "end_turn") && !cancel.is_cancelled();
        // Its parent was told that it goes on, or it waits.
        let promised = lock(&c.meta).goes_on && ended.as_ref().is_some_and(|(reason, _)| reason == "shutdown");
        if rt.stopping.is_cancelled() && (promised || waits_for_user(rt, &c.id)) {
            return stays_open(rt, parent, c, work);
        }
        // Decided under the turn lock, which whoever writes to it takes too: so nothing is lost in between.
        let turn = lock(&c.turn);
        let waits = |from: Provenance| lock(&c.inbox).iter().any(|i| i.from == from);
        if turn.is_some() || waits(Provenance::User) {
            break;
        }
        if done && (c.waits_for_work() || waits(Provenance::Tool) || waits(Provenance::McpServer)) {
            next = Some((BELOW.into(), TurnOrigin::caused(Provenance::System, "below".into())));
        } else if !(done && waits(Provenance::OtherSession)) {
            lock(&c.meta).closed = true;
        } else {
            // What its parent wrote in the last instant belongs to the task.
            next = Some((crate::extras::MESSAGES_KEPT.into(), TurnOrigin::caused(Provenance::System, "message:kept".into())));
        }
    }
    // What its parent was promised is over.
    lock(&c.meta).goes_on = false;
    let events = c.log.read_from(from).unwrap_or_default();
    let (reason, result) = ended.unwrap_or_else(|| ("busy".into(), Some("This subagent is busy with something else now, for you or the user. Go on with it later.".into())));
    let ok = reason == "end_turn";
    let summary = match result {
        Some(r) if !r.trim().is_empty() => [answers_before(&events), vec![r]].concat().join("\n\n"),
        _ => format!("The subagent stopped ({reason}) without a result."),
    };
    let summary = match stewpot_protocol::checks_line(events.iter()) {
        Some(l) => format!("{summary}\n\n[Stewpot: {l}]"),
        None => summary,
    };
    let summary = match crate::setup::line(events.iter()) {
        Some(l) => format!("{summary}\n\n[Stewpot: {l}]"),
        None => summary,
    };
    let summary = match left_in(&c.env.scratch) {
        Some(l) => format!("{summary}\n\n[Stewpot: {l}]"),
        None => summary,
    };
    // Its answer is about to enter the parent's context.
    parent.heard(c);
    // After a question the call that started it was over, and what it changed since then is in no call.
    let meta = if work.now.borrow().task.is_some() { EventMeta::default() } else { call };
    bill(rt, parent, c, meta.clone());
    parent.emit(EventKind::SubagentFinished { subagent: c.id.clone(), summary: summary.clone(), ok }, meta);
    // Unless the user goes on with it.
    if lock(&c.meta).closed {
        let owner = lock(&c.meta).owner.clone();
        let client = crate::extras::system_client(&owner, DONE, vec![Scope::SendTurns]);
        let _ = crate::extras::call(rt, &client, "session/close", json!({"session_id": c.id})).await;
    }
    match &sub.copy {
        Some(place) => (ok, format!("{summary}\n\n{}", crate::copies::report(rt, place).await)),
        None => (ok, summary),
    }
}

/// Where the files are that a subagent left in its scratchpad, which its parent may read (SCR-7).
fn left_in(scratch: &std::path::Path) -> Option<String> {
    const SHOWN: usize = 5;
    let files: Vec<String> = crate::scratch::list(scratch).into_iter().filter(|f| f != crate::scratch::NOTES_FILE && !f.starts_with("tmp/")).collect();
    // The subagent chose the names.
    let name = |f: &String| f.chars().map(|c| if c.is_control() { ' ' } else { c }).take(100).collect::<String>();
    let more = files.len().saturating_sub(SHOWN);
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    (!files.is_empty()).then(|| format!("it left files in its scratchpad {}: {}{more}", scratch.display(), files.iter().take(SHOWN).map(name).collect::<Vec<_>>().join(", ")))
}

/// Answers a subagent had ready when more was written to it. The last one alone could be about that only.
fn answers_before(events: &[stewpot_protocol::Event]) -> Vec<String> {
    let (mut out, mut last) = (vec![], None);
    for e in events {
        match &e.kind {
            EventKind::ModelMessage { message, .. } => last = Some(message).filter(|m| m.tool_uses().is_empty()).map(|m| m.text()).filter(|t| !t.trim().is_empty()),
            EventKind::InputAdded { .. } => out.extend(last.take()),
            _ => {}
        }
    }
    out
}

/// Start a subagent as `core.agent` would, wait for it, and return whether it finished and its answer.
pub(crate) async fn run_to_end(h: &crate::extras::Harness, input: &Value, shared: Option<InCopy>) -> (bool, String) {
    let sub = match start(&h.rt, &h.session, input, shared.as_ref()).await {
        Ok(c) => c,
        Err(e) => return (false, e),
    };
    let task = input.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
    h.session.emit(EventKind::SubagentStarted { subagent: sub.session.id.clone(), name: sub.name.clone(), task: task.clone() }, h.meta.clone());
    // The model hears nothing before all are done, so it cannot answer questions of one.
    let work = begin(&h.rt, &h.session, sub, task, Some(h.meta.clone()), false);
    match follow(&h.rt, &h.session, &work).await {
        News::Over(ok, summary) => (ok, summary),
        News::Asks(text, _) => (false, text),
    }
}

/// Whether the model of this session can answer what a subagent asks. An external agent never answers
/// for the user (ADP-17), and a script cannot read a question.
fn can_lead(h: &crate::extras::Harness) -> bool {
    let in_script = h.meta.call_id.as_ref().is_some_and(|c| c.contains('.'));
    !in_script && may_answer(&h.session)
}

#[async_trait]
impl Tool for AgentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.agent".into(),
            description: "Start a subagent: a session with its own context that works on one task and returns \
                          its final answer to you. Its permissions and tools are never wider than yours. Give a \
                          complete, self-contained task. Optionally name a configured agent. With background: true it \
                          runs as a task and its result arrives later. With own_copy: true it works in its own copy of \
                          the project instead of your folder, so several can change files at the same time; you then bring \
                          its changes back with core.copy. To go on with a subagent you started before, which keeps all it \
                          knows, give its session ID as resume and what it should do next as task. One that still works reads \
                          that at its next step."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Complete instruction for the subagent"},
                    "agent": {"type": "string", "description": "Name of a configured subagent"},
                    "mode": {"type": "string", "enum": ["plan", "manual", "auto"], "description": "A stricter mode for the subagent"},
                    "background": {"type": "boolean", "description": "Run as a background task"},
                    "own_copy": {"type": "boolean", "description": "Work in an own copy of the project"},
                    "shared_scratch": {"type": "array", "items": {"type": "string"}, "description": "Names of shared scratchpads of yours that it may use too"},
                    "budgets": {
                        "type": "object",
                        "description": "The most it may use. It stops there and says so. Never more than you have left",
                        "properties": {
                            "max_tokens": {"type": "integer", "minimum": 1},
                            "max_cost_usd": {"type": "number", "exclusiveMinimum": 0},
                            "max_wall_secs": {"type": "integer", "minimum": 1},
                            "max_steps_per_turn": {"type": "integer", "minimum": 1}
                        },
                        "additionalProperties": false
                    },
                    "resume": {"type": "string", "description": "Session ID of a subagent of yours to go on with, only together with task and background"}
                },
                "required": ["task"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                parallel: true,
                idempotent: false,
                long_running: true,
                timeout_ms: Some(3_600_000),
                max_output: Some(64 * 1024),
                ..CapabilityDecl::read_only()
            },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let task = input.get("task").and_then(Value::as_str).unwrap_or_default();
        if task.trim().is_empty() {
            return Err(ToolError::InvalidInput("task is empty".into()));
        }
        let short: String = task.chars().take(100).collect();
        if let Some(id) = input["resume"].as_str().filter(|r| !r.is_empty()) {
            if ["agent", "mode", "own_copy", "shared_scratch", "budgets"].iter().any(|k| input.get(k).is_some()) {
                return Err(ToolError::InvalidInput("a subagent keeps its name, mode, folder, scratchpads and budgets: give only task and background with resume".into()));
            }
            return Ok(CallPlan { summary: format!("subagent {id} again: {short}"), effect: Some(Effect::ReadOnly), ..Default::default() });
        }
        asked_budgets(input).map_err(ToolError::InvalidInput)?;
        let who = input.get("agent").and_then(Value::as_str).map(|a| format!(" {a}")).unwrap_or_default();
        let place = if input["own_copy"] == true { " (in its own copy)" } else { "" };
        let shared = shared_asked(input).map_err(ToolError::InvalidInput)?;
        let shared = if shared.is_empty() { String::new() } else { format!(" (shares {})", shared.join(", ")) };
        Ok(CallPlan { summary: format!("subagent{who}{place}{shared}: {short}"), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("subagents are not available here".into()))?;
        let task = input.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
        let found = match input["resume"].as_str().filter(|r| !r.is_empty()) {
            Some(id) => go_on(&h.rt, &h.session, id, &task).await,
            None => start(&h.rt, &h.session, &input, None).await.map(More::Again),
        };
        let sub = match found {
            Ok(More::Again(c)) => c,
            Ok(More::Reads(said)) => return Ok(ToolResult::ok(said)),
            Err(e) => return Ok(ToolResult::error(e)),
        };
        h.session.emit(EventKind::SubagentStarted { subagent: sub.session.id.clone(), name: sub.name.clone(), task: task.clone() }, h.meta.clone());
        let background = input["background"] == true;
        let work = begin(&h.rt, &h.session, sub, task, (!background).then(|| h.meta.clone()), can_lead(&h));
        if background {
            let task_id = work.now.borrow().task.clone();
            return Ok(ToolResult {
                output: format!("Started subagent {} (session {}) as background task {}. You will be told when it finishes.", work.name, work.id.0, task_id.as_deref().unwrap_or_default()),
                task_id,
                ..Default::default()
            });
        }
        let news = follow(&h.rt, &h.session, &work).await;
        Ok(told(&work, news))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What woke a subagent since the user had it do something belongs to that.
    #[test]
    fn what_the_user_had_it_do_stays_theirs() {
        let of = |turns: &[(&str, &str)]| {
            let e = |(n, (from, cause)): (usize, &(&str, &str))| {
                let (from, cause) = (from.to_string(), (!cause.is_empty()).then(|| cause.to_string()));
                serde_json::from_value(json!({"schema_version": 1, "seq": n + 1, "ts": "2026-01-01T00:00:00Z", "session_id": "s", "provenance": from, "cause": cause, "type": "turn.started", "text": "x"})).unwrap()
            };
            is_by_user(&turns.iter().enumerate().map(e).collect::<Vec<stewpot_protocol::Event>>())
        };
        assert!(of(&[("other_session", "session:a"), ("user", ""), ("system", "task:b"), ("system", "restart")]));
        assert!(!of(&[("user", ""), ("other_session", "session:a"), ("system", "task:b")]));
        assert!(!of(&[]));
    }
}
