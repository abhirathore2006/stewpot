//! Shared test helpers: a temp-dir engine and an in-memory line client.

#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::{Engine, EngineConfig};
use stewpot_server::{run_lines, AuthMode, ConnConfig};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use tokio::task::JoinHandle;

pub fn engine(dir: &Path) -> Engine {
    engine_with(dir, Default::default())
}

/// A model that only has to exist: sessions can be made, and no turn runs.
pub struct Idle;

#[async_trait::async_trait]
impl ModelProvider for Idle {
    fn id(&self) -> &str {
        "idle"
    }
    async fn complete(&self, _: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        unreachable!("no turn runs")
    }
}

pub fn engine_with(dir: &Path, providers: ProviderRegistry) -> Engine {
    let mut cfg = EngineConfig::from_home();
    cfg.providers = providers;
    cfg.data_dir = dir.join("data");
    cfg.scratch_dir = dir.join("scratch");
    cfg.home = dir.join("home");
    cfg.trace = Some(stewpot_server::trace);
    Engine::new(cfg).expect("engine starts")
}

pub struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    writer: Option<WriteHalf<DuplexStream>>,
    next_id: i64,
    pub task: JoinHandle<()>,
}

impl Client {
    pub fn spawn(engine: Engine, auth: AuthMode, cfg: ConnConfig) -> Client {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server);
        let task = tokio::spawn(run_lines(engine, sr, sw, auth, cfg));
        let (cr, cw) = tokio::io::split(client);
        Client {
            lines: BufReader::new(cr).lines(),
            writer: Some(cw),
            next_id: 1,
            task,
        }
    }

    pub async fn send_raw(&mut self, line: &str) {
        let w = self.writer.as_mut().expect("writer open");
        w.write_all(line.as_bytes()).await.expect("write");
        w.write_all(b"\n").await.expect("write");
        w.flush().await.expect("flush");
    }

    pub async fn send_bytes(&mut self, bytes: &[u8]) {
        let w = self.writer.as_mut().expect("writer open");
        let _ = w.write_all(bytes).await;
        let _ = w.flush().await;
    }

    /// Close our sending side (EOF for the server).
    pub async fn close(&mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.shutdown().await;
        }
    }

    /// Next frame from the server, or `None` when it closed the connection.
    pub async fn recv(&mut self) -> Option<Value> {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .expect("server answered in time")
            .ok()??;
        Some(serde_json::from_str(&line).expect("server sends valid JSON"))
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_raw(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        )
        .await;
        let resp = self.recv().await.expect("connection open");
        assert_eq!(resp["id"], json!(id), "response matches request: {resp}");
        resp
    }

    pub async fn init(&mut self, token: Option<&str>) -> Value {
        let mut p = init_params();
        if let Some(t) = token {
            p["token"] = json!(t);
        }
        self.call("initialize", p).await
    }
}

pub fn init_params() -> Value {
    json!({"protocol_version": "0.1", "client": {"name": "test", "version": "0"}})
}

/// The stable error code of a response, if it is an error.
pub fn err_code(resp: &Value) -> Option<String> {
    resp.get("error")
        .map(|e| e["data"]["code"].as_str().unwrap_or("?").to_string())
}
