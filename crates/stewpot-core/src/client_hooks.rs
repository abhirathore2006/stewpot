//! Hooks that run in a client, such as a function of a program that uses an SDK (SDK-5).
//!
//! Before a tool call the client is asked with a `hook.requested` event and answers with `hook/result`. Like
//! every hook it can refuse, have the user asked or give other input, which is checked again; it cannot allow
//! what the policy refuses. When no answer comes in time the call is refused: also after a restart, and while the
//! client is gone. The hooks of a session hold for its subagents too, so that a task given on is no way around.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_policy::HookOutcome;
use stewpot_protocol::{EventKind, HookDecision, HookMoment, HookRegisterParams, HookRegisterResult, HookResultParams, MaskPlace, Origin, ParentKind, RpcError, ToolOutcome};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::eventlog::EventMeta;
use crate::hooks::HookRun;
use crate::runtime::Runtime;
use crate::session::{lock, Session, SessionMeta};

/// How long an answer may take, when the client does not say.
const USUAL: u64 = 60_000;
/// And at most.
const LONGEST: u64 = 600_000;
const MAX_HOOKS: usize = 32;
const MAX_TOOLS: usize = 64;
const MAX_NAME: usize = 64;
/// Longest reason kept.
const MAX_REASON: usize = 4096;

/// A hook as the session keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientHook {
    name: String,
    at: Vec<HookMoment>,
    #[serde(default)]
    tools: Vec<String>,
    timeout_ms: u64,
    /// Another one each time a program registers it, so that the program before does not answer for it.
    #[serde(default)]
    registration: String,
}

impl ClientHook {
    fn wants(&self, at: HookMoment, tool: &str) -> bool {
        self.at.contains(&at) && (self.tools.is_empty() || self.tools.iter().any(|t| stewpot_policy::glob_match(t, tool)))
    }
}

pub(crate) fn register(s: &Session, r: HookRegisterParams, client: &str) -> Result<HookRegisterResult, RpcError> {
    let bad = |why: &str| Err(RpcError::invalid_params(why));
    if r.name.is_empty() || r.name.len() > MAX_NAME || !r.name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return bad("the name of a hook has 1 to 64 letters, digits, `-`, `_` and `.`");
    }
    if r.at.is_empty() {
        return bad("`at` is empty, so the hook would never run");
    }
    if r.tools.len() > MAX_TOOLS || r.tools.iter().any(|t| t.is_empty() || t.len() > 200) {
        return bad("`tools` has at most 64 names, with up to 200 characters each");
    }
    let timeout_ms = r.timeout_ms.unwrap_or(USUAL);
    if !(1..=LONGEST).contains(&timeout_ms) {
        return bad("`timeout_ms` is from 1 to 600000");
    }
    let hook = ClientHook { name: r.name, at: r.at, tools: r.tools, timeout_ms, registration: crate::ids::new_id("reg") };
    let same = |h: &ClientHook| h.name == hook.name;
    let mine = |h: &ClientHook| h.registration == hook.registration;
    let before = {
        let mut m = lock(&s.meta);
        // A fork can have more than one of a name: its own and that of the session above.
        let before: Vec<_> = m.client_hooks.iter().filter(|h| same(h)).cloned().collect();
        if before.is_empty() && m.client_hooks.len() >= MAX_HOOKS {
            return bad("a session has at most 32 hooks of clients");
        }
        m.client_hooks.retain(|h| !same(h));
        m.client_hooks.push(hook.clone());
        before
    };
    // Whoever registers it counts on it, also after the service died.
    if let Err(e) = s.try_save_meta() {
        let mut m = lock(&s.meta);
        if m.client_hooks.iter().any(mine) {
            m.client_hooks.retain(|h| !mine(h));
            m.client_hooks.extend(before);
        }
        return Err(RpcError::internal(format!("the hook could not be saved: {e}")));
    }
    said(s, client, format!("client hook {} registered", hook.name));
    Ok(HookRegisterResult { registration: hook.registration })
}

pub(crate) fn unregister(s: &Session, name: &str, client: &str) -> Result<(), RpcError> {
    let gone = {
        let mut m = lock(&s.meta);
        let before = m.client_hooks.len();
        m.client_hooks.retain(|h| h.name != name);
        m.client_hooks.len() < before
    };
    if gone {
        // If that fails it is back after a restart, and refuses.
        s.save_meta();
        said(s, client, format!("client hook {name} removed"));
    }
    Ok(())
}

fn said(s: &Session, client: &str, what: String) {
    s.emit(EventKind::ConfigChanged { what, origin: Origin::Client }, EventMeta::default().with_client(Some(client.into())));
}

pub(crate) fn answer(s: &Session, r: HookResultParams) -> Result<(), RpcError> {
    if r.input.is_some() && r.decision != HookDecision::Continue {
        return Err(RpcError::invalid_params("`input` goes with `continue` only"));
    }
    let tx = lock(&s.hook_calls).remove(&r.request_id).ok_or_else(|| RpcError::not_found("no hook waits for an answer under that ID"))?;
    let _ = tx.send(r);
    Ok(())
}

const CLOSED: &str = "the session with this hook is closed";
const UNKNOWN: &str = "the record of the session above cannot be read, so nobody knows its hooks";

/// The session a subagent belongs to. `None` when there is none, or none any more; an error when its record
/// is there and cannot be read.
fn above(rt: &Runtime, m: &SessionMeta) -> std::io::Result<Option<SessionMeta>> {
    let Some(p) = m.parent.as_ref().filter(|p| p.kind == ParentKind::Subagent) else { return Ok(None) };
    match rt.live(&p.session_id) {
        Some(s) => Ok(Some(lock(&s.meta).clone())),
        None => SessionMeta::read(&*rt.store, &p.session_id),
    }
}

/// The hooks a fork of this session gets. It has no session above it any more, so theirs come along.
pub(crate) fn for_fork(rt: &Runtime, m: &SessionMeta) -> Result<Vec<ClientHook>, RpcError> {
    let mut out = m.client_hooks.clone();
    let mut m = m.clone();
    for _ in 0..crate::subagent::MAX_DEPTH {
        let Some(up) = above(rt, &m).map_err(|e| RpcError::internal(format!("{UNKNOWN}: {e}")))? else { break };
        out.extend(up.client_hooks.iter().cloned());
        m = up;
    }
    Ok(out)
}

/// The hooks for a call: those of the session, and of the sessions it is a subagent of. An error is why nobody
/// can be asked.
fn hooks_for(rt: &Runtime, s: &Arc<Session>, at: HookMoment, tool: &str) -> Vec<(Result<Arc<Session>, &'static str>, ClientHook)> {
    let mut out = vec![];
    let mut meta = lock(&s.meta).clone();
    let mut of = Ok(s.clone());
    for _ in 0..=crate::subagent::MAX_DEPTH {
        out.extend(meta.client_hooks.iter().filter(|h| h.wants(at, tool)).map(|h| (of.clone(), h.clone())));
        match above(rt, &meta) {
            Ok(Some(m)) => {
                of = rt.live(&m.session_id).ok_or(CLOSED);
                meta = m;
            }
            Ok(None) => break,
            Err(e) => {
                tracing::error!(session = %s.id, "{UNKNOWN}: {e}");
                out.push((Err(UNKNOWN), ClientHook { name: "unknown".into(), at: vec![at], tools: vec![], timeout_ms: 0, registration: String::new() }));
                break;
            }
        }
    }
    out
}

/// Ask before a call, one hook after the other.
pub(crate) async fn before(rt: &Runtime, s: &Arc<Session>, meta: &EventMeta, tool: &str, input: &Value, cancel: &CancellationToken) -> Vec<HookRun> {
    let mut runs = vec![];
    for (of, hook) in hooks_for(rt, s, HookMoment::PreTool, tool) {
        let started = Instant::now();
        let run = match &of {
            Ok(of) => ask(of, &hook, s, meta, tool, input, cancel).await,
            Err(why) => HookRun::failed(*why),
        };
        let run = HookRun { name: hook.name, own_input: true, duration_ms: started.elapsed().as_millis() as u64, ..run };
        s.emit(run.event("pre_tool"), meta.clone());
        runs.push(run);
    }
    runs
}

async fn ask(of: &Arc<Session>, hook: &ClientHook, s: &Session, meta: &EventMeta, tool: &str, input: &Value, cancel: &CancellationToken) -> HookRun {
    let request_id = crate::ids::new_id("hook");
    let (tx, rx) = oneshot::channel();
    lock(&of.hook_calls).insert(request_id.clone(), tx);
    let event = requested(&request_id, hook, HookMoment::PreTool, s, tool, input);
    let Some(shown) = of.emit(event, meta_in(of, s, meta)) else {
        lock(&of.hook_calls).remove(&request_id);
        return HookRun::failed("the question could not be written down");
    };
    let given = tokio::select! {
        r = rx => r.ok(),
        _ = tokio::time::sleep(Duration::from_millis(hook.timeout_ms)) => None,
        _ = cancel.cancelled() => None,
    };
    lock(&of.hook_calls).remove(&request_id);
    let Some(r) = given else {
        return HookRun::failed(if cancel.is_cancelled() { "the turn was stopped".into() } else { format!("no answer from the program within {} ms", hook.timeout_ms) });
    };
    let why = || r.reason.as_deref().map(|t| t.chars().take(MAX_REASON).collect::<String>()).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "no reason given".into());
    match (r.decision, r.input) {
        (HookDecision::Reject, _) => HookRun::new(HookOutcome::Reject(why())),
        (HookDecision::Ask, _) => HookRun::new(HookOutcome::Ask(why())),
        (HookDecision::Continue, None) => HookRun::new(HookOutcome::Continue),
        (HookDecision::Continue, Some(new)) => {
            let seen = if let EventKind::HookRequested { input, .. } = &shown.kind { input } else { input };
            if new == *seen {
                HookRun::new(HookOutcome::Continue)
            } else if seen != input {
                // What it sends back has the marks of masking in it, and not what they stand for.
                HookRun::failed("a part of the input is hidden from hooks, so they cannot change it")
            } else {
                HookRun { updated_input: Some(new), ..HookRun::new(HookOutcome::Continue) }
            }
        }
    }
}

/// Tell what became of a call. Nobody waits.
pub(crate) fn after(rt: &Runtime, s: &Arc<Session>, meta: &EventMeta, tool: &str, input: &Value, outcome: ToolOutcome, output: &str) {
    for (of, hook) in hooks_for(rt, s, HookMoment::PostTool, tool) {
        let Ok(of) = of else { continue };
        let mut e = requested(&crate::ids::new_id("hook"), &hook, HookMoment::PostTool, s, tool, input);
        if let EventKind::HookRequested { outcome: o, output: out, timeout_ms, .. } = &mut e {
            (*o, *out, *timeout_ms) = (Some(outcome), Some(output.into()), None);
        }
        of.emit(e, meta_in(&of, s, meta));
    }
}

fn requested(request_id: &str, hook: &ClientHook, at: HookMoment, s: &Session, tool: &str, input: &Value) -> EventKind {
    let mut e = EventKind::HookRequested {
        request_id: request_id.into(),
        hook: hook.name.clone(),
        registration: hook.registration.clone(),
        at,
        session: s.id.clone(),
        tool: tool.into(),
        input: input.clone(),
        timeout_ms: Some(hook.timeout_ms),
        outcome: None,
        output: None,
    };
    // The session with the hook may hide less than the one with the call.
    s.mask.event(&mut e, MaskPlace::Stored);
    e
}

/// In the log of another session the turn and the call of this one would name nothing.
fn meta_in(of: &Session, s: &Session, meta: &EventMeta) -> EventMeta {
    if of.id == s.id { meta.clone() } else { EventMeta::default() }
}
