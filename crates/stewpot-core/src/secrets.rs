//! The secrets broker (SEC-1) and redaction (SEC-2).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use serde_json::Value;
use stewpot_protocol::{ContentBlock, EventKind};

use crate::provider::ProviderRegistry;

/// Hands credentials to tools by name. Values never enter the model context.
pub trait SecretsBroker: Send + Sync {
    /// Get a secret by name.
    fn get(&self, name: &str) -> Option<String>;

    /// Every value this broker could hand out, for redaction.
    fn known_values(&self) -> Vec<String>;

    /// Hide this value from now on. It came from elsewhere, such as the key of an outside agent.
    fn hide(&self, _value: &str) {}
}

/// Secrets from environment variables, named by an explicit map from secret name
/// to variable name, plus values set directly.
#[derive(Default)]
pub struct EnvSecrets {
    names: BTreeMap<String, String>,
    direct: RwLock<BTreeMap<String, String>>,
}

impl EnvSecrets {
    /// A broker with no secrets.
    pub fn new() -> Self {
        Self::default()
    }

    /// Map a secret name to an environment variable.
    pub fn map(mut self, secret: &str, env_var: &str) -> Self {
        self.names.insert(secret.into(), env_var.into());
        self
    }

    /// Set a value directly.
    pub fn set(&self, name: &str, value: &str) {
        self.direct.write().unwrap().insert(name.into(), value.into());
    }
}

impl SecretsBroker for EnvSecrets {
    fn get(&self, name: &str) -> Option<String> {
        if let Some(v) = self.direct.read().unwrap().get(name) {
            return Some(v.clone());
        }
        self.names.get(name).and_then(|var| std::env::var(var).ok())
    }

    fn known_values(&self) -> Vec<String> {
        let mut v: Vec<String> = self.direct.read().unwrap().values().cloned().collect();
        v.extend(self.names.values().filter_map(|var| std::env::var(var).ok()));
        v.retain(|s| s.len() >= 6);
        v
    }
}

/// What the engine hides: what the broker knows, and the keys its model providers hold.
pub(crate) struct Known {
    pub broker: Arc<dyn SecretsBroker>,
    pub providers: ProviderRegistry,
    pub store: Arc<dyn crate::store::Store>,
    pub more: RwLock<std::collections::BTreeSet<String>>,
}

/// Shorter model keys are place-holders such as `ollama`, not secrets.
const MODEL_KEY: usize = 16;

impl SecretsBroker for Known {
    fn get(&self, name: &str) -> Option<String> {
        self.broker.get(name)
    }

    fn known_values(&self) -> Vec<String> {
        let mut v = self.broker.known_values();
        v.extend(self.providers.secrets().into_iter().filter(|k| k.len() >= MODEL_KEY));
        v.extend(self.store.secrets());
        v.extend(self.more.read().unwrap_or_else(|e| e.into_inner()).iter().cloned());
        v
    }

    fn hide(&self, value: &str) {
        self.more.write().unwrap_or_else(|e| e.into_inner()).insert(value.into());
    }
}

/// Shorter values are left alone: they would turn up in ordinary text.
const SHORTEST: usize = 6;
const HIDDEN: &str = "[REDACTED]";

/// Replace every known secret value in `text` with `[REDACTED]`. Values that overlap become one.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut c = Cleaner::new(secrets);
    let mut out = c.push(text);
    out.push_str(&c.finish());
    out
}

/// [`redact`] for text that arrives in pieces. It keeps back the end of the text as long as that
/// may be the start of a secret.
pub(crate) struct Cleaner {
    secrets: Vec<String>,
    /// First bytes of the secrets, so that ordinary text is passed over quickly.
    starts: [bool; 256],
    held: String,
    /// How much of the front of `held` went out already, when the text paused.
    shown: usize,
}

/// Most of a secret that is shown when the text pauses in it.
const PEEK: usize = 4;

impl Cleaner {
    pub fn new(secrets: &[String]) -> Self {
        let mut secrets: Vec<String> = secrets.iter().filter(|s| s.len() >= SHORTEST).cloned().collect();
        secrets.sort();
        secrets.dedup();
        let mut starts = [false; 256];
        secrets.iter().for_each(|s| starts[s.as_bytes()[0] as usize] = true);
        Cleaner { secrets, starts, held: String::new(), shown: 0 }
    }

    /// Whether something is kept back that [`Cleaner::pause`] could give.
    pub fn waits(&self) -> bool {
        self.held.len() > self.shown
    }

    /// Add a piece, and get what is certain.
    pub fn push(&mut self, piece: &str) -> String {
        if self.secrets.is_empty() {
            return piece.to_string();
        }
        self.held.push_str(piece);
        self.take(false)
    }

    /// The text ended: get the rest.
    pub fn finish(&mut self) -> String {
        self.take(true)
    }

    /// Nothing came for a while. A few characters that only might start a secret are shown, so a
    /// prompt is not cut short. Should the rest of a secret follow, that is still hidden.
    pub fn pause(&mut self) -> String {
        if self.held.len() > PEEK || !self.waits() {
            return String::new();
        }
        let out = self.held[self.shown..].to_string();
        self.shown = self.held.len();
        out
    }

    fn take(&mut self, all: bool) -> String {
        let text = self.held.as_bytes();
        // What is hidden, as ranges in order, and where a secret may have begun.
        let mut hide: Vec<(usize, usize)> = vec![];
        let mut keep = text.len();
        for at in 0..text.len() {
            if !self.starts[text[at] as usize] {
                continue;
            }
            let rest = &text[at..];
            for s in &self.secrets {
                let s = s.as_bytes();
                if rest.starts_with(s) {
                    let end = at + s.len();
                    match hide.last_mut() {
                        Some(last) if at < last.1 => last.1 = last.1.max(end),
                        _ => hide.push((at, end)),
                    }
                } else if !all && s.starts_with(rest) {
                    keep = keep.min(at);
                }
            }
        }
        // A secret that another one may grow out of waits with it.
        if let Some(i) = hide.iter().position(|h| h.1 > keep) {
            keep = keep.min(hide[i].0);
            hide.truncate(i);
        }
        let mut out = String::new();
        // What was shown at a pause is not shown twice; the rest of its secret is still hidden.
        let mut at = self.shown;
        for (from, to) in hide {
            if from > at {
                out.push_str(&self.held[at..from]);
            }
            out.push_str(HIDDEN);
            at = to;
        }
        if keep > at {
            out.push_str(&self.held[at..keep]);
        }
        self.shown = self.shown.saturating_sub(keep);
        self.held.drain(..keep);
        out
    }
}

/// [`redact`] for every text in a JSON value. Names of fields stay.
pub(crate) fn redact_json(v: &mut Value, secrets: &[String]) {
    match v {
        Value::String(s) => redact_in(s, secrets),
        Value::Array(a) => a.iter_mut().for_each(|v| redact_json(v, secrets)),
        Value::Object(m) => m.values_mut().for_each(|v| redact_json(v, secrets)),
        _ => {}
    }
}

fn redact_in(s: &mut String, secrets: &[String]) {
    if secrets.iter().any(|x| x.len() >= SHORTEST && s.contains(x.as_str())) {
        *s = redact(s, secrets);
    }
}

/// Hide secrets in what an event tells, before it is stored and sent. What the user wrote stays as
/// it is, and so do the parts that are only names and numbers. Streamed pieces are not looked at
/// here: a secret may be spread over several, see [`Cleaner`].
pub(crate) fn redact_event(kind: &mut EventKind, known: impl FnOnce() -> Vec<String>) {
    use EventKind::*;
    let mut texts: Vec<&mut String> = vec![];
    let mut values: Vec<&mut Value> = vec![];
    match kind {
        ModelMessage { message, .. } => {
            let known = known();
            for b in &mut message.content {
                match b {
                    ContentBlock::Text { text } => redact_in(text, &known),
                    ContentBlock::ToolUse { input, .. } => redact_json(input, &known),
                    ContentBlock::Thinking { thinking, signature } => {
                        let clean = redact(thinking, &known);
                        if clean != *thinking {
                            *thinking = clean;
                            // It signed the text that is gone; providers leave out what has none.
                            *signature = None;
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        ToolRequested { input, .. } => values.push(input),
        ApprovalRequested { summary, input, reason, .. } => {
            texts.extend([summary, reason]);
            values.push(input);
        }
        ApprovalResolved { reason: Some(text), .. }
        | PolicyDecided { reason: text, .. }
        | Error { message: text, .. }
        | ToolFinished { output: text, .. }
        | HookRan { message: Some(text), .. }
        | ContextCompacted { summary: text, .. }
        | MessageReceived { text, .. }
        | SubagentStarted { task: text, .. }
        | SubagentFinished { summary: text, .. }
        | TimerFired { note: text, .. }
        | TimerSet { note: text, .. } => texts.push(text),
        FileChanged { change } => texts.push(&mut change.diff),
        TaskUpdated { task } => {
            texts.push(&mut task.title);
            texts.extend(&mut task.summary);
        }
        TurnFinished { result, structured, .. } => {
            texts.extend(result);
            values.extend(structured);
        }
        UiBlock { payload, fallback_text, .. } => {
            texts.push(fallback_text);
            values.push(payload);
        }
        _ => return,
    }
    if texts.is_empty() && values.is_empty() {
        return;
    }
    let known = known();
    texts.into_iter().for_each(|t| redact_in(t, &known));
    values.into_iter().for_each(|v| redact_json(v, &known));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_known_values() {
        let s = vec!["sk-abcdef123".to_string(), "short".to_string()];
        assert_eq!(redact("key=sk-abcdef123 short", &s), "key=[REDACTED] short");
    }

    #[test]
    fn broker_reads_direct_values() {
        let b = EnvSecrets::new();
        b.set("gh", "ghp_123456");
        assert_eq!(b.get("gh").as_deref(), Some("ghp_123456"));
        assert!(b.known_values().contains(&"ghp_123456".to_string()));
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn overlapping_values_hide_each_other_whole() {
        assert_eq!(redact("xabcdefghijkx", &strs(&["abcdefg", "efghijk"])), "x[REDACTED]x");
        assert_eq!(redact("abcdefgabcdefg", &strs(&["abcdefg"])), "[REDACTED][REDACTED]");
        assert_eq!(redact("abcdefghij", &strs(&["abcdef", "abcdefghij"])), "[REDACTED]");
    }

    /// However the text is cut up, the pieces join to what the whole would have become.
    #[test]
    fn pieces_give_the_same_as_the_whole() {
        let secrets = strs(&["sk-abcdef123", "abcdef", "ababab-c", "pässwörd-日本", "123sk-", "aaaaaaaa"]);
        let parts = ["sk-abcdef123", "sk-abc", "ababababab-c", "pässwörd-日本", "pässwörd-日", "aaaaaaaaaaa", "plain ", "日本", "123sk-abcdef123", "\n"];
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..3000 {
            let text: String = (0..next(6) + 1).map(|_| parts[next(parts.len())]).collect();
            let mut c = Cleaner::new(&secrets);
            let mut out = String::new();
            let mut left = text.as_str();
            while !left.is_empty() {
                let mut n = next(5) + 1;
                while n < left.len() && !left.is_char_boundary(n) {
                    n += 1;
                }
                let (a, b) = left.split_at(n.min(left.len()));
                out.push_str(&c.push(a));
                assert!(c.held.len() < 80, "{}", c.held.len());
                left = b;
            }
            out.push_str(&c.finish());
            assert_eq!(out, redact(&text, &secrets), "{text:?}");
            assert!(!secrets.iter().any(|s| out.contains(s.as_str())), "{out:?}");
        }
    }

    #[test]
    fn a_pause_shows_little_and_hides_the_rest() {
        let secrets = strs(&["sk-abcdef123"]);
        let mut c = Cleaner::new(&secrets);
        assert_eq!(c.push("Send it? s"), "Send it? ");
        assert_eq!((c.waits(), c.pause().as_str(), c.waits(), c.pause().as_str()), (true, "s", false, ""));
        assert_eq!(c.push("k-abcdef123!"), "[REDACTED]!");
        assert_eq!(c.push("s"), "");
        assert_eq!(c.pause(), "s");
        assert_eq!(c.push("o it goes on"), "o it goes on");
        assert_eq!(c.push("sk-abcdef"), "");
        assert_eq!(c.pause(), "", "this much of a secret waits for the end");
        assert_eq!(c.finish(), "sk-abcdef");
    }

    #[test]
    fn events_are_cleaned_where_they_tell_something() {
        let known = || strs(&["sk-abcdef123"]);
        let block = |t: &str| ContentBlock::Thinking { thinking: t.into(), signature: Some("sig".into()) };
        let message = stewpot_protocol::Message {
            role: stewpot_protocol::Role::Assistant,
            content: vec![
                block("is it sk-abcdef123?"),
                block("no"),
                ContentBlock::text("sk-abcdef123"),
                ContentBlock::ToolUse { id: "1".into(), name: "x".into(), input: serde_json::json!({"a": ["-sk-abcdef123-"]}) },
            ],
        };
        let mut e = EventKind::ModelMessage { message, stop_reason: stewpot_protocol::StopReason::EndTurn, model: "m".into() };
        redact_event(&mut e, known);
        let v = serde_json::to_value(&e).unwrap();
        assert!(!v.to_string().contains("abcdef"), "{v}");
        assert_eq!(v["message"]["content"][0].get("signature"), None);
        assert_eq!(v["message"]["content"][1]["signature"], "sig");
        let mut mine = EventKind::TurnStarted { text: "use sk-abcdef123".into(), output_schema: None, idempotency_key: None };
        redact_event(&mut mine, || panic!("not needed"));
    }
}
