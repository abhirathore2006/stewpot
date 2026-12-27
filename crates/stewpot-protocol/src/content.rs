//! Conversation content: messages, content blocks, usage and stop reasons.
//!
//! These are provider-neutral. Each `ModelProvider` translates them to and from
//! its own API (MDL-1).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Who wrote a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The user, tool results, and labelled untrusted input.
    User,
    /// The model.
    Assistant,
}

/// One block of a message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// The model asks to call a tool.
    ToolUse {
        /// Call ID, unique within the session.
        id: String,
        /// Tool name.
        name: String,
        /// Input matching the tool's schema.
        input: serde_json::Value,
    },
    /// The result of a tool call, returned to the model.
    ToolResult {
        /// ID of the `tool_use` block this answers.
        tool_use_id: String,
        /// Result text.
        content: String,
        /// True when the call failed or was rejected.
        #[serde(default)]
        is_error: bool,
    },
    /// Reasoning content, kept so it can be passed back to providers that need it.
    Thinking {
        /// Reasoning text.
        thinking: String,
        /// Provider signature, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// An image, base64-encoded.
    Image {
        /// MIME type, such as `image/png`.
        media_type: String,
        /// Base64 data.
        data: String,
    },
    /// A PDF, base64-encoded.
    Document {
        /// Its name.
        name: String,
        /// Base64 data.
        data: String,
    },
    /// A file that is kept with the session. It is filled in for the model that is asked, so a
    /// provider never sees one.
    Attached {
        /// Which.
        attachment: crate::Attachment,
        /// Its number in the message, as in `[Image #1]`.
        number: u32,
    },
}

impl ContentBlock {
    /// A text block.
    pub fn text(s: impl Into<String>) -> Self {
        ContentBlock::Text { text: s.into() }
    }
}

/// A message in the conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Message {
    /// Author.
    pub role: Role,
    /// Content blocks, in order.
    pub content: Vec<ContentBlock>,
}

impl Message {
    /// A user message with one text block.
    pub fn user_text(s: impl Into<String>) -> Self {
        Message { role: Role::User, content: vec![ContentBlock::text(s)] }
    }

    /// An assistant message with one text block.
    pub fn assistant_text(s: impl Into<String>) -> Self {
        Message { role: Role::Assistant, content: vec![ContentBlock::text(s)] }
    }

    /// Concatenated text of every text block.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    /// Every tool-use block, as (id, name, input).
    pub fn tool_uses(&self) -> Vec<(&str, &str, &serde_json::Value)> {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse { id, name, input } => Some((id.as_str(), name.as_str(), input)),
                _ => None,
            })
            .collect()
    }
}

/// Why the model stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// Finished its answer.
    EndTurn,
    /// Wants tool results.
    ToolUse,
    /// Hit the output token limit.
    MaxTokens,
    /// Hit a stop sequence.
    StopSequence,
    /// The provider refused.
    Refusal,
    /// Anything else.
    Other,
}

/// Token usage for one model call or a running total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    /// Input tokens not read from cache.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Input tokens read from cache.
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Input tokens written to cache.
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Estimated cost in US dollars, when the price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

impl Usage {
    /// Add another usage record to this one.
    pub fn add(&mut self, o: &Usage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_read_tokens += o.cache_read_tokens;
        self.cache_write_tokens += o.cache_write_tokens;
        self.cost_usd = match (self.cost_usd, o.cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
    }

    /// Every token counted, in and out.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
}
