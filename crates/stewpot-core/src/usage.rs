//! What models were used for, by day, project, agent and model, and what fills a context.
//!
//! The logs decide: they are there for every session, also from before this was built, and nothing
//! has to be kept in step with them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use stewpot_protocol::{
    ContentBlock, ContextGetResult, ContextItem, ContextItemState, ContextPart, ContextPartKind as Part, ContextReadParams, ContextReadResult, ContextSetParams, Event, EventKind, MaskPlace, Message, ModelCallPurpose, ParentKind, Role, RpcError, SessionId, Usage, UsageGetParams,
    UsageGetResult, UsageRow, UsageSession,
};
use time::{Duration, OffsetDateTime, UtcOffset};

use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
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

/// A session whose context is known, and its log.
fn of_context(rt: &Runtime, client: &ClientCtx, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), RpcError> {
    let meta = crate::dispatch::check_visible(rt, client, id)?;
    if let Some(a) = &meta.external_agent {
        return Err(RpcError::conflict(format!("the external agent {} keeps its own context, and does not show it", a.name.chars().take(NAME).collect::<String>())));
    }
    let events = rt.events(id).map_err(|e| RpcError::internal(e.to_string()))?;
    Ok((meta, events))
}

/// How much of a part is shown in a list, in characters.
const BEGINNING: usize = 500;
/// How many parts are listed.
const LISTED: usize = 1000;

/// What the next request would hold, part by part (CTX-1).
pub(crate) fn read_context(rt: &Arc<Runtime>, client: &ClientCtx, p: ContextReadParams) -> Result<ContextReadResult, RpcError> {
    let (meta, mut events) = of_context(rt, client, &p.session_id)?;
    if let Some(at) = p.at {
        events.retain(|e| e.seq <= at);
    }
    let ctx = crate::context::assemble(&events);
    let decided = crate::context::decided(&events);
    let pdfs = rt.chain_for(&meta.model, &[]).is_some_and(|c| c.takes_pdfs());
    let system = ContextItem { seq: 0, kind: Part::System, name: None, text: ctx.system.clone(), cut: false, tokens: ctx.system.len().div_ceil(4) as u64, state: ContextItemState::Normal };
    let mut items = vec![system];
    items.extend(parts(&ctx, pdfs));
    if decided.values().any(|d| *d == ContextItemState::LeftOut) {
        // What it would be, so that the user can take it back.
        let all: Vec<Event> = events.iter().filter(|e| !matches!(e.kind, EventKind::ContextChanged { .. })).cloned().collect();
        let whole: HashMap<u64, ContextItem> = parts(&crate::context::assemble(&all), pdfs).into_iter().map(|i| (i.seq, i)).collect();
        for i in items.iter_mut().filter(|i| decided.get(&i.seq) == Some(&ContextItemState::LeftOut)) {
            if let Some(w) = whole.get(&i.seq) {
                *i = w.clone();
            }
        }
    }
    let live = rt.live(&p.session_id);
    if let Some(seq) = p.seq {
        items.retain(|i| i.seq == seq);
        if items.is_empty() {
            return Err(RpcError::not_found(format!("event {seq} brought nothing that the next request holds")));
        }
    }
    let earlier = items.len().saturating_sub(LISTED + 1);
    items.drain(1.min(items.len())..1.min(items.len()) + earlier);
    for i in &mut items {
        i.state = decided.get(&i.seq).copied().unwrap_or_default();
        if let Some(s) = &live {
            i.text = s.mask.at(MaskPlace::Model).text(&i.text).into_owned();
        }
        if let Some((at, _)) = i.text.char_indices().nth(BEGINNING).filter(|_| p.seq.is_none()) {
            i.text.truncate(at);
            i.cut = true;
        }
    }
    Ok(ContextReadResult { items, earlier: earlier as u64 })
}

/// The messages of a context, one part for each event.
fn parts(ctx: &crate::context::Assembled, pdfs: bool) -> Vec<ContextItem> {
    let mut out: Vec<ContextItem> = vec![];
    let mut tools: HashMap<&str, String> = HashMap::new();
    for (m, b, seq) in ctx.messages.iter().zip(&ctx.from).flat_map(|(m, f)| m.content.iter().zip(f).map(move |(b, s)| (m, b, *s))) {
        let (kind, name, text) = match b {
            ContentBlock::Text { text } if m.role == Role::Assistant => (Part::Answers, None, text.clone()),
            ContentBlock::Text { text } => (Part::Messages, None, text.clone()),
            ContentBlock::Thinking { .. } => (Part::Thinking, None, String::new()),
            ContentBlock::ToolUse { id, name, input } => {
                let name = name.replace("__", ".").chars().take(NAME).collect::<String>();
                tools.insert(id, name.clone());
                (Part::Calls, Some(name.clone()), format!("{name} {input}"))
            }
            ContentBlock::ToolResult { tool_use_id, content, .. } => (Part::Results, tools.get(tool_use_id.as_str()).cloned(), content.clone()),
            ContentBlock::Attached { attachment, .. } => (Part::Files, None, format!("[{}]", attachment.name)),
            ContentBlock::Image { .. } | ContentBlock::Document { .. } => (Part::Files, None, String::new()),
        };
        let tokens = crate::context::chars(std::slice::from_ref(b), pdfs).div_ceil(4) as u64;
        match out.last_mut().filter(|i| seq != 0 && i.seq == seq) {
            Some(i) => {
                i.tokens += tokens;
                if !text.is_empty() {
                    i.text = if i.text.is_empty() { text } else { format!("{}\n{text}", i.text) };
                }
                if i.kind == Part::Thinking {
                    (i.kind, i.name) = (kind, name);
                }
            }
            None => out.push(ContextItem { seq, kind, name, text, cut: false, tokens, state: ContextItemState::Normal }),
        }
    }
    out
}

/// Pin parts of a context, leave them out, or take that back (CTX-1, CLD-58). The log keeps everything.
pub(crate) async fn set_context(rt: &Arc<Runtime>, client: &ClientCtx, p: ContextSetParams) -> Result<ContextGetResult, RpcError> {
    const MOST: usize = 200;
    if p.seqs.is_empty() || p.seqs.len() > MOST {
        return Err(RpcError::invalid_params(format!("name 1 to {MOST} parts")));
    }
    of_context(rt, client, &p.session_id)?;
    let s = crate::dispatch::live_session(rt, client, &p.session_id).await?;
    let (meta, mut events) = of_context(rt, client, &p.session_id)?;
    let part = |e: &Event| matches!(e.kind, EventKind::TurnStarted { .. } | EventKind::InputAdded { .. } | EventKind::ModelMessage { .. } | EventKind::ToolFinished { .. });
    if let Some(seq) = p.seqs.iter().find(|n| !events.iter().any(|e| e.seq == **n && part(e))) {
        return Err(RpcError::invalid_params(format!("event {seq} is no message, answer or result, so it cannot be pinned or left out")));
    }
    let only_calls = |e: &Event| matches!(&e.kind, EventKind::ModelMessage { message, .. } if message.text().trim().is_empty());
    if let Some(e) = events.iter().find(|e| p.state != ContextItemState::Normal && p.seqs.contains(&e.seq) && only_calls(e)) {
        return Err(RpcError::invalid_params(format!("event {} has calls and no words. Calls stay as long as their results do: choose the results", e.seq)));
    }
    if p.state == ContextItemState::LeftOut {
        let ctx = crate::context::assemble(&events);
        if let Some(seq) = p.seqs.iter().find(|n| !ctx.from.iter().flatten().any(|f| f == *n)) {
            return Err(RpcError::invalid_params(format!("event {seq} is not in the context any more, only the summary that replaced it")));
        }
    }
    let kind = EventKind::ContextChanged { seqs: p.seqs, state: p.state };
    if p.state == ContextItemState::Pinned {
        // What is pinned comes back after every summary. If it filled the room, there would be one summary after the other.
        let room = crate::agent::compact_at(&s, &meta.model) / 4;
        let mut then = events.last().cloned().ok_or_else(|| RpcError::internal("the log is empty"))?;
        then.kind = kind.clone();
        events.push(then);
        let decided = crate::context::decided(&events);
        let text = |e: &Event| match &e.kind {
            EventKind::TurnStarted { text, .. } | EventKind::InputAdded { text, .. } | EventKind::ToolFinished { output: text, .. } => text.len(),
            EventKind::ModelMessage { message, .. } => message.text().len(),
            _ => 0,
        };
        let all = events.iter().filter(|e| decided.get(&e.seq) == Some(&ContextItemState::Pinned)).map(text).sum::<usize>().div_ceil(4) as u64;
        if all > room {
            return Err(RpcError::invalid_params(format!("all that is pinned would be about {all} tokens, and {room} are the most, a quarter of what fits before a summary")));
        }
    }
    // The next request starts differently, as it should.
    lock(&s.live).cached = None;
    s.emit(kind, EventMeta { client_id: Some(client.client_id.clone()), ..Default::default() });
    context(rt, client, &p.session_id)
}

pub(crate) fn context(rt: &Arc<Runtime>, client: &ClientCtx, id: &SessionId) -> Result<ContextGetResult, RpcError> {
    let (meta, events) = of_context(rt, client, id)?;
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
