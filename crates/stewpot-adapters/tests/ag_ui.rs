//! AG-UI adapter tests over real HTTP on loopback.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{call, env, Env, Scripted};
use futures::StreamExt;
use serde_json::{json, Value};
use stewpot_adapters::{AdapterHttpServer, AgUiOptions, HttpAdapterConfig, SessionDefaults};
use stewpot_auth::{presets, TokenIssuer};
use stewpot_protocol::{Message, Scope};

struct Srv {
    url: String,
    token: String,
    client: reqwest::Client,
    issuer: Arc<TokenIssuer>,
    _env: Env,
}

async fn start(model: Arc<Scripted>, operator_enabled: bool) -> Srv {
    let env = env(model);
    let issuer = Arc::new(TokenIssuer::open(&env.data).unwrap());
    let (token, _) = issuer.issue("tester", &presets::automation(), None, None, None).unwrap();
    let cfg = HttpAdapterConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        session: SessionDefaults { workspace: Some(env.ws.clone()), ..Default::default() },
        ag_ui: Some(AgUiOptions { operator_enabled, ..Default::default() }),
        ..Default::default()
    };
    let server = AdapterHttpServer::bind(env.engine.clone(), issuer.clone(), cfg).await.unwrap();
    let url = server.base_url().to_string();
    tokio::spawn(server.serve());
    Srv { url, token, client: reqwest::Client::new(), issuer, _env: env }
}

fn input(thread: &str, text: &str) -> Value {
    json!({
        "threadId": thread, "runId": "run-1", "state": {}, "tools": [], "context": [], "forwardedProps": {},
        "messages": [{"id": "u1", "role": "user", "content": text}],
    })
}

/// Read SSE events, calling `on_event` for each; stops after RUN_FINISHED or RUN_ERROR.
async fn read_events(resp: reqwest::Response, mut on_event: impl FnMut(&Value)) -> Vec<Value> {
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let mut out = vec![];
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(20), stream.next()).await.expect("timed out");
        let Some(chunk) = chunk else { break };
        buf.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        while let Some(i) = buf.find("\n\n") {
            let frame: String = buf.drain(..i + 2).collect();
            if let Some(d) = frame.trim_end().strip_prefix("data: ") {
                let v: Value = serde_json::from_str(d).unwrap();
                on_event(&v);
                let end = matches!(v["type"].as_str(), Some("RUN_FINISHED" | "RUN_ERROR"));
                out.push(v);
                if end {
                    return out;
                }
            }
        }
    }
    out
}

fn types(v: &[Value]) -> Vec<String> {
    v.iter().map(|e| e["type"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn requests_need_a_valid_token() {
    let s = start(Scripted::new(vec![]), true).await;
    let r = s.client.post(format!("{}/ag-ui", s.url)).json(&input("t1", "hi")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth("stp_nope.nope").json(&input("t1", "hi")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let r = s.client.post(format!("{}/ag-ui/approval", s.url)).json(&json!({})).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    // A2A is not mounted on this server.
    let r = s.client.get(format!("{}/.well-known/agent-card.json", s.url)).bearer_auth(&s.token).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 404);
    // Cross-site browser requests are refused.
    let r = s.client.post(format!("{}/ag-ui", s.url)).header("origin", "https://evil.example").bearer_auth(&s.token).json(&input("t1", "hi")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403);
}

#[tokio::test]
async fn run_streams_text_events() {
    // Clients choose thread IDs; the official one uses UUIDs, which look like session IDs.
    for thread in ["thread-a", "0f8fad5b-d9cb-469f-a165-70867728950e", "01a2ae88-9dd9-761e-af63-acfbb8ac42dc"] {
        run_streams_text_events_on(thread).await;
    }
}

async fn run_streams_text_events_on(thread: &str) {
    let s = start(Scripted::new(vec![Message::assistant_text("hi there"), Message::assistant_text("again")]), true).await;
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth(&s.token).json(&input(thread, "hello")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    let events = read_events(r, |_| {}).await;
    // The last word can come by itself: it waits until it is certain that it starts no secret.
    let mut kinds = types(&events);
    kinds.dedup();
    assert_eq!(kinds, vec!["RUN_STARTED", "STATE_SNAPSHOT", "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END", "RUN_FINISHED"]);
    assert_eq!(events[0]["threadId"], thread);
    assert_eq!(events[0]["runId"], "run-1");
    assert_eq!(events.iter().filter_map(|e| e["delta"].as_str()).collect::<String>(), "hi there");
    let session = events[1]["snapshot"]["stewpot"]["sessionId"].as_str().unwrap().to_string();

    // The same thread maps to the same session.
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth(&s.token).json(&input(thread, "more")).send().await.unwrap();
    let events = read_events(r, |_| {}).await;
    assert_eq!(events[1]["snapshot"]["stewpot"]["sessionId"], session.as_str());
    assert!(events.iter().any(|e| e["delta"] == "again"));
}

#[tokio::test]
async fn approval_is_an_interactive_event() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("It says hello.")]);
    let s = start(model, true).await;
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth(&s.token).json(&input("t-appr", "read")).send().await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let client = s.client.clone();
    let url = s.url.clone();
    let token = s.token.clone();
    // Answer approvals from a separate task while the stream stays open.
    let answerer = tokio::spawn(async move {
        let mut statuses = vec![];
        while let Some(v) = rx.recv().await {
            let r = client
                .post(format!("{url}/ag-ui/approval"))
                .bearer_auth(&token)
                .json(&json!({"sessionId": v["sessionId"], "requestId": v["requestId"], "decision": "allow_once"}))
                .send()
                .await
                .unwrap();
            statuses.push(r.status().as_u16());
        }
        statuses
    });
    let events = read_events(r, |e| {
        if e["type"] == "CUSTOM" && e["name"] == "stewpot.approval_requested" {
            tx.send(e["value"].clone()).unwrap();
        }
    })
    .await;
    drop(tx);
    assert_eq!(answerer.await.unwrap(), vec![200]);
    let t = types(&events);
    for want in ["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END", "TOOL_CALL_RESULT", "RUN_FINISHED"] {
        assert!(t.iter().any(|x| x == want), "{want} missing from {t:?}");
    }
    let result = events.iter().find(|e| e["type"] == "TOOL_CALL_RESULT").unwrap();
    assert_eq!(result["toolCallId"], "c1");
    assert!(result["content"].as_str().unwrap().contains("hello stewpot"));
    // The pending approval appeared in the shared state, then cleared.
    let snaps: Vec<usize> = events
        .iter()
        .filter(|e| e["type"] == "STATE_SNAPSHOT")
        .map(|e| e["snapshot"]["stewpot"]["pendingApprovals"].as_array().unwrap().len())
        .collect();
    assert_eq!(snaps, vec![0, 1, 0]);
}

#[tokio::test]
async fn approvals_need_the_scope() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("ok")]);
    let s = start(model, true).await;
    let (weak, _) = s.issuer.issue("tester", &[Scope::ReadEvents, Scope::SendTurns], None, None, None).unwrap();
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth(&weak).json(&input("t-weak", "read")).send().await.unwrap();
    let mut stream = r.bytes_stream();
    let mut buf = String::new();
    let value = loop {
        let chunk = tokio::time::timeout(Duration::from_secs(20), stream.next()).await.unwrap().unwrap().unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
        if let Some(line) = buf.split("\n\n").filter_map(|f| f.strip_prefix("data: ")).map(|d| serde_json::from_str::<Value>(d).unwrap()).find(|e| e["name"] == "stewpot.approval_requested") {
            break line["value"].clone();
        }
    };
    let r = s
        .client
        .post(format!("{}/ag-ui/approval", s.url))
        .bearer_auth(&weak)
        .json(&json!({"sessionId": value["sessionId"], "requestId": value["requestId"], "decision": "allow_once"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
}

#[tokio::test]
async fn refused_when_flag_is_off() {
    let s = start(Scripted::new(vec![]), false).await;
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth(&s.token).json(&input("t1", "hi")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403);
    let body: Value = r.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("adapters.ag_ui"), "{body}");
}

/// A page gets the results as data, and the words for them (CHK-5).
#[tokio::test]
async fn checks_are_an_event() {
    let s = start(Scripted::new(vec![call("c1", "core.edit", json!({"path": "new.txt", "new_string": "x"})), Message::assistant_text("made")]), true).await;
    let r = s.client.post(format!("{}/ag-ui", s.url)).bearer_auth(&s.token).json(&input("t", "make it")).send().await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let (client, url, token) = (s.client.clone(), s.url.clone(), s.token.clone());
    tokio::spawn(async move {
        let v = rx.recv().await.unwrap();
        let answer = json!({"sessionId": v["sessionId"], "requestId": v["requestId"], "decision": "allow_once"});
        client.post(format!("{url}/ag-ui/approval")).bearer_auth(&token).json(&answer).send().await.unwrap();
    });
    let events = read_events(r, |e| {
        if e["name"] == "stewpot.approval_requested" {
            tx.send(e["value"].clone()).unwrap();
        }
    })
    .await;
    let got = events.iter().find(|e| e["name"] == "stewpot.checks_finished").unwrap_or_else(|| panic!("{events:?}"));
    assert!(got["value"]["text"].as_str().unwrap().starts_with("Not checked: ") && got["value"]["results"] == json!([]), "{got}");
}
