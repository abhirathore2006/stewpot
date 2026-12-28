//! What models were used for, by day, project, agent and model, and what fills a context.
//!
//! The logs decide: they are there for every session, also from before this was built, and nothing
//! has to be kept in step with them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use stewpot_protocol::{
    ContentBlock, ContextGetResult, ContextPart, ContextPartKind as Part, Event, EventKind, Message, ModelCallPurpose, ParentKind, Role, RpcError, SessionId, Usage, UsageGetParams,
    UsageGetResult, UsageRow, UsageSession,
};
use time::{Duration, OffsetDateTime, UtcOffset};

use crate::engine::ClientCtx;
use crate::ids::parse_time;
use crate::provider::wire_name;
use crate::runtime::Runtime;
use crate::session::{lock, SessionMeta};

/// Time that is looked at when none is named.
const USUAL: Duration = Duration::days(30);
/// Most sessions named one by one.
const SESSIONS: usize = 50;
/// Uses are kept by quarter of an hour: every time zone's day begins at one.
const QUARTER: i64 = 15 * 60;

/// What one session used, and how far its log had come.
#[derive(Clone)]
pub(crate) struct Read {
    seq: u64,
    at: Option<String>,
    used: Arc<Vec<Used>>,
}

struct Used {
    /// The subagents it was reported for. Their own logs have it, and it counts here only if those are gone.
    of: Vec<SessionId>,
    quarter: i64,
    model: String,
    purpose: Option<ModelCallPurpose>,
    usage: Usage,
    calls: u32,
    unpriced: u32,
}

/// The model calls in a log. `copied`: how much of a fork belongs to its parent.
fn calls(meta: &SessionMeta, events: &[Event], copied: Copied) -> Vec<Used> {
    let mut out: BTreeMap<(i64, String, Option<u8>, Vec<SessionId>), Used> = BTreeMap::new();
    let mut started: HashMap<&str, Vec<SessionId>> = HashMap::new();
    for e in events {
        if let (EventKind::SubagentStarted { subagent, .. }, Some(call)) = (&e.kind, &e.call_id) {
            started.entry(call).or_default().push(subagent.clone());
        }
    }
    let mut nth = 0;
    for e in events {
        let EventKind::UsageUpdated { call, model_call, subagent, .. } = &e.kind else { continue };
        nth += 1;
        let theirs = match copied {
            Copied::Until(seq) => e.seq <= seq,
            Copied::Calls(n) => nth <= n,
        };
        // Older logs do not name the subagent. There it is told by the call that started it.
        let of = match (subagent, &e.call_id) {
            (Some(s), _) => vec![s.clone()],
            (None, Some(c)) if model_call.is_none() => started.get(c.as_str()).cloned().unwrap_or_default(),
            _ => vec![],
        };
        if theirs {
            continue;
        }
        let Some(at) = parse_time(&e.ts) else { continue };
        let model = match (model_call, &meta.external_agent) {
            (Some(c), _) => format!("{}/{}", c.provider, c.model),
            (None, Some(a)) => format!("external/{}", a.name),
            (None, None) => meta.model.clone(),
        };
        let (quarter, purpose) = (at.unix_timestamp().div_euclid(QUARTER), model_call.as_ref().map(|c| c.purpose));
        let u = out.entry((quarter, model.clone(), purpose.map(|p| p as u8), of.clone())).or_insert_with(|| Used { of, quarter, model, purpose, usage: Usage::default(), calls: 0, unpriced: 0 });
        u.usage.add(call);
        u.calls += 1;
        u.unpriced += u32::from(crate::agents::unpriced(call));
    }
    out.into_values().collect()
}

#[derive(Clone, Copy)]
enum Copied {
    /// Everything up to this event.
    Until(u64),
    /// So many calls: a fork from before the first was kept.
    Calls(usize),
}

fn copied(rt: &Runtime, meta: &SessionMeta) -> Copied {
    match (&meta.copied, &meta.parent) {
        (Some(seq), _) => Copied::Until(*seq),
        (None, Some(p)) if p.kind == ParentKind::Fork => {
            let events = rt.events(&p.session_id).unwrap_or_default();
            Copied::Calls(events.iter().filter(|e| p.seq.is_none_or(|s| e.seq <= s) && matches!(e.kind, EventKind::UsageUpdated { .. })).count())
        }
        _ => Copied::Until(0),
    }
}

fn time(s: &Option<String>, name: &str) -> Result<Option<OffsetDateTime>, RpcError> {
    s.as_ref().map(|s| parse_time(s).ok_or_else(|| RpcError::invalid_params(format!("`{name}` is not a time as in RFC 3339")))).transpose()
}

/// When a session last used a model, as far as it says so.
fn last_use(m: &SessionMeta) -> Option<OffsetDateTime> {
    let time = |t: &Option<String>| t.as_deref().and_then(parse_time);
    time(&m.active_at).max(time(&m.asked_at))
}

pub(crate) async fn get(rt: &Arc<Runtime>, client: &ClientCtx, p: UsageGetParams) -> Result<UsageGetResult, RpcError> {
    let since = time(&p.since, "since")?.unwrap_or_else(|| OffsetDateTime::now_utc() - USUAL);
    let until = time(&p.until, "until")?;
    let offset = p.utc_offset_minutes.checked_mul(60).and_then(|s| UtcOffset::from_whole_seconds(s).ok()).ok_or_else(|| RpcError::invalid_params("`utc_offset_minutes` is no time zone"))?;
    let workspace = p.workspace.map(|w| crate::paths::normalize(std::path::Path::new(&w)).display().to_string());
    let all = rt.all_meta();
    let known: HashSet<SessionId> = all.iter().map(|m| m.session_id.clone()).collect();
    let mine: Vec<SessionMeta> = all
        .into_iter()
        .filter(|m| client.may_see(&m.owner, &m.session_id) && workspace.as_ref().is_none_or(|w| *w == m.workspace))
        // Nothing is used in a session after its last turn ended, but for side questions.
        .filter(|m| rt.live(&m.session_id).is_some() || last_use(m).is_none_or(|t| t + Duration::hours(1) >= since))
        .collect();
    let rt = rt.clone();
    // Reading many logs takes a while.
    tokio::task::spawn_blocking(move || sum(&rt, mine, &known, since, until, offset)).await.map_err(|e| RpcError::internal(e.to_string()))
}

/// Day, workspace, agent, model and purpose of a row, which is also their order.
type Key = (std::cmp::Reverse<String>, String, Option<String>, String, Option<u8>);

pub(crate) fn sum(rt: &Arc<Runtime>, mine: Vec<SessionMeta>, known: &HashSet<SessionId>, since: OffsetDateTime, until: Option<OffsetDateTime>, offset: UtcOffset) -> UsageGetResult {
    let quarter = |t: OffsetDateTime| t.unix_timestamp().div_euclid(QUARTER);
    let (first, last) = (quarter(since), until.map(|t| (t.unix_timestamp() + QUARTER - 1).div_euclid(QUARTER)));
    let mut rows: BTreeMap<Key, UsageRow> = BTreeMap::new();
    let (mut sessions, mut unreadable) = (vec![], 0);
    lock(&rt.longrun.usage).retain(|id, _| known.contains(id));
    for m in mine {
        let Some(used) = read(rt, &m) else {
            unreadable += 1;
            continue;
        };
        let mut s = UsageSession { session_id: m.session_id.clone(), title: m.name.clone().or(m.title.clone()), workspace: m.workspace.clone(), usage: Usage::default(), calls: 0, unpriced: 0 };
        let agent = m.external_agent.as_ref().map(|a| a.name.clone()).or(m.agent.clone());
        for u in used.iter().filter(|u| !u.of.iter().any(|s| known.contains(s)) && u.quarter >= first && last.is_none_or(|l| u.quarter < l)) {
            let Ok(at) = OffsetDateTime::from_unix_timestamp(u.quarter * QUARTER) else { continue };
            let day = at.to_offset(offset).date().to_string();
            let key = (std::cmp::Reverse(day.clone()), m.workspace.clone(), agent.clone(), u.model.clone(), u.purpose.map(|p| p as u8));
            let row = rows.entry(key).or_insert_with(|| UsageRow {
                day, workspace: m.workspace.clone(), agent: agent.clone(), model: u.model.clone(), purpose: u.purpose, usage: Usage::default(), calls: 0, unpriced: 0,
            });
            for (usage, calls, unpriced) in [(&mut row.usage, &mut row.calls, &mut row.unpriced), (&mut s.usage, &mut s.calls, &mut s.unpriced)] {
                usage.add(&u.usage);
                *calls += u.calls;
                *unpriced += u.unpriced;
            }
        }
        if s.calls > 0 {
            sessions.push(s);
        }
    }
    // By cost, and by tokens where no price is known.
    let cost = |s: &UsageSession| s.usage.cost_usd.unwrap_or(0.0);
    sessions.sort_by(|a, b| cost(b).total_cmp(&cost(a)).then_with(|| b.usage.total_tokens().cmp(&a.usage.total_tokens())));
    sessions.truncate(SESSIONS);
    UsageGetResult { rows: rows.into_values().collect(), sessions, unreadable }
}

/// What a session used. Its log is read again only when it has grown. None: it cannot be read.
fn read(rt: &Arc<Runtime>, m: &SessionMeta) -> Option<Arc<Vec<Used>>> {
    let live = rt.live(&m.session_id);
    let seq = live.as_ref().map_or(m.last_seq, |s| s.log.last_seq());
    // Another program may be working in it, and says how far it is only when a turn ends.
    let settled = live.is_some() || last_use(m).is_some_and(|t| OffsetDateTime::now_utc() - t > Duration::hours(1));
    let before = lock(&rt.longrun.usage).get(&m.session_id).filter(|r| settled && r.seq == seq && r.at == m.active_at).cloned();
    if let Some(r) = before {
        return Some(r.used);
    }
    let events = rt.events(&m.session_id).map_err(|e| tracing::warn!(session = %m.session_id, "its use is not counted: {e}")).ok()?;
    let used = Arc::new(calls(m, &events, copied(rt, m)));
    lock(&rt.longrun.usage).insert(m.session_id.clone(), Read { seq, at: m.active_at.clone(), used: used.clone() });
    Some(used)
}

// ------------------------------------------------------------------ what fills a context

/// Longest name of a part. A model can call tools by any name.
const NAME: usize = 200;

/// Parts of a context in characters, in the order they first come.
#[derive(Default)]
struct Sizes(Vec<(Part, Option<String>, usize, u32)>);

impl Sizes {
    fn add(&mut self, kind: Part, name: Option<&str>, chars: usize) {
        let name = name.map(|n| n.chars().take(NAME).collect::<String>());
        match self.0.iter_mut().find(|(k, n, ..)| *k == kind && *n == name) {
            Some(p) => (p.2, p.3) = (p.2 + chars, p.3 + 1),
            None => self.0.push((kind, name, chars, 1)),
        }
    }

    fn system(&mut self, text: &str) {
        const OPEN: &str = "\n\n<instructions origin=\"";
        const CLOSE: &str = "\n</instructions>";
        let (mut rest, mut own) = (text, 0);
        while let Some(at) = rest.find(OPEN) {
            let part = &rest[at..];
            let (Some(name), Some(end)) = (part[OPEN.len()..].split_once('"').map(|(n, _)| n), part.find(CLOSE)) else { break };
            own += at;
            self.add(Part::Instructions, Some(name), end + CLOSE.len());
            rest = &part[end + CLOSE.len()..];
        }
        self.0.insert(0, (Part::System, None, own + rest.len(), 1));
    }

    fn messages(&mut self, messages: &[Message], pdfs: bool, called: impl Fn(&str) -> String) {
        let mut tools: HashMap<&str, String> = HashMap::new();
        for (m, b) in messages.iter().flat_map(|m| m.content.iter().map(move |b| (m, b))) {
            let one = std::slice::from_ref(b);
            // The same measure that decides when to summarise.
            let chars = crate::context::chars(one, pdfs);
            match b {
                ContentBlock::Text { .. } if m.role == Role::Assistant => self.add(Part::Answers, None, chars),
                ContentBlock::Text { .. } => self.add(Part::Messages, None, chars),
                ContentBlock::Thinking { .. } => self.add(Part::Thinking, None, chars),
                ContentBlock::ToolUse { id, name, .. } => {
                    let name = called(name);
                    self.add(Part::Calls, Some(&name), chars);
                    tools.insert(id, name);
                }
                ContentBlock::ToolResult { tool_use_id, .. } => self.add(Part::Results, tools.get(tool_use_id.as_str()).map(String::as_str), chars),
                ContentBlock::Image { .. } | ContentBlock::Document { .. } | ContentBlock::Attached { .. } => self.add(Part::Files, None, chars),
            }
        }
    }
}

pub(crate) fn context(rt: &Arc<Runtime>, client: &ClientCtx, id: &SessionId) -> Result<ContextGetResult, RpcError> {
    let meta = crate::dispatch::check_visible(rt, client, id)?;
    if let Some(a) = &meta.external_agent {
        return Err(RpcError::conflict(format!("the external agent {} keeps its own context, and does not show it", a.name.chars().take(NAME).collect::<String>())));
    }
    let events = rt.events(id).map_err(|e| RpcError::internal(e.to_string()))?;
    let ctx = crate::context::assemble(&events);
    let live = rt.live(id);
    let mut sizes = Sizes::default();
    sizes.system(&ctx.system);
    let mut names: HashMap<String, String> = HashMap::new();
    if let Some(s) = &live {
        names = lock(&s.live).tools.keys().map(|n| (wire_name(n), n.clone())).collect();
        for t in crate::agent::tool_defs(s) {
            let name = names.get(&t.name).unwrap_or(&t.name);
            let group = name.rsplit_once('.').map_or(name.as_str(), |(g, _)| g);
            sizes.add(Part::Tools, Some(group), t.name.len() + t.description.len() + t.input_schema.to_string().len());
        }
    }
    let pdfs = rt.chain_for(&meta.model, &[]).is_some_and(|c| c.takes_pdfs());
    sizes.messages(&ctx.messages, pdfs, |n| names.get(n).cloned().unwrap_or_else(|| n.replace("__", ".")));
    let parts: Vec<ContextPart> = sizes.0.into_iter().map(|(kind, name, chars, count)| ContextPart { kind, name, tokens: chars.div_ceil(4) as u64, count }).collect();
    let last_call = events.iter().rev().find_map(|e| match &e.kind {
        EventKind::UsageUpdated { call, model_call: Some(c), .. } if c.purpose == ModelCallPurpose::Turn => Some(call.total_tokens() - call.output_tokens),
        _ => None,
    });
    let compacts = live.as_ref().is_some_and(|s| stewpot_protocol::flags::is_on(&s.flags, "context.compaction"));
    Ok(ContextGetResult { tokens: parts.iter().map(|p| p.tokens).sum(), parts, compact_at: compacts.then(|| live.as_ref().map(|s| crate::agent::compact_at(s, &meta.model))).flatten(), last_call, open: live.is_some() })
}
