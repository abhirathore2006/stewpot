//! `core.message`: send a message to another session of the same owner (MSG-1 to
//! MSG-7). Delivery goes through the same in-process mailbox as `message/send`.
//! Hop counts and a per-session budget stop agents from looping (MSG-7).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ErrorCode, Event, EventKind, Scope, SessionId, ToolKind, ToolSpec};

use crate::ids::new_id;
use crate::runtime::Runtime;
use crate::session::{lock, Session, SessionMeta};
use crate::store;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Most hops a message chain may take before sending is refused (MSG-7).
pub const MAX_HOPS: u32 = 4;
/// Most messages one session may send while it is open (MSG-7).
pub const MAX_MESSAGES: u32 = 50;

/// Hop count of the message the session is acting on: the hops of the latest
/// message it received, unless a client turn started after it, which resets to 0.
pub fn current_hops(s: &Session) -> u32 {
    let mut hops = 0;
    for e in s.log.read_from(1).unwrap_or_default() {
        match &e.kind {
            EventKind::MessageReceived { hops: h, .. } => hops = *h,
            EventKind::TurnStarted { .. } if e.client_id.is_some() => hops = 0,
            _ => {}
        }
    }
    hops
}

/// The hop count of a message the session sends now, or why it may not send one.
pub(crate) fn next_hop(s: &Session) -> Result<u32, String> {
    let hops = current_hops(s) + 1;
    if hops > MAX_HOPS {
        return Err(format!("Not sent: this message would be hop {hops} of a chain between sessions, over the limit of {MAX_HOPS}."));
    }
    Ok(hops)
}

/// Find a session of `owner` by ID or name.
pub fn resolve(rt: &crate::runtime::Runtime, owner: &str, to: &str) -> Option<SessionMeta> {
    let id = SessionId(to.to_string());
    if id.is_well_formed() {
        return rt.meta(&id).filter(|m| m.owner == owner);
    }
    rt.all_meta().into_iter().find(|m| m.owner == owner && m.name.as_deref() == Some(to))
}

/// Messages for sessions that could not take them yet.
const MAIL: &str = "mail.json";
/// Most messages kept for one session.
const MAX_KEPT: usize = 100;
/// How long a sender waits for an answer, unless it says otherwise.
const WAIT: u64 = 600;
const MAX_WAIT: u64 = 3600;
/// Longest a sender keeps waiting while the other agent needs an approval.
const APPROVAL_WAIT: Duration = Duration::from_secs(60);
/// How often another process is looked at.
const LOOK: Duration = Duration::from_millis(500);
/// Added to a message whose sender waits.
const REPLY_HINT: &str = "\n[The sender is waiting. Your last text in this turn is sent back as the answer, so do not send a message.]";

#[derive(Clone, Serialize, Deserialize)]
struct Mail {
    to: SessionId,
    id: String,
    from: String,
    text: String,
    hops: u32,
    /// Untrusted content may be in it (SEC-5). Unknown for one kept before that was written down.
    #[serde(default = "yes", alias = "outside")]
    untrusted: bool,
}

fn yes() -> bool {
    true
}

/// Where a message went.
pub(crate) enum Posted {
    /// To the open session.
    Delivered(Arc<Session>),
    /// Kept until the session can take it.
    Kept,
}

/// Send a message to a session, or keep it when the session is stopped or open in another process.
/// `untrusted`: whether untrusted content may be in it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn post(rt: &Arc<Runtime>, owner: &str, to: &SessionMeta, id: &str, from: &str, text: &str, hops: u32, untrusted: bool) -> Result<Posted, String> {
    let client = crate::extras::system_client(owner, "message", vec![Scope::SendTurns]);
    let e = match crate::dispatch::live_session(rt, &client, &to.session_id).await {
        Ok(s) => {
            crate::extras::deliver_and_wake(rt, &s, id, from, text, hops, untrusted);
            return Ok(Posted::Delivered(s));
        }
        Err(e) => e,
    };
    // A closed session is only opened again if it is an agent's.
    if e.data.code != ErrorCode::Conflict || (to.closed && !crate::agents::held(rt, to)) {
        return Err(e.message);
    }
    let kept = store::wait_lock(&*rt.store, "mail").map_err(|e| e.to_string())?;
    let mut all: Vec<Mail> = store::read_json(&*rt.store, MAIL).map_err(|e| e.to_string())?;
    if all.iter().filter(|m| m.to == to.session_id).count() >= MAX_KEPT {
        return Err(format!("{MAX_KEPT} messages are already waiting for it"));
    }
    all.push(Mail { to: to.session_id.clone(), id: id.into(), from: from.into(), text: text.into(), hops, untrusted });
    store::put_json(&*rt.store, MAIL, &all).map_err(|e| e.to_string())?;
    drop(kept);
    Ok(Posted::Kept)
}

/// Move the messages kept for this session into its inbox. Whether there were any.
pub(crate) fn collect(rt: &Arc<Runtime>, s: &Arc<Session>) -> bool {
    let mine = |m: &Mail| m.to == s.id;
    if !store::get_json::<Vec<Mail>>(&*rt.store, MAIL).is_some_and(|all| all.iter().any(mine)) {
        return false;
    }
    let Ok(_g) = store::wait_lock(&*rt.store, "mail") else { return false };
    let Ok(mut all) = store::read_json::<Vec<Mail>>(&*rt.store, MAIL) else { return false };
    let before = all.len();
    // Into the log first: after a crash in between, the message ID stops a second delivery.
    for m in all.iter().filter(|m| mine(m)) {
        crate::extras::deliver_message(rt, s, &m.id, &m.from, &m.text, m.hops, m.untrusted);
    }
    let _ = s.log.sync();
    all.retain(|m| !mine(m));
    if let Err(e) = store::put_json(&*rt.store, MAIL, &all) {
        tracing::error!("could not update the kept messages: {e}");
    }
    all.len() < before
}

/// The service gives kept messages to every session that can take them now.
pub(crate) async fn hand_out(rt: &Arc<Runtime>) {
    let all: Vec<Mail> = store::get_json(&*rt.store, MAIL).unwrap_or_default();
    let to: std::collections::HashSet<SessionId> = all.into_iter().map(|m| m.to).collect();
    for id in to {
        let Some(m) = rt.meta(&id).filter(|m| !m.closed && !crate::agents::held(rt, m)) else { continue };
        let client = crate::extras::system_client(&m.owner, "message", vec![Scope::SendTurns]);
        // Opening it collects them. When another process has it, they stay for that one.
        if let Ok(s) = crate::dispatch::live_session(rt, &client, &id).await {
            collect(rt, &s);
            crate::extras::wake(rt, &s, "message:kept".into(), crate::extras::MESSAGES_KEPT.into());
        }
    }
}

/// A process that is not the service takes the messages kept for the sessions it has open, also while they are idle.
pub(crate) fn watch(rt: &Arc<Runtime>) {
    let Ok(on) = tokio::runtime::Handle::try_current() else { return };
    if rt.cfg.service {
        return;
    }
    let weak = Arc::downgrade(rt);
    on.spawn(async move {
        loop {
            tokio::time::sleep(LOOK).await;
            let Some(rt) = weak.upgrade().filter(|rt| !rt.stopping.is_cancelled()) else { return };
            let all: Vec<Mail> = store::get_json(&*rt.store, MAIL).unwrap_or_default();
            let live: Vec<Arc<Session>> = lock(&rt.sessions).values().filter(|s| all.iter().any(|m| m.to == s.id)).cloned().collect();
            for s in live.into_iter().filter(|s| !crate::agents::held(&rt, &lock(&s.meta).clone())) {
                // Its own turn may have been first.
                if collect(&rt, &s) {
                    crate::extras::wake(&rt, &s, "message:kept".into(), crate::extras::MESSAGES_KEPT.into());
                }
            }
        }
    });
}

/// Count a message towards the session's budget.
pub(crate) fn count(rt: &Runtime, s: &Session) -> Result<(), String> {
    let mut sent = lock(&rt.longrun.sent);
    let n = sent.entry(s.id.clone()).or_insert(0);
    if *n >= MAX_MESSAGES {
        return Err(format!("Not sent: this session has used its budget of {MAX_MESSAGES} messages."));
    }
    *n += 1;
    Ok(())
}

/// Which sessions wait for which, in all processes.
const ASKING: &str = "asking.json";

#[derive(Clone, Serialize, Deserialize)]
struct Waits {
    me: SessionId,
    to: SessionId,
    /// It is over then at the latest, whatever became of its process.
    until: String,
}

/// Marks a session as waiting for another, until dropped.
struct Asking<'a> {
    rt: &'a Runtime,
    me: SessionId,
}

impl<'a> Asking<'a> {
    /// `None` when `to` is itself waiting for `me`, directly or through others: nobody would answer.
    fn start(rt: &'a Runtime, me: &SessionId, to: &SessionId, wait: Duration) -> std::io::Result<Option<Self>> {
        let _g = store::wait_lock(&*rt.store, "asking")?;
        let now = time::OffsetDateTime::now_utc();
        let mut all: Vec<Waits> = store::read_json(&*rt.store, ASKING)?;
        // Its own from before a crash goes too: a session waits once at a time.
        all.retain(|w| w.me != *me && crate::ids::parse_time(&w.until).is_some_and(|t| t > now));
        let mut at = to;
        // Each session is there once at most, so more steps than that would be a circle of others.
        for _ in 0..all.len() {
            let Some(next) = all.iter().find(|w| w.me == *at && open_somewhere(rt, at)) else { break };
            if next.to == *me {
                return Ok(None);
            }
            at = &next.to;
        }
        all.push(Waits { me: me.clone(), to: to.clone(), until: crate::ids::at_second((now + wait).unix_timestamp() + 1).unwrap_or_default() });
        write_asking(rt, &all)?;
        Ok(Some(Asking { rt, me: me.clone() }))
    }
}

/// Not a record that a backup has: it says what is so now.
fn write_asking(rt: &Runtime, all: &[Waits]) -> std::io::Result<()> {
    rt.store.put(ASKING, &serde_json::to_vec(all)?)
}

/// Whether a session is open, here or in another process.
fn open_somewhere(rt: &Runtime, id: &SessionId) -> bool {
    rt.live(id).is_some() || rt.store.log_is_held(id).unwrap_or(false)
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        let gone = || -> std::io::Result<()> {
            let _g = store::wait_lock(&*self.rt.store, "asking")?;
            let mut all: Vec<Waits> = store::read_json(&*self.rt.store, ASKING)?;
            all.retain(|w| w.me != self.me);
            write_asking(self.rt, &all)
        };
        if let Err(e) = gone() {
            tracing::warn!("could not note that a session waits no more: {e}");
        }
    }
}

/// Where the events of the other session come from.
enum Seen {
    Here(tokio::sync::broadcast::Receiver<Event>),
    Elsewhere(Followed),
}

/// The log of a session that another process has open. Only reading it again shows what is new.
struct Followed {
    rt: Arc<Runtime>,
    id: SessionId,
    /// Up to where it was read.
    seq: u64,
    new: std::collections::VecDeque<Event>,
}

impl Followed {
    async fn next(&mut self) -> Result<Event, tokio::sync::broadcast::error::RecvError> {
        let mut last = false;
        loop {
            if let Some(e) = self.new.pop_front() {
                return Ok(e);
            }
            if last {
                return Err(tokio::sync::broadcast::error::RecvError::Closed);
            }
            let began = std::time::Instant::now();
            // Asked first: what is in the log of one that nobody has open is all there will be.
            last = !self.rt.store.log_is_held(&self.id).unwrap_or(true);
            let after = self.seq;
            self.new.extend(self.rt.events(&self.id).unwrap_or_default().into_iter().filter(|e| e.seq > after));
            self.seq = self.new.back().map_or(after, |e| e.seq);
            if self.new.is_empty() && !last {
                // A long log is read less often.
                tokio::time::sleep(LOOK.max(began.elapsed() * 20)).await;
            }
        }
    }
}

impl Seen {
    async fn recv(&mut self) -> Result<Event, tokio::sync::broadcast::error::RecvError> {
        match self {
            Seen::Here(events) => events.recv().await,
            Seen::Elsewhere(log) => log.next().await,
        }
    }
}

/// Wait for the end of the turn in which the other session reads the message.
async fn answer(events: &mut Seen, seen_as: &str, me: Option<&str>, patience: Duration) -> String {
    use tokio::sync::broadcast::error::RecvError;
    let mut turn = None;
    let mut checked = None;
    let mut stuck: Option<(tokio::time::Instant, String)> = None;
    loop {
        let next = async {
            match &stuck {
                Some((until, _)) => tokio::time::timeout_at(*until, events.recv()).await.ok(),
                None => Some(events.recv().await),
            }
        };
        let Some(next) = next.await else {
            let what = stuck.map(|(_, s)| s).unwrap_or_default();
            return format!("No answer yet: that agent needs the user's approval for \"{what}\". It goes on when the user decides. Ask again later, or tell the user.");
        };
        let e = match next {
            Ok(e) => e,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return "The other session closed without answering.".into(),
        };
        match e.kind {
            EventKind::InputAdded { text, .. } if text == seen_as || e.provenance == stewpot_protocol::Provenance::OtherSession && crate::guardrails::has_mark(&text) => turn = e.turn_id,
            EventKind::ApprovalRequested { summary, .. } if turn.is_some() && e.turn_id == turn => {
                stuck = Some((tokio::time::Instant::now() + patience, summary));
            }
            EventKind::ApprovalResolved { .. } if e.turn_id == turn => stuck = None,
            // It waits for this one, which can only answer when it does not wait itself.
            EventKind::QuestionRequested { lead: Some(lead), .. } if me == Some(&lead) => {
                return "No answer yet: that agent has a question for you, which comes to you as a message. Answer it with core.answer. It goes on then, and you can ask it again.".into();
            }
            EventKind::ChecksFinished { .. } if turn.is_some() && e.turn_id == turn => {
                checked = stewpot_protocol::checks_line([&e].into_iter()).or(checked);
            }
            EventKind::TurnFinished { reason, result, .. } if turn.is_some() && e.turn_id == turn => {
                let checked = checked.map(|c| format!("\n\n[Stewpot: {c}]")).unwrap_or_default();
                return match result {
                    Some(r) if reason == "end_turn" => format!("Answer:\n{r}"),
                    Some(r) => format!("It stopped without a full answer ({reason}): {r}"),
                    None => format!("It stopped without an answer ({reason})."),
                } + &checked;
            }
            _ => {}
        }
    }
}

/// Whether a session waits for the answer of this agent, by its log.
fn asks(events: &[Event], me: &str) -> bool {
    let mut open = std::collections::HashSet::new();
    for e in events {
        match &e.kind {
            EventKind::QuestionRequested { request_id, lead: Some(lead), .. } if lead == me => drop(open.insert(request_id)),
            EventKind::QuestionResolved { request_id, .. } => drop(open.remove(request_id)),
            EventKind::TurnFinished { .. } => open.clear(),
            _ => {}
        }
    }
    !open.is_empty()
}

/// The `core.message` tool.
pub struct MessageTool;

#[async_trait]
impl Tool for MessageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.message".into(),
            description: "Send a message to another session you can see, by session ID or name. It arrives in that \
                          session as untrusted input from you and may wake it. Share files by path, not by pasting them. \
                          Set wait to get its answer back from this call; otherwise the call returns at once. \
                          A message to a stopped agent is kept for it."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "Recipient session ID or name"},
                    "text": {"type": "string"},
                    "wait": {"type": "boolean", "description": "Wait for the answer"},
                    "wait_seconds": {"type": "integer", "minimum": 1, "maximum": MAX_WAIT, "description": "How long to wait (default 600)"}
                },
                "required": ["to", "text"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                effect: Effect::Mutating,
                idempotent: false,
                parallel: false,
                timeout_ms: Some((MAX_WAIT + 60) * 1000),
                ..CapabilityDecl::read_only()
            },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let to = input.get("to").and_then(Value::as_str).unwrap_or_default();
        if to.trim().is_empty() {
            return Err(ToolError::InvalidInput("to is empty".into()));
        }
        let text: String = input.get("text").and_then(Value::as_str).unwrap_or_default().chars().take(100).collect();
        Ok(CallPlan { summary: format!("message to {to}: {text}"), effect: Some(Effect::Mutating), ..Default::default() })
    }

    async fn run(&self, input: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("messaging is not available here".into()))?;
        let to = input.get("to").and_then(Value::as_str).unwrap_or_default();
        let text = &h.session.mask.at(stewpot_protocol::MaskPlace::Stored).text(input.get("text").and_then(Value::as_str).unwrap_or_default());
        let owner = lock(&h.session.meta).owner.clone();
        let Some(target) = resolve(&h.rt, &owner, to) else {
            return Ok(ToolResult::error(format!("No session {to} that you can see.")));
        };
        if target.session_id == h.session.id {
            return Ok(ToolResult::error("You cannot send a message to yourself."));
        }
        let hops = match next_hop(&h.session) {
            Ok(n) => n,
            Err(why) => return Ok(ToolResult::error(why)),
        };
        // Its own line, so that the lock is free again: this looks at all sessions above both.
        let me = lock(&h.session.meta).clone();
        if let Err(why) = crate::agents::may_reach(&h.rt, &me, &target) {
            return Ok(ToolResult::error(format!("Not sent. {why}")));
        }
        let wait = input.get("wait").and_then(Value::as_bool).unwrap_or(false);
        let secs = input.get("wait_seconds").and_then(Value::as_u64).unwrap_or(WAIT).clamp(1, MAX_WAIT);
        let asking = match wait.then(|| Asking::start(&h.rt, &h.session.id, &target.session_id, Duration::from_secs(secs))).transpose() {
            Ok(a) => a.flatten(),
            Err(e) => return Ok(ToolResult::error(format!("Not sent: {e}"))),
        };
        if wait && asking.is_none() {
            return Ok(ToolResult::error("Not sent: that session is waiting for your answer, so neither would go on. Send it without wait, or just finish your turn: your last text is the answer."));
        }
        if let Err(why) = count(&h.rt, &h.session) {
            return Ok(ToolResult::error(why));
        }
        // Listen before sending, so a quick answer is not missed.
        let client = crate::extras::system_client(&owner, "message", vec![Scope::SendTurns]);
        let mut events = match crate::dispatch::live_session(&h.rt, &client, &target.session_id).await {
            Ok(s) if wait => Some(Seen::Here(s.log.subscribe())),
            Err(_) if wait && !target.closed && h.rt.store.log_is_held(&target.session_id).unwrap_or(false) => {
                let seq = h.rt.events(&target.session_id).unwrap_or_default().last().map_or(0, |e| e.seq);
                Some(Seen::Elsewhere(Followed { rt: h.rt.clone(), id: target.session_id.clone(), seq, new: Default::default() }))
            }
            _ => None,
        };
        // It reads nothing before it has its answer. A question from now on is among the events.
        if events.is_some() && me.agent.as_deref().is_some_and(|me| asks(&h.rt.events(&target.session_id).unwrap_or_default(), me)) {
            return Ok(ToolResult::error("Not sent: that agent waits for your answer to its question, which came to you as a message. Answer it with core.answer first."));
        }
        let sent = if wait { format!("{text}{REPLY_HINT}") } else { text.to_string() };
        let (message_id, from) = (new_id("msg"), h.session.id.0.as_str());
        let other = match post(&h.rt, &owner, &target, &message_id, from, &sent, hops, h.session.has_untrusted()).await {
            Err(e) => return Ok(ToolResult::error(format!("Not sent: {e}"))),
            // Its own process takes it from there.
            Ok(Posted::Kept) if matches!(events, Some(Seen::Elsewhere(_))) && !crate::agents::held(&h.rt, &target) => None,
            Ok(Posted::Kept) => return Ok(ToolResult::ok(format!("Message {message_id} is kept for {to}, who will get it later. No answer will come now."))),
            Ok(Posted::Delivered(s)) => {
                let paused = crate::agents::held(&h.rt, &lock(&s.meta).clone());
                if paused {
                    return Ok(ToolResult::ok(format!("Message {message_id} delivered, but {to} is paused and will read it when it is resumed.")));
                }
                Some(s)
            }
        };
        let Some(events) = &mut events else {
            return Ok(ToolResult::ok(format!("Message {message_id} delivered to {}.", target.session_id.0)));
        };
        let seen_as = crate::extras::as_input(from, &sent);
        let me = lock(&h.session.meta).agent.clone();
        let said = tokio::time::timeout(Duration::from_secs(secs), answer(events, &seen_as, me.as_deref(), APPROVAL_WAIT.min(Duration::from_secs(secs) / 2))).await;
        match &other {
            Some(s) => h.session.heard(s),
            None if !crate::untrusted::marks_in(&h.rt.events(&target.session_id).unwrap_or_default()).is_empty() => {
                h.session.mark(stewpot_protocol::UntrustedKind::Session, &crate::untrusted::name_of(&target));
            }
            None => {}
        }
        Ok(match said {
            // The words of another session, not of the user.
            Ok(a) => ToolResult::ok(crate::context::label_untrusted("other_session", &a)),
            Err(_) => ToolResult::ok(format!("No answer after {secs} seconds. {to} has the message and may still act on it.")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message that waits since an earlier version still says whether text of others is in it.
    #[test]
    fn mail_of_an_earlier_version_keeps_its_mark() {
        for was in [true, false] {
            let old = serde_json::json!({"to": "s1", "id": "m", "from": "ann", "text": "t", "hops": 0, "outside": was});
            assert_eq!(serde_json::from_value::<Mail>(old).unwrap().untrusted, was);
        }
    }
}
