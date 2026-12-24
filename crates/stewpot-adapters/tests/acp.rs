//! ACP adapter tests: a fake editor drives the agent over in-memory pipes.

mod common;

use std::time::Duration;

use common::{call, env, Env, Scripted};
use serde_json::{json, Value};
use stewpot_adapters::{serve_acp, AcpConfig};
use stewpot_protocol::Message;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

struct Editor {
    w: DuplexStream,
    r: Lines<BufReader<DuplexStream>>,
    next: i64,
    _env: Env,
}

fn start(model: std::sync::Arc<Scripted>, operator_enabled: bool) -> Editor {
    let env = env(model);
    let (client_w, agent_r) = tokio::io::duplex(1 << 20);
    let (agent_w, client_r) = tokio::io::duplex(1 << 20);
    let cfg = AcpConfig { owner: Some("tester".into()), operator_enabled, ..Default::default() };
    tokio::spawn(serve_acp(env.engine.clone(), agent_r, agent_w, cfg));
    Editor { w: client_w, r: BufReader::new(client_r).lines(), next: 1, _env: env }
}

impl Editor {
    fn ws(&self) -> String {
        self._env.ws.display().to_string()
    }

    async fn send(&mut self, v: Value) {
        let mut s = v.to_string();
        s.push('\n');
        self.w.write_all(s.as_bytes()).await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(20), self.r.next_line()).await.expect("timed out").unwrap().expect("eof");
        serde_json::from_str(&line).unwrap()
    }

    /// Send a request; collect notifications until its response. `on_request`
    /// answers agent → client requests.
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        mut on_request: impl FnMut(&Value) -> Option<Value>,
        mut also: impl FnMut(&Value) -> Vec<Value>,
    ) -> (Value, Vec<Value>) {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        let mut notes = vec![];
        loop {
            let m = self.recv().await;
            if m.get("method").is_some() && m.get("id").is_some() {
                for extra in also(&m) {
                    self.send(extra).await;
                }
                if let Some(result) = on_request(&m) {
                    self.send(json!({"jsonrpc": "2.0", "id": m["id"], "result": result})).await;
                }
                notes.push(m);
            } else if m.get("method").is_some() {
                notes.push(m);
            } else if m["id"] == json!(id) {
                return (m, notes);
            }
        }
    }

    async fn simple(&mut self, method: &str, params: Value) -> Value {
        self.request(method, params, |_| None, |_| vec![]).await.0
    }

    async fn init_and_new(&mut self) -> String {
        let r = self.simple("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}})).await;
        assert_eq!(r["result"]["protocolVersion"], 1);
        assert_eq!(r["result"]["agentCapabilities"]["loadSession"], true);
        let ws = self.ws();
        let r = self.simple("session/new", json!({"cwd": ws, "mcpServers": []})).await;
        assert_eq!(r["result"]["modes"]["currentModeId"], "manual", "{r}");
        r["result"]["sessionId"].as_str().expect("sessionId").to_string()
    }
}

fn updates(notes: &[Value]) -> Vec<Value> {
    notes.iter().filter(|n| n["method"] == "session/update").map(|n| n["params"]["update"].clone()).collect()
}

fn select(option: &'static str) -> impl FnMut(&Value) -> Option<Value> {
    move |m: &Value| {
        (m["method"] == "session/request_permission").then(|| json!({"outcome": {"outcome": "selected", "optionId": option}}))
    }
}

#[tokio::test]
async fn prompt_streams_updates_and_permission_round_trip() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("It says hello.")]);
    let mut ed = start(model, true);
    let sid = ed.init_and_new().await;
    let (resp, notes) = ed
        .request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "what does the readme say?"}]}),
            select("allow_once"),
            |_| vec![],
        )
        .await;
    assert_eq!(resp["result"]["stopReason"], "end_turn", "{resp}");

    // The permission request named the pending tool call and offered three options.
    let perm = notes.iter().find(|n| n["method"] == "session/request_permission").expect("permission request");
    assert_eq!(perm["params"]["sessionId"], sid.as_str());
    assert_eq!(perm["params"]["toolCall"]["toolCallId"], "c1");
    let opts: Vec<&str> = perm["params"]["options"].as_array().unwrap().iter().map(|o| o["optionId"].as_str().unwrap()).collect();
    assert_eq!(opts, vec!["allow_once", "allow_session", "reject"]);

    let ups = updates(&notes);
    let call = ups.iter().find(|u| u["sessionUpdate"] == "tool_call").expect("tool_call");
    assert_eq!(call["toolCallId"], "c1");
    assert_eq!(call["kind"], "read");
    assert_eq!(call["status"], "pending");
    let done = ups.iter().find(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed").expect("completed");
    assert!(done["content"].to_string().contains("hello stewpot"), "{done}");
    let text: String = ups
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .map(|u| u["content"]["text"].as_str().unwrap().to_string())
        .collect();
    assert!(text.contains("It says hello."), "{text}");

    // session/load replays the conversation.
    let (r, notes) = ed.request("session/load", json!({"sessionId": sid, "cwd": ed.ws(), "mcpServers": []}), |_| None, |_| vec![]).await;
    assert!(r.get("result").is_some(), "{r}");
    let ups = updates(&notes);
    assert!(ups.iter().any(|u| u["sessionUpdate"] == "user_message_chunk" && u["content"]["text"] == "what does the readme say?"));
    assert!(ups.iter().any(|u| u["sessionUpdate"] == "agent_message_chunk" && u["content"]["text"] == "It says hello."));
}

#[tokio::test]
async fn rejected_permission_fails_the_tool_call() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("ok")]);
    let mut ed = start(model, true);
    let sid = ed.init_and_new().await;
    let (resp, notes) = ed
        .request("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": "read"}]}), select("reject"), |_| vec![])
        .await;
    assert_eq!(resp["result"]["stopReason"], "end_turn");
    let ups = updates(&notes);
    let failed = ups.iter().find(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "failed").expect("failed update");
    assert!(!failed.to_string().contains("hello stewpot"));
}

#[tokio::test]
async fn edits_arrive_as_diffs() {
    let model = Scripted::new(vec![
        call("c1", "core.edit", json!({"path": "README.md", "old_string": "hello", "new_string": "goodbye"})),
        Message::assistant_text("edited"),
    ]);
    let mut ed = start(model, true);
    let sid = ed.init_and_new().await;
    let (resp, notes) = ed
        .request("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": "edit"}]}), select("allow_once"), |_| vec![])
        .await;
    assert_eq!(resp["result"]["stopReason"], "end_turn");
    let ups = updates(&notes);
    let diff = ups
        .iter()
        .flat_map(|u| u["content"].as_array().cloned().unwrap_or_default())
        .find(|c| c["type"] == "diff")
        .expect("diff content");
    assert_eq!(diff["oldText"], "hello stewpot\n");
    assert_eq!(diff["newText"], "goodbye stewpot\n");
    assert!(diff["path"].as_str().unwrap().ends_with("README.md"));
}

#[tokio::test]
async fn cancel_during_permission_stops_the_prompt() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("never")]);
    let mut ed = start(model, true);
    let sid = ed.init_and_new().await;
    let sid2 = sid.clone();
    let (resp, _) = ed
        .request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "read"}]}),
            |m| (m["method"] == "session/request_permission").then(|| json!({"outcome": {"outcome": "cancelled"}})),
            move |m| {
                if m["method"] == "session/request_permission" {
                    vec![json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid2}})]
                } else {
                    vec![]
                }
            },
        )
        .await;
    assert_eq!(resp["result"]["stopReason"], "cancelled", "{resp}");
}

#[tokio::test]
async fn refused_when_flag_is_off() {
    let mut ed = start(Scripted::new(vec![]), false);
    ed.simple("initialize", json!({"protocolVersion": 1})).await;
    let ws = ed.ws();
    let r = ed.simple("session/new", json!({"cwd": ws, "mcpServers": []})).await;
    let err = &r["error"];
    assert_eq!(err["data"]["code"], "forbidden", "{r}");
    assert!(err["message"].as_str().unwrap().contains("adapters.acp"));
}

#[tokio::test]
async fn methods_need_initialize_and_known_sessions() {
    let mut ed = start(Scripted::new(vec![]), true);
    let r = ed.simple("session/new", json!({"cwd": "/tmp"})).await;
    assert_eq!(r["error"]["code"], -32600);
    ed.simple("initialize", json!({"protocolVersion": 1})).await;
    let r = ed.simple("session/prompt", json!({"sessionId": "nope", "prompt": [{"type": "text", "text": "x"}]})).await;
    assert_eq!(r["error"]["code"], -32602);
    let r = ed.simple("session/new", json!({"cwd": "relative/path"})).await;
    assert_eq!(r["error"]["code"], -32602);
    let r = ed.simple("does/not/exist", json!({})).await;
    assert_eq!(r["error"]["code"], -32601);
}
