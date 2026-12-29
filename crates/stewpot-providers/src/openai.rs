//! OpenAI-compatible Chat Completions provider (`openai`, or any configured ID
//! such as `ollama`). Works with local endpoints, where the API key is optional
//! (MDL-4).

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

/// Default OpenAI API base URL.
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// Talks to an OpenAI-compatible `/chat/completions` endpoint with streaming.
pub struct OpenAiProvider {
    id: String,
    base_url: String,
    api_key: Option<String>,
    client: reqwest::Client,
    idle_timeout: Duration,
    max_completion_tokens: bool,
}

impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("id", &self.id)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl OpenAiProvider {
    /// A provider with the given ID (`openai`, `ollama`, ...), base URL (such as
    /// `http://localhost:11434/v1`) and optional API key.
    pub fn new(id: impl Into<String>, base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        // OpenAI's own API wants `max_completion_tokens`; most compatible servers
        // only know `max_tokens`.
        let max_completion_tokens = base_url.contains("api.openai.com");
        OpenAiProvider {
            id: id.into(),
            base_url,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            client: http::build_client(),
            idle_timeout: http::DEFAULT_IDLE_TIMEOUT,
            max_completion_tokens,
        }
    }

    /// Build the `openai` provider from `OPENAI_API_KEY` (optional) and
    /// `OPENAI_BASE_URL` (default [`DEFAULT_OPENAI_BASE_URL`]).
    pub fn from_env() -> Self {
        let key = std::env::var("OPENAI_API_KEY").ok();
        let url = std::env::var("OPENAI_BASE_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_OPENAI_BASE_URL.to_string());
        Self::new("openai", url, key)
    }

    /// Use another base URL.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim_end_matches('/').to_string();
        self
    }

    /// Choose whether the output limit is sent as `max_completion_tokens`
    /// (OpenAI) or `max_tokens` (most compatible servers).
    pub fn with_max_completion_tokens(mut self, yes: bool) -> Self {
        self.max_completion_tokens = yes;
        self
    }

    /// Set how long to wait for the next streamed chunk before giving up.
    pub fn with_idle_timeout(mut self, idle: Duration) -> Self {
        self.idle_timeout = idle;
        self
    }

    /// The base URL in use.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn build_body(&self, req: &ModelRequest) -> Value {
        body(req, self.max_completion_tokens)
    }
}

/// What is asked. OpenAI's own API wants `max_completion_tokens`.
pub(crate) fn body(req: &ModelRequest, max_completion_tokens: bool) -> Value {
    let mut body = json!({
        "model": req.model,
        "stream": true,
        "stream_options": {"include_usage": true},
        "messages": to_wire_messages(req),
    });
    let limit_field = if max_completion_tokens { "max_completion_tokens" } else { "max_tokens" };
    body[limit_field] = json!(req.max_tokens);
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t);
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t.name, "description": t.description, "parameters": t.input_schema,
                }})
            })
            .collect();
    }
    body
}

fn to_wire_messages(req: &ModelRequest) -> Vec<Value> {
    let mut out = Vec::new();
    if !req.system.is_empty() {
        out.push(json!({"role": "system", "content": req.system}));
    }
    for m in &req.messages {
        match m.role {
            Role::Assistant => {
                let text: String = m.text();
                let calls: Vec<Value> = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolUse { id, name, input } => Some(json!({
                            "id": id, "type": "function",
                            "function": {"name": name, "arguments": input.to_string()},
                        })),
                        _ => None,
                    })
                    .collect();
                if text.is_empty() && calls.is_empty() {
                    continue;
                }
                let mut msg = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
                if !calls.is_empty() {
                    msg["tool_calls"] = Value::Array(calls);
                }
                out.push(msg);
            }
            Role::User => {
                // Tool results go first, as `tool` messages, so they directly
                // follow the assistant message that asked for them.
                let mut parts = Vec::new();
                let mut has_image = false;
                for b in &m.content {
                    match b {
                        ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                            let content = if *is_error { format!("[error] {content}") } else { content.clone() };
                            out.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": content}));
                        }
                        ContentBlock::Text { text } if !text.is_empty() => parts.push(json!({"type": "text", "text": text})),
                        ContentBlock::Image { media_type, data } => {
                            has_image = true;
                            parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{media_type};base64,{data}")}}));
                        }
                        ContentBlock::Document { name, data } => {
                            has_image = true;
                            parts.push(json!({"type": "file", "file": {"filename": name, "file_data": format!("data:application/pdf;base64,{data}")}}));
                        }
                        ContentBlock::Attached { attachment, .. } => parts.push(json!({"type": "text", "text": format!("[{} is not shown]", attachment.name)})),
                        _ => {}
                    }
                }
                if parts.is_empty() {
                    continue;
                }
                let content = if has_image {
                    Value::Array(parts)
                } else {
                    json!(parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"))
                };
                out.push(json!({"role": "user", "content": content}));
            }
        }
    }
    out
}

#[derive(Debug, Default)]
struct ToolCallAcc {
    id: String,
    name: String,
    args: String,
}

/// Accumulates a streamed Chat Completions response.
#[derive(Debug, Default)]
pub(crate) struct ChatStreamState {
    text: String,
    reasoning: String,
    calls: BTreeMap<u64, ToolCallAcc>,
    finish: Option<String>,
    usage: Usage,
    model: Option<String>,
    done: bool,
    /// The service says what a call cost, in US dollars.
    says_cost: bool,
}

impl ChatStreamState {
    /// Handle one SSE `data` payload. Returns `Ok(true)` at `[DONE]`.
    pub(crate) fn handle(&mut self, data: &str, deltas: &DeltaSink, secret: &[&str]) -> Result<bool, ProviderError> {
        let data = data.trim();
        if data == "[DONE]" {
            self.done = true;
            return Ok(true);
        }
        if data.is_empty() {
            return Ok(false);
        }
        let v: Value = serde_json::from_str(data)
            .map_err(|_| ProviderError::new(ProviderErrorKind::Transient, "malformed stream chunk: invalid JSON"))?;
        if let Some(err) = v.get("error") {
            let ty = err.get("type").and_then(Value::as_str).or_else(|| err.get("code").and_then(Value::as_str));
            let msg = err.get("message").and_then(Value::as_str).unwrap_or("unknown error");
            return Err(http::stream_error(ty, msg, secret));
        }
        if let Some(m) = v.get("model").and_then(Value::as_str) {
            self.model = Some(m.to_string());
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let prompt = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
            let cached = u.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0);
            self.usage.input_tokens = prompt.saturating_sub(cached);
            self.usage.cache_read_tokens = cached;
            self.usage.output_tokens = u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0);
            if self.says_cost {
                let cost = |v: Option<&Value>| v.and_then(Value::as_f64).filter(|c| c.is_finite() && *c >= 0.0);
                // With a key of the user's own at the maker of the model, that bill comes on top.
                let own = u.get("is_byok").and_then(Value::as_bool).unwrap_or(false);
                let there = if own { cost(u.pointer("/cost_details/upstream_inference_cost")) } else { Some(0.0) };
                self.usage.cost_usd = cost(u.get("cost")).zip(there).map(|(a, b)| a + b);
            }
        }
        let Some(choice) = v.get("choices").and_then(Value::as_array).and_then(|c| c.first()) else {
            return Ok(false);
        };
        if let Some(f) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(f.to_string());
        }
        let Some(d) = choice.get("delta") else { return Ok(false) };
        if let Some(t) = d.get("content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            self.text.push_str(t);
            let _ = deltas.send(StreamDelta::Text(t.to_string()));
        }
        // Reasoning text from servers that stream it (DeepSeek, Ollama, vLLM).
        let reasoning = d.get("reasoning_content").or_else(|| d.get("reasoning")).and_then(Value::as_str);
        if let Some(t) = reasoning.filter(|t| !t.is_empty()) {
            self.reasoning.push_str(t);
            let _ = deltas.send(StreamDelta::Thinking(t.to_string()));
        }
        if let Some(calls) = d.get("tool_calls").and_then(Value::as_array) {
            for (pos, c) in calls.iter().enumerate() {
                let idx = c.get("index").and_then(Value::as_u64).unwrap_or(pos as u64);
                let acc = self.calls.entry(idx).or_default();
                if let Some(id) = c.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    acc.id = id.to_string();
                }
                if let Some(f) = c.get("function") {
                    if let Some(n) = f.get("name").and_then(Value::as_str) {
                        acc.name.push_str(n);
                    }
                    if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                        acc.args.push_str(a);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Finish the response.
    pub(crate) fn finish(self, requested_model: &str) -> Result<ModelResponse, ProviderError> {
        if !self.done && self.finish.is_none() {
            return Err(ProviderError::new(ProviderErrorKind::Transient, "stream ended before completion"));
        }
        let mut content = Vec::new();
        if !self.reasoning.is_empty() {
            content.push(ContentBlock::Thinking { thinking: self.reasoning, signature: None });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        for (idx, c) in self.calls {
            let id = if c.id.is_empty() { format!("call_{idx}") } else { c.id };
            content.push(ContentBlock::ToolUse { id, name: c.name, input: http::parse_tool_input(&c.args) });
        }
        let has_tools = content.iter().any(|b| matches!(b, ContentBlock::ToolUse { .. }));
        let stop_reason = match self.finish.as_deref() {
            Some("stop") if has_tools => StopReason::ToolUse,
            Some("stop") => StopReason::EndTurn,
            Some("tool_calls" | "function_call") => StopReason::ToolUse,
            Some("length") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Refusal,
            Some(_) => StopReason::Other,
            None if has_tools => StopReason::ToolUse,
            None => StopReason::EndTurn,
        };
        Ok(ModelResponse {
            message: Message { role: Role::Assistant, content },
            stop_reason,
            usage: self.usage,
            model: self.model.unwrap_or_else(|| requested_model.to_string()),
        })
    }
}

#[async_trait]
impl ModelProvider for OpenAiProvider {
    fn takes(&self, model: &str) -> Takes {
        // The same protocol leads to any model elsewhere, and what that takes is not known.
        let known = ["gpt-4o", "gpt-4.1", "gpt-5", "o1", "o3", "o4-mini"].iter().any(|m| model.starts_with(m));
        let not = ["o1-mini", "o1-preview", "o3-mini", "gpt-4o-audio", "gpt-4o-realtime", "gpt-4o-transcribe", "gpt-4o-mini-audio", "gpt-4o-mini-transcribe", "gpt-4o-mini-tts", "gpt-4o-search", "gpt-4o-mini-search"].iter().any(|m| model.starts_with(m));
        let yes = known && !not && self.base_url.starts_with("https://api.openai.com/");
        Takes { pictures: yes, pdfs: yes }
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn secrets(&self) -> Vec<String> {
        self.api_key.iter().cloned().collect()
    }

    async fn models(&self) -> Result<Vec<ModelEntry>, ProviderError> {
        let req = self.client.get(format!("{}/models", self.base_url));
        http::models(self.api_key.iter().fold(req, |r, k| r.bearer_auth(k)), self.api_key.as_deref().as_slice()).await
    }

    async fn embed(&self, model: &str, texts: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        let req = self.client.post(format!("{}/embeddings", self.base_url)).json(&json!({"model": model, "input": texts, "encoding_format": "float"}));
        let v = http::json(self.api_key.iter().fold(req, |r, k| r.bearer_auth(k)), self.api_key.as_deref().as_slice(), "its answer").await?;
        let odd = || ProviderError::new(ProviderErrorKind::Other, "its answer is not understood");
        let mut all = vec![vec![]; texts.len()];
        for (at, one) in v["data"].as_array().ok_or_else(odd)?.iter().enumerate() {
            let at = one["index"].as_u64().map_or(at, |i| i as usize);
            let numbers = one["embedding"].as_array().ok_or_else(odd)?.iter().map(|x| x.as_f64().map(|x| x as f32)).collect::<Option<Vec<_>>>().ok_or_else(odd)?;
            *all.get_mut(at).ok_or_else(odd)? = numbers;
        }
        if all.iter().any(Vec::is_empty) { Err(odd()) } else { Ok(all) }
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let body = self.build_body(req);
        let secret = self.api_key.as_deref();
        let secret = secret.as_slice();
        let mut builder = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("accept", "text/event-stream")
            .json(&body);
        if let Some(k) = &self.api_key {
            builder = builder.bearer_auth(k);
        }
        let resp = http::send(builder, secret).await?;
        read(resp, &req.model, self.idle_timeout, self.base_url.starts_with("https://openrouter.ai/"), deltas, secret).await
    }
}

/// The answer, as it comes. `says_cost`: what it says it cost is believed.
pub(crate) async fn read(resp: reqwest::Response, model: &str, idle: Duration, says_cost: bool, deltas: &DeltaSink, secret: &[&str]) -> Result<ModelResponse, ProviderError> {
    let mut state = ChatStreamState { says_cost, ..Default::default() };
    http::read_sse(resp, idle, |ev| state.handle(&ev.data, deltas, secret)).await?;
    state.finish(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_core::provider::ToolDef;

    #[test]
    fn only_openrouter_is_believed_about_the_cost() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cost = |says_cost: bool, usage: Value| {
            let mut s = ChatStreamState { says_cost, ..Default::default() };
            s.handle(&json!({"choices": [], "usage": usage}).to_string(), &tx, &[]).unwrap();
            s.usage.cost_usd
        };
        let used = json!({"prompt_tokens": 10, "completion_tokens": 5, "cost": 0.25});
        assert_eq!((cost(true, used.clone()), cost(false, used)), (Some(0.25), None));
        assert_eq!(cost(true, json!({"prompt_tokens": 10, "cost": 0})), Some(0.0), "a free model");
        for unknown in [json!({"prompt_tokens": 10}), json!({"cost": -1}), json!({"cost": "0.1"}), json!({"cost": 0.0, "is_byok": true})] {
            assert_eq!(cost(true, unknown.clone()), None, "{unknown}");
        }
        assert_eq!(cost(true, json!({"cost": 0.25, "is_byok": true, "cost_details": {"upstream_inference_cost": 0.5}})), Some(0.75));
    }

    #[test]
    fn body_shape() {
        let p = OpenAiProvider::new("ollama", "http://localhost:11434/v1/", None);
        assert_eq!(p.base_url(), "http://localhost:11434/v1");
        let req = ModelRequest {
            model: "llama3".into(),
            system: "sys".into(),
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Thinking { thinking: "x".into(), signature: None },
                        ContentBlock::ToolUse { id: "c1".into(), name: "core__read".into(), input: json!({"path": "a"}) },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![
                        ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "ok".into(), is_error: false },
                        ContentBlock::ToolResult { tool_use_id: "c2".into(), content: "bad".into(), is_error: true },
                        ContentBlock::text("next"),
                        ContentBlock::Image { media_type: "image/png".into(), data: "AA".into() },
                    ],
                },
            ],
            tools: vec![ToolDef { name: "core__read".into(), description: "Read".into(), input_schema: json!({"type": "object"}) }],
            max_tokens: 100,
            temperature: Some(0.2),
            thinking_budget: None,
        };
        let b = p.build_body(&req);
        assert_eq!(b["stream_options"], json!({"include_usage": true}));
        assert_eq!(b["max_tokens"], json!(100));
        assert_eq!(b["tools"][0], json!({"type": "function", "function": {"name": "core__read", "description": "Read", "parameters": {"type": "object"}}}));
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m[0], json!({"role": "system", "content": "sys"}));
        assert_eq!(m[1], json!({"role": "user", "content": "hi"}));
        assert_eq!(m[2]["content"], Value::Null);
        assert_eq!(m[2]["tool_calls"][0]["function"]["arguments"], json!(r#"{"path":"a"}"#));
        assert_eq!(m[3], json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}));
        assert_eq!(m[4]["content"], json!("[error] bad"));
        assert_eq!(m[5]["content"][1]["image_url"]["url"], json!("data:image/png;base64,AA"));

        let p = OpenAiProvider::new("openai", DEFAULT_OPENAI_BASE_URL, Some("k".into()));
        assert_eq!(p.build_body(&req)["max_completion_tokens"], json!(100));
    }

    #[test]
    fn only_known_models_at_openai_take_files() {
        let at = |url: &str, m: &str| OpenAiProvider::new("openai", url, None).takes(m);
        let all = Takes { pictures: true, pdfs: true };
        assert_eq!((at(DEFAULT_OPENAI_BASE_URL, "gpt-4o"), at(DEFAULT_OPENAI_BASE_URL, "gpt-5-mini")), (all, all));
        for (url, m) in [(DEFAULT_OPENAI_BASE_URL, "o3-mini"), (DEFAULT_OPENAI_BASE_URL, "gpt-3.5-turbo"), ("http://localhost:11434/v1", "gpt-4o"), ("https://api.openai.com.evil.example/v1", "gpt-4o")] {
            assert_eq!(at(url, m), Takes::default(), "{url} {m}");
        }
        let doc = ContentBlock::Document { name: "a.pdf".into(), data: "AA".into() };
        let req = ModelRequest { model: "gpt-4o".into(), messages: vec![Message { role: Role::User, content: vec![doc] }], system: String::new(), tools: vec![], max_tokens: 1, temperature: None, thinking_budget: None };
        let b = OpenAiProvider::new("openai", DEFAULT_OPENAI_BASE_URL, None).build_body(&req);
        let sent = b["messages"].as_array().unwrap().last().unwrap()["content"][0].clone();
        assert_eq!(sent, json!({"type": "file", "file": {"filename": "a.pdf", "file_data": "data:application/pdf;base64,AA"}}));
    }

    #[test]
    fn debug_hides_key() {
        let p = OpenAiProvider::new("openai", DEFAULT_OPENAI_BASE_URL, Some("sk-very-secret".into()));
        assert!(!format!("{p:?}").contains("very-secret"));
    }
}
