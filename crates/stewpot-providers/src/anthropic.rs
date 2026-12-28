//! The Anthropic Messages API provider (`anthropic`).

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{
    DeltaSink, ModelEntry, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, StreamDelta, Takes,
};
use stewpot_protocol::{ContentBlock, Message, Role, StopReason, Usage};

use crate::http;
use crate::pricing::anthropic_cost;

/// Default Anthropic model.
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";

/// Default API base URL.
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

/// API version header value.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Talks to the Claude Messages API with streaming.
pub struct AnthropicProvider {
    api_key: String,
    base_url: String,
    client: reqwest::Client,
    idle_timeout: Duration,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider").field("base_url", &self.base_url).field("api_key", &"[redacted]").finish()
    }
}

impl AnthropicProvider {
    /// A provider using `api_key` against the public API.
    pub fn new(api_key: String) -> Self {
        AnthropicProvider {
            api_key,
            base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
            client: http::build_client(),
            idle_timeout: http::DEFAULT_IDLE_TIMEOUT,
        }
    }

    /// Use another base URL (a proxy, gateway or test server). A trailing `/` is
    /// ignored.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim_end_matches('/').to_string();
        self
    }

    /// Set how long to wait for the next streamed chunk before giving up.
    pub fn with_idle_timeout(mut self, idle: Duration) -> Self {
        self.idle_timeout = idle;
        self
    }

    /// Build from `ANTHROPIC_API_KEY` and, if set, `ANTHROPIC_BASE_URL`.
    pub fn from_env() -> Result<Self, ProviderError> {
        Self::from_env_or(None)
    }

    /// [`from_env`](Self::from_env), with a key for when the environment has none.
    pub fn from_env_or(key: Option<String>) -> Result<Self, ProviderError> {
        let key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .or(key)
            .ok_or_else(|| ProviderError::new(ProviderErrorKind::Auth, "ANTHROPIC_API_KEY is not set"))?;
        let mut p = Self::new(key);
        if let Some(url) = std::env::var("ANTHROPIC_BASE_URL").ok().filter(|u| !u.trim().is_empty()) {
            p = p.with_base_url(url);
        }
        Ok(p)
    }

    /// The base URL in use.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

/// How a model wants reasoning configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThinkingStyle {
    /// Fixed `budget_tokens` (Claude 4.5 and older).
    Budget,
    /// `{type: "adaptive"}`; sampling parameters still accepted (Claude 4.6).
    Adaptive,
    /// `{type: "adaptive"}` only, `budget_tokens` and sampling parameters are
    /// rejected, and reasoning text is omitted unless asked for (Opus 4.7 and
    /// later, the 5 family, Fable, Mythos).
    AdaptiveOnly,
}

fn thinking_style(model: &str) -> ThinkingStyle {
    const ADAPTIVE_ONLY: &[&str] = &[
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-haiku-5",
        "claude-fable",
        "claude-mythos",
        "claude-opus-4-7",
        "claude-opus-4-8",
    ];
    if ADAPTIVE_ONLY.iter().any(|p| model.starts_with(p)) {
        ThinkingStyle::AdaptiveOnly
    } else if model.starts_with("claude-opus-4-6") || model.starts_with("claude-sonnet-4-6") {
        ThinkingStyle::Adaptive
    } else {
        ThinkingStyle::Budget
    }
}

fn ephemeral() -> Value {
    json!({"type": "ephemeral"})
}

fn block_to_wire(b: &ContentBlock) -> Option<Value> {
    Some(match b {
        ContentBlock::Text { text } if text.is_empty() => return None,
        ContentBlock::Text { text } => json!({"type": "text", "text": text}),
        ContentBlock::ToolUse { id, name, input } => {
            let input = if input.is_object() { input.clone() } else { json!({}) };
            json!({"type": "tool_use", "id": id, "name": name, "input": input})
        }
        ContentBlock::ToolResult { tool_use_id, content, is_error } => {
            let mut v = json!({"type": "tool_result", "tool_use_id": tool_use_id, "content": content});
            if *is_error {
                v["is_error"] = json!(true);
            }
            v
        }
        // The API only accepts thinking blocks it signed; unsigned ones (from
        // another provider) are dropped.
        ContentBlock::Thinking { signature: Some(sig), .. } if sig.starts_with(crate::chatgpt::REASONING_PREFIX) => return None,
        ContentBlock::Thinking { thinking, signature: Some(sig) } => {
            json!({"type": "thinking", "thinking": thinking, "signature": sig})
        }
        ContentBlock::Thinking { signature: None, .. } => return None,
        ContentBlock::Image { media_type, data } => {
            json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}})
        }
        ContentBlock::Document { name, data } => {
            json!({"type": "document", "title": name, "source": {"type": "base64", "media_type": "application/pdf", "data": data}})
        }
        // It was filled in before, or there was no session to fill it in from.
        ContentBlock::Attached { attachment, .. } => json!({"type": "text", "text": format!("[{} is not shown]", attachment.name)}),
    })
}

/// Build the JSON request body for the Messages API.
pub(crate) fn build_body(req: &ModelRequest) -> Value {
    let messages: Vec<Value> = req
        .messages
        .iter()
        .filter_map(|m| {
            let content: Vec<Value> = m.content.iter().filter_map(block_to_wire).collect();
            if content.is_empty() {
                return None;
            }
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            Some(json!({"role": role, "content": content}))
        })
        .collect();

    let style = thinking_style(&req.model);
    let mut max_tokens = req.max_tokens;
    let mut body = json!({
        "model": req.model,
        "stream": true,
        "messages": messages,
    });
    if !req.system.is_empty() {
        body["system"] = json!([{"type": "text", "text": req.system, "cache_control": ephemeral()}]);
    }
    if !req.tools.is_empty() {
        let n = req.tools.len();
        let tools: Vec<Value> = req
            .tools
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut v = json!({"name": t.name, "description": t.description, "input_schema": t.input_schema});
                if i + 1 == n {
                    v["cache_control"] = ephemeral();
                }
                v
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    if let Some(budget) = req.thinking_budget {
        match style {
            ThinkingStyle::Budget => {
                let budget = budget.max(1024);
                if max_tokens <= budget {
                    max_tokens = budget.saturating_add(req.max_tokens.max(1024));
                }
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            }
            ThinkingStyle::Adaptive => body["thinking"] = json!({"type": "adaptive"}),
            ThinkingStyle::AdaptiveOnly => body["thinking"] = json!({"type": "adaptive", "display": "summarized"}),
        }
    }
    // Sampling parameters are rejected by newer models, and with thinking on.
    if let Some(t) = req.temperature {
        if style != ThinkingStyle::AdaptiveOnly && req.thinking_budget.is_none() {
            body["temperature"] = json!(t);
        }
    }
    body["max_tokens"] = json!(max_tokens);
    body
}

#[derive(Debug)]
enum Block {
    Text(String),
    ToolUse { id: String, name: String, json: String, initial: Value },
    Thinking { text: String, signature: Option<String> },
    Ignored,
}

/// Accumulates a streamed Messages API response.
#[derive(Debug, Default)]
pub(crate) struct StreamState {
    blocks: BTreeMap<u64, Block>,
    usage: Usage,
    model: Option<String>,
    stop_reason: Option<StopReason>,
    done: bool,
}

fn u64_at(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn apply_usage(dst: &mut Usage, u: &Value) {
    if let Some(n) = u64_at(u, "input_tokens") {
        dst.input_tokens = n;
    }
    if let Some(n) = u64_at(u, "output_tokens") {
        dst.output_tokens = n;
    }
    if let Some(n) = u64_at(u, "cache_creation_input_tokens") {
        dst.cache_write_tokens = n;
    }
    if let Some(n) = u64_at(u, "cache_read_input_tokens") {
        dst.cache_read_tokens = n;
    }
}

fn map_stop(s: &str) -> StopReason {
    match s {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" | "model_context_window_exceeded" => StopReason::MaxTokens,
        "stop_sequence" => StopReason::StopSequence,
        "refusal" => StopReason::Refusal,
        _ => StopReason::Other,
    }
}

fn bad_event(what: &str) -> ProviderError {
    ProviderError::new(ProviderErrorKind::Transient, format!("malformed stream event: {what}"))
}

impl StreamState {
    /// Handle one SSE event. Returns `Ok(true)` at `message_stop`.
    pub(crate) fn handle(&mut self, event: Option<&str>, data: &str, deltas: &DeltaSink, secret: Option<&str>) -> Result<bool, ProviderError> {
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) if event == Some("ping") || data.is_empty() => return Ok(false),
            Err(_) => return Err(bad_event("invalid JSON")),
        };
        let ty = v.get("type").and_then(Value::as_str).or(event).unwrap_or("");
        match ty {
            "message_start" => {
                if let Some(msg) = v.get("message") {
                    self.model = msg.get("model").and_then(Value::as_str).map(str::to_string);
                    if let Some(u) = msg.get("usage") {
                        apply_usage(&mut self.usage, u);
                    }
                }
            }
            "content_block_start" => {
                let idx = u64_at(&v, "index").ok_or_else(|| bad_event("content_block_start without index"))?;
                let cb = v.get("content_block").ok_or_else(|| bad_event("content_block_start without block"))?;
                let s = |k: &str| cb.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
                let block = match cb.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = s("text");
                        if !t.is_empty() {
                            let _ = deltas.send(StreamDelta::Text(t.clone()));
                        }
                        Block::Text(t)
                    }
                    Some("tool_use") => Block::ToolUse {
                        id: s("id"),
                        name: s("name"),
                        json: String::new(),
                        initial: cb.get("input").cloned().unwrap_or(Value::Null),
                    },
                    Some("thinking") => Block::Thinking {
                        text: s("thinking"),
                        signature: cb.get("signature").and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string),
                    },
                    _ => Block::Ignored,
                };
                self.blocks.insert(idx, block);
            }
            "content_block_delta" => {
                let idx = u64_at(&v, "index").ok_or_else(|| bad_event("content_block_delta without index"))?;
                let d = v.get("delta").ok_or_else(|| bad_event("content_block_delta without delta"))?;
                let field = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or_default();
                let block = self.blocks.entry(idx).or_insert_with(|| match d.get("type").and_then(Value::as_str) {
                    Some("thinking_delta" | "signature_delta") => Block::Thinking { text: String::new(), signature: None },
                    _ => Block::Text(String::new()),
                });
                match (d.get("type").and_then(Value::as_str), block) {
                    (Some("text_delta"), Block::Text(t)) => {
                        let s = field("text");
                        t.push_str(s);
                        if !s.is_empty() {
                            let _ = deltas.send(StreamDelta::Text(s.to_string()));
                        }
                    }
                    (Some("input_json_delta"), Block::ToolUse { json, .. }) => json.push_str(field("partial_json")),
                    (Some("thinking_delta"), Block::Thinking { text, .. }) => {
                        let s = field("thinking");
                        text.push_str(s);
                        if !s.is_empty() {
                            let _ = deltas.send(StreamDelta::Thinking(s.to_string()));
                        }
                    }
                    (Some("signature_delta"), Block::Thinking { signature, .. }) => {
                        signature.get_or_insert_with(String::new).push_str(field("signature"));
                    }
                    _ => {}
                }
            }
            "content_block_stop" | "ping" => {}
            "message_delta" => {
                if let Some(s) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop_reason = Some(map_stop(s));
                }
                if let Some(u) = v.get("usage") {
                    apply_usage(&mut self.usage, u);
                }
            }
            "message_stop" => {
                self.done = true;
                return Ok(true);
            }
            "error" => {
                let err = v.get("error").unwrap_or(&v);
                let ety = err.get("type").and_then(Value::as_str);
                let msg = err.get("message").and_then(Value::as_str).unwrap_or("unknown error");
                return Err(http::stream_error(ety, msg, secret));
            }
            _ => {}
        }
        Ok(false)
    }

    /// Finish the response.
    pub(crate) fn finish(self, requested_model: &str) -> Result<ModelResponse, ProviderError> {
        if !self.done {
            return Err(ProviderError::new(ProviderErrorKind::Transient, "stream ended before message_stop"));
        }
        let mut content = Vec::new();
        for (_, b) in self.blocks {
            match b {
                Block::Text(t) if !t.is_empty() => content.push(ContentBlock::Text { text: t }),
                Block::ToolUse { id, name, json, initial } => {
                    let input = if json.is_empty() && initial.is_object() { initial } else { http::parse_tool_input(&json) };
                    content.push(ContentBlock::ToolUse { id, name, input });
                }
                Block::Thinking { text, signature } => content.push(ContentBlock::Thinking { thinking: text, signature }),
                _ => {}
            }
        }
        let model = self.model.unwrap_or_else(|| requested_model.to_string());
        let mut usage = self.usage;
        usage.cost_usd = anthropic_cost(&model, &usage);
        let has_tools = content.iter().any(|b| matches!(b, ContentBlock::ToolUse { .. }));
        let stop_reason = self.stop_reason.unwrap_or(if has_tools { StopReason::ToolUse } else { StopReason::EndTurn });
        Ok(ModelResponse { message: Message { role: Role::Assistant, content }, stop_reason, usage, model })
    }
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    fn takes(&self, model: &str) -> Takes {
        // Every model that the API still has. Others behind the same API are not known.
        let claude = model.starts_with("claude-");
        Takes { pictures: claude, pdfs: claude }
    }

    fn id(&self) -> &str {
        "anthropic"
    }

    fn secrets(&self) -> Vec<String> {
        vec![self.api_key.clone()]
    }

    async fn models(&self) -> Result<Vec<ModelEntry>, ProviderError> {
        let req = self.client.get(format!("{}/v1/models?limit=1000", self.base_url)).header("x-api-key", &self.api_key).header("anthropic-version", ANTHROPIC_VERSION);
        http::models(req, Some(&self.api_key)).await
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let body = build_body(req);
        let secret = Some(self.api_key.as_str());
        let builder = self
            .client
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("accept", "text/event-stream")
            .json(&body);
        let resp = http::send(builder, secret).await?;
        read(resp, &req.model, self.idle_timeout, deltas, secret).await
    }
}

/// The answer, as it comes.
pub(crate) async fn read(resp: reqwest::Response, model: &str, idle: Duration, deltas: &DeltaSink, secret: Option<&str>) -> Result<ModelResponse, ProviderError> {
    let mut state = StreamState::default();
    http::read_sse(resp, idle, |ev| state.handle(ev.event.as_deref(), &ev.data, deltas, secret)).await?;
    state.finish(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_core::provider::ToolDef;

    fn req(model: &str) -> ModelRequest {
        ModelRequest {
            model: model.into(),
            system: "be brief".into(),
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Thinking { thinking: "hmm".into(), signature: Some("sig".into()) },
                        ContentBlock::Thinking { thinking: "foreign".into(), signature: None },
                        ContentBlock::text(""),
                        ContentBlock::ToolUse { id: "t1".into(), name: "core__read".into(), input: json!({"path": "a"}) },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![
                        ContentBlock::ToolResult { tool_use_id: "t1".into(), content: "data".into(), is_error: true },
                        ContentBlock::Image { media_type: "image/png".into(), data: "AAAA".into() },
                    ],
                },
            ],
            tools: vec![
                ToolDef { name: "a".into(), description: "A".into(), input_schema: json!({"type": "object"}) },
                ToolDef { name: "b".into(), description: "B".into(), input_schema: json!({"type": "object"}) },
            ],
            max_tokens: 4096,
            temperature: Some(0.5),
            thinking_budget: None,
        }
    }

    #[test]
    fn a_pdf_is_a_document() {
        let mut r = req("claude-sonnet-4-5");
        r.messages = vec![Message { role: Role::User, content: vec![ContentBlock::Document { name: "a.pdf".into(), data: "AA".into() }, ContentBlock::text("x")] }];
        let sent = build_body(&r)["messages"][0]["content"][0].clone();
        assert_eq!(sent, json!({"type": "document", "title": "a.pdf", "source": {"type": "base64", "media_type": "application/pdf", "data": "AA"}}));
    }

    #[test]
    fn body_shape() {
        let b = build_body(&req("claude-sonnet-4-5"));
        assert_eq!(b["stream"], json!(true));
        assert_eq!(b["system"][0]["cache_control"], json!({"type": "ephemeral"}));
        assert!(b["tools"][0].get("cache_control").is_none());
        assert_eq!(b["tools"][1]["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(b["tools"][1]["input_schema"], json!({"type": "object"}));
        assert_eq!(b["temperature"], json!(0.5));
        let asst = &b["messages"][1]["content"];
        assert_eq!(asst.as_array().unwrap().len(), 2, "unsigned thinking and empty text dropped");
        assert_eq!(asst[0], json!({"type": "thinking", "thinking": "hmm", "signature": "sig"}));
        assert_eq!(asst[1]["type"], json!("tool_use"));
        let user = &b["messages"][2]["content"];
        assert_eq!(user[0], json!({"type": "tool_result", "tool_use_id": "t1", "content": "data", "is_error": true}));
        assert_eq!(user[1]["source"]["type"], json!("base64"));
    }

    #[test]
    fn thinking_budget_on_older_models() {
        let mut r = req("claude-sonnet-4-5");
        r.thinking_budget = Some(8000);
        let b = build_body(&r);
        assert_eq!(b["thinking"], json!({"type": "enabled", "budget_tokens": 8000}));
        assert!(b["max_tokens"].as_u64().unwrap() > 8000);
        assert!(b.get("temperature").is_none());
    }

    #[test]
    fn adaptive_thinking_on_current_models() {
        let mut r = req(DEFAULT_ANTHROPIC_MODEL);
        let b = build_body(&r);
        assert!(b.get("thinking").is_none());
        assert!(b.get("temperature").is_none(), "sampling params are rejected by current models");
        r.thinking_budget = Some(8000);
        let b = build_body(&r);
        assert_eq!(b["thinking"], json!({"type": "adaptive", "display": "summarized"}));
        assert_eq!(b["max_tokens"], json!(4096));
        let mut r = req("claude-opus-4-6");
        r.thinking_budget = Some(8000);
        assert_eq!(build_body(&r)["thinking"], json!({"type": "adaptive"}));
    }

    #[test]
    fn empty_system_and_tools_omitted() {
        let mut r = req("claude-opus-5");
        r.system.clear();
        r.tools.clear();
        let b = build_body(&r);
        assert!(b.get("system").is_none());
        assert!(b.get("tools").is_none());
    }

    #[test]
    fn debug_hides_key() {
        let p = AnthropicProvider::new("sk-ant-very-secret".into());
        assert!(!format!("{p:?}").contains("very-secret"));
    }
}
