//! Subagents (SUB-1 to SUB-6): `core.agent` starts a subagent, a session of its own that works on
//! one task and returns its final answer to the parent.
//!
//! The subagent's policy is derived from the parent's and can never be looser
//! (SUB-2): it inherits the deny list, its mode is at most as permissive, and its
//! tools are a subset of the parent's. Depth and fan-out are limited (SUB-4).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{
    CapabilityDecl, Effect, EventKind, Mode, ParentKind, ParentRef, Provenance, Scope, TaskInfo, TaskKind, TaskState,
    ToolKind, ToolSpec,
};
use tokio_util::sync::CancellationToken;

use crate::agent::TurnOrigin;
use crate::copies::InCopy;
use crate::eventlog::EventMeta;
use crate::ids::{new_id, new_session_id, now};
use crate::runtime::Runtime;
use crate::session::{lock, mode_to_policy, open_session, IntoProtocol, OpenKind, Session, SessionMeta, TurnHandle};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Deepest nesting of subagents below a top-level session (SUB-4).
pub const MAX_DEPTH: usize = 3;
/// Most subagents one session may start while it is open (SUB-4).
pub const MAX_SUBAGENTS: u32 = 16;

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

fn parse_mode(v: &Value) -> Option<Mode> {
    serde_json::from_value(v.clone()).ok()
}

/// A started subagent and what the parent needs to report on it.
struct Started {
    session: Arc<Session>,
    name: String,
    /// It has a copy of its own, about which the parent is told at the end.
    copy: Option<InCopy>,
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
    if depth(rt, &pmeta) >= MAX_DEPTH {
        return Err(format!("Subagents may nest at most {MAX_DEPTH} deep; do this task yourself."));
    }
    let agent = input.get("agent").and_then(Value::as_str).filter(|a| !a.is_empty());
    let def = match agent {
        Some(a) => Some(parent.cfg.agents.get(a).cloned().ok_or_else(|| {
            let known: Vec<&str> = parent.cfg.agents.keys().map(String::as_str).collect();
            format!("No subagent named {a}. Configured: {}.", if known.is_empty() { "none".to_string() } else { known.join(", ") })
        })?),
        None => None,
    };
    {
        let mut started = lock(&rt.longrun.subagents);
        let n = started.entry(parent.id.clone()).or_insert(0);
        if *n >= MAX_SUBAGENTS {
            return Err(format!("This session has already started {MAX_SUBAGENTS} subagents."));
        }
        *n += 1;
    }

    let (ppol, pdeny, ptools) = {
        let live = lock(&parent.live);
        let tools: Vec<(String, ToolSpec)> = live.tools.iter().map(|(n, t)| (n.clone(), t.spec())).collect();
        (live.policy.clone(), live.deny_rules.clone(), tools)
    };
    // Mode: never looser than the parent's (SUB-2).
    let mut mode = ppol.mode().into_protocol();
    for m in [def.as_ref().and_then(|d| d.mode), input.get("mode").and_then(parse_mode)].into_iter().flatten() {
        mode = stricter(mode, m);
    }
    // Tools: a subset of the parent's; client tools stay with the parent's client.
    let allowed: Vec<String> = ptools
        .iter()
        .filter(|(_, spec)| spec.kind != ToolKind::Client)
        .filter(|(name, spec)| match &def {
            Some(d) if d.tools.is_empty() => spec.capabilities.effect == Effect::ReadOnly,
            Some(d) => d.tools.iter().any(|t| t == name || t == "*"),
            None => true,
        })
        .map(|(n, _)| n.clone())
        .collect();
    let model = def.as_ref().and_then(|d| d.model.clone()).unwrap_or_else(|| pmeta.model.clone());
    let name = agent.unwrap_or("subagent").to_string();

    let mut params = pmeta.params.clone();
    params.name = None;
    params.idempotency_key = None;
    let own = (shared.is_none() && wants_copy(parent, input)).then(|| new_copy(rt, parent));
    let place = own.as_ref().or(shared).cloned();
    params.own_copy = Some(place.is_some());
    // The user gave them to the parent, not to what it starts.
    params.credentials = vec![];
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
        closed: false,
        scratch: None,
        unfinished: false,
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
    };
    let failed = |e: String| format!("Could not start the subagent: {e}");
    let prepared = crate::copies::prepare(rt, &meta).await.map_err(failed)?;
    let sub = {
        let _g = rt.open_lock.lock().await;
        open_session(rt, meta, OpenKind::Create, None).await.map_err(|e| failed(e.message))?
    };
    prepared.taken();
    {
        let mut live = lock(&sub.live);
        let mut pdeny = pdeny;
        let mut ppol = ppol;
        if place.is_some() {
            // What the parent may do in its folder, the subagent may do in its copy of that.
            let (from, to) = (&parent.env.workspace, &sub.env.workspace);
            pdeny.extend(crate::copies::also(&pdeny, from, to));
            pdeny.iter().for_each(|r| ppol.add_deny(r.clone()));
            ppol = ppol.in_folder(crate::paths::to_policy_path(to), |r| crate::copies::instead(r, to, from));
        }
        let own: Vec<_> = live.deny_rules.iter().filter(|r| !pdeny.iter().any(|d| d.id == r.id)).cloned().collect();
        live.policy = ppol.derive_subagent(mode_to_policy(mode), own.clone());
        let mut deny = pdeny;
        deny.extend(own);
        live.deny_rules = deny;
        live.tools.retain(|n, _| allowed.contains(n));
    }
    sub.emit(
        EventKind::ConfigChanged { what: format!("subagent policy derived from {}; tools: {}", parent.id, allowed.join(", ")), origin: stewpot_protocol::Origin::Config },
        EventMeta::default(),
    );
    // Its task is written by a session that has read untrusted content, and so may be what that text wants.
    sub.inherit(parent);
    sub.save_meta();
    crate::untrusted::enter(rt, &sub);
    Ok(Started { session: sub, name, copy: own })
}

/// Run the subagent's one turn and report back to the parent. Returns (ok, summary).
async fn run(rt: &Arc<Runtime>, parent: &Arc<Session>, sub: &Started, task: String, meta: EventMeta, cancel: CancellationToken) -> (bool, String) {
    let c = &sub.session;
    let turn_id = new_id("turn");
    *lock(&c.turn) = Some(TurnHandle::new(turn_id.clone(), cancel.clone()));
    crate::agent::run_turn(rt.clone(), c.clone(), turn_id, task, None, TurnOrigin::caused(Provenance::OtherSession, format!("session:{}", parent.id)), cancel).await;
    let events = c.log.read_from(1).unwrap_or_default();
    let (reason, result) = events
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            EventKind::TurnFinished { reason, result, .. } => Some((reason.clone(), result.clone())),
            _ => None,
        })
        .unwrap_or_else(|| ("error".into(), None));
    let ok = reason == "end_turn";
    let summary = match result {
        Some(r) if !r.trim().is_empty() => r,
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
    // Its answer is about to enter the parent's context.
    parent.heard(c);
    // The subagent's spending counts toward the parent's budget.
    let spent = lock(&c.live).usage;
    let total = {
        let mut live = lock(&parent.live);
        live.usage.add(&spent);
        live.usage
    };
    parent.emit(EventKind::UsageUpdated { call: spent, total, cache_broken: false, model_call: None }, meta.clone());
    parent.emit(EventKind::SubagentFinished { subagent: c.id.clone(), summary: summary.clone(), ok }, meta);
    let owner = lock(&c.meta).owner.clone();
    let client = crate::extras::system_client(&owner, "subagent", vec![Scope::SendTurns]);
    let _ = crate::extras::call(rt, &client, "session/close", json!({"session_id": c.id})).await;
    match &sub.copy {
        Some(place) => (ok, format!("{summary}\n\n{}", crate::copies::report(rt, place).await)),
        None => (ok, summary),
    }
}

/// Start a subagent as `core.agent` would, wait for it, and return whether it finished and its answer.
pub(crate) async fn run_to_end(h: &crate::extras::Harness, input: &Value, shared: Option<InCopy>, cancel: CancellationToken) -> (bool, String) {
    let sub = match start(&h.rt, &h.session, input, shared.as_ref()).await {
        Ok(c) => c,
        Err(e) => return (false, e),
    };
    let task = input.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
    h.session.emit(EventKind::SubagentStarted { subagent: sub.session.id.clone(), name: sub.name.clone(), task: task.clone() }, h.meta.clone());
    // Run in its own task so an interrupt of the parent still lets the subagent stop cleanly, report
    // and close, even though this call returns at once.
    let (rt, parent, meta) = (h.rt.clone(), h.session.clone(), h.meta.clone());
    tokio::spawn(async move { run(&rt, &parent, &sub, task, meta, cancel).await })
        .await
        .unwrap_or_else(|e| (false, format!("The subagent failed: {e}")))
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
                          its changes back with core.copy."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Complete instruction for the subagent"},
                    "agent": {"type": "string", "description": "Name of a configured subagent"},
                    "mode": {"type": "string", "enum": ["plan", "manual", "auto"], "description": "A stricter mode for the subagent"},
                    "background": {"type": "boolean", "description": "Run as a background task"},
                    "own_copy": {"type": "boolean", "description": "Work in an own copy of the project"}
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
        let who = input.get("agent").and_then(Value::as_str).map(|a| format!(" {a}")).unwrap_or_default();
        let place = if input["own_copy"] == true { " (in its own copy)" } else { "" };
        Ok(CallPlan { summary: format!("subagent{who}{place}: {short}"), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("subagents are not available here".into()))?;
        let task = input.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
        let sub = match start(&h.rt, &h.session, &input, None).await {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e)),
        };
        h.session.emit(EventKind::SubagentStarted { subagent: sub.session.id.clone(), name: sub.name.clone(), task: task.clone() }, h.meta.clone());
        if input.get("background").and_then(Value::as_bool) == Some(true) {
            let (task_id, token) = crate::tasks::register(&h.rt, &h.session, TaskKind::Subagent, format!("subagent {}", sub.name));
            let (rt, parent, tid) = (h.rt.clone(), h.session.clone(), task_id.clone());
            let (sub_id, sub_name) = (sub.session.id.clone(), sub.name.clone());
            tokio::spawn(async move {
                let (ok, summary) = run(&rt, &parent, &sub, task, EventMeta::default(), token.clone()).await;
                let state = if token.is_cancelled() {
                    TaskState::Cancelled
                } else if ok {
                    TaskState::Completed
                } else {
                    TaskState::Failed
                };
                let notice = format!("Background subagent task {tid} (session {}) finished:\n{summary}", sub.session.id.0);
                let short: String = summary.chars().take(200).collect();
                let info = TaskInfo { task_id: tid, kind: TaskKind::Subagent, state, title: format!("subagent {}", sub.name), progress: None, result_ref: None, summary: Some(short) };
                crate::tasks::finish(&rt, &parent, info, notice);
            });
            return Ok(ToolResult {
                output: format!("Started subagent {sub_name} (session {}) as background task {task_id}. You will be told when it finishes.", sub_id.0),
                task_id: Some(task_id),
                ..Default::default()
            });
        }
        // Run in its own task so an interrupt of the parent still lets the subagent stop
        // cleanly, report and close, even though this call returns at once.
        let (rt, parent, meta, cancel) = (h.rt.clone(), h.session.clone(), h.meta.clone(), ctx.cancel.child_token());
        let name = sub.name.clone();
        let sub_id = sub.session.id.clone();
        let (ok, summary) = tokio::spawn(async move { run(&rt, &parent, &sub, task, meta, cancel).await })
            .await
            .unwrap_or_else(|e| (false, format!("The subagent failed: {e}")));
        Ok(ToolResult { output: format!("Subagent {name} (session {}) {}:\n{summary}", sub_id.0, if ok { "finished" } else { "stopped" }), is_error: !ok, ..Default::default() })
    }
}
