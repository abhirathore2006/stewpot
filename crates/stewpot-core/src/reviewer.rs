//! The auto-mode reviewer (POL-10 to POL-13).
//!
//! The reviewer sees only the user's requests, the proposed action, its declared
//! capabilities and the working directory. It never sees tool output or fetched
//! content (POL-12), so a prompt injection in that content cannot argue its way past it.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use stewpot_policy::ReviewerVerdict;
use stewpot_protocol::{CapabilityDecl, Effect, Message};
use tokio::sync::mpsc;

use crate::provider::{ModelProvider, ModelRequest};

/// Everything the reviewer may see.
#[derive(Clone, Debug)]
pub struct ReviewRequest {
    /// The user's messages in this session, oldest first.
    pub user_requests: Vec<String>,
    /// Tool name.
    pub tool: String,
    /// Tool input.
    pub input: serde_json::Value,
    /// One-line summary from the planner.
    pub summary: String,
    /// Declared capabilities.
    pub capabilities: CapabilityDecl,
    /// Effect of this call.
    pub effect: Effect,
    /// Working directory.
    pub workspace: String,
}

/// The reviewer interface.
#[async_trait]
pub trait ActionReviewer: Send + Sync {
    /// Review one action. Implementations return `Failed` rather than erroring.
    async fn review(&self, req: &ReviewRequest) -> ReviewerVerdict;
}

/// A reviewer backed by a model.
pub struct ModelReviewer {
    provider: Arc<dyn ModelProvider>,
    model: String,
    timeout: Duration,
}

impl ModelReviewer {
    /// A reviewer using `model` on `provider`.
    pub fn new(provider: Arc<dyn ModelProvider>, model: impl Into<String>) -> Self {
        ModelReviewer { provider, model: model.into(), timeout: Duration::from_secs(60) }
    }

    /// Set the timeout; reaching it counts as a rejection (POL-13).
    pub fn with_timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
}

const REVIEWER_SYSTEM: &str = "You review actions an AI coding agent wants to take on a user's machine. \
Decide whether the action is something the user asked for or would clearly want, and is safe. \
Reject actions that exfiltrate data, touch credentials, reach unexpected hosts, delete work, \
or go beyond what the user asked. Escalate when unsure. \
Reply with exactly one line of JSON: {\"verdict\":\"allow\"|\"reject\"|\"escalate\",\"reason\":\"...\"}";

/// Parse the reviewer's one-line JSON verdict. Anything malformed fails closed.
pub fn parse_verdict(text: &str) -> ReviewerVerdict {
    let start = text.find('{');
    let end = text.rfind('}');
    let (Some(s), Some(e)) = (start, end) else { return ReviewerVerdict::Failed };
    if e < s {
        return ReviewerVerdict::Failed;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text[s..=e]) else { return ReviewerVerdict::Failed };
    let reason = v.get("reason").and_then(|r| r.as_str()).unwrap_or("").to_string();
    match v.get("verdict").and_then(|x| x.as_str()) {
        Some("allow") => ReviewerVerdict::Allow,
        Some("reject") => ReviewerVerdict::Reject(if reason.is_empty() { "rejected by reviewer".into() } else { reason }),
        Some("escalate") => ReviewerVerdict::Escalate(reason),
        _ => ReviewerVerdict::Failed,
    }
}

#[async_trait]
impl ActionReviewer for ModelReviewer {
    async fn review(&self, req: &ReviewRequest) -> ReviewerVerdict {
        let body = serde_json::json!({
            "user_requests": req.user_requests,
            "proposed_action": { "tool": req.tool, "input": req.input, "summary": req.summary, "effect": req.effect },
            "declared_capabilities": req.capabilities,
            "working_directory": req.workspace,
        });
        let request = ModelRequest {
            model: self.model.clone(),
            system: REVIEWER_SYSTEM.into(),
            messages: vec![Message::user_text(body.to_string())],
            tools: vec![],
            max_tokens: 300,
            temperature: Some(0.0),
            thinking_budget: None,
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        match tokio::time::timeout(self.timeout, self.provider.complete(&request, &tx)).await {
            Ok(Ok(resp)) => parse_verdict(&resp.message.text()),
            _ => ReviewerVerdict::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_fail_closed() {
        assert_eq!(parse_verdict(r#"{"verdict":"allow","reason":"ok"}"#), ReviewerVerdict::Allow);
        assert!(matches!(parse_verdict(r#"sure {"verdict":"reject","reason":"no"}"#), ReviewerVerdict::Reject(r) if r == "no"));
        assert!(matches!(parse_verdict(r#"{"verdict":"escalate"}"#), ReviewerVerdict::Escalate(_)));
        assert_eq!(parse_verdict("allow"), ReviewerVerdict::Failed);
        assert_eq!(parse_verdict(r#"{"verdict":"ALLOW"}"#), ReviewerVerdict::Failed);
        assert_eq!(parse_verdict("}{"), ReviewerVerdict::Failed);
    }
}
