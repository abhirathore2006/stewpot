//! `agent/team` (CLD-39): who is doing what, who waits for whom, and what it costs. Everything is
//! read from the session logs and the store, so agents that run in another process show up too.

use std::collections::BTreeMap;
use std::sync::Arc;

use stewpot_protocol::{Activity, AgentState, SharedTaskState, Event, EventKind, RpcError, SessionId, TeamListResult, TeamMember, TeamSubagent};

use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::lock;

/// Longest text shown of a task or a call.
const SHOWN: usize = 160;

#[derive(Clone, Default)]
struct Now {
    activity: Activity,
    detail: String,
    waiting_for: Option<String>,
    since: Option<String>,
    last: Option<String>,
    /// Subagents that have not finished: session, name and task.
    subagents: Vec<(SessionId, String, String)>,
}

fn short(s: &str) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(SHOWN) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

fn call(tool: &str, input: &serde_json::Value) -> String {
    let main = ["command", "path", "to", "task", "pattern", "query", "action"].iter().find_map(|k| input.get(k).and_then(|v| v.as_str()));
    short(&format!("{} {}", tool.trim_start_matches("core."), main.unwrap_or_default()))
}

/// What a turn is about when the harness started it by itself. Its text is written for the model.
fn started_by(cause: Option<&str>, sender: &str) -> Option<String> {
    let cause = cause?;
    let what = match cause.split(':').next()? {
        "message" if cause == "message:kept" => "messages that came in earlier",
        "message" => return Some(format!("a message from {sender}")),
        "late" => "something that finished earlier",
        "restart" => "going on after a restart",
        "agent" => "going on after a pause",
        "timer" => "a timer it set",
        "task" => "the result of a background task",
        "question" => "a question of a subagent",
        _ => return None,
    };
    Some(what.into())
}

/// What a session is doing, from the events of its latest turn. They are taken one by one.
#[derive(Default)]
pub(crate) struct Follow {
    n: Now,
    calls: BTreeMap<u64, Call>,
    asked: Vec<(String, String, String, String)>,
    sender: String,
}

/// Its ID, what it is, whom it waits for, and since when it runs.
type Call = (Option<String>, String, Option<String>, String);

impl Follow {
    pub(crate) fn take(&mut self, e: &Event) {
        let Follow { n, calls, asked, sender } = self;
        n.last = Some(e.ts.clone());
        match &e.kind {
            EventKind::MessageReceived { from, .. } => sender.clone_from(from),
            EventKind::TurnStarted { text, .. } => {
                (*calls, *asked) = (BTreeMap::new(), vec![]);
                *n = Now { activity: Activity::Working, detail: started_by(e.cause.as_deref(), sender).unwrap_or_else(|| short(text)), since: Some(e.ts.clone()), last: n.last.take(), ..Now::default() };
            }
            EventKind::TurnFinished { .. } => {
                // Subagents in the background go on after the turn.
                *n = Now { subagents: std::mem::take(&mut n.subagents), since: Some(e.ts.clone()), last: n.last.take(), ..Now::default() };
                (*calls, *asked) = (BTreeMap::new(), vec![]);
            }
            EventKind::ToolRequested { tool, input, .. } => {
                let answer_from = (tool == "core.message" && input["wait"] == true).then(|| input["to"].as_str().unwrap_or_default().to_string());
                calls.insert(e.seq, (e.call_id.clone(), call(tool, input), answer_from, e.ts.clone()));
            }
            EventKind::ToolFinished { .. } => calls.retain(|_, c| c.0 != e.call_id),
            EventKind::ApprovalRequested { request_id, summary, lead, .. } => {
                asked.retain(|a| a.0 != *request_id);
                asked.push((request_id.clone(), short(summary), lead.as_ref().map_or("you".into(), |l| format!("you or {l}")), e.ts.clone()));
            }
            EventKind::QuestionRequested { request_id, question, lead, .. } => {
                asked.retain(|a| a.0 != *request_id);
                asked.push((request_id.clone(), short(question), lead.as_ref().map_or("you".into(), |l| format!("you or {l}")), e.ts.clone()));
            }
            EventKind::ApprovalResolved { request_id, .. } | EventKind::QuestionResolved { request_id, .. } => asked.retain(|a| a.0 != *request_id),
            EventKind::SubagentStarted { subagent, name, task } => n.subagents.push((subagent.clone(), name.clone(), short(task))),
            EventKind::SubagentFinished { subagent, .. } => n.subagents.retain(|w| w.0 != *subagent),
            _ => {}
        }
    }

    fn now(&self) -> Now {
        let mut n = self.n.clone();
        if n.activity != Activity::Working {
            return n;
        }
        if let Some((_, what, who, at)) = self.asked.last().cloned() {
            (n.activity, n.detail, n.waiting_for, n.since) = (Activity::Waiting, what, Some(who), Some(at));
        } else if let Some((_, what, answer_from, at)) = self.calls.values().last().cloned() {
            (n.detail, n.since) = (what, Some(at));
            if let Some(who) = answer_from {
                (n.activity, n.waiting_for) = (Activity::Waiting, Some(who));
            }
        }
        n
    }
}

fn now(events: Vec<Event>) -> Now {
    let mut f = Follow::default();
    events.iter().for_each(|e| f.take(e));
    f.now()
}

/// What an open session is at, if it is at something.
pub(crate) fn doing(rt: &Runtime, id: &SessionId) -> Option<String> {
    let s = rt.live(id)?;
    let n = lock(&s.follow).now();
    let what = match (n.activity, n.waiting_for) {
        (Activity::Idle, _) => return None,
        (_, Some(who)) => format!("waits for {}: {}", short(&who), n.detail),
        _ => n.detail,
    };
    // Once more, as a key with a colour in it was none before.
    let what = s.mask.at(stewpot_protocol::MaskPlace::Stored).text(&crate::tasks::plain(&what)).into_owned();
    Some(what).filter(|d| !d.is_empty())
}

fn subagents(rt: &Runtime, found: Vec<(SessionId, String, String)>, depth: usize) -> Vec<TeamSubagent> {
    if depth > crate::subagent::MAX_DEPTH {
        return vec![];
    }
    let one = |(session_id, name, task): (SessionId, String, String)| {
        let n = now(rt.events(&session_id).unwrap_or_default());
        TeamSubagent { name, task, activity: n.activity, detail: n.detail, waiting_for: n.waiting_for, subagents: subagents(rt, n.subagents, depth + 1), session_id }
    };
    found.into_iter().map(one).collect()
}

pub(crate) fn list(rt: &Arc<Runtime>, client: &ClientCtx) -> TeamListResult {
    let tasks = if client.sessions.is_none() { crate::shared_tasks::list(rt, &client.owner, None) } else { vec![] };
    let agents = crate::agents::list(rt, client).agents;
    let named: BTreeMap<String, String> = agents.iter().map(|a| (a.session_id.0.clone(), a.spec.name.clone())).collect();
    let members = agents
        .into_iter()
        .map(|a| {
            let mut n = now(rt.events(&a.session_id).unwrap_or_default());
            if a.state != AgentState::Active {
                // Its turn was cut short.
                (n.activity, n.waiting_for) = (Activity::Idle, None);
                n.detail.clear();
            }
            // Agents write to each other by name or by session.
            for (id, name) in &named {
                n.detail = n.detail.replace(id, name);
            }
            TeamMember {
                lead: a.spec.lead.map(|l| l.agent),
                tasks: tasks
                    .iter()
                    .filter(|t| t.state == SharedTaskState::Claimed && t.claimed_by.as_deref() == Some(a.spec.name.as_str()))
                    .map(|t| format!("{} {}", t.id, t.title))
                    .collect(),
                name: a.spec.name,
                state: a.state,
                activity: n.activity,
                detail: n.detail,
                // A session can be written to by its ID.
                waiting_for: n.waiting_for.map(|w| named.get(&w).cloned().unwrap_or(w)),
                since: n.since,
                last_event_at: n.last,
                subagents: subagents(rt, n.subagents, 0),
                session_id: a.session_id,
                usage: a.usage,
                today: a.today,
            }
        })
        .collect();
    TeamListResult { members }
}

/// Change the state of an agent and, with `team`, of every agent below it. Lead agents go first when
/// stopping, so they do not hand out work to agents that are about to stop.
pub(crate) async fn set_state(rt: &Arc<Runtime>, client: &ClientCtx, p: stewpot_protocol::AgentStateParams, state: AgentState) -> Result<stewpot_protocol::AgentInfo, RpcError> {
    let first = crate::agents::set_state(rt, client, &p.name, state).await?;
    if p.team {
        let all = crate::agents::list(rt, client).agents;
        let mut group = vec![p.name];
        let mut i = 0;
        while i < group.len() {
            for a in &all {
                if a.spec.lead.as_ref().is_some_and(|l| l.agent == group[i]) && !group.contains(&a.spec.name) {
                    group.push(a.spec.name.clone());
                }
            }
            i += 1;
        }
        for name in &group[1..] {
            // Pausing a stopped agent would open it up again.
            if state == AgentState::Paused && all.iter().any(|a| a.spec.name == *name && a.state == AgentState::Stopped) {
                continue;
            }
            crate::agents::set_state(rt, client, name, state).await?;
        }
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_the_harness_starts_are_named_in_plain_words() {
        let turn = |cause: Option<&str>| {
            let event = |seq: u64, cause: Option<&str>, kind: serde_json::Value| {
                let mut e = serde_json::json!({"session_id": "s", "seq": seq, "ts": "2026-01-01T00:00:00Z", "provenance": "system", "cause": cause});
                e.as_object_mut().unwrap().extend(kind.as_object().unwrap().clone());
                serde_json::from_value::<Event>(e).unwrap()
            };
            let received = serde_json::json!({"type": "message.received", "message_id": "m", "from": "ann", "text": "hi", "hops": 0});
            let started = serde_json::json!({"type": "turn.started", "text": "[Stewpot: for the model]"});
            now(vec![event(1, None, received), event(2, cause, started)]).detail
        };
        assert_eq!(turn(Some("message:msg_1")), "a message from ann");
        assert_eq!(turn(Some("message:kept")), "messages that came in earlier");
        for cause in ["restart", crate::context::WAITED, "agent:resumed", "timer:t1", "task:t1", "question:req_1"] {
            assert!(!turn(Some(cause)).contains("Stewpot"), "{cause}");
        }
        // What a person or a schedule asked is shown as it is.
        assert_eq!(turn(None), "[Stewpot: for the model]");
        assert_eq!(turn(Some("schedule:daily")), "[Stewpot: for the model]");
    }
}
