//! Running a recorded session again with changes (TEL-7).
//!
//! A replay is a new session. It sends the recorded turns to a model again, and the policy decides
//! every call again. What differs from a normal session is where the results of calls come from:
//!
//! - With [`ReplayTools::Record`] nothing runs. A call that was recorded, with the same input, gets
//!   the recorded result; any other call is told that there is none.
//! - With [`ReplayTools::Copy`] the tools in [`LOCAL`] run in an own copy of the project, in the
//!   sandbox and without network. All other tools are answered as above.
//!
//! So a replay never reaches a server, a client, a message box, a schedule or memory: those tools
//! are stand-ins that hold the recorded description and cannot run ([`Recorded`]). There is no
//! option to change that. `docs/replay.md` has the rules in words.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_protocol::{
    Budgets, Event, EventKind, Mode, UntrustedSource, Provenance, ReplayDifference, ReplayReport, ReplayTools, RunFigures, SessionId, ToolKind, ToolOutcome, ToolSpec,
};
use tokio_util::sync::CancellationToken;

use crate::agent::{run_turn, signature, TurnOrigin};
use crate::config::LoadedConfig;
use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::session::{lock, Session, SessionMeta, TurnHandle};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Tools that run in the copy. They read and change files and run commands, all in the sandbox.
const LOCAL: &[&str] = &["core.read", "core.search", "core.edit", "core.shell", crate::code::NAME];
/// This only looks through the session's own list of tools.
const LOOKUP: &str = "core.tool_search";
/// Longest answer and call in a report.
const SHOWN: usize = 4000;
const SHOWN_CALL: usize = 300;
/// Limits when the client names none.
const COST_USD: f64 = 1.0;
const TOKENS: u64 = 1_000_000;

/// What a session remembers about being a replay. It stays one: turns sent to it later follow the
/// same rules, and so do its forks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplayOf {
    /// The recorded session.
    pub session: SessionId,
    /// Last event of the record.
    pub upto: u64,
    /// Where results come from.
    pub tools: ReplayTools,
    /// Build the system prompt anew.
    pub current_prompt: bool,
    /// The mode was not changed: what was allowed then, by whatever, is allowed now.
    pub same_mode: bool,
}

/// A recorded result.
struct Answer {
    seq: u64,
    output: String,
    outcome: ToolOutcome,
    provenance: Provenance,
}

#[derive(Default)]
struct Counts {
    from_record: u32,
    ran: u32,
    missing: Vec<String>,
    needed_person: u32,
}

/// The record a live replay answers from.
pub(crate) struct Replay {
    tools: ReplayTools,
    same_mode: bool,
    events: Vec<Event>,
    /// Folders of the recorded session, and those of this one that stand for them.
    folders: Vec<(String, String)>,
    answers: Mutex<HashMap<String, VecDeque<Answer>>>,
    /// Calls that a person allowed, or anything when the mode is the recorded one.
    allowed: HashSet<String>,
    counts: Mutex<Counts>,
}

/// Put `to` for each `from` that is a whole path or the start of one.
pub fn swap(text: &str, folders: impl Iterator<Item = (String, String)>) -> String {
    let mut out = text.to_string();
    for (from, to) in folders.filter(|(a, b)| !a.is_empty() && a != b) {
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find(&from) {
            let after = &rest[i + from.len()..];
            next.push_str(&rest[..i]);
            let ends = !after.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'));
            next.push_str(if ends { &to } else { &from });
            rest = after;
        }
        next.push_str(rest);
        out = next;
    }
    out
}

fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

/// The folder a session worked in.
fn folder(m: &SessionMeta) -> String {
    crate::paths::normalize(Path::new(m.copy.as_ref().map_or(&m.workspace, |c| &c.path))).display().to_string()
}

impl Replay {
    /// The record for a session in `env`. Without the recorded session no call has an answer.
    pub fn load(rt: &Runtime, of: &ReplayOf, env: &PlanEnv) -> Replay {
        let mut events = rt.events(&of.session).unwrap_or_default();
        events.retain(|e| e.seq <= of.upto);
        let mut folders = vec![];
        if let Some(m) = rt.meta(&of.session) {
            folders.push((folder(&m), env.workspace.display().to_string()));
            folders.push((crate::paths::normalize(&rt.scratch_of(&m)).display().to_string(), env.scratch.display().to_string()));
            let own = |n: &String| env.shared.joined.iter().find(|s| s.0 == *n).map(|s| s.1.display().to_string());
            folders.extend(rt.shared_of(&m).iter().filter_map(|(n, at)| Some((crate::paths::normalize(at).display().to_string(), own(n)?))));
        }
        // As they are in JSON, where Windows paths look different.
        let quoted = |s: &String| serde_json::to_string(s).unwrap_or_default().trim_matches('"').to_string();
        let more: Vec<_> = folders.iter().map(|(a, b)| (quoted(a), quoted(b))).filter(|q| !folders.contains(q)).collect();
        folders.extend(more);
        // A folder inside another one comes first.
        folders.sort_by_key(|f| std::cmp::Reverse(f.0.len()));

        let mut r = Replay { tools: of.tools, same_mode: of.same_mode, events, folders, answers: Default::default(), allowed: Default::default(), counts: Default::default() };
        let mut asked: HashMap<&str, String> = HashMap::new();
        let mut answers: HashMap<String, VecDeque<Answer>> = HashMap::new();
        let mut allowed = HashSet::new();
        for e in &r.events {
            let Some(call) = e.call_id.as_deref() else { continue };
            match &e.kind {
                EventKind::ToolRequested { tool, input, .. } => {
                    asked.insert(call, r.now(&signature(tool, input)));
                }
                EventKind::ApprovalResolved { decision, timed_out: false, .. } if *decision != stewpot_protocol::ApprovalDecision::Reject => {
                    allowed.extend(asked.get(call).cloned());
                }
                // A call that was refused or never ended has no result. The policy decides it again.
                EventKind::ToolFinished { outcome, output, .. } if matches!(outcome, ToolOutcome::Ok | ToolOutcome::Error | ToolOutcome::Timeout | ToolOutcome::Task) => {
                    let Some(sig) = asked.get(call) else { continue };
                    if of.same_mode {
                        allowed.insert(sig.clone());
                    }
                    let answer = Answer { seq: e.seq, output: r.now(output), outcome: *outcome, provenance: e.provenance };
                    answers.entry(sig.clone()).or_default().push_back(answer);
                }
                _ => {}
            }
        }
        r.answers = Mutex::new(answers);
        r.allowed = allowed;
        r
    }

    /// Recorded text, with the folders of now.
    fn now(&self, text: &str) -> String {
        swap(text, self.folders.iter().cloned())
    }

    /// Whether the tool runs, and is not answered from the record.
    pub fn runs(&self, tool: &str) -> bool {
        tool == LOOKUP || self.tools == ReplayTools::Copy && LOCAL.contains(&tool)
    }

    /// A call runs.
    pub fn count_run(&self, tool: &str) {
        lock(&self.counts).ran += u32::from(tool != LOOKUP);
    }

    /// Whether nobody needs to be asked: the same call was allowed in the recorded session, or the
    /// policy is not what is tried and nothing will run.
    pub fn allowed(&self, tool: &str, sig: &str) -> bool {
        self.allowed.contains(sig) || self.same_mode && !self.runs(tool)
    }

    /// Nobody is asked. The call is refused, and counted.
    pub fn refuse(&self) {
        lock(&self.counts).needed_person += 1;
    }

    /// The recorded result of a call. The third equal call gets the third result, and once there are
    /// no more, a call that only reads gets the last one again.
    pub fn answer(&self, s: &Session, spec: &ToolSpec, sig: &str, reads: bool) -> (String, ToolOutcome, Provenance) {
        let found = {
            let mut all = lock(&self.answers);
            all.get_mut(sig).and_then(|q| {
                let a = q.pop_front()?;
                let out = (a.seq, a.output.clone(), a.outcome, a.provenance);
                if reads && q.is_empty() {
                    q.push_back(a);
                }
                Some(out)
            })
        };
        let mut counts = lock(&self.counts);
        let Some((seq, output, outcome, provenance)) = found else {
            counts.missing.push(spec.name.clone());
            let text = "Not run: this session replays a recorded one, and the record has no result for this call. Go on without it.";
            return (text.into(), ToolOutcome::Error, Provenance::System);
        };
        counts.from_record += 1;
        drop(counts);
        self.mark(s, seq);
        (output, outcome, provenance)
    }

    /// Text recorded up to `seq` enters the context. If untrusted content had by then, it has now (SEC-5).
    fn mark(&self, s: &Session, seq: u64) {
        let until = self.events.partition_point(|e| e.seq <= seq);
        let marks: Vec<UntrustedSource> = crate::untrusted::marks_in(&self.events[..until]);
        marks.iter().for_each(|m| s.mark(m.kind, &m.name));
    }

    /// The recorded system prompt.
    fn prompt(&self) -> Option<String> {
        self.events.iter().find_map(|e| match &e.kind {
            EventKind::SessionStarted { system_prompt, .. } => Some(self.now(system_prompt)),
            _ => None,
        })
    }

    /// The tools the recorded session had: those that run, and stand-ins for the rest.
    pub fn tool_set(&self, builtins: Vec<Arc<dyn Tool>>) -> BTreeMap<String, Arc<dyn Tool>> {
        let specs = self.events.iter().rev().find_map(|e| match &e.kind {
            EventKind::SessionStarted { tools, .. } => Some(tools.clone()),
            _ => None,
        });
        let real: HashMap<String, Arc<dyn Tool>> = builtins.into_iter().map(|t| (t.spec().name, t)).filter(|(n, _)| n == LOOKUP || LOCAL.contains(&n.as_str())).collect();
        let one = |spec: ToolSpec| {
            let known = real.get(&spec.name).filter(|_| spec.kind == ToolKind::Builtin).cloned();
            (spec.name.clone(), known.unwrap_or_else(|| Arc::new(Recorded(spec))))
        };
        specs.unwrap_or_default().into_iter().map(one).collect()
    }

    /// The system prompt of the replay. `built` is what a session of now would get.
    pub fn system_prompt(&self, of: &ReplayOf, built: String, extra: Option<&str>, copy: Option<&crate::copies::InCopy>) -> String {
        let Some(mut p) = self.prompt().filter(|_| !of.current_prompt) else { return built };
        if let Some(e) = extra.filter(|e| !e.trim().is_empty()) {
            p.push_str("\n\n");
            p.push_str(e);
        }
        if let Some(c) = copy {
            p = crate::copies::without_notice(&p) + &crate::copies::notice(c);
        }
        p
    }

    /// The recorded turns.
    fn turns(&self) -> Vec<Said> {
        let mut out: Vec<Said> = vec![];
        for e in &self.events {
            match &e.kind {
                // It only went on with calls that had waited.
                EventKind::TurnStarted { .. } if e.cause.as_deref() == Some(crate::context::WAITED) => {}
                EventKind::TurnStarted { text, attachments, .. } => out.push(Said { text: self.now(text), files: attachments.clone(), from: e.provenance, seq: e.seq }),
                EventKind::InputAdded { text, attachments } if !matches!(e.provenance, Provenance::System | Provenance::Hook) => {
                    let Some(last) = out.last_mut() else { continue };
                    last.text = format!("{}\n\n{}", last.text, self.now(text)).trim().to_string();
                    last.files.extend(attachments.iter().cloned());
                    last.seq = e.seq;
                    if e.provenance.is_untrusted() {
                        last.from = e.provenance;
                    }
                }
                _ => {}
            }
        }
        out.retain(|s| !s.text.trim().is_empty() || !s.files.is_empty());
        out
    }
}

/// What the model was told in one turn, with what was added while it ran.
struct Said {
    text: String,
    files: Vec<stewpot_protocol::Attachment>,
    from: Provenance,
    seq: u64,
}

/// A tool of the recorded session that cannot run now. Policy decides with its recorded description.
struct Recorded(ToolSpec);

#[async_trait]
impl Tool for Recorded {
    fn spec(&self) -> ToolSpec {
        self.0.clone()
    }

    fn plan(&self, _: &Value, _: &PlanEnv) -> Result<CallPlan, ToolError> {
        // Rules can name the server.
        let mcp = self.0.name.strip_prefix("mcp.").filter(|_| self.0.kind == ToolKind::Mcp).and_then(|n| n.split_once('.'));
        Ok(CallPlan { summary: self.0.name.clone(), mcp: mcp.map(|(s, t)| (s.into(), t.into())), ..Default::default() })
    }

    async fn run(&self, _: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        Err(ToolError::Failed("this session replays a recorded one; the tool cannot run".into()))
    }
}

/// Take from the configuration all that would reach out of the replay, or answer in place of the model.
pub(crate) fn contain(cfg: &mut LoadedConfig) {
    cfg.hooks.clear();
    for name in cfg.guardrails.without_programs() {
        let note = Some("a replay runs no programs of guardrails".to_string());
        cfg.skipped.push(stewpot_protocol::ConfigItem { kind: "guardrail".into(), name, origin: "replay".into(), note });
    }
    cfg.checks.clear();
    cfg.setup.clear();
    cfg.lsp_servers.clear();
    cfg.mcp_servers.clear();
    cfg.command_tools.clear();
    cfg.served_tools.clear();
    cfg.served_commands.clear();
    cfg.programs.clear();
    cfg.sandbox_allow.clear();
    cfg.network.clear();
    cfg.write_roots.clear();
    cfg.fallback_models.clear();
    cfg.external_agents = Default::default();
    cfg.agents.retain(|_, a| a.model.as_deref().and_then(crate::external_agents::name_in).is_none());
}

/// The mode of a replay, and whether the copy itself is the permission for what runs in it.
pub(crate) fn mode(recorded: Mode, wanted: Option<Mode>, tools: ReplayTools) -> (Mode, bool) {
    match wanted {
        // The policy is what is tried.
        Some(m) => (m, false),
        None => match recorded {
            Mode::Manual | Mode::Dangerous => (Mode::Manual, tools == ReplayTools::Copy),
            m => (m, false),
        },
    }
}

/// Allow rules for what is confined to the copy. The deny list goes first, as always.
pub(crate) fn allow_in_copy() -> Vec<stewpot_protocol::RuleSpec> {
    let rule = |t: &&str| stewpot_protocol::RuleSpec { id: format!("replay.{t}"), after_untrusted: true, matcher: stewpot_protocol::MatcherSpec::Tool { tool: t.to_string() } };
    LOCAL.iter().map(rule).collect()
}

/// The limits: what the client says, else what the session had, else more than the recorded run took.
pub(crate) fn budgets(asked: &Budgets, recorded: &Budgets, took: &RunFigures) -> Budgets {
    let mut b = asked.clone();
    let from_record = Budgets {
        max_tokens: Some(TOKENS.max(took.usage.total_tokens().saturating_mul(3))),
        max_cost_usd: Some(COST_USD),
        max_wall_secs: recorded.max_wall_secs,
        max_steps_per_turn: recorded.max_steps_per_turn,
        max_turns: None,
        max_age_secs: None,
        max_idle_secs: None,
    };
    b.fill_from(&from_record);
    b
}

/// How many turns a record has.
pub(crate) fn turns_in(events: &[Event]) -> u32 {
    let r = Replay { tools: ReplayTools::Record, same_mode: true, events: events.to_vec(), folders: vec![], answers: Default::default(), allowed: Default::default(), counts: Default::default() };
    r.turns().len() as u32
}

/// What a run took.
pub(crate) fn figures(events: &[Event], model: &str) -> RunFigures {
    let mut f = RunFigures { model: model.into(), ..Default::default() };
    let mut calls = HashSet::new();
    let mut began = None;
    for e in events {
        match &e.kind {
            EventKind::TurnStarted { .. } => {
                f.turns += 1;
                began = crate::ids::parse_time(&e.ts);
            }
            EventKind::TurnFinished { result, .. } => {
                if let (Some(a), Some(b)) = (began.take(), crate::ids::parse_time(&e.ts)) {
                    f.duration_ms += (b - a).whole_milliseconds().max(0) as u64;
                }
                f.answer = cut(result.as_deref().unwrap_or_default(), SHOWN);
            }
            EventKind::ModelMessage { .. } => f.steps += 1,
            EventKind::UsageUpdated { total, .. } => f.usage = *total,
            EventKind::ToolRequested { .. } => {
                f.calls += u32::from(e.call_id.as_ref().is_none_or(|c| calls.insert(c)));
            }
            EventKind::ToolFinished { outcome, .. } => match outcome {
                ToolOutcome::Rejected => f.refused += 1,
                ToolOutcome::Error | ToolOutcome::Timeout => f.failed += 1,
                _ => {}
            },
            _ => {}
        }
    }
    f
}

/// The calls of a run, in order.
fn calls(events: &[Event], text: impl Fn(&str) -> String) -> Vec<String> {
    let mut seen = HashSet::new();
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ToolRequested { tool, input, .. } if e.call_id.as_ref().is_none_or(|c| seen.insert(c)) => Some(text(&signature(tool, input))),
            _ => None,
        })
        .collect()
}

fn report(s: &Session, r: &Replay, recorded_model: &str, reason: &str, turns_left: u32) -> ReplayReport {
    let mine = s.log.read_from(1).unwrap_or_default();
    let (then, now) = (calls(&r.events, |t| r.now(t)), calls(&mine, str::to_string));
    let first = (0..then.len().max(now.len())).find(|i| then.get(*i) != now.get(*i));
    let mut left: HashMap<&str, u32> = HashMap::new();
    then.iter().for_each(|c| *left.entry(c).or_default() += 1);
    let same = now.iter().filter(|c| left.get_mut(c.as_str()).filter(|n| **n > 0).map(|n| *n -= 1).is_some()).count();
    let (of, model) = {
        let m = lock(&s.meta);
        (m.replay.as_ref().map(|r| r.session.clone()).unwrap_or_default(), m.model.clone())
    };
    let c = lock(&r.counts);
    ReplayReport {
        of,
        reason: reason.into(),
        turns_left,
        recorded: figures(&r.events, recorded_model),
        replayed: figures(&mine, &model),
        same_calls: same as u32,
        first_difference: first.map(|i| ReplayDifference {
            call: i as u32 + 1,
            recorded: then.get(i).map(|c| cut(c, SHOWN_CALL)),
            replayed: now.get(i).map(|c| cut(c, SHOWN_CALL)),
        }),
        from_record: c.from_record,
        ran: c.ran,
        not_in_record: c.missing.clone(),
        needed_person: c.needed_person,
    }
}

/// Send the recorded turns, one after the other, and say how it went. `request` replaces the first.
pub(crate) async fn drive(rt: Arc<Runtime>, s: Arc<Session>, client: Option<String>, request: Option<String>, recorded_model: String) {
    let Some(r) = &s.replay else { return };
    let mut turns = r.turns();
    if let (Some(text), Some(first)) = (request, turns.first_mut()) {
        // The words are the user's now, but what came before them in the record still counts.
        (first.text, first.from) = (text, Provenance::User);
    }
    let all = turns.len();
    let mut reason = "finished".to_string();
    let mut sent = 0;
    for t in turns {
        let turn_id = crate::ids::new_id("turn");
        let cancel = CancellationToken::new();
        let busy = s.at_work().await || {
            let mut turn = lock(&s.turn);
            let busy = turn.is_some();
            if !busy {
                *turn = Some(TurnHandle::new(turn_id.clone(), cancel.clone()));
            }
            busy
        };
        // Somebody closed it, or sends turns of their own.
        if busy || rt.stopping.is_cancelled() || rt.live(&s.id).is_none() {
            if !busy {
                lock(&s.turn).take();
            }
            reason = "interrupted".into();
            break;
        }
        r.mark(&s, t.seq);
        let origin = TurnOrigin { provenance: t.from, client: client.clone(), cause: None, key: None, queued: false, attachments: t.files };
        run_turn(rt.clone(), s.clone(), turn_id.clone(), t.text, None, origin, cancel).await;
        sent += 1;
        let end = s.log.read_from(1).unwrap_or_default().into_iter().rev().find_map(|e| match e.kind {
            EventKind::TurnFinished { reason, .. } if e.turn_id.as_deref() == Some(&turn_id) => Some(reason),
            _ => None,
        });
        match end.as_deref() {
            Some("end_turn") => {}
            other => {
                reason = other.unwrap_or("error").into();
                break;
            }
        }
    }
    let report = report(&s, r, &recorded_model, &reason, (all - sent) as u32);
    s.emit(EventKind::ReplayFinished { report }, EventMeta::default());
    let _ = s.log.sync();
    s.save_meta();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_only_replaced_where_its_name_ends() {
        let to = |t: &str| swap(t, [("/w/app".to_string(), "/copies/1/app".to_string())].into_iter());
        assert_eq!(to("cat /w/app/a.txt /w/app2/b /w/app"), "cat /copies/1/app/a.txt /w/app2/b /copies/1/app");
        assert_eq!(to("/w/app-old \"/w/app\""), "/w/app-old \"/copies/1/app\"");
    }

    #[test]
    fn a_named_mode_is_tried_as_it_is() {
        assert_eq!(mode(Mode::Dangerous, None, ReplayTools::Copy), (Mode::Manual, true));
        assert_eq!(mode(Mode::Manual, None, ReplayTools::Record), (Mode::Manual, false));
        assert_eq!(mode(Mode::Auto, None, ReplayTools::Copy), (Mode::Auto, false));
        assert_eq!(mode(Mode::Dangerous, Some(Mode::Manual), ReplayTools::Copy), (Mode::Manual, false));
    }

    #[test]
    fn there_is_always_a_limit() {
        let took = RunFigures { usage: stewpot_protocol::Usage { input_tokens: 900_000, ..Default::default() }, ..Default::default() };
        let b = budgets(&Budgets { max_cost_usd: Some(0.2), ..Default::default() }, &Budgets { max_steps_per_turn: Some(9), max_tokens: Some(5), ..Default::default() }, &took);
        assert_eq!((b.max_cost_usd, b.max_tokens, b.max_steps_per_turn), (Some(0.2), Some(2_700_000), Some(9)));
    }
}
