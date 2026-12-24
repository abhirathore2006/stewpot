//! Folding streamed model deltas into complete messages (SDK-6).

use stewpot_protocol::{ContentBlock, Event, EventKind};

/// Folds `model.delta` events into complete assistant messages.
///
/// Feed every event of a turn to [`DeltaFolder::push`]. Deltas accumulate until a
/// `model.message` closes the message; the message's own text blocks win when
/// present (deltas are ephemeral and absent on replay), else the folded deltas
/// are used.
#[derive(Clone, Debug, Default)]
pub struct DeltaFolder {
    text: String,
    thinking: String,
    messages: Vec<String>,
}

impl DeltaFolder {
    /// An empty folder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one event. Returns the completed text when a `model.message` closes a
    /// message that has text.
    pub fn push(&mut self, event: &Event) -> Option<String> {
        match &event.kind {
            EventKind::ModelDelta { text, thinking: true } => {
                self.thinking.push_str(text);
                None
            }
            EventKind::ModelDelta { text, thinking: false } => {
                self.text.push_str(text);
                None
            }
            EventKind::ModelMessage { message, .. } => {
                let from_message: String = message
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let streamed = std::mem::take(&mut self.text);
                self.thinking.clear();
                let done = if from_message.is_empty() { streamed } else { from_message };
                if done.is_empty() {
                    return None;
                }
                self.messages.push(done.clone());
                Some(done)
            }
            _ => None,
        }
    }

    /// Text streamed so far for the message in progress.
    pub fn partial(&self) -> &str {
        &self.text
    }

    /// Reasoning text streamed so far for the message in progress.
    pub fn partial_thinking(&self) -> &str {
        &self.thinking
    }

    /// Completed messages, in order.
    pub fn messages(&self) -> &[String] {
        &self.messages
    }

    /// Take the completed messages.
    pub fn into_messages(self) -> Vec<String> {
        self.messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(kind: serde_json::Value) -> Event {
        let mut v = json!({"session_id": "s", "seq": 1, "ts": "t", "provenance": "system"});
        v.as_object_mut().unwrap().extend(kind.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn folds_deltas_and_prefers_message_text() {
        let mut f = DeltaFolder::new();
        assert_eq!(f.push(&ev(json!({"type": "model.delta", "text": "Hel"}))), None);
        f.push(&ev(json!({"type": "model.delta", "text": "hmm", "thinking": true})));
        f.push(&ev(json!({"type": "model.delta", "text": "lo"})));
        assert_eq!(f.partial(), "Hello");
        assert_eq!(f.partial_thinking(), "hmm");
        let msg = |content: serde_json::Value| {
            ev(json!({"type": "model.message", "message": {"role": "assistant", "content": content},
                      "stop_reason": "end_turn", "model": "fake"}))
        };
        // No text blocks: the deltas are the message.
        assert_eq!(f.push(&msg(json!([]))).as_deref(), Some("Hello"));
        assert_eq!(f.partial(), "");
        assert_eq!(f.partial_thinking(), "");
        // Text blocks win over deltas.
        f.push(&ev(json!({"type": "model.delta", "text": "partial"})));
        assert_eq!(f.push(&msg(json!([{"type": "text", "text": "Full"}]))).as_deref(), Some("Full"));
        // A tool-only message adds nothing.
        let tool = json!([{"type": "tool_use", "id": "c1", "name": "core.read", "input": {}}]);
        assert_eq!(f.push(&msg(tool)), None);
        assert_eq!(f.into_messages(), vec!["Hello".to_string(), "Full".to_string()]);
    }
}
