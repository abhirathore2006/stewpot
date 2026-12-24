//! `core.message`: send a message to another session of the same owner (MSG-1 to
//! MSG-7). Delivery goes through the same in-process mailbox as `message/send`.
//! Hop counts and a per-session budget stop agents from looping (MSG-7).

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, EventKind, Scope, SessionId, ToolKind, ToolSpec};

use crate::ids::new_id;
use crate::session::{lock, Session, SessionMeta};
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

/// Find a session of `owner` by ID or name.
pub fn resolve(rt: &crate::runtime::Runtime, owner: &str, to: &str) -> Option<SessionMeta> {
    let id = SessionId(to.to_string());
    if id.is_well_formed() {
        return rt.meta(&id).filter(|m| m.owner == owner);
    }
    rt.all_meta().into_iter().find(|m| m.owner == owner && m.name.as_deref() == Some(to))
}

/// The `core.message` tool.
pub struct MessageTool;

#[async_trait]
impl Tool for MessageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.message".into(),
            description: "Send a message to another session you can see, by session ID or name. It arrives in that \
                          session as untrusted input from you and may wake it. Share files by path, not by pasting them."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "Recipient session ID or name"},
                    "text": {"type": "string"}
                },
                "required": ["to", "text"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                effect: Effect::Mutating,
                idempotent: false,
                parallel: false,
                timeout_ms: Some(30_000),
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

    async fn run(&self, input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("messaging is not available here".into()))?;
        let to = input.get("to").and_then(Value::as_str).unwrap_or_default();
        let text = input.get("text").and_then(Value::as_str).unwrap_or_default();
        let owner = lock(&h.session.meta).owner.clone();
        let Some(target) = resolve(&h.rt, &owner, to) else {
            return Ok(ToolResult::error(format!("No session {to} that you can see.")));
        };
        if target.session_id == h.session.id {
            return Ok(ToolResult::error("You cannot send a message to yourself."));
        }
        let hops = current_hops(&h.session) + 1;
        if hops > MAX_HOPS {
            return Ok(ToolResult::error(format!(
                "Not sent: this message would be hop {hops} of a chain between sessions, over the limit of {MAX_HOPS}."
            )));
        }
        {
            let mut sent = lock(&h.rt.longrun.sent);
            let n = sent.entry(h.session.id.clone()).or_insert(0);
            if *n >= MAX_MESSAGES {
                return Ok(ToolResult::error(format!("Not sent: this session has used its budget of {MAX_MESSAGES} messages.")));
            }
            *n += 1;
        }
        let client = crate::extras::system_client(&owner, "message", vec![Scope::SendTurns]);
        let recipient = match crate::dispatch::live_session(&h.rt, &client, &target.session_id).await {
            Ok(s) => s,
            Err(e) => return Ok(ToolResult::error(format!("Not sent: {}", e.message))),
        };
        let message_id = new_id("msg");
        crate::extras::deliver_and_wake(&h.rt, &recipient, &message_id, &h.session.id.0, text, hops);
        Ok(ToolResult::ok(format!("Message {message_id} delivered to {}.", target.session_id.0)))
    }
}
