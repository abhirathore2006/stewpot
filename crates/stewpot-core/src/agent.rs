//! The agent loop: model steps, the policy pipeline for every tool call, approvals,
//! the reviewer, execution, budgets and stuck detection.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use stewpot_policy::{self as policy, Decision, ReviewerVerdict, Source, UserAnswer};
use stewpot_protocol::{
    ApprovalDecision, DecisionKind, DecisionSource, Effect, ErrorCode, EventKind, FlagState, Mode, ParentKind, Provenance,
    SessionState, StopReason, TaskState, ToolKind, ToolOutcome, ToolSpec,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::context::{assemble, by_user, estimate_tokens, user_requests, waiting_calls, WAITED};
use crate::eventlog::EventMeta;
use crate::hooks::{matching, run_hook};
use crate::provider::{wire_name, ModelRequest, StreamDelta, ToolDef};
use crate::reviewer::ReviewRequest;
use crate::runtime::Runtime;
use crate::secrets::redact;
use crate::session::{lock, IntoProtocol, Session};
use crate::tool::{policy_capabilities, to_action, validate_input, CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Default output token limit per model call.
pub const DEFAULT_MAX_TOKENS: u32 = 16_000;
/// Default model steps per turn.
pub const DEFAULT_MAX_STEPS: u32 = 200;
/// Identical calls in a row that count as stuck (STB-4).
pub const STUCK_REPEATS: usize = 3;
/// Estimated context tokens that trigger compaction.
pub const COMPACT_AT: u64 = 150_000;

/// A tool implemented by a client and called back over the protocol (SDK-4).
pub struct ClientTool {
    spec: ToolSpec,
}

impl ClientTool {
    /// Wrap a registered spec.
    pub fn new(mut spec: ToolSpec) -> Self {
        spec.kind = ToolKind::Client;
        ClientTool { spec }
    }
}

#[async_trait]
impl Tool for ClientTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn plan(&self, _input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        Ok(CallPlan { summary: format!("client tool {}", self.spec.name), effect: Some(self.spec.capabilities.effect), ..Default::default() })
    }

    async fn run(&self, _input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        Err(ToolError::Failed("client tools are run by the client".into()))
    }
}

/// Tools the harness adds itself, gated by flags. Subagents, timers and memory
/// tools register here as they are enabled.
pub fn harness_tools(flags: &[FlagState]) -> Vec<Arc<dyn Tool>> {
    crate::extras::harness_tools(flags)
}

/// After a crash: restore totals and mark interrupted calls as outcome unknown (STB-2, TASK-3).
pub fn recover(s: &Session) {
    let Ok(events) = s.log.read_from(1) else { return };
    let mut open: Vec<(String, String, Option<String>)> = vec![];
    // Calls that only waited for approval have not run. They stay open for the turn that goes on.
    let waiting: Vec<String> = waiting_calls(&events).into_iter().filter(|c| c.waiting).map(|c| c.id).collect();
    let mut turn_open: Option<String> = None;
    // Messages that arrived but that no turn has read, such as those of a paused agent.
    let mut unread: Vec<String> = vec![];
    let mut live = lock(&s.live);
    for e in &events {
        match &e.kind {
            EventKind::UsageUpdated { total, .. } => live.usage = *total,
            EventKind::TurnStarted { idempotency_key, .. } => {
                if let (Some(k), Some(t)) = (idempotency_key, &e.turn_id) {
                    lock(&s.idempotency).insert(k.clone(), t.clone());
                }
                live.turns += 1;
                turn_open = e.turn_id.clone();
            }
            EventKind::TurnFinished { .. } => turn_open = None,
            EventKind::MessageReceived { message_id, from, text, .. } => {
                lock(&s.seen_messages).insert(message_id.clone());
                unread.push(crate::extras::as_input(from, text));
            }
            EventKind::InputAdded { text } => {
                if let Some(i) = unread.iter().position(|u| u == text) {
                    unread.remove(i);
                }
            }
            EventKind::ToolRequested { tool, .. } => {
                live.loaded.insert(tool.clone());
                if let Some(c) = e.call_id.as_ref().filter(|c| !waiting.contains(c) && open.iter().all(|(id, _, _)| id != *c)) {
                    open.push((c.clone(), tool.clone(), e.turn_id.clone()));
                }
            }
            EventKind::ToolFinished { .. } => {
                if let Some(c) = &e.call_id {
                    open.retain(|(id, _, _)| id != c);
                }
            }
            EventKind::TaskUpdated { task } => {
                lock(&s.tasks).insert(task.task_id.clone(), task.clone());
            }
            _ => {}
        }
    }
    drop(live);
    s.restore_inbox(&events, unread);
    for (call, tool, turn) in open {
        s.emit(
            EventKind::ToolFinished {
                tool,
                outcome: ToolOutcome::Unknown,
                output: "The harness stopped before this call finished. It may or may not have run; check before repeating it."
                    .into(),
                output_ref: None,
                task_id: None,
                duration_ms: 0,
            },
            EventMeta { turn_id: turn, call_id: Some(call), ..Default::default() },
        );
    }
    if let Some(t) = turn_open {
        s.emit(
            EventKind::TurnFinished { reason: "error".into(), result: Some("The turn was interrupted by a restart.".into()), structured: None },
            EventMeta::turn(&t),
        );
    }
    let lost: Vec<_> = lock(&s.tasks).values().filter(|t| !t.state.is_terminal()).cloned().collect();
    for mut t in lost {
        t.state = TaskState::Lost;
        t.summary = Some("lost across a restart".into());
        lock(&s.tasks).insert(t.task_id.clone(), t.clone());
        s.emit(EventKind::TaskUpdated { task: t }, EventMeta::default());
    }
}

fn decision_source(src: &Source) -> (DecisionSource, Option<String>) {
    match src {
        Source::DenyList { rule } => (DecisionSource::DenyRule, Some(rule.clone())),
        Source::Capability => (DecisionSource::CapabilityCheck, None),
        Source::Hook { name } => (DecisionSource::Hook, Some(name.clone())),
        Source::PlanMode | Source::PlanReadOnly => (DecisionSource::PlanMode, None),
        Source::AllowRule { rule } => (DecisionSource::AllowRule, Some(rule.clone())),
        Source::StaticCheck => (DecisionSource::StaticCheck, None),
        Source::ReadOnlyAuto => (DecisionSource::ReadOnlyAuto, None),
        Source::Reviewer => (DecisionSource::Reviewer, None),
        Source::User => (DecisionSource::User, None),
        Source::DangerousMode => (DecisionSource::DangerousMode, None),
    }
}

/// Describe a decision for events and `policy/explain`.
pub fn describe(d: &Decision, mode: Mode) -> (DecisionKind, DecisionSource, Option<String>, String) {
    match d {
        Decision::Approved(t) => {
            let (s, r) = decision_source(t.source());
            (DecisionKind::Approved, s, r, "approved".into())
        }
        Decision::Rejected(rej) => {
            let (s, r) = decision_source(&rej.source);
            (DecisionKind::Rejected, s, r, rej.reason.clone())
        }
        Decision::NeedsUser(p) => (
            DecisionKind::NeedsUser,
            if mode == Mode::Auto { DecisionSource::Reviewer } else { DecisionSource::User },
            None,
            match p.reason() {
                Some(why) => format!("the reviewer passed this to the user: {why}"),
                None => "no allow rule matched; the user decides".into(),
            },
        ),
        Decision::NeedsReview(_) => (DecisionKind::NeedsReview, DecisionSource::Reviewer, None, "no allow rule matched; the reviewer decides".into()),
    }
}

fn emit_decision(s: &Session, meta: &EventMeta, tool: &str, d: &Decision, effect: Effect) {
    let mode = lock(&s.live).policy.mode().into_protocol();
    let (decision, source, rule, reason) = describe(d, mode);
    s.emit(
        EventKind::PolicyDecided { tool: tool.into(), decision, source, rule, reason, mode, effect, dangerous: mode == Mode::Dangerous },
        meta.clone(),
    );
}

/// What the user asked for, for the reviewer (POL-12). A subagent's own turns were written by
/// its parent agent, so the user's words come from the sessions above it.
fn requests_for_review(rt: &Runtime, s: &Session) -> Vec<String> {
    let mut out = by_user(&s.log.read_from(1).unwrap_or_default());
    let mut parent = lock(&s.meta).parent.clone();
    let mut depth = 0;
    while let Some(p) = parent.take().filter(|p| p.kind == ParentKind::Subagent && depth <= crate::subagent::MAX_DEPTH) {
        depth += 1;
        out.splice(0..0, by_user(&rt.events(&p.session_id).unwrap_or_default()));
        parent = rt.meta(&p.session_id).and_then(|m| m.parent);
    }
    out
}

/// The tool a model-supplied name refers to, accepting wire and namespaced forms.
pub fn resolve_tool(s: &Session, name: &str) -> Option<Arc<dyn Tool>> {
    let live = lock(&s.live);
    if let Some(t) = live.tools.get(name) {
        return Some(t.clone());
    }
    live.tools.iter().find(|(n, _)| wire_name(n) == name).map(|(_, t)| t.clone())
}

/// Tools offered to the model.
pub fn tool_defs(s: &Session) -> Vec<ToolDef> {
    crate::toolsearch::shown(&lock(&s.live))
}

/// Outcome of one call, for the loop's bookkeeping.
pub(crate) struct CallDone {
    signature: String,
    /// True when the call ran and succeeded.
    pub(crate) ok: bool,
    /// The output as the model would see it: redacted and truncated.
    pub(crate) output: String,
    /// Where the tool runs, when it is known.
    pub(crate) kind: Option<ToolKind>,
    /// The service stopped while the call waited for approval. It is asked again after the restart.
    postponed: bool,
}

/// Who or what started a turn.
#[derive(Clone, Debug)]
pub struct TurnOrigin {
    /// Whose words the turn's text is.
    pub provenance: Provenance,
    /// The client that sent it.
    pub client: Option<String>,
    /// What caused it, when no client did ([`stewpot_protocol::Event::cause`]).
    pub cause: Option<String>,
    /// The client's idempotency key.
    pub key: Option<String>,
    /// The text is the first of the user's in the inbox, and leaves it once it is in the log.
    pub queued: bool,
}

impl TurnOrigin {
    /// A turn the user sent through a client.
    pub fn client(c: &crate::engine::ClientCtx, key: Option<String>) -> Self {
        TurnOrigin { provenance: Provenance::User, client: Some(c.client_id.clone()), cause: None, key, queued: false }
    }

    /// A turn no client sent.
    pub fn caused(provenance: Provenance, cause: String) -> Self {
        TurnOrigin { provenance, client: None, cause: Some(cause), key: None, queued: false }
    }
}

/// Run one turn to completion.
pub async fn run_turn(
    rt: Arc<Runtime>,
    s: Arc<Session>,
    turn_id: String,
    text: String,
    output_schema: Option<Value>,
    from: TurnOrigin,
    cancel: CancellationToken,
) {
    let tmeta = EventMeta::turn(&turn_id).with_client(from.client.clone()).with_cause(from.cause);
    if tmeta.cause.as_deref() != Some(WAITED) {
        // Something else is said first, so calls left waiting by a restart are over.
        for c in waiting_calls(&s.log.read_from(1).unwrap_or_default()).into_iter().filter(|c| c.waiting) {
            let meta = EventMeta { call_id: Some(c.id), ..tmeta.clone() };
            finished(&s, &meta, &c.name, ToolOutcome::Cancelled, "Not run: the harness stopped while this call was waiting for approval.".into(), Instant::now());
        }
    }

    // user_prompt hooks may reject the turn.
    for h in matching(&s.cfg.hooks, "user_prompt", None) {
        let run = run_hook(h, &serde_json::json!({"event": "user_prompt", "session_id": s.id, "prompt": text}), &s.env.workspace).await;
        s.emit(run.event("user_prompt"), tmeta.clone());
        if let policy::HookOutcome::Reject(why) = &run.verdict {
            begun(&s, &tmeta, text, output_schema, from.key, from.provenance, from.queued);
            // A hook that refuses the harness's own turns would refuse the next one too.
            let own = from.provenance == Provenance::System;
            finish(&rt, &s, &tmeta, "rejected", Some(format!("Rejected by hook {}: {why}", run.name)), None, !own);
            return;
        }
    }

    begun(&s, &tmeta, text, output_schema.clone(), from.key, from.provenance, from.queued);
    // Only the service continues turns: one that a person ran and stopped stays stopped.
    if rt.cfg.service {
        lock(&s.meta).unfinished = true;
        s.save_meta();
    }
    {
        let mut live = lock(&s.live);
        live.state = SessionState::Running;
        live.turns += 1;
        live.rejection_count = 0;
        live.waited = Default::default();
    }
    let budgets = lock(&s.meta).params.budgets.clone();
    let model_spec = lock(&s.meta).model.clone();
    let started = Instant::now();
    let max_steps = budgets.max_steps_per_turn.unwrap_or(DEFAULT_MAX_STEPS);
    let mut steps = 0u32;
    let mut schema_retries = 0u32;
    let mut recent: VecDeque<String> = VecDeque::new();

    // Before anything can end the turn: every turn reads what waits, so late input starts one more
    // turn and not one after another.
    // A paused agent reads it when it is resumed, and calls left waiting are answered first.
    let mut postponed = false;
    if tmeta.cause.as_deref() == Some(WAITED) {
        postponed = continue_waiting(&rt, &s, &tmeta, &cancel).await;
    } else if !crate::agents::held(&rt, &lock(&s.meta).clone()) {
        read_inbox(&s, &tmeta);
    }

    let (reason, result, structured): (&str, Option<String>, Option<Value>) = 'turn: loop {
        if postponed || cancel.is_cancelled() || rt.stopping.is_cancelled() {
            break 'turn ("interrupted", None, None);
        }
        // Paused, perhaps from another process.
        let meta = lock(&s.meta).clone();
        if crate::agents::held(&rt, &meta) {
            break 'turn ("paused", Some("This agent was paused.".into()), None);
        }
        // Budgets (CTX-5).
        let own = check_budgets(&s, &budgets, steps, max_steps, started);
        let daily = own.is_none();
        if let Some(b) = own.or_else(|| crate::agents::over_today(&rt, &meta)) {
            crate::notices::budget_reached(&rt, &s, tmeta.turn_id.as_deref().unwrap_or_default(), daily);
            s.emit(EventKind::BudgetExceeded { budget: b.0.into(), limit: b.1, value: b.2 }, tmeta.clone());
            break 'turn ("budget", Some(format!("Stopped: the {} budget was reached.", b.0)), None);
        }
        crate::messaging::collect(&rt, &s);
        // Step boundary: deliver queued input (PROTO-6, MSG-2, TASK-4, TMR-5).
        read_inbox(&s, &tmeta);

        let events = match s.log.read_from(1) {
            Ok(e) => e,
            Err(e) => {
                s.emit(EventKind::Error { code: ErrorCode::Internal, message: e.to_string(), retryable: false }, tmeta.clone());
                break 'turn ("error", None, None);
            }
        };
        let mut ctx = assemble(&events);
        if stewpot_protocol::flags::is_on(&s.flags, "context.compaction")
            && estimate_tokens(&ctx.system, &ctx.messages) > COMPACT_AT
            && compact(&rt, &s, &tmeta, &model_spec, &events, &cancel).await {
                if let Ok(ev) = s.log.read_from(1) {
                    ctx = assemble(&ev);
                }
            }

        let Some(chain) = rt.chain_for(&model_spec, &s.cfg.fallback_models) else {
            s.emit(
                EventKind::Error { code: ErrorCode::Unavailable, message: format!("no provider for model {model_spec}"), retryable: false },
                tmeta.clone(),
            );
            break 'turn ("error", Some(format!("No model provider is configured for {model_spec}.")), None);
        };
        let req = ModelRequest {
            model: String::new(),
            system: ctx.system,
            messages: ctx.messages,
            tools: tool_defs(&s),
            max_tokens: DEFAULT_MAX_TOKENS,
            temperature: None,
            thinking_budget: None,
        };
        for h in matching(&s.cfg.hooks, "pre_model", None) {
            let run = run_hook(h, &serde_json::json!({"event": "pre_model", "session_id": s.id}), &s.env.workspace).await;
            s.emit(run.event("pre_model"), tmeta.clone());
        }
        let (dtx, mut drx) = mpsc::unbounded_channel::<StreamDelta>();
        let s2 = s.clone();
        let m2 = tmeta.clone();
        let fwd = tokio::spawn(async move {
            while let Some(d) = drx.recv().await {
                let (text, thinking) = match d {
                    StreamDelta::Text(t) => (t, false),
                    StreamDelta::Thinking(t) => (t, true),
                };
                s2.emit(EventKind::ModelDelta { text, thinking }, m2.clone());
            }
        });
        let resp = chain.complete(&req, &dtx, &cancel).await;
        drop(dtx);
        let _ = fwd.await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                if cancel.is_cancelled() {
                    break 'turn ("interrupted", None, None);
                }
                let code = match e.kind {
                    crate::provider::ProviderErrorKind::RateLimited => ErrorCode::RateLimited,
                    crate::provider::ProviderErrorKind::Auth => ErrorCode::Unauthenticated,
                    crate::provider::ProviderErrorKind::InvalidRequest | crate::provider::ProviderErrorKind::ContextTooLong => ErrorCode::InvalidParams,
                    _ => ErrorCode::Unavailable,
                };
                s.emit(EventKind::Error { code, message: format!("model call failed: {}", e.message), retryable: e.retryable() }, tmeta.clone());
                break 'turn ("error", Some(format!("The model call failed: {}", e.message)), None);
            }
        };
        steps += 1;
        let total = {
            let mut live = lock(&s.live);
            live.usage.add(&resp.usage);
            live.usage
        };
        crate::agents::charge(&rt, &meta, &resp.usage);
        s.emit(
            EventKind::ModelMessage { message: resp.message.clone(), stop_reason: resp.stop_reason, model: resp.model.clone() },
            tmeta.clone().with_provenance(Provenance::System),
        );
        s.emit(EventKind::UsageUpdated { call: resp.usage, total, cache_broken: false }, tmeta.clone());
        let _ = s.log.sync();
        for h in matching(&s.cfg.hooks, "post_model", None) {
            let run = run_hook(h, &serde_json::json!({"event": "post_model", "session_id": s.id, "text": resp.message.text()}), &s.env.workspace).await;
            s.emit(run.event("post_model"), tmeta.clone());
        }

        let uses: Vec<(String, String, Value)> =
            resp.message.tool_uses().into_iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.clone())).collect();
        if uses.is_empty() {
            let final_text = resp.message.text();
            if resp.stop_reason == StopReason::MaxTokens && final_text.trim().is_empty() {
                break 'turn ("error", Some("The model hit its output limit without answering.".into()), None);
            }
            // The user added something while this answer was being written: go on with that.
            if lock(&s.inbox).iter().any(|i| i.from == Provenance::User) {
                continue 'turn;
            }
            if let Some(schema) = &output_schema {
                match check_output(schema, &final_text) {
                    Ok(v) => break 'turn ("end_turn", Some(final_text), Some(v)),
                    Err(why) if schema_retries < 2 => {
                        schema_retries += 1;
                        s.queue(
                            format!("Your final answer must be only JSON matching the required schema. Problem: {why}. Reply again with only the JSON."),
                            Provenance::System,
                            None,
                        );
                        continue 'turn;
                    }
                    Err(why) => break 'turn ("error", Some(format!("The final answer did not match the output schema: {why}")), None),
                }
            }
            break 'turn ("end_turn", Some(final_text), None);
        }

        let mut paused = false;
        let mut stuck = false;
        let mut i = 0;
        while i < uses.len() {
            if cancel.is_cancelled() {
                for (id2, name2, _) in &uses[i..] {
                    s.emit(
                        EventKind::ToolFinished { tool: name2.clone(), outcome: ToolOutcome::Cancelled, output: "Cancelled by an interrupt.".into(), output_ref: None, task_id: None, duration_ms: 0 },
                        EventMeta::call(&turn_id, id2),
                    );
                }
                break 'turn ("interrupted", None, None);
            }
            // Neighbouring parallel-safe calls run together; anything else runs alone, in order.
            let batch = &uses[i..i + batch_len(&s, &uses[i..])];
            i += batch.len();
            let calls = batch.iter().map(|(id, name, input)| async {
                let done = handle_call(&rt, &s, &tmeta, id, name, input.clone(), &cancel).await;
                // Checked at once: a later approval in the same batch resets the count.
                // Scripts reject on behalf of their own calls, so the outer call may be fine.
                let pause = lock(&s.live).rejections_paused();
                (done, pause)
            });
            for (done, pause) in futures::future::join_all(calls).await {
                postponed |= done.postponed;
                recent.push_back(done.signature);
                if recent.len() > STUCK_REPEATS {
                    recent.pop_front();
                }
                if recent.len() == STUCK_REPEATS && recent.iter().all(|x| *x == recent[0]) {
                    stuck = true;
                }
                paused |= pause;
            }
            if postponed {
                // The calls after it have not started; they stay open too.
                break 'turn ("interrupted", None, None);
            }
        }
        if paused {
            break 'turn ("paused", Some("Paused after three rejected calls in a row. Tell me how you want to proceed.".into()), None);
        }
        if stuck {
            break 'turn ("stuck", Some("Stopped: the same call was repeated without progress.".into()), None);
        }
    };

    for h in matching(&s.cfg.hooks, "stop", None) {
        let run = run_hook(h, &serde_json::json!({"event": "stop", "session_id": s.id, "reason": reason}), &s.env.workspace).await;
        s.emit(run.event("stop"), tmeta.clone());
    }
    // A turn cut short because the server is stopping is continued when it starts again.
    let reason = if reason == "interrupted" && rt.stopping.is_cancelled() { "shutdown" } else { reason };
    finish(&rt, &s, &tmeta, reason, result, structured, true);
}

/// Go on with the calls a stopped service left waiting. Each goes through the whole pipeline again, so rules and files that changed meanwhile count. Returns whether the
/// service is stopping again.
async fn continue_waiting(rt: &Arc<Runtime>, s: &Arc<Session>, tmeta: &EventMeta, cancel: &CancellationToken) -> bool {
    let open = waiting_calls(&s.log.read_from(1).unwrap_or_default());
    let calls: Vec<_> = open.into_iter().filter(|c| c.waiting).map(|c| (c.id, c.name, c.input)).collect();
    let mut i = 0;
    while i < calls.len() {
        let batch = &calls[i..i + batch_len(s, &calls[i..])];
        i += batch.len();
        let running = batch.iter().map(|(id, name, input)| handle_call(rt, s, tmeta, id, name, input.clone(), cancel));
        if futures::future::join_all(running).await.iter().any(|d| d.postponed) {
            return true;
        }
    }
    false
}

fn begun(s: &Session, meta: &EventMeta, text: String, output_schema: Option<Value>, idempotency_key: Option<String>, from: Provenance, queued: bool) {
    let logged = s.emit(EventKind::TurnStarted { text: text.clone(), output_schema, idempotency_key }, meta.clone().with_provenance(from)).is_some();
    if queued && logged {
        let taken = std::cell::Cell::new(false);
        s.take_input(|i| i.from == Provenance::User && i.text == text && !taken.replace(true), |_| true);
    }
}

fn read_inbox(s: &Session, meta: &EventMeta) {
    s.take_input(|_| true, |i| s.emit(EventKind::InputAdded { text: i.text.clone() }, EventMeta { client_id: i.client.clone().or(meta.client_id.clone()), ..meta.clone().with_provenance(i.from) }).is_some());
}

/// Record the end of a turn. With `go_on`, input that came too late for it starts the next one.
fn finish(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, reason: &str, result: Option<String>, structured: Option<Value>, go_on: bool) {
    let logged = s.emit(EventKind::TurnFinished { reason: reason.into(), result, structured }, meta.clone()).is_some();
    {
        let mut m = lock(&s.meta);
        m.unfinished &= reason == "shutdown";
        m.crashes = 0;
    }
    s.save_notes();
    lock(&s.live).state = SessionState::Idle;
    let ended = lock(&s.turn).take();
    let _ = s.log.sync();
    s.save_meta();
    // Input is queued before the turn is looked at, so none is missed here. Without a log nothing goes on.
    if go_on && logged && !ended.as_ref().is_some_and(|t| t.hold) {
        crate::extras::settle(rt, s, ended.and_then(|t| t.next));
    }
}

impl crate::session::Live {
    /// True when consecutive rejections reached the limit (POL-14).
    pub fn rejections_paused(&self) -> bool {
        self.rejection_count >= 3
    }
}

fn check_budgets(
    s: &Session,
    b: &stewpot_protocol::Budgets,
    steps: u32,
    max_steps: u32,
    started: Instant,
) -> Option<(&'static str, f64, f64)> {
    let live = lock(&s.live);
    if steps >= max_steps {
        return Some(("steps per turn", max_steps as f64, steps as f64));
    }
    if let Some(m) = b.max_tokens {
        let used = live.usage.total_tokens();
        if used >= m {
            return Some(("tokens", m as f64, used as f64));
        }
    }
    if let (Some(m), Some(c)) = (b.max_cost_usd, live.usage.cost_usd) {
        if c >= m {
            return Some(("cost", m, c));
        }
    }
    if let Some(m) = b.max_wall_secs {
        // Time spent waiting for a person does not count.
        let el = started.elapsed().saturating_sub(live.waited).as_secs();
        if el >= m {
            return Some(("wall time", m as f64, el as f64));
        }
    }
    if let Some(m) = b.max_turns {
        if live.turns > m {
            return Some(("turns", m as f64, live.turns as f64));
        }
    }
    None
}

/// Extract and validate a JSON answer against a schema (SDK-7).
pub fn check_output(schema: &Value, text: &str) -> Result<Value, String> {
    let t = text.trim();
    let candidates = [
        t.to_string(),
        t.trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim().to_string(),
        match (t.find(['{', '[']), t.rfind(['}', ']'])) {
            (Some(a), Some(b)) if b >= a => t[a..=b].to_string(),
            _ => String::new(),
        },
    ];
    let v = candidates
        .iter()
        .find_map(|c| serde_json::from_str::<Value>(c).ok())
        .ok_or_else(|| "the answer is not JSON".to_string())?;
    validate_input(schema, &v).map_err(|e| e.to_string())?;
    Ok(v)
}

async fn compact(
    rt: &Arc<Runtime>,
    s: &Arc<Session>,
    meta: &EventMeta,
    model: &str,
    events: &[stewpot_protocol::Event],
    cancel: &CancellationToken,
) -> bool {
    for h in matching(&s.cfg.hooks, "pre_compact", None) {
        let run = run_hook(h, &serde_json::json!({"event": "pre_compact", "session_id": s.id}), &s.env.workspace).await;
        s.emit(run.event("pre_compact"), meta.clone());
    }
    let ctx = assemble(events);
    let before = estimate_tokens(&ctx.system, &ctx.messages);
    let compaction_model = s.cfg.compaction_model.clone().unwrap_or_else(|| model.to_string());
    let Some(chain) = rt.chain_for(&compaction_model, &[]) else { return false };
    let mut messages = ctx.messages.clone();
    messages.push(stewpot_protocol::Message::user_text(
        "Summarize this conversation so work can continue from the summary alone. Keep: every instruction the user gave, \
         decisions made, open tasks and next steps, and the files changed. Be concise but complete.",
    ));
    let req = ModelRequest { model: String::new(), system: ctx.system.clone(), messages, tools: vec![], max_tokens: 4000, temperature: None, thinking_budget: None };
    let (tx, _rx) = mpsc::unbounded_channel();
    let Ok(resp) = chain.complete(&req, &tx, cancel).await else { return false };
    let session = lock(&s.meta).clone();
    crate::agents::charge(rt, &session, &resp.usage);
    let mut summary = resp.message.text();
    // CTX-3: the user's instructions, changed files and the scratch notes survive verbatim.
    let reqs = user_requests(events);
    if !reqs.is_empty() {
        summary.push_str("\n\nThe user's messages, verbatim:\n");
        for r in reqs {
            summary.push_str(&format!("- {r}\n"));
        }
    }
    let mut changed: Vec<String> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::FileChanged { change } => Some(change.path.clone()),
            _ => None,
        })
        .collect();
    changed.dedup();
    if !changed.is_empty() {
        summary.push_str(&format!("\nFiles changed so far: {}\n", changed.join(", ")));
    }
    if let Ok(notes) = std::fs::read_to_string(s.env.scratch.join(crate::scratch::NOTES_FILE)) {
        summary.push_str(&format!("\nScratchpad notes (scratch:notes.md):\n{notes}\n"));
    }
    let through_seq = events.last().map(|e| e.seq).unwrap_or(0);
    let after = (summary.len() / 4) as u64;
    s.emit(EventKind::ContextCompacted { before_tokens: before, after_tokens: after, summary, through_seq }, meta.clone());
    true
}

/// Signature of a call, for "allow for the session" (POL-9).
pub fn signature(tool: &str, input: &Value) -> String {
    format!("{tool}|{}", serde_json::to_string(input).unwrap_or_default())
}

/// Record a call that ended without running, and return its text.
fn finished(s: &Session, meta: &EventMeta, tool: &str, outcome: ToolOutcome, output: String, started: Instant) -> String {
    s.emit(
        EventKind::ToolFinished { tool: tool.into(), outcome, output: output.clone(), output_ref: None, task_id: None, duration_ms: started.elapsed().as_millis() as u64 },
        meta.clone(),
    );
    output
}

/// Most calls to run at once.
const MAX_PARALLEL: usize = 8;

/// How many of the next calls may run together (TOOL-9): a run of read-only calls to tools
/// declared parallel-safe, or else one.
fn batch_len(s: &Session, next: &[(String, String, Value)]) -> usize {
    if !stewpot_protocol::flags::is_on(&s.flags, "tools.parallel") {
        return 1;
    }
    let safe = |name: &str| {
        resolve_tool(s, name).is_some_and(|t| {
            let c = t.spec().capabilities;
            c.parallel && c.effect == Effect::ReadOnly
        })
    };
    next.iter().take(MAX_PARALLEL).take_while(|(_, name, _)| safe(name)).count().max(1)
}

/// A tool call made by a script (code mode), through the same path as a direct one. `outer` is
/// the script's own call.
pub(crate) fn inner_call(
    rt: Arc<Runtime>,
    s: Arc<Session>,
    outer: EventMeta,
    call_id: String,
    name: String,
    input: Value,
    cancel: CancellationToken,
) -> futures::future::BoxFuture<'static, CallDone> {
    Box::pin(async move { handle_call(&rt, &s, &outer, &call_id, &name, input, &cancel).await })
}

/// Run one call of the turn `turn` describes.
async fn handle_call(
    rt: &Arc<Runtime>,
    s: &Arc<Session>,
    turn: &EventMeta,
    call_id: &str,
    name: &str,
    input: Value,
    cancel: &CancellationToken,
) -> CallDone {
    let started = Instant::now();
    let meta = EventMeta { call_id: Some(call_id.into()), provenance: None, ..turn.clone() };
    let Some(tool) = resolve_tool(s, name) else {
        s.emit(EventKind::ToolRequested { tool: name.into(), input: input.clone(), client_side: false }, meta.clone());
        let output = finished(s, &meta, name, ToolOutcome::Error, format!("Unknown tool {name}."), started);
        return CallDone { signature: signature(name, &input), ok: false, output, kind: None, postponed: false };
    };
    let spec = tool.spec();
    let sig = signature(&spec.name, &input);
    lock(&s.live).loaded.insert(spec.name.clone());
    let client_side = spec.kind == ToolKind::Client;
    if !client_side {
        s.emit(EventKind::ToolRequested { tool: spec.name.clone(), input: input.clone(), client_side: false }, meta.clone());
    }
    if let Err(e) = validate_input(&spec.input_schema, &input) {
        if client_side {
            s.emit(EventKind::ToolRequested { tool: spec.name.clone(), input: input.clone(), client_side: false }, meta.clone());
        }
        let output = finished(s, &meta, &spec.name, ToolOutcome::Error, e.to_string(), started);
        return CallDone { signature: sig, ok: false, output, kind: None, postponed: false };
    }
    let plan = match tool.plan(&input, &s.env) {
        Ok(p) => p,
        Err(e) => {
            let output = finished(s, &meta, &spec.name, ToolOutcome::Error, e.to_string(), started);
            return CallDone { signature: sig, ok: false, output, kind: None, postponed: false };
        }
    };
    let action = to_action(call_id, &spec.name, &plan, &spec.capabilities);
    let caps = policy_capabilities(&spec.capabilities, &s.env);
    let effect = plan.effect.unwrap_or(spec.capabilities.effect);

    // Hooks (HOOK-2): may reject or add labelled context, never grant.
    let mut verdicts = vec![];
    for h in matching(&s.cfg.hooks, "pre_tool", Some(&spec.name)) {
        let payload = serde_json::json!({"event": "pre_tool", "session_id": s.id, "tool": spec.name, "input": input, "summary": plan.summary});
        let run = run_hook(h, &payload, &s.env.workspace).await;
        s.emit(run.event("pre_tool"), meta.clone());
        if let Some(c) = &run.add_context {
            s.queue(c.clone(), Provenance::Hook, None);
        }
        verdicts.push(run.as_verdict());
    }

    let pol = lock(&s.live).policy.clone();
    let mut decision = policy::decide(&pol, &caps, &action, &verdicts);
    emit_decision(s, &meta, &spec.name, &decision, effect);
    // Extra PermissionPolicy implementations can only tighten.
    loop {
        decision = match decision {
            Decision::NeedsReview(p) => {
                let verdict = match &rt.cfg.reviewer {
                    Some(r) => {
                        let req = ReviewRequest {
                            model: s.cfg.reviewer_model.clone().unwrap_or_else(|| lock(&s.meta).model.clone()),
                            user_requests: requests_for_review(rt, s),
                            tool: spec.name.clone(),
                            input: input.clone(),
                            summary: plan.summary.clone(),
                            capabilities: spec.capabilities.clone(),
                            effect,
                            workspace: s.env.workspace.display().to_string(),
                            guidance: s.cfg.reviewer_guidance.clone(),
                        };
                        let review = tokio::select! {
                            v = r.review(&req) => v,
                            _ = cancel.cancelled() => ReviewerVerdict::Failed("the turn was cancelled".into()).into(),
                        };
                        // The reviewer's tokens count toward the session's budgets like any other call.
                        if let Some(call) = review.usage {
                            let total = {
                                let mut live = lock(&s.live);
                                live.usage.add(&call);
                                live.usage
                            };
                            let session = lock(&s.meta).clone();
                            crate::agents::charge(rt, &session, &call);
                            s.emit(EventKind::UsageUpdated { call, total, cache_broken: false }, meta.clone());
                        }
                        review.verdict
                    }
                    None => ReviewerVerdict::Escalate("no reviewer model is configured".into()),
                };
                let d = p.resolve(&pol, verdict);
                emit_decision(s, &meta, &spec.name, &d, effect);
                d
            }
            Decision::NeedsUser(p) => {
                let approved_before = lock(&s.live).session_approved.contains(&sig);
                let answer = if approved_before {
                    UserAnswer::Allow
                } else {
                    let reason = match p.reason() {
                        Some(why) => format!("the reviewer is unsure: {why}"),
                        None if pol.mode() == policy::Mode::Auto => "the reviewer escalated this call".into(),
                        None => "no allow rule matches this call".to_string(),
                    };
                    // Only a service comes back to the call, and only to one the model made itself.
                    let keep = rt.cfg.service && turn.call_id.is_none() && lock(&s.meta).parent.as_ref().is_none_or(|p| p.kind != ParentKind::Subagent);
                    let asked = ask_user(rt, s, &meta, &spec, (&action, effect), &plan.summary, &input, &reason, cancel, keep).await;
                    let Ok(asked) = asked else {
                        return CallDone { signature: sig, ok: false, output: String::new(), kind: None, postponed: true };
                    };
                    match asked {
                        Some(ApprovalDecision::AllowOnce) => UserAnswer::Allow,
                        Some(ApprovalDecision::AllowSession) => {
                            lock(&s.live).session_approved.insert(sig.clone());
                            s.save_meta();
                            UserAnswer::Allow
                        }
                        Some(ApprovalDecision::Reject) => UserAnswer::Reject,
                        None => UserAnswer::TimedOut,
                    }
                };
                let current = lock(&s.live).policy.clone();
                let d = p.resolve(&current, answer);
                emit_decision(s, &meta, &spec.name, &d, effect);
                d
            }
            other => other,
        };
        if matches!(decision, Decision::Approved(_) | Decision::Rejected(_)) {
            break;
        }
    }

    {
        let mut live = lock(&s.live);
        match &decision {
            Decision::Rejected(_) => live.rejection_count += 1,
            Decision::Approved(_) => live.rejection_count = 0,
            _ => {}
        }
    }
    let token = match decision {
        Decision::Approved(t) => t,
        Decision::Rejected(r) => {
            let (src, rule) = decision_source(&r.source);
            let by = match rule {
                Some(rule) => format!("{src:?} {rule}"),
                None => format!("{src:?}"),
            };
            if client_side {
                s.emit(EventKind::ToolRequested { tool: spec.name.clone(), input: input.clone(), client_side: false }, meta.clone());
            }
            let output = finished(s, &meta, &spec.name, ToolOutcome::Rejected, format!("Rejected by policy ({by}): {}", r.reason), started);
            return CallDone { signature: sig, ok: false, output, kind: None, postponed: false };
        }
        _ => unreachable!("loop exits only on a final decision"),
    };
    if !token.authorizes(&action) {
        let output = finished(s, &meta, &spec.name, ToolOutcome::Error, "internal error: approval does not match the call".into(), started);
        return CallDone { signature: sig, ok: false, output, kind: None, postponed: false };
    }

    // Checkpoint before edits (STB-3).
    if !plan.writes.is_empty() && stewpot_protocol::flags::is_on(&s.flags, "checkpoints") {
        let cps = crate::checkpoint::Checkpoints::new(&*s.store, &s.id);
        if let Ok(id) = cps.create(&plan.writes, s.log.last_seq()) {
            s.emit(
                EventKind::CheckpointCreated { checkpoint_id: id, files: plan.writes.iter().map(|p| crate::paths::to_policy_path(p)).collect() },
                meta.clone(),
            );
        }
    }

    let (result, outcome) = if client_side {
        client_call(s, &meta, &spec, input.clone(), cancel).await
    } else {
        execute(rt, s, &meta, tool, &spec, input.clone(), token, cancel).await
    };
    let secrets = rt.cfg.secrets.known_values();
    let ok = matches!(outcome, ToolOutcome::Ok | ToolOutcome::Task);
    let output = deliver(s, &meta, &spec, result, outcome, started, call_id, &secrets);

    for h in matching(&s.cfg.hooks, "post_tool", Some(&spec.name)) {
        let payload = serde_json::json!({"event": "post_tool", "session_id": s.id, "tool": spec.name, "input": input});
        let run = run_hook(h, &payload, &s.env.workspace).await;
        s.emit(run.event("post_tool"), meta.clone());
        if let Some(c) = run.add_context {
            s.queue(c, Provenance::Hook, None);
        }
    }
    CallDone { signature: sig, ok, output, kind: Some(spec.kind), postponed: false }
}

/// The service stopped before anyone answered.
struct Postponed;

#[allow(clippy::too_many_arguments)]
async fn ask_user(
    rt: &Arc<Runtime>,
    s: &Arc<Session>,
    meta: &EventMeta,
    spec: &ToolSpec,
    (action, effect): (&policy::Action, Effect),
    summary: &str,
    input: &Value,
    reason: &str,
    cancel: &CancellationToken,
    keep: bool,
) -> Result<Option<ApprovalDecision>, Postponed> {
    // Asked before a restart: the same request goes on, with what is left of its time.
    let timeout = rt.cfg.approval_timeout;
    let before = if keep { waiting_calls(&s.log.read_from(1).unwrap_or_default()) } else { vec![] };
    let before = before.into_iter().find(|c| Some(&c.id) == meta.call_id.as_ref()).and_then(|c| c.request);
    let (request_id, left) = match before {
        Some((id, since, limit)) => {
            let gone = crate::ids::parse_time(&since).map_or(Duration::ZERO, |t| (time::OffsetDateTime::now_utc() - t).try_into().unwrap_or(Duration::ZERO));
            (id, Duration::from_millis(limit).saturating_sub(gone))
        }
        None => (crate::ids::new_id("req"), timeout),
    };
    let (tx, rx) = oneshot::channel();
    let open = crate::session::OpenApproval { answer: tx, action: action.clone(), effect, capabilities: spec.capabilities.clone() };
    lock(&s.approvals).insert(request_id.clone(), open);
    {
        let mut live = lock(&s.live);
        live.state = SessionState::Waiting;
        live.waiting_since.get_or_insert_with(Instant::now);
    }
    let leader = crate::agents::ask_leader(rt, s, &request_id, input, reason);
    let led = leader.is_some();
    s.emit(
        EventKind::ApprovalRequested {
            request_id: request_id.clone(),
            tool: spec.name.clone(),
            summary: summary.into(),
            input: input.clone(),
            reason: reason.into(),
            timeout_ms: left.as_millis() as u64,
            leader,
        },
        meta.clone(),
    );
    crate::notices::approval_asked(rt, s, &request_id, led);
    // The log holds the question, so it must be on disk before a wait that can take days.
    let _ = s.log.sync();
    let answer = tokio::select! {
        biased;
        r = rx => Ok(r.ok()),
        _ = rt.stopping.cancelled(), if keep => Err(Postponed),
        _ = cancel.cancelled() => Ok(None),
        _ = tokio::time::sleep(left) => Ok(None),
    };
    // Another call in the same batch may still be waiting for its own answer.
    let others = {
        let mut open = lock(&s.approvals);
        open.remove(&request_id);
        !open.is_empty()
    };
    if !others {
        let mut live = lock(&s.live);
        live.state = SessionState::Running;
        if let Some(t) = live.waiting_since.take() {
            live.waited += t.elapsed();
        }
    }
    let answer = answer?;
    s.emit(
        EventKind::ApprovalResolved {
            request_id,
            decision: answer.as_ref().map_or(ApprovalDecision::Reject, |a| a.decision),
            timed_out: answer.is_none(),
            by: answer.as_ref().and_then(|a| a.by.clone()),
            reason: answer.as_ref().and_then(|a| a.reason.clone()),
        },
        meta.clone(),
    );
    Ok(answer.map(|a| a.decision))
}

async fn client_call(
    s: &Arc<Session>,
    meta: &EventMeta,
    spec: &ToolSpec,
    input: Value,
    cancel: &CancellationToken,
) -> (Result<ToolResult, ToolError>, ToolOutcome) {
    let call_id = meta.call_id.clone().unwrap_or_default();
    let (tx, rx) = oneshot::channel();
    lock(&s.client_calls).insert(call_id.clone(), tx);
    // For client tools, tool.requested is sent only after approval, so a client never runs an unapproved call.
    s.emit(EventKind::ToolRequested { tool: spec.name.clone(), input, client_side: true }, meta.clone());
    let timeout = Duration::from_millis(spec.capabilities.timeout_ms.unwrap_or(120_000));
    let res = tokio::select! {
        r = rx => r.ok(),
        _ = tokio::time::sleep(timeout) => None,
        _ = cancel.cancelled() => { lock(&s.client_calls).remove(&call_id); return (Err(ToolError::Cancelled), ToolOutcome::Cancelled) }
    };
    lock(&s.client_calls).remove(&call_id);
    match res {
        Some((output, is_error)) => (Ok(ToolResult { output, is_error, ..Default::default() }), if is_error { ToolOutcome::Error } else { ToolOutcome::Ok }),
        None => (Err(ToolError::Timeout), ToolOutcome::Timeout),
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute(
    rt: &Arc<Runtime>,
    s: &Arc<Session>,
    meta: &EventMeta,
    tool: Arc<dyn Tool>,
    spec: &ToolSpec,
    input: Value,
    token: policy::ApprovalToken,
    cancel: &CancellationToken,
) -> (Result<ToolResult, ToolError>, ToolOutcome) {
    let profile = s.profile_for(spec);
    let wall = profile.limits.wall;
    let (otx, mut orx) = mpsc::unbounded_channel::<String>();
    let s2 = s.clone();
    let m2 = meta.clone();
    let fwd = tokio::spawn(async move {
        while let Some(chunk) = orx.recv().await {
            s2.emit(EventKind::ToolOutputChunk { chunk }, m2.clone());
        }
    });
    let call_cancel = cancel.child_token();
    let ctx = ToolContext {
        call_id: meta.call_id.clone().unwrap_or_default(),
        env: s.env.clone(),
        approved: token.into_action(),
        sandbox: rt.cfg.sandbox.clone(),
        profile,
        cancel: call_cancel.clone(),
        output: Some(otx),
        secrets: rt.cfg.secrets.clone(),
        declared_secrets: spec.capabilities.secrets.clone(),
        env_allow: vec![],
    };
    s.emit(EventKind::ToolStarted { tool: spec.name.clone() }, meta.clone());
    let res = tokio::select! {
        // Cancelled first, always: a turn stopped because its log cannot be written must not
        // start another step.
        biased;
        _ = cancel.cancelled() => { call_cancel.cancel(); Err(ToolError::Cancelled) }
        r = crate::extras::scoped(rt, s, meta, tool.run(input, ctx)) => r,
        _ = tokio::time::sleep(wall + Duration::from_secs(5)) => { call_cancel.cancel(); Err(ToolError::Timeout) }
    };
    let _ = fwd.await;
    let outcome = match &res {
        Ok(r) if r.task_id.is_some() => ToolOutcome::Task,
        Ok(r) if r.is_error => ToolOutcome::Error,
        Ok(_) => ToolOutcome::Ok,
        Err(ToolError::Timeout) => ToolOutcome::Timeout,
        Err(ToolError::Cancelled) => ToolOutcome::Cancelled,
        Err(_) => ToolOutcome::Error,
    };
    (res, outcome)
}

#[allow(clippy::too_many_arguments)]
fn deliver(
    s: &Arc<Session>,
    meta: &EventMeta,
    spec: &ToolSpec,
    result: Result<ToolResult, ToolError>,
    outcome: ToolOutcome,
    started: Instant,
    call_id: &str,
    secrets: &[String],
) -> String {
    let (raw, changes, task_id, provenance) = match result {
        Ok(r) => (r.output, r.changes, r.task_id, r.provenance),
        Err(ToolError::Timeout) => ("The call timed out and its process tree was killed.".to_string(), vec![], None, None),
        Err(e) => (e.to_string(), vec![], None, None),
    };
    let text = redact(&raw, secrets);
    let cap = spec.capabilities.max_output.unwrap_or(256 * 1024) as usize;
    let (output, output_ref) = truncate_output(s, &text, cap, call_id);
    for c in changes {
        s.emit(EventKind::FileChanged { change: c }, meta.clone());
    }
    s.emit(
        EventKind::ToolFinished { tool: spec.name.clone(), outcome, output: output.clone(), output_ref, task_id, duration_ms: started.elapsed().as_millis() as u64 },
        meta.clone().with_provenance(match spec.kind {
            ToolKind::Mcp => Provenance::McpServer,
            ToolKind::Client => Provenance::ClientTool,
            _ => provenance.unwrap_or(Provenance::Tool),
        }),
    );
    let _ = s.log.sync();
    output
}

/// Truncate output over the cap, storing the full text in the scratchpad (TOOL-11, CTX-4).
fn truncate_output(s: &Session, text: &str, cap: usize, call_id: &str) -> (String, Option<String>) {
    if text.len() <= cap {
        return (text.to_string(), None);
    }
    let dir = s.env.scratch.join(".outputs");
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join(format!("{call_id}.txt"));
    let stored = std::fs::write(&file, text).is_ok();
    let mut cut = cap.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let pointer = format!("scratch:.outputs/{call_id}.txt");
    let note = if stored {
        format!("\n… output truncated at {cap} of {} bytes; the full output is in {pointer} (read it with core.read)", text.len())
    } else {
        format!("\n… output truncated at {cap} of {} bytes", text.len())
    };
    (format!("{}{note}", &text[..cut]), stored.then_some(pointer))
}
