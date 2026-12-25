//! A2A adapter tests over real HTTP on loopback.

mod common;

use std::sync::Arc;

use common::{call, env, Env, Scripted};
use serde_json::{json, Value};
use stewpot_adapters::{A2aOptions, AdapterHttpServer, HttpAdapterConfig, SessionDefaults};
use stewpot_auth::{presets, TokenIssuer};
use stewpot_protocol::Message;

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
        a2a: Some(A2aOptions { operator_enabled, ..Default::default() }),
        ..Default::default()
    };
    let server = AdapterHttpServer::bind(env.engine.clone(), issuer.clone(), cfg).await.unwrap();
    let url = server.base_url().to_string();
    tokio::spawn(server.serve());
    Srv { url, token, client: reqwest::Client::new(), issuer, _env: env }
}

impl Srv {
    async fn rpc_with(&self, token: Option<&str>, method: &str, params: Value) -> (u16, Value) {
        let mut req = self.client.post(format!("{}/a2a", self.url)).json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let (status, v) = self.rpc_with(Some(&self.token), method, params).await;
        assert_eq!(status, 200);
        v
    }
}

fn user(text: &str) -> Value {
    json!({"kind": "message", "messageId": uuid(), "role": "user", "parts": [{"kind": "text", "text": text}]})
}

fn uuid() -> String {
    format!("m-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}

#[tokio::test]
async fn every_request_needs_a_valid_token() {
    let s = start(Scripted::new(vec![]), true).await;
    let (status, _) = s.rpc_with(None, "message/send", json!({"message": user("hi")})).await;
    assert_eq!(status, 401);
    let (status, _) = s.rpc_with(Some("stp_forged.token"), "message/send", json!({"message": user("hi")})).await;
    assert_eq!(status, 401);
    // A revoked token is refused too.
    let (tok, info) = s.issuer.issue("tester", &presets::automation(), None, None, None).unwrap();
    s.issuer.revoke(&info.id).unwrap();
    let (status, _) = s.rpc_with(Some(&tok), "tasks/get", json!({"id": "x"})).await;
    assert_eq!(status, 401);

    let r = s.client.get(format!("{}/.well-known/agent-card.json", s.url)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    assert!(r.headers().get("www-authenticate").is_some());
    let card: Value = s.client.get(format!("{}/.well-known/agent-card.json", s.url)).bearer_auth(&s.token).send().await.unwrap().json().await.unwrap();
    assert_eq!(card["protocolVersion"], "0.3.0");
    assert_eq!(card["capabilities"]["streaming"], true);
    assert_eq!(card["url"], format!("{}/a2a", s.url));
    assert_eq!(card["supportedInterfaces"][0]["protocolVersion"], "1.0");
    assert_eq!(card["supportedInterfaces"][0]["url"], card["url"]);
    assert_eq!(card["securitySchemes"]["bearer"]["scheme"], "bearer");

    // DNS rebinding: a foreign Host header is refused before auth.
    let r = s.client.post(format!("{}/a2a", s.url)).header("host", "evil.example:80").bearer_auth(&s.token).body("{}").send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403);
}

#[tokio::test]
async fn approval_maps_to_input_required_and_back() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("It says hello.")]);
    let s = start(model, true).await;
    let r = s.rpc("message/send", json!({"message": user("what does the readme say?")})).await;
    let task = &r["result"];
    assert_eq!(task["kind"], "task", "{r}");
    assert_eq!(task["status"]["state"], "input-required", "{r}");
    let parts = task["status"]["message"]["parts"].as_array().unwrap();
    let data = parts.iter().find(|p| p["kind"] == "data").expect("data part");
    assert_eq!(data["data"]["stewpot"]["type"], "approval");
    assert_eq!(data["data"]["stewpot"]["tool"], "core.read");
    let task_id = task["id"].as_str().unwrap().to_string();
    let context_id = task["contextId"].as_str().unwrap().to_string();

    // Answer on the same task.
    let answer = json!({"kind": "message", "messageId": uuid(), "role": "user", "taskId": task_id, "contextId": context_id,
        "parts": [{"kind": "data", "data": {"decision": "allow_once"}}]});
    let r = s.rpc("message/send", json!({"message": answer})).await;
    let task = &r["result"];
    assert_eq!(task["status"]["state"], "completed", "{r}");
    assert_eq!(task["status"]["message"]["parts"][0]["text"], "It says hello.");
    assert!(task["artifacts"][0]["parts"][0]["text"].as_str().unwrap().contains("It says hello."));

    let r = s.rpc("tasks/get", json!({"id": task_id})).await;
    assert_eq!(r["result"]["status"]["state"], "completed");
    assert!(r["result"]["history"].as_array().unwrap().len() >= 3);

    // Finished tasks cannot be cancelled or answered.
    let r = s.rpc("tasks/cancel", json!({"id": task_id})).await;
    assert_eq!(r["error"]["code"], -32002);
    let again = json!({"kind": "message", "messageId": uuid(), "role": "user", "taskId": task_id, "parts": [{"kind": "text", "text": "allow"}]});
    let r = s.rpc("message/send", json!({"message": again})).await;
    assert_eq!(r["error"]["code"], -32004);
    let r = s.rpc("tasks/get", json!({"id": "turn_unknown"})).await;
    assert_eq!(r["error"]["code"], -32001);
}

#[tokio::test]
async fn stream_emits_task_then_updates_and_context_continues() {
    let model = Scripted::new(vec![Message::assistant_text("first answer"), Message::assistant_text("second answer")]);
    let s = start(model, true).await;
    let body = s
        .client
        .post(format!("{}/a2a", s.url))
        .bearer_auth(&s.token)
        .json(&json!({"jsonrpc": "2.0", "id": 7, "method": "message/stream", "params": {"message": user("hello")}}))
        .send()
        .await
        .unwrap();
    assert_eq!(body.headers()["content-type"], "text/event-stream");
    let text = body.text().await.unwrap();
    let events: Vec<Value> = text
        .split("\n\n")
        .filter_map(|f| f.strip_prefix("data: "))
        .map(|d| serde_json::from_str(d).unwrap())
        .collect();
    assert!(events.iter().all(|e| e["id"] == 7 && e["jsonrpc"] == "2.0"));
    assert_eq!(events[0]["result"]["kind"], "task");
    assert!(events.iter().any(|e| e["result"]["kind"] == "artifact-update"));
    let last = &events.last().unwrap()["result"];
    assert_eq!(last["kind"], "status-update");
    assert_eq!(last["final"], true);
    assert_eq!(last["status"]["state"], "completed");
    let context_id = last["contextId"].as_str().unwrap().to_string();

    // A new message in the same context continues the session.
    let mut m = user("again");
    m["contextId"] = json!(context_id);
    let r = s.rpc("message/send", json!({"message": m})).await;
    assert_eq!(r["result"]["contextId"], context_id.as_str());
    assert_eq!(r["result"]["status"]["message"]["parts"][0]["text"], "second answer");
}

/// No 0.3 spelling may be left in a 1.0 answer.
fn assert_v1(v: &Value) {
    let text = v.to_string();
    for old in ["\"kind\"", "\"final\"", "\"role\":\"user\"", "\"role\":\"agent\"", "\"state\":\"c", "\"state\":\"w", "\"state\":\"i"] {
        assert!(!text.contains(old), "{old} in {text}");
    }
}

#[tokio::test]
async fn version_1_uses_its_own_message_format() {
    let model = Scripted::new(vec![
        call("c1", "core.read", json!({"path": "README.md"})),
        Message::assistant_text("It says hello."),
        Message::assistant_text("streamed"),
    ]);
    let s = start(model, true).await;
    let msg = |parts: Value| json!({"messageId": uuid(), "role": "ROLE_USER", "parts": parts});
    let r = s.rpc("SendMessage", json!({"message": msg(json!([{"text": "what does it say?"}]))})).await;
    assert_v1(&r);
    let task = &r["result"]["task"];
    assert_eq!(task["status"]["state"], "TASK_STATE_INPUT_REQUIRED", "{r}");
    assert_eq!(task["history"][0]["role"], "ROLE_USER");
    assert_eq!(task["status"]["message"]["role"], "ROLE_AGENT");
    let id = task["id"].clone();

    let mut answer = msg(json!([{"data": {"decision": "allow_once"}}]));
    answer["taskId"] = id.clone();
    let r = s.rpc("SendMessage", json!({"message": answer})).await;
    assert_v1(&r);
    assert_eq!(r["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED", "{r}");

    let r = s.rpc("GetTask", json!({"id": id, "historyLength": 1})).await;
    assert_v1(&r);
    assert_eq!(r["result"]["history"].as_array().unwrap().len(), 1);
    // The same task still reads as 0.3 for a 0.3 client.
    let r = s.rpc("tasks/get", json!({"id": id})).await;
    assert_eq!(r["result"]["history"][0]["role"], "user");
    assert_eq!(r["result"]["history"][0]["parts"][0]["kind"], "text");

    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "SendStreamingMessage", "params": {"message": msg(json!([{"text": "go"}]))}});
    let r = s.client.post(format!("{}/a2a", s.url)).header("a2a-version", "1.0").bearer_auth(&s.token).json(&body).send().await.unwrap();
    let text = r.text().await.unwrap();
    let events: Vec<Value> = text.split("\n\n").filter_map(|f| f.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).collect();
    events.iter().for_each(assert_v1);
    assert!(events[0]["result"]["task"].is_object());
    assert!(events.iter().any(|e| e["result"]["artifactUpdate"]["artifact"]["parts"][0]["text"].is_string()));
    assert_eq!(events.last().unwrap()["result"]["statusUpdate"]["status"]["state"], "TASK_STATE_COMPLETED");

    // Listing, one per page, without artifacts unless asked.
    let r = s.rpc("ListTasks", json!({"pageSize": 1})).await;
    assert_v1(&r);
    assert_eq!((r["result"]["totalSize"].as_u64(), r["result"]["nextPageToken"].as_str()), (Some(2), Some("1")), "{r}");
    assert!(r["result"]["tasks"][0].get("artifacts").is_none());
    let r = s.rpc("ListTasks", json!({"pageSize": 1, "pageToken": "1", "includeArtifacts": true})).await;
    assert_eq!(r["result"]["nextPageToken"], "");
    assert!(r["result"]["tasks"][0]["artifacts"].is_array());
    let r = s.rpc("ListTasks", json!({"status": "TASK_STATE_WORKING"})).await;
    assert_eq!(r["result"]["totalSize"], 0);
    // Another user sees none of them.
    let (other, _) = s.issuer.issue("someone-else", &presets::automation(), None, None, None).unwrap();
    let (_, r) = s.rpc_with(Some(&other), "ListTasks", json!({})).await;
    assert_eq!(r["result"]["totalSize"], 0);

    for (method, params, code, reason) in [
        ("GetTask", json!({"id": "none"}), -32001, "TASK_NOT_FOUND"),
        ("SubscribeToTask", json!({"id": id}), -32004, "UNSUPPORTED_OPERATION"),
        ("CancelTask", json!({"id": id}), -32002, "TASK_NOT_CANCELABLE"),
        ("CreateTaskPushNotificationConfig", json!({}), -32003, "PUSH_NOTIFICATION_NOT_SUPPORTED"),
        ("SendMessage", json!({"message": msg(json!([{"url": "https://x.test/f"}]))}), -32005, "CONTENT_TYPE_NOT_SUPPORTED"),
    ] {
        let r = s.rpc(method, params).await;
        assert_eq!(r["error"]["code"], code, "{method}: {r}");
        assert_eq!(r["error"]["data"][0]["reason"], reason);
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "GetTask", "params": {"id": id}});
    let r = s.client.post(format!("{}/a2a", s.url)).header("a2a-version", "2.0").bearer_auth(&s.token).json(&body).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["code"], -32009);
}

#[tokio::test]
async fn refused_when_flag_is_off() {
    let s = start(Scripted::new(vec![]), false).await;
    let r = s.rpc("message/send", json!({"message": user("hi")})).await;
    assert_eq!(r["error"]["data"]["code"], "forbidden", "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("adapters.a2a"));
}

#[tokio::test]
async fn tokens_without_approval_scope_cannot_approve() {
    let model = Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("ok")]);
    let s = start(model, true).await;
    let (weak, _) = s.issuer.issue("tester", &[stewpot_protocol::Scope::ReadEvents, stewpot_protocol::Scope::SendTurns], None, None, None).unwrap();
    let (_, r) = s.rpc_with(Some(&weak), "message/send", json!({"message": user("read it")})).await;
    assert_eq!(r["result"]["status"]["state"], "input-required", "{r}");
    let task_id = r["result"]["id"].as_str().unwrap().to_string();
    let answer = json!({"kind": "message", "messageId": uuid(), "role": "user", "taskId": task_id, "parts": [{"kind": "text", "text": "allow_once"}]});
    let (_, r) = s.rpc_with(Some(&weak), "message/send", json!({"message": answer})).await;
    assert_eq!(r["error"]["data"]["code"], "forbidden", "{r}");
    // Another owner cannot see the task at all.
    let (other, _) = s.issuer.issue("mallory", &presets::automation(), None, None, None).unwrap();
    let (_, r) = s.rpc_with(Some(&other), "tasks/get", json!({"id": task_id})).await;
    assert_eq!(r["error"]["code"], -32001);
    // Cancelling the waiting task ends it.
    let r = s.rpc("tasks/cancel", json!({"id": task_id})).await;
    assert_eq!(r["result"]["status"]["state"], "canceled", "{r}");
}
