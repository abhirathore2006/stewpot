//! Known secrets stay out of what leaves the engine while it happens (SEC-2).
#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry, StreamDelta};
use stewpot_core::secrets::EnvSecrets;
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

const CREDENTIAL: &str = "made-up-credential-pässwörd";
const MODEL_KEY: &str = "made-up-model-key-0123456789";

/// Streams each reply in pieces of a few characters.
struct Streams {
    steps: Mutex<Vec<Message>>,
    seen: Mutex<Vec<ModelRequest>>,
}

#[async_trait]
impl ModelProvider for Streams {
    fn id(&self) -> &str {
        "fake"
    }
    fn secrets(&self) -> Vec<String> {
        vec![MODEL_KEY.into()]
    }
    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        self.seen.lock().unwrap().push(req.clone());
        let message = self.steps.lock().unwrap().remove(0);
        for b in &message.content {
            let (text, thinking) = match b {
                ContentBlock::Text { text } => (text, false),
                ContentBlock::Thinking { thinking, .. } => (thinking, true),
                _ => continue,
            };
            for piece in text.chars().collect::<Vec<_>>().chunks(5) {
                let piece = piece.iter().collect();
                let _ = deltas.send(if thinking { StreamDelta::Thinking(piece) } else { StreamDelta::Text(piece) });
                tokio::task::yield_now().await;
            }
        }
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage::default(), model: req.model.clone() })
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    dir: tempfile::TempDir,
    model: Arc<Streams>,
}

fn harness(steps: Vec<Message>) -> H {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("ws")).unwrap();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = dir.path().join("data");
    cfg.scratch_dir = dir.path().join("scratch");
    cfg.home = dir.path().join("home");
    let secrets = EnvSecrets::new();
    secrets.set("made-up", CREDENTIAL);
    cfg.secrets = Arc::new(secrets);
    let model = Arc::new(Streams { steps: Mutex::new(steps), seen: Mutex::default() });
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(),
        owner: "tester".into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None, agent: None,
        capabilities: Default::default(),
        outbound: tx,
    };
    H { engine: Engine::new(cfg).unwrap(), client, rx, dir, model }
}

impl H {
    /// Everything a client is sent in one turn, with when it came.
    async fn turn(&mut self) -> Vec<(Duration, Value)> {
        let session = json!({"workspace": self.dir.path().join("ws"), "allow": [{"id": "sh", "match": "tool", "tool": "core.shell"}]});
        let s = self.engine.handle(&self.client, "session/create", session).await.unwrap();
        let id = s["session_id"].clone();
        self.engine.handle(&self.client, "events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        let start = Instant::now();
        self.engine.handle(&self.client, "turn/send", json!({"session_id": id, "text": "go"})).await.unwrap();
        let mut all = vec![];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(20), self.rx.recv()).await.unwrap().unwrap();
            let e = n.params.get("event").cloned().unwrap_or(n.params);
            let done = e["type"] == "turn.finished";
            all.push((start.elapsed(), e));
            if done {
                return all;
            }
        }
    }
}

fn joined(events: &[(Duration, Value)], kind: &str, field: &str) -> String {
    events.iter().filter(|(_, e)| e["type"] == kind).map(|(_, e)| e[field].as_str().unwrap()).collect()
}

fn shell(command: &str) -> Message {
    Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: "c1".into(), name: "core__shell".into(), input: json!({"command": command}) }] }
}

#[tokio::test]
async fn the_model_and_commands_cannot_stream_a_secret() {
    // The command builds the value from halves, and one half ends inside a character.
    let halves = "printf 'got: made-up-cred'; sleep 0.4; printf 'ential-p\\303'; sleep 0.4; printf '\\244ssw\\303\\266rd 日本\\n'; printf 'made-up-model-key-'; sleep 0.4; printf '0123456789 end'";
    let said = Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Thinking { thinking: format!("the key is {MODEL_KEY}, or"), signature: Some("sig".into()) },
            ContentBlock::text(format!("It printed {CREDENTIAL} and {MODEL_KEY}. Done")),
        ],
    };
    let mut h = harness(vec![shell(halves), said]);
    let events = h.turn().await;
    let all = serde_json::to_string(&events.iter().map(|(_, e)| e).collect::<Vec<_>>()).unwrap();
    assert!(!all.contains(CREDENTIAL) && !all.contains(MODEL_KEY), "{all}");
    assert_eq!(joined(&events, "tool.output", "chunk"), "got: [REDACTED] 日本\n[REDACTED] end");
    let deltas: Vec<_> = events.iter().filter(|(_, e)| e["type"] == "model.delta").cloned().collect();
    let (thought, spoken): (Vec<_>, Vec<_>) = deltas.into_iter().partition(|(_, e)| e["thinking"] == true);
    assert_eq!(joined(&thought, "model.delta", "text"), "the key is [REDACTED], or");
    assert_eq!(joined(&spoken, "model.delta", "text"), "It printed [REDACTED] and [REDACTED]. Done");
    assert!(spoken.len() > 3, "still in pieces");
    let last = &events.last().unwrap().1;
    assert_eq!(last["result"], "It printed [REDACTED] and [REDACTED]. Done");
}

#[tokio::test]
async fn ordinary_output_is_neither_changed_nor_held_up() {
    // Ends in what may be the start of the credential, and then waits.
    let mut h = harness(vec![shell("printf 'name: m'; sleep 1.5; printf 'ary'; printf ' err\\n' >&2"), Message::assistant_text("done")]);
    let events = h.turn().await;
    let text = joined(&events, "tool.output", "chunk");
    assert!(text.starts_with("name: mary") || text.starts_with("name: m err"), "{text}");
    let at = |what: &str| events.iter().find(|(_, e)| e["type"] == "tool.output" && e["chunk"].as_str().unwrap().contains(what)).unwrap().0;
    let end = events.iter().find(|(_, e)| e["type"] == "tool.finished").unwrap().0;
    assert!(end - at("name: ") > Duration::from_millis(1200), "shown at once");
    assert!(end - at("m") > Duration::from_millis(900), "and the last letter soon after");
}

#[tokio::test]
async fn an_interrupt_gives_what_was_kept_back() {
    let mut h = harness(vec![shell("printf 'x made-up-c'; sleep 30")]);
    let engine = h.engine.clone();
    let client = h.client.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(900)).await;
        let all = engine.handle(&client, "session/list", json!({})).await.unwrap();
        engine.handle(&client, "turn/interrupt", json!({"session_id": all["sessions"][0]["session_id"]})).await.unwrap();
    });
    let events = h.turn().await;
    assert_eq!(joined(&events, "tool.output", "chunk"), "x made-up-c");
}

/// What the model said of a secret does not come back to it with a signature that no longer fits.
#[tokio::test]
async fn changed_reasoning_loses_its_signature() {
    let first = Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Thinking { thinking: format!("{MODEL_KEY}?"), signature: Some("sig".into()) },
            ContentBlock::ToolUse { id: "c1".into(), name: "core__shell".into(), input: json!({"command": "echo hi"}) },
        ],
    };
    let mut h = harness(vec![first, Message::assistant_text("done")]);
    h.turn().await;
    let sent = serde_json::to_string(&h.model.seen.lock().unwrap()[1].messages).unwrap();
    assert!(sent.contains("[REDACTED]?") && !sent.contains("sig\"") && !sent.contains(MODEL_KEY), "{sent}");
}
