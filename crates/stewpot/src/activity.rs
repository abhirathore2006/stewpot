//! What the web app shows of a session, worked out from its events.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use serde_json::Value;
use stewpot_protocol::{ContentBlock, DecisionKind, DecisionSource, Event, EventKind, ModelCallPurpose, ToolOutcome, Usage};

/// Lines that were added and removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Lines {
    /// Lines added.
    pub added: u64,
    /// Lines removed.
    pub removed: u64,
}

/// A turn, as the apps show it: what was asked, what was done, and the answer.
#[derive(Clone, Debug, Serialize)]
pub struct FoldedTurn {
    /// Turn ID.
    pub turn_id: String,
    /// `working`, or why it ended: `end_turn`, `interrupted`, `budget`, `error` and so on.
    pub state: String,
    /// What started it.
    pub asked: String,
    /// When it started, RFC 3339.
    pub started_at: String,
    /// What the agent said last.
    pub answer: Option<String>,
    /// From its start to its end.
    pub ms: Option<u64>,
    /// IDs of its calls, in order.
    pub calls: Vec<String>,
    /// Files it changed.
    pub files: BTreeMap<String, Lines>,
}

/// A tool call. What the log does not say is `None`, and never made up.
#[derive(Clone, Debug, Serialize)]
pub struct FoldedCall {
    /// Call ID.
    pub call_id: String,
    /// The turn it belongs to.
    pub turn_id: Option<String>,
    /// Tool name.
    pub tool: String,
    /// What it was called with.
    pub input: Value,
    /// Where it stands.
    pub state: CallState,
    /// When it started to run, RFC 3339.
    pub started_at: Option<String>,
    /// How long it ran.
    pub ms: Option<u64>,
    /// How long somebody took to allow or refuse it.
    pub waited_ms: Option<u64>,
    /// Who or what decided on it last, and how.
    pub decided: Option<Decided>,
    /// Lines added.
    pub added: u64,
    /// Lines removed.
    pub removed: u64,
    /// What came out of it.
    pub output: Option<String>,
}

/// Where a call stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    /// The model asked for it.
    Asked,
    /// It runs.
    Running,
    /// The turn ended before it did.
    Unknown,
    /// How it ended.
    #[serde(untagged)]
    Ended(ToolOutcome),
}

/// A decision on a call.
#[derive(Clone, Debug, Serialize)]
pub struct Decided {
    /// What was decided.
    pub decision: DecisionKind,
    /// What decided it.
    pub source: DecisionSource,
    /// ID of the rule, if one did.
    pub rule: Option<String>,
    /// Why, in words.
    pub reason: String,
}

/// A call of a model.
#[derive(Clone, Debug, Serialize)]
pub struct FoldedModelCall {
    /// The turn it belongs to.
    pub turn_id: Option<String>,
    /// `provider/model`.
    pub model: String,
    /// The next step of a turn, or what else needed a model.
    pub purpose: ModelCallPurpose,
    /// When it started, RFC 3339.
    pub started_at: String,
    /// How long it took.
    pub ms: u64,
    /// Tokens and cost of this call alone.
    pub usage: Usage,
}

/// What kind of answer is waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    /// To answer with `session.approvals().respond(...)`.
    Approval,
    /// To answer with `session.questions().respond(...)`.
    Question,
}

/// Something that waits for a person.
#[derive(Clone, Debug, Serialize)]
pub struct Waiting {
    /// An approval or a question.
    pub kind: WaitingKind,
    /// ID to answer to.
    pub request_id: String,
    /// The call that waits.
    pub call_id: Option<String>,
    /// What is asked, on one line.
    pub text: String,
    /// Since when, RFC 3339.
    pub since: String,
}

/// What a session did, and whom it waits for.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Activity {
    /// Turns, in order.
    pub turns: Vec<FoldedTurn>,
    /// Tool calls, in order.
    pub calls: Vec<FoldedCall>,
    /// Calls of models, in order.
    pub model_calls: Vec<FoldedModelCall>,
    /// What waits for a person now.
    pub waiting: Vec<Waiting>,
    /// All of the session so far.
    pub usage: Option<Usage>,
}

/// Works out from the events of a session what the web app shows of it: turns, calls with their time, model
/// calls with tokens and cost, and what waits for a person. Feed it every event of one session, in order.
#[derive(Clone, Debug, Default)]
pub struct ActivityFolder {
    activity: Activity,
    turns: HashMap<String, usize>,
    calls: HashMap<String, usize>,
    waits: HashMap<String, String>,
}

/// What the events of a session come to.
pub fn fold_activity<'a>(events: impl IntoIterator<Item = &'a Event>) -> Activity {
    let mut f = ActivityFolder::default();
    events.into_iter().for_each(|e| f.push(e));
    f.activity
}

impl ActivityFolder {
    /// What the events so far come to.
    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    /// Feed one event.
    pub fn push(&mut self, e: &Event) {
        let a = &mut self.activity;
        let turn = e.turn_id.as_ref().and_then(|t| self.turns.get(t)).map(|i| &mut a.turns[*i]);
        let call = e.call_id.as_ref().and_then(|c| self.calls.get(c)).map(|i| &mut a.calls[*i]);
        match &e.kind {
            EventKind::TurnStarted { text, .. } => {
                let Some(id) = &e.turn_id else { return };
                self.turns.insert(id.clone(), a.turns.len());
                a.turns.push(FoldedTurn { turn_id: id.clone(), state: "working".into(), asked: text.clone(), started_at: e.ts.clone(), answer: None, ms: None, calls: vec![], files: BTreeMap::new() });
            }
            EventKind::TurnFinished { reason, .. } => {
                let Some(turn) = turn else { return };
                turn.state = reason.clone();
                turn.ms = between(&turn.started_at, &e.ts);
                // A call that was cut off has no end of its own, and nobody has to answer for it any more.
                for c in a.calls.iter_mut().filter(|c| turn.calls.contains(&c.call_id) && matches!(c.state, CallState::Asked | CallState::Running)) {
                    c.state = CallState::Unknown;
                }
                a.waiting.retain(|w| !w.call_id.as_ref().is_some_and(|c| turn.calls.contains(c)));
            }
            EventKind::ModelMessage { message, .. } => {
                let text: String = message.content.iter().filter_map(|b| if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }).collect();
                if let Some(turn) = turn.filter(|_| !text.trim().is_empty()) {
                    turn.answer = Some(text);
                }
            }
            EventKind::UsageUpdated { call, total, model_call, .. } => {
                a.usage = Some(*total);
                if let Some(m) = model_call {
                    a.model_calls.push(FoldedModelCall { turn_id: e.turn_id.clone(), model: format!("{}/{}", m.provider, m.model), purpose: m.purpose, started_at: m.started.clone(), ms: m.duration_ms, usage: *call });
                }
            }
            EventKind::ToolRequested { tool, input, .. } => {
                let (Some(id), None) = (&e.call_id, &call) else { return };
                if let Some(turn) = turn {
                    turn.calls.push(id.clone());
                }
                self.calls.insert(id.clone(), a.calls.len());
                a.calls.push(FoldedCall {
                    call_id: id.clone(),
                    turn_id: e.turn_id.clone(),
                    tool: tool.clone(),
                    input: input.clone(),
                    state: CallState::Asked,
                    started_at: None,
                    ms: None,
                    waited_ms: None,
                    decided: None,
                    added: 0,
                    removed: 0,
                    output: None,
                });
            }
            EventKind::ToolStarted { .. } => {
                if let Some(c) = call {
                    c.state = CallState::Running;
                    c.started_at = Some(e.ts.clone());
                }
            }
            EventKind::ToolFinished { outcome, output, duration_ms, .. } => {
                let Some(c) = call else { return };
                c.state = CallState::Ended(*outcome);
                c.output = Some(output.clone());
                // Without a start in the log, the time that was measured tells how long it was.
                if *outcome != ToolOutcome::Rejected {
                    c.ms = Some(*duration_ms).filter(|ms| *ms > 0).or_else(|| c.started_at.as_ref().and_then(|s| between(s, &e.ts)));
                }
            }
            EventKind::FileChanged { change } => {
                let n = count_diff(&change.diff);
                if let Some(c) = call {
                    (c.added, c.removed) = (c.added + n.added, c.removed + n.removed);
                }
                if let Some(turn) = turn {
                    let f = turn.files.entry(change.path.clone()).or_default();
                    (f.added, f.removed) = (f.added + n.added, f.removed + n.removed);
                }
            }
            EventKind::PolicyDecided { decision, source, rule, reason, .. } => {
                if let Some(c) = call {
                    c.decided = Some(Decided { decision: *decision, source: *source, rule: rule.clone(), reason: reason.clone() });
                }
            }
            EventKind::ApprovalRequested { request_id, summary, .. } => self.wait(WaitingKind::Approval, request_id, e, summary),
            EventKind::QuestionRequested { request_id, question, .. } => self.wait(WaitingKind::Question, request_id, e, question),
            EventKind::ApprovalResolved { request_id, .. } => {
                if let (Some(c), Some(since)) = (call, self.waits.get(request_id)) {
                    c.waited_ms = between(since, &e.ts);
                }
                a.waiting.retain(|w| w.request_id != *request_id);
            }
            EventKind::QuestionResolved { request_id, .. } => a.waiting.retain(|w| w.request_id != *request_id),
            _ => {}
        }
    }

    fn wait(&mut self, kind: WaitingKind, id: &str, e: &Event, text: &str) {
        // A restarted service asks again under the same ID.
        let since = self.waits.entry(id.into()).or_insert_with(|| e.ts.clone()).clone();
        self.activity.waiting.retain(|w| w.request_id != id);
        self.activity.waiting.push(Waiting { kind, request_id: id.into(), call_id: e.call_id.clone(), text: text.into(), since });
    }
}

/// Milliseconds from one time to another.
fn between(from: &str, to: &str) -> Option<u64> {
    let ms = |t: &str| t.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond());
    (ms(to)? - ms(from)?).try_into().ok()
}

/// Lines that a unified diff adds and removes.
fn count_diff(diff: &str) -> Lines {
    let (mut n, mut inside) = (Lines::default(), false);
    for l in diff.split('\n') {
        if l.starts_with("@@") {
            inside = true;
        } else if inside && l.starts_with('+') {
            n.added += 1;
        } else if inside && l.starts_with('-') {
            n.removed += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_come_to_the_same_as_in_the_other_sdks() {
        let shared: Value = serde_json::from_str(include_str!("../../../sdk/conformance/activity.json")).unwrap();
        let events: Vec<Event> = serde_json::from_value(shared["events"].clone()).unwrap();
        let mut f = ActivityFolder::default();
        for (n, e) in events.iter().enumerate() {
            f.push(e);
            if n + 1 == shared["open_after"] {
                assert_eq!(serde_json::to_value(&f.activity().waiting).unwrap(), shared["waiting"]);
            }
        }
        assert_eq!(serde_json::to_value(f.activity()).unwrap(), shared["activity"]);
        assert_eq!(serde_json::to_value(fold_activity(&events)).unwrap(), shared["activity"]);
    }
}
