//! Helpers every adapter shares: client contexts, session opening with the flag
//! check, event decoding and small translations.

use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use stewpot_core::{ClientCtx, Engine};
use stewpot_protocol::{
    decode_event, ApprovalDecision, ClientCapabilities, ErrorCode, Event, EventKind, FlagState,
    McpServerSpec, Mode, Notification, RpcError, Scope, SessionId, SessionInfo,
};
use tokio::sync::mpsc;

/// Flag gating the ACP adapter.
pub const FLAG_ACP: &str = "adapters.acp";
/// Flag gating the A2A adapter.
pub const FLAG_A2A: &str = "adapters.a2a";
/// Flag gating the AG-UI adapter.
pub const FLAG_AG_UI: &str = "adapters.ag_ui";
/// Flag gating Stewpot as an MCP server.
pub const FLAG_MCP: &str = "adapters.mcp";

/// Settings for sessions an adapter creates. They come from the operator, never
/// from the external client: a remote caller cannot pick the workspace, the mode
/// or the model.
#[derive(Clone, Debug, Default)]
pub struct SessionDefaults {
    /// Workspace for new sessions. Required by the HTTP adapters; ACP uses the
    /// editor's `cwd` instead.
    pub workspace: Option<PathBuf>,
    /// Mode for new sessions; the engine's default (`manual`) when absent.
    /// `dangerous` is refused by every adapter.
    pub mode: Option<Mode>,
    /// Model for new sessions.
    pub model: Option<String>,
    /// Extra system prompt text.
    pub system_prompt: Option<String>,
    /// Acknowledge that no sandbox backend is available (SBX-7).
    pub acknowledge_no_sandbox: bool,
    /// Load the user's config and that of a trusted project, as `stewpot run` does: plugins, commands, skills,
    /// hooks and rules. Otherwise only the user's limits count. Not together with `untrusted_input`.
    pub config: bool,
    /// The turns come from somebody other than the user, so risky calls are strict from the start
    /// (SEC-5). The A2A adapter always sets this.
    pub untrusted_input: bool,
}

/// True when an adapter may serve a session with these resolved flags: the flag
/// is on, or the operator enabled the adapter and no administrator locked it.
pub fn adapter_allowed(flags: &[FlagState], flag: &str, operator_enabled: bool) -> bool {
    match flags.iter().find(|f| f.name == flag) {
        Some(f) => f.enabled || (operator_enabled && !f.locked),
        None => false,
    }
}

/// A client context for an adapter connection, and the receiver of its
/// notifications.
pub(crate) fn new_ctx(
    owner: String,
    scopes: Vec<Scope>,
    sessions: Option<Vec<SessionId>>,
    agent: Option<String>,
) -> (ClientCtx, mpsc::UnboundedReceiver<Notification>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let approvals = stewpot_protocol::grants(&scopes, Scope::AnswerApprovals);
    let ctx = ClientCtx {
        client_id: stewpot_server::new_client_id(),
        owner,
        scopes,
        sessions,
        agent,
        capabilities: ClientCapabilities { approvals, client_tools: false, ui_formats: vec![] },
        outbound: tx,
    };
    (ctx, rx)
}

/// A copy of `ctx` with a fresh connection ID and notification channel, for a
/// watcher that subscribes to one session.
pub(crate) fn fork_ctx(ctx: &ClientCtx) -> (ClientCtx, mpsc::UnboundedReceiver<Notification>) {
    new_ctx(ctx.owner.clone(), ctx.scopes.clone(), ctx.sessions.clone(), ctx.agent.clone())
}

/// The event inside an `event` notification. Unknown event types are skipped.
pub(crate) fn decode_notification(n: &Notification) -> Option<Event> {
    if n.method != "event" {
        return None;
    }
    decode_event(n.params.get("event")?.clone()).ok().flatten()
}

/// Call a method and decode its result.
pub(crate) async fn call<R: DeserializeOwned>(
    engine: &Engine,
    ctx: &ClientCtx,
    method: &str,
    params: Value,
) -> Result<R, RpcError> {
    let v = engine.handle(ctx, method, params).await?;
    serde_json::from_value(v).map_err(|e| RpcError::internal(format!("unexpected {method} result: {e}")))
}

/// What to open a session with.
pub(crate) struct OpenSpec<'a> {
    pub workspace: String,
    pub defaults: &'a SessionDefaults,
    pub flag: &'static str,
    pub operator_enabled: bool,
    pub mcp_servers: Vec<McpServerSpec>,
    /// A name to find the session by later.
    pub name: Option<String>,
    /// How many agents called each other before this session.
    pub depth: usize,
}

fn adapter_disabled(flag: &str) -> RpcError {
    RpcError::forbidden(format!(
        "this adapter is disabled: enable the {flag} flag, or start the adapter with it explicitly enabled"
    ))
}

/// Create a session for an adapter and check its flag. A session whose flag is off
/// is closed again and the call refused.
pub(crate) async fn create_session(engine: &Engine, ctx: &ClientCtx, spec: OpenSpec<'_>) -> Result<SessionInfo, RpcError> {
    if spec.defaults.mode == Some(Mode::Dangerous) {
        return Err(RpcError::forbidden("adapters never open sessions in dangerous mode"));
    }
    let mut p = json!({
        "workspace": spec.workspace,
        "acknowledge_no_sandbox": spec.defaults.acknowledge_no_sandbox,
        "mcp_servers": spec.mcp_servers,
        "config_sources": if spec.defaults.config && !spec.defaults.untrusted_input { json!([{"kind": "user"}, {"kind": "project"}]) } else { json!([{"kind": "user_limits"}]) },
        "untrusted_input": spec.defaults.untrusted_input,
        "depth": spec.depth,
    });
    if spec.operator_enabled {
        p["flags"] = json!([{"name": spec.flag, "enabled": true, "source": "cli"}]);
    }
    if let Some(n) = spec.name {
        p["name"] = json!(n);
    }
    if let Some(m) = spec.defaults.mode {
        p["mode"] = serde_json::to_value(m).unwrap_or(Value::Null);
    }
    if let Some(m) = &spec.defaults.model {
        p["model"] = json!(m);
    }
    if let Some(s) = &spec.defaults.system_prompt {
        p["system_prompt"] = json!(s);
    }
    let info: SessionInfo = call(engine, ctx, "session/create", p).await?;
    if let Err(e) = check_flag(engine, ctx, &info, spec.flag, spec.operator_enabled).await {
        let _ = engine.handle(ctx, "session/close", json!({"session_id": info.session_id})).await;
        return Err(e);
    }
    Ok(info)
}

/// Resume (or attach to) a session for an adapter and check its flag.
pub(crate) async fn resume_session(
    engine: &Engine,
    ctx: &ClientCtx,
    id: &SessionId,
    flag: &'static str,
    operator_enabled: bool,
) -> Result<SessionInfo, RpcError> {
    resume_with(engine, ctx, json!({"session_id": id}), flag, operator_enabled).await
}

/// [`resume_session`] by name.
pub(crate) async fn resume_named(
    engine: &Engine,
    ctx: &ClientCtx,
    name: &str,
    flag: &'static str,
    operator_enabled: bool,
) -> Result<SessionInfo, RpcError> {
    resume_with(engine, ctx, json!({"name": name}), flag, operator_enabled).await
}

async fn resume_with(
    engine: &Engine,
    ctx: &ClientCtx,
    params: Value,
    flag: &'static str,
    operator_enabled: bool,
) -> Result<SessionInfo, RpcError> {
    let info: SessionInfo = call(engine, ctx, "session/resume", params).await?;
    check_flag(engine, ctx, &info, flag, operator_enabled).await?;
    Ok(info)
}

/// Check the adapter flag in the session's latest `session.started` event.
pub(crate) async fn check_flag(
    engine: &Engine,
    ctx: &ClientCtx,
    info: &SessionInfo,
    flag: &str,
    operator_enabled: bool,
) -> Result<(), RpcError> {
    let flags = session_flags(engine, ctx, info).await?;
    if adapter_allowed(&flags, flag, operator_enabled) {
        Ok(())
    } else {
        Err(adapter_disabled(flag))
    }
}

/// The resolved flags of a session, from its latest `session.started` event.
pub(crate) async fn session_flags(engine: &Engine, ctx: &ClientCtx, info: &SessionInfo) -> Result<Vec<FlagState>, RpcError> {
    // The latest session.started is near the end of the log; look there first.
    let tail_from = info.last_seq.saturating_sub(32).max(1);
    for from in [tail_from, 1] {
        let events = read_events(engine, ctx, &info.session_id, from).await?;
        let found = events.iter().rev().find_map(|e| match &e.kind {
            EventKind::SessionStarted { flags, .. } => Some(flags.clone()),
            _ => None,
        });
        if let Some(f) = found {
            return Ok(f);
        }
        if from == 1 {
            break;
        }
    }
    Err(RpcError::internal("session has no session.started event"))
}

/// Stored events of a session from `from_seq`.
pub(crate) async fn read_events(engine: &Engine, ctx: &ClientCtx, id: &SessionId, from_seq: u64) -> Result<Vec<Event>, RpcError> {
    let v = engine.handle(ctx, "events/read", json!({"session_id": id, "from_seq": from_seq})).await?;
    Ok(v.get("events")
        .and_then(|e| e.as_array())
        .map(|a| a.iter().filter_map(|e| decode_event(e.clone()).ok().flatten()).collect())
        .unwrap_or_default())
}

/// Subscribe `ctx` to a session's events from `from_seq`.
pub(crate) async fn subscribe(engine: &Engine, ctx: &ClientCtx, id: &SessionId, from_seq: u64) -> Result<(), RpcError> {
    engine.handle(ctx, "events/subscribe", json!({"session_id": id, "from_seq": from_seq})).await.map(|_| ())
}

/// Interpret a free-text or structured approval answer.
pub(crate) fn parse_decision(s: &str) -> Option<ApprovalDecision> {
    match s.trim().to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
        "allow_once" | "allow" | "approve" | "approved" | "yes" | "y" | "ok" => Some(ApprovalDecision::AllowOnce),
        "allow_session" | "allow_always" | "always" => Some(ApprovalDecision::AllowSession),
        "reject" | "rejected" | "deny" | "denied" | "no" | "n" | "cancel" => Some(ApprovalDecision::Reject),
        _ => None,
    }
}

/// The wire form of an approval decision.
pub(crate) fn decision_str(d: ApprovalDecision) -> &'static str {
    match d {
        ApprovalDecision::AllowOnce => "allow_once",
        ApprovalDecision::AllowSession => "allow_session",
        ApprovalDecision::Reject => "reject",
    }
}

/// A short hint of what a tool call touches, for titles.
pub(crate) fn input_hint(input: &Value) -> Option<String> {
    ["path", "command", "pattern", "url", "query"]
        .iter()
        .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
        .map(|s| {
            let s: String = s.chars().take(120).collect();
            s
        })
}

/// A path the tool call reads or writes, if it names one.
pub(crate) fn input_path(input: &Value) -> Option<&str> {
    input.get("path").and_then(|v| v.as_str())
}

/// Old and new text of a unified diff's hunks (context plus removed lines, and
/// context plus added lines). Hunks are joined in order; file headers dropped.
pub(crate) fn diff_texts(diff: &str) -> (String, String) {
    let (mut old, mut new) = (String::new(), String::new());
    for line in diff.lines() {
        if line.starts_with("---") || line.starts_with("+++") || line.starts_with("@@") || line.starts_with('\\') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('-') {
            old.push_str(rest);
            old.push('\n');
        } else if let Some(rest) = line.strip_prefix('+') {
            new.push_str(rest);
            new.push('\n');
        } else {
            let rest = line.strip_prefix(' ').unwrap_or(line);
            old.push_str(rest);
            old.push('\n');
            new.push_str(rest);
            new.push('\n');
        }
    }
    (old, new)
}

/// HTTP-ish classification of an engine error.
pub(crate) fn http_status(e: &RpcError) -> u16 {
    match e.kind() {
        ErrorCode::Unauthenticated => 401,
        ErrorCode::Forbidden | ErrorCode::PolicyRejected => 403,
        ErrorCode::NotFound => 404,
        ErrorCode::Conflict => 409,
        ErrorCode::InvalidParams | ErrorCode::InvalidRequest | ErrorCode::ParseError => 400,
        ErrorCode::RateLimited => 429,
        ErrorCode::Unavailable => 503,
        _ => 500,
    }
}

/// RFC 3339 timestamp, UTC, seconds precision.
pub(crate) fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_protocol::FlagStage;

    fn st(enabled: bool, locked: bool) -> Vec<FlagState> {
        vec![FlagState { name: FLAG_ACP.into(), enabled, stage: FlagStage::Experimental, locked }]
    }

    #[test]
    fn flag_rules() {
        assert!(adapter_allowed(&st(true, false), FLAG_ACP, false));
        assert!(!adapter_allowed(&st(false, false), FLAG_ACP, false));
        assert!(adapter_allowed(&st(false, false), FLAG_ACP, true));
        assert!(!adapter_allowed(&st(false, true), FLAG_ACP, true));
        assert!(!adapter_allowed(&[], FLAG_ACP, true));
    }

    #[test]
    fn diff_round() {
        let d = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-hello\n+goodbye\n same\n";
        let (o, n) = diff_texts(d);
        assert_eq!(o, "hello\nsame\n");
        assert_eq!(n, "goodbye\nsame\n");
    }

    #[test]
    fn decisions() {
        assert_eq!(parse_decision("Allow once"), Some(ApprovalDecision::AllowOnce));
        assert_eq!(parse_decision("allow-session"), Some(ApprovalDecision::AllowSession));
        assert_eq!(parse_decision("deny"), Some(ApprovalDecision::Reject));
        assert_eq!(parse_decision("maybe"), None);
    }

    #[test]
    fn timestamps() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_811), (2026, 12, 24));
        assert!(now_rfc3339().ends_with('Z'));
    }
}
