//! Stewpot's own tools for an agent that is spoken to over ACP (ADP-15): an MCP server at the other end
//! of a [`Door`].
//!
//! It only speaks MCP. What a call may do is decided behind [`ExternalHost::tool`], and only while a turn
//! runs. Programs wait for a tool for a minute or so and then give up, and a subagent or a person takes
//! longer: such a call is answered with an ID, and the tool [`WAIT`] waits for the rest.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use stewpot_core::door::{Door, Heard};
use stewpot_core::external_agents::{ExternalHost, ExternalTools, WAIT};
use stewpot_server::{FrameReader, Inbound, LineReader};
use tokio::io::AsyncWriteExt;
use tokio::net::unix::pipe::Sender;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::mcp_server::MCP_OLDER;

/// Longest message of the agent.
const MAX_LINE: usize = 1024 * 1024;
/// Calls that run or whose result nobody fetched yet, and requests that are not answered yet.
const MAX_CALLS: usize = 32;
const MAX_REQUESTS: usize = 64;
/// How often its server may be started anew.
const MAX_VISITS: usize = 50;

/// The turn that a call belongs to.
pub(crate) struct Running {
    pub host: Arc<dyn ExternalHost>,
    pub over: CancellationToken,
    /// Held while a call runs: the program waits for something from here, and is not silent.
    pub open: Box<dyn Send + Sync>,
}

/// What the bridge needs of the conversation.
pub(crate) trait Conversation: Send + Sync + 'static {
    /// The turn that runs now, with a mark that something of it is open.
    fn running(&self) -> Option<Running>;
    /// A message came. False when there were too many.
    fn heard(&self) -> bool;
    /// Done when the program is.
    fn ended(&self) -> CancellationToken;
}

type Outcome = Option<Result<String, String>>;

struct Call {
    result: watch::Receiver<Outcome>,
    over: CancellationToken,
    stop: CancellationToken,
}

struct Bridge {
    with: Arc<dyn Conversation>,
    tools: ExternalTools,
    calls: Mutex<(u64, HashMap<String, Call>)>,
    /// Requests that are worked on, by ID, so that they can be taken back.
    asked: Mutex<HashMap<String, CancellationToken>>,
    patience: Duration,
}

/// Serve until the program is over. One after the other may come, as some agents start their servers anew.
pub(crate) async fn serve(mut door: Door, tools: ExternalTools, with: Arc<dyn Conversation>, patience: Duration) {
    let ended = with.ended();
    let bridge = Arc::new(Bridge { with, tools, calls: Mutex::default(), asked: Mutex::default(), patience });
    for _ in 0..MAX_VISITS {
        tokio::select! {
            r = door.wait() => match r {
                Ok((from, to)) => bridge.visit(from, to, ended.child_token()).await,
                Err(_) => return,
            },
            _ = ended.cancelled() => return,
        }
        if ended.is_cancelled() {
            return;
        }
    }
}

fn failed(id: &Value, code: i64, why: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": why}})
}

fn text(r: Result<String, String>) -> Value {
    let (ok, text) = match r {
        Ok(t) => (true, t),
        Err(t) => (false, t),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": !ok})
}

impl Bridge {
    /// Until whoever came goes.
    async fn visit(self: &Arc<Self>, from: Heard, mut to: Sender, gone: CancellationToken) {
        let (out, mut lines) = mpsc::channel::<String>(256);
        let _over = gone.clone().drop_guard();
        let stop = gone.clone();
        tokio::spawn(async move {
            let write = async {
                while let Some(l) = lines.recv().await {
                    if to.write_all(l.as_bytes()).await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! { _ = write => stop.cancel(), _ = stop.cancelled() => {} }
        });
        let mut r = LineReader::new(from, MAX_LINE);
        loop {
            let line = tokio::select! { l = r.next_frame() => l, _ = gone.cancelled() => return };
            let line = match line {
                Some(Inbound::Text(l)) => l,
                Some(Inbound::NotUtf8) => continue,
                Some(Inbound::TooLarge) | None => return,
            };
            if !self.with.heard() {
                return;
            }
            self.take(&line, &out, &gone);
        }
    }

    fn take(self: &Arc<Self>, line: &str, out: &mpsc::Sender<String>, gone: &CancellationToken) {
        // Never waits: one that does not read its answers gets no more.
        let send = |v: Value| if out.try_send(format!("{v}\n")).is_err() { gone.cancel() };
        let Ok(v) = serde_json::from_str::<Value>(line) else { return send(failed(&Value::Null, -32700, "not JSON")) };
        let method = v["method"].as_str().unwrap_or_default();
        let p = &v["params"];
        let Some(id) = v.get("id").filter(|i| i.is_string() || i.is_number()).cloned() else {
            if method == "notifications/cancelled" {
                if let Some(c) = lock(&self.asked).get(&p["requestId"].to_string()) {
                    c.cancel();
                }
            }
            return;
        };
        match method {
            "initialize" => {
                let version = MCP_OLDER.iter().find(|r| p["protocolVersion"] == **r).unwrap_or(&MCP_OLDER[0]);
                send(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "stewpot", "title": "Stewpot", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": self.tools.about,
                }}));
            }
            "ping" => send(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
            "tools/list" => {
                let tools: Vec<Value> = self.tools.offered.iter().map(|t| json!({
                    "name": t.name, "description": t.description, "inputSchema": t.input_schema,
                    "annotations": {"readOnlyHint": t.read_only, "openWorldHint": false},
                })).collect();
                send(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}));
            }
            "tools/call" => {
                let name = p["name"].as_str().unwrap_or_default().to_string();
                if !self.tools.offered.iter().any(|t| t.name == name) {
                    return send(failed(&id, -32602, "no such tool"));
                }
                let input = Some(p["arguments"].clone()).filter(|a| !a.is_null()).unwrap_or_else(|| json!({}));
                let (key, taken_back) = (id.to_string(), gone.child_token());
                {
                    let mut asked = lock(&self.asked);
                    if asked.len() >= MAX_REQUESTS || asked.contains_key(&key) {
                        drop(asked);
                        return send(failed(&id, -32603, "too many requests at once"));
                    }
                    asked.insert(key.clone(), taken_back.clone());
                }
                let (me, out, gone) = (self.clone(), out.clone(), gone.clone());
                tokio::spawn(async move {
                    let r = me.call(&name, input, &taken_back).await;
                    lock(&me.asked).remove(&key);
                    // The protocol wants no answer to what was taken back.
                    if !taken_back.is_cancelled() && out.try_send(format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": text(r)}))).is_err() {
                        gone.cancel();
                    }
                });
            }
            _ => send(failed(&id, -32601, "Stewpot does not offer this here")),
        }
    }

    async fn call(&self, name: &str, mut input: Value, taken_back: &CancellationToken) -> Result<String, String> {
        // Nobody would see or answer what it does between turns.
        let Some(Running { host, over, open }) = self.with.running() else { return Err("no turn is running".into()) };
        // What ends in the background is told between the steps of a model, and this agent has none that are
        // seen. So it gets the ID at once, and the result when it waits for it.
        let at_once = input["background"] == json!(true);
        if at_once {
            input["background"] = json!(false);
        }
        let patience = if at_once { Duration::ZERO } else { self.patience };
        let id = if name == WAIT {
            input["call"].as_str().unwrap_or_default().to_string()
        } else {
            let (tx, result) = watch::channel(None);
            let stop = over.child_token();
            let id = {
                let mut calls = lock(&self.calls);
                calls.1.retain(|_, c| !c.over.is_cancelled());
                if calls.1.len() >= MAX_CALLS {
                    return Err("too many calls are open; fetch the results of those first".into());
                }
                calls.0 += 1;
                let id = format!("call-{}", calls.0);
                calls.1.insert(id.clone(), Call { result, over: over.clone(), stop: stop.clone() });
                id
            };
            let name = name.to_string();
            let gone = self.with.ended();
            tokio::spawn(async move {
                let _open = open;
                // Not dropped when the turn is over, so that a subagent can stop and say so.
                let run = host.tool(&name, input, stop.clone());
                tokio::pin!(run);
                let r = tokio::select! {
                    r = &mut run => r,
                    _ = gone.cancelled() => { stop.cancel(); run.await }
                };
                let _ = tx.send(Some(r));
            });
            id
        };
        let found = lock(&self.calls).1.get(&id).filter(|c| !c.over.is_cancelled()).map(|c| c.result.clone());
        let Some(mut result) = found else { return Err("there is no open call with that ID. Calls end with the turn that they were made in".into()) };
        let r = tokio::select! {
            r = result.wait_for(Option::is_some) => r.ok().and_then(|r| r.clone()).unwrap_or_else(|| Err("the call failed".into())),
            _ = over.cancelled() => Err("the turn is over".into()),
            // It asked for the call and no longer wants it. A mere wait stops nothing.
            _ = taken_back.cancelled() => {
                if name != WAIT {
                    if let Some(c) = lock(&self.calls).1.remove(&id) {
                        c.stop.cancel();
                    }
                }
                return Err("taken back".into());
            }
            _ = tokio::time::sleep(patience) => {
                return Ok(format!("Not done yet. This is {id}: call the tool {WAIT} with {{\"call\": \"{id}\"}} for its result, as often as needed. If you end your turn before, it is stopped."));
            }
        };
        lock(&self.calls).1.remove(&id);
        r
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
