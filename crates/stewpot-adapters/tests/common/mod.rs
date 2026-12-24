//! Shared test harness: an in-process engine with a scripted model.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry, StreamDelta};
use stewpot_core::{Engine, EngineConfig};
use stewpot_protocol::{ContentBlock, Message, Role, StopReason, Usage};

/// A model that replays scripted replies.
pub struct Scripted {
    steps: Mutex<VecDeque<Message>>,
}

impl Scripted {
    pub fn new(steps: Vec<Message>) -> Arc<Self> {
        Arc::new(Scripted { steps: Mutex::new(steps.into()) })
    }
}

#[async_trait]
impl ModelProvider for Scripted {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let msg = self.steps.lock().unwrap().pop_front().unwrap_or_else(|| Message::assistant_text("done"));
        let text = msg.text();
        if !text.is_empty() {
            let _ = deltas.send(StreamDelta::Text(text));
        }
        let stop = if msg.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message: msg, stop_reason: stop, usage: Usage { input_tokens: 10, output_tokens: 5, ..Default::default() }, model: req.model.clone() })
    }
}

pub fn call(id: &str, name: &str, input: Value) -> Message {
    Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: id.into(), name: name.into(), input }] }
}

pub struct Env {
    pub engine: Engine,
    pub ws: PathBuf,
    pub data: PathBuf,
    pub dir: tempfile::TempDir,
}

pub fn env(model: Arc<Scripted>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("README.md"), "hello stewpot\n").unwrap();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = dir.path().join("data");
    cfg.scratch_dir = dir.path().join("scratch");
    cfg.home = dir.path().join("home");
    std::fs::create_dir_all(&cfg.home).unwrap();
    let mut reg = ProviderRegistry::new();
    reg.add(model);
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    cfg.approval_timeout = Duration::from_secs(10);
    let data = cfg.data_dir.clone();
    let engine = Engine::new(cfg).unwrap();
    Env { engine, ws, data, dir }
}
