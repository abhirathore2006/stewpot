//! Test kit (SDK-9): a stand-in for the core, recorded sessions that play again, and scripts for the fake model of
//! the real core.
//!
//! ```
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! use serde_json::json;
//! use stewpot::testing::FakeCore;
//!
//! let core = FakeCore::new();
//! core.on("schedule/list", |_| Ok(json!({"schedules": []})));
//! let client = core.connect().await.unwrap();
//! assert_eq!(client.request("schedule/list", json!({})).await.unwrap(), json!({"schedules": []}));
//! assert_eq!(core.calls("schedule/list").len(), 1);
//! # });
//! ```

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{ErrorCode, Event, EventKind, RpcError, SessionInfo};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::{Client, Error, EventStream};

type Handler = Arc<dyn Fn(Value) -> Result<Value, RpcError> + Send + Sync>;

#[derive(Default)]
struct State {
    handlers: HashMap<String, Handler>,
    requests: Vec<(String, Value)>,
    /// Subscriptions: where they go, their ID and their session.
    subs: Vec<(mpsc::UnboundedSender<String>, String, String)>,
    /// One for each client. Without it the connection ends.
    clients: Vec<mpsc::UnboundedSender<String>>,
    next: u64,
}

/// A stand-in for the core that answers what a test tells it to. Cheap to clone; clones are the same core.
#[derive(Clone, Default)]
pub struct FakeCore(Arc<Mutex<State>>);

impl std::fmt::Debug for FakeCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCore").field("requests", &self.state().requests.len()).finish_non_exhaustive()
    }
}

impl FakeCore {
    /// One that knows `initialize` and `events/subscribe`.
    pub fn new() -> FakeCore {
        let core = FakeCore::default();
        core.on("initialize", |_| {
            Ok(json!({
                "protocol_version": crate::PROTOCOL_VERSION,
                "server": {"name": "stewpot", "version": "0.0.0-fake", "channel": "nightly"},
                "scopes": ["administer"], "flags": [], "methods": [], "client_id": "fake-client"
            }))
        });
        core
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Answer a method. A method without an answer is one the core does not have.
    pub fn on(&self, method: impl Into<String>, answer: impl Fn(Value) -> Result<Value, RpcError> + Send + Sync + 'static) -> &Self {
        self.state().handlers.insert(method.into(), Arc::new(answer));
        self
    }

    /// Connect a client.
    pub async fn connect(&self) -> Result<Client, Error> {
        let (near, far) = tokio::io::duplex(1 << 16);
        let (from, mut to) = tokio::io::split(far);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        self.state().clients.push(tx.clone());
        let (core, weak) = (self.clone(), tx.downgrade());
        drop(tx);
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if to.write_all(line.as_bytes()).await.is_err() || to.write_all(b"\n").await.is_err() {
                    break;
                }
            }
            let _ = to.shutdown().await;
        });
        tokio::spawn(async move {
            let mut lines = BufReader::new(from).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(tx) = weak.upgrade() else { return };
                core.answer(&tx, &line);
            }
        });
        let (from, to) = tokio::io::split(near);
        Client::connect_stream(from, to).await
    }

    fn answer(&self, tx: &mpsc::UnboundedSender<String>, line: &str) {
        let Ok(mut m) = serde_json::from_str::<Value>(line) else { return };
        let (id, params) = (m["id"].take(), m["params"].take());
        let Some(method) = m["method"].as_str() else { return };
        let handler = {
            let mut s = self.state();
            s.requests.push((method.into(), params.clone()));
            s.handlers.get(method).cloned()
        };
        // Without the lock: an answer may send events.
        let said = match handler {
            Some(h) => h(params),
            None if method == "events/subscribe" => Ok(self.subscribe(tx, &params)),
            None => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {method}"))),
        };
        let _ = tx.send(match said {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        }.to_string());
    }

    fn subscribe(&self, tx: &mpsc::UnboundedSender<String>, p: &Value) -> Value {
        let mut s = self.state();
        s.next += 1;
        let id = format!("sub-{}", s.next);
        s.subs.push((tx.clone(), id.clone(), p["session_id"].as_str().unwrap_or_default().into()));
        json!({"subscription": id})
    }

    /// Send an event to whoever listens to its session.
    pub fn emit(&self, event: &Event) {
        for (tx, id, _) in self.state().subs.iter().filter(|(_, _, session)| *session == event.session_id.0) {
            let _ = tx.send(json!({"jsonrpc": "2.0", "method": "event", "params": {"subscription": id, "event": event}}).to_string());
        }
    }

    /// Every request so far, in order: the method and its parameters.
    pub fn requests(&self) -> Vec<(String, Value)> {
        self.state().requests.clone()
    }

    /// The parameters of every request for a method.
    pub fn calls(&self, method: &str) -> Vec<Value> {
        self.state().requests.iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
    }

    /// End every connection, as if the core had stopped.
    pub fn disconnect(&self) {
        let mut s = self.state();
        s.clients.clear();
        s.subs.clear();
    }
}

/// A recorded session. The files are the same in all three SDKs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    /// The session.
    pub session: SessionInfo,
    /// Its events, in order.
    pub events: Vec<Event>,
}

impl Recording {
    /// Read one from a file.
    pub fn load(path: impl AsRef<Path>) -> std::io::Result<Recording> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    /// Write it to a file.
    pub fn save(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        std::fs::write(path, serde_json::to_string_pretty(self)?)
    }

    /// A core that plays it again, the same each time: a session that is created or resumed is the recorded one, and
    /// each message is answered with its next turn, whatever the message says.
    pub fn replay(&self) -> FakeCore {
        let core = FakeCore::new();
        let mut turns: VecDeque<Vec<Event>> = VecDeque::new();
        let mut now: Option<Vec<Event>> = None;
        for e in &self.events {
            if matches!(e.kind, EventKind::TurnStarted { .. }) {
                now = Some(vec![]);
            }
            if let Some(t) = &mut now {
                t.push(e.clone());
            }
            if matches!(e.kind, EventKind::TurnFinished { .. }) {
                turns.extend(now.take());
            }
        }
        let session = SessionInfo { last_seq: 0, ..self.session.clone() };
        for method in ["session/create", "session/resume"] {
            let session = session.clone();
            core.on(method, move |_| Ok(serde_json::to_value(&session).unwrap_or_default()));
        }
        core.on("session/close", |_| Ok(json!({})));
        // Not the core itself, which would keep itself alive.
        let (weak, turns) = (Arc::downgrade(&core.0), Mutex::new((0, turns)));
        core.on("turn/send", move |_| {
            let mut left = turns.lock().unwrap_or_else(|e| e.into_inner());
            let turn = left.1.pop_front().ok_or_else(|| RpcError::conflict("the recording has no more turns"))?;
            left.0 += 1;
            if let Some(core) = weak.upgrade().map(FakeCore) {
                turn.iter().for_each(|e| core.emit(e));
            }
            Ok(json!({"turn_id": turn[0].turn_id.clone().unwrap_or_else(|| format!("turn-{}", left.0))}))
        });
        core
    }
}

/// The events of a stream up to the end of the turn, with it, or to the end of the stream.
pub async fn collect(stream: &mut EventStream) -> Vec<Event> {
    let mut out = vec![];
    while let Some(e) = stream.recv().await {
        let last = matches!(e.kind, EventKind::TurnFinished { .. });
        out.push(e);
        if last {
            break;
        }
    }
    out
}

/// Write a script for the fake model of the real core into a folder, for
/// [`SpawnOptions::fake_model`](crate::SpawnOptions::fake_model). Each step is one answer of the model:
/// `{"text": "...", "tool_calls": [{"name": "core.read", "input": {"path": "README.md"}}]}`.
pub fn fake_model_script(folder: impl AsRef<Path>, steps: &[Value]) -> std::io::Result<PathBuf> {
    let path = folder.as_ref().join("fake-model.json");
    std::fs::write(&path, serde_json::to_string_pretty(&json!({"steps": steps}))?)?;
    Ok(path)
}
