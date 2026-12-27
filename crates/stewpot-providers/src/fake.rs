//! The scripted fake model (`fake`), for tests and deterministic replay (SDK-9).
//!
//! Script format (a contract other components rely on):
//!
//! ```json
//! {"steps": [
//!   {"text": "I'll read it.", "tool_calls": [{"id": "call_1", "name": "core.read", "input": {"path": "README.md"}}]},
//!   {"text": "Done.", "thinking": "optional reasoning text", "stop_reason": "end_turn"}
//! ]}
//! ```
//!
//! `id` is optional (generated as `fake_call_<n>`), `tool_calls` is optional, and
//! `stop_reason` defaults to `tool_use` when there are tool calls, else
//! `end_turn`. Tool names are returned exactly as written in the script.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, StreamDelta, Takes};
use stewpot_protocol::{ContentBlock, Message, Role, StopReason, Usage};

/// Text returned once the script has no steps left.
pub const SCRIPT_EXHAUSTED_TEXT: &str = "(fake model script exhausted)";

/// One scripted tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FakeToolCall {
    /// Call ID; generated when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Tool name, returned verbatim.
    pub name: String,
    /// Tool input.
    #[serde(default = "empty_object")]
    pub input: serde_json::Value,
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

/// One scripted model reply.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FakeStep {
    /// Answer text.
    #[serde(default)]
    pub text: String,
    /// Reasoning text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Tool calls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<FakeToolCall>,
    /// Stop reason; defaults from whether there are tool calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<StopReason>,
}

impl FakeStep {
    /// A step that only answers with text.
    pub fn text(s: impl Into<String>) -> Self {
        FakeStep { text: s.into(), ..Default::default() }
    }

    /// Add a tool call with a generated ID.
    pub fn with_tool_call(mut self, name: impl Into<String>, input: serde_json::Value) -> Self {
        self.tool_calls.push(FakeToolCall { id: None, name: name.into(), input });
        self
    }
}

/// A whole script.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FakeScript {
    /// Steps, in order.
    pub steps: Vec<FakeStep>,
}

/// Failure to load a script.
#[derive(Debug, thiserror::Error)]
pub enum FakeScriptError {
    /// The file could not be read.
    #[error("cannot read fake model script: {0}")]
    Io(#[from] std::io::Error),
    /// The script is not valid.
    #[error("invalid fake model script: {0}")]
    Parse(#[from] serde_json::Error),
}

#[derive(Debug)]
enum Entry {
    Step(FakeStep),
    Replay(ModelResponse),
}

#[derive(Debug, Default)]
struct State {
    queue: VecDeque<Entry>,
    requests: Vec<ModelRequest>,
    next_call: u64,
}

/// A model that replies from a script, and records every request it receives.
#[derive(Debug, Default)]
pub struct FakeProvider {
    state: Mutex<State>,
    takes: Takes,
}

impl FakeProvider {
    /// A fake that returns `steps` in order.
    pub fn new(steps: Vec<FakeStep>) -> Self {
        Self::from_entries(steps.into_iter().map(Entry::Step))
    }

    /// A fake that returns recorded responses verbatim, in order.
    pub fn replay(responses: Vec<ModelResponse>) -> Self {
        Self::from_entries(responses.into_iter().map(Entry::Replay))
    }

    fn from_entries(entries: impl Iterator<Item = Entry>) -> Self {
        FakeProvider { state: Mutex::new(State { queue: entries.collect(), requests: Vec::new(), next_call: 1 }), takes: Takes::default() }
    }

    /// A fake that takes files.
    pub fn taking(mut self, takes: Takes) -> Self {
        self.takes = takes;
        self
    }

    /// Parse a JSON script.
    pub fn from_json(s: &str) -> Result<Self, FakeScriptError> {
        let script: FakeScript = serde_json::from_str(s)?;
        Ok(Self::new(script.steps))
    }

    /// Load a JSON script from a file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, FakeScriptError> {
        Self::from_json(&std::fs::read_to_string(path)?)
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.lock().requests.clone()
    }

    /// Steps or recorded responses not yet returned.
    pub fn remaining(&self) -> usize {
        self.lock().queue.len()
    }

    /// Append a step to the end of the script.
    pub fn push_step(&self, step: FakeStep) {
        self.lock().queue.push_back(Entry::Step(step));
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Rough token estimate: a quarter of the character count, rounded up.
fn estimate_tokens(chars: usize) -> u64 {
    chars.div_ceil(4) as u64
}

fn block_chars(b: &ContentBlock) -> usize {
    match b {
        ContentBlock::Text { text } => text.chars().count(),
        ContentBlock::ToolUse { name, input, .. } => name.chars().count() + input.to_string().chars().count(),
        ContentBlock::ToolResult { content, .. } => content.chars().count(),
        ContentBlock::Thinking { thinking, .. } => thinking.chars().count(),
        // A number that shows that something was there.
        ContentBlock::Image { .. } | ContentBlock::Document { .. } | ContentBlock::Attached { .. } => 6000,
    }
}

fn input_chars(req: &ModelRequest) -> usize {
    req.system.chars().count() + req.messages.iter().flat_map(|m| &m.content).map(block_chars).sum::<usize>()
}

/// Split text into up to three pieces on character boundaries.
fn chunks(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let size = chars.len().div_ceil(3).max(1);
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

fn emit(deltas: &DeltaSink, content: &[ContentBlock]) {
    for b in content {
        match b {
            ContentBlock::Thinking { thinking, .. } => {
                for c in chunks(thinking) {
                    let _ = deltas.send(StreamDelta::Thinking(c));
                }
            }
            ContentBlock::Text { text } => {
                for c in chunks(text) {
                    let _ = deltas.send(StreamDelta::Text(c));
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl ModelProvider for FakeProvider {
    fn takes(&self, _: &str) -> Takes {
        self.takes
    }

    fn id(&self) -> &str {
        "fake"
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let (entry, first_call) = {
            let mut st = self.lock();
            st.requests.push(req.clone());
            let entry = st.queue.pop_front();
            if let Some(Entry::Step(s)) = &entry {
                let generated = s.tool_calls.iter().filter(|c| c.id.is_none()).count() as u64;
                let first = st.next_call;
                st.next_call += generated;
                (entry, first)
            } else {
                (entry, 0)
            }
        };
        let step = match entry {
            Some(Entry::Replay(resp)) => {
                emit(deltas, &resp.message.content);
                return Ok(resp);
            }
            Some(Entry::Step(s)) => s,
            None => FakeStep { text: SCRIPT_EXHAUSTED_TEXT.into(), stop_reason: Some(StopReason::EndTurn), ..Default::default() },
        };

        let mut content = Vec::new();
        if let Some(t) = step.thinking.filter(|t| !t.is_empty()) {
            content.push(ContentBlock::Thinking { thinking: t, signature: None });
        }
        if !step.text.is_empty() {
            content.push(ContentBlock::Text { text: step.text });
        }
        let has_tools = !step.tool_calls.is_empty();
        let mut n = first_call;
        for c in step.tool_calls {
            let id = c.id.unwrap_or_else(|| {
                let id = format!("fake_call_{n}");
                n += 1;
                id
            });
            content.push(ContentBlock::ToolUse { id, name: c.name, input: c.input });
        }
        emit(deltas, &content);
        let stop_reason = step.stop_reason.unwrap_or(if has_tools { StopReason::ToolUse } else { StopReason::EndTurn });
        let usage = Usage {
            input_tokens: estimate_tokens(input_chars(req)),
            output_tokens: estimate_tokens(content.iter().map(block_chars).sum()),
            ..Default::default()
        };
        Ok(ModelResponse { message: Message { role: Role::Assistant, content }, stop_reason, usage, model: req.model.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunking() {
        assert_eq!(chunks(""), Vec::<String>::new());
        assert_eq!(chunks("ab"), vec!["a", "b"]);
        assert_eq!(chunks("héllo wörld").concat(), "héllo wörld");
        assert!(chunks("héllo wörld").len() <= 3);
    }

    #[test]
    fn script_round_trips() {
        let s = FakeScript { steps: vec![FakeStep::text("hi").with_tool_call("core.read", serde_json::json!({"path": "a"}))] };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<FakeScript>(&j).unwrap(), s);
    }

    #[test]
    fn bad_script_is_an_error() {
        assert!(matches!(FakeProvider::from_json("{\"steps\": [{\"stop_reason\": \"nope\"}]}"), Err(FakeScriptError::Parse(_))));
        assert!(matches!(FakeProvider::from_file("/nonexistent/script.json"), Err(FakeScriptError::Io(_))));
    }
}
