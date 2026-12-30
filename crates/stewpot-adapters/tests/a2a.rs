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
    serve(model, A2aOptions { operator_enabled, ..Default::default() }).await
}

async fn serve(model: Arc<Scripted>, a2a: A2aOptions) -> Srv {
    let env = env(model);
    let issuer = Arc::new(TokenIssuer::open(&env.data).unwrap());
    let (token, _) = issuer.issue("tester", &presets::automation(), None, None, None).unwrap();
    let cfg = HttpAdapterConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        session: SessionDefaults { workspace: Some(env.ws.clone()), ..Default::default() },
        a2a: Some(a2a),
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
async fn a_public_card_needs_no_token_and_nothing_else_is_public() {
    let s = serve(Scripted::new(vec![]), A2aOptions { public_agent_card: true, ..Default::default() }).await;
    let r = s.client.get(format!("{}/.well-known/agent-card.json", s.url)).send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.headers()["cache-control"].to_str().unwrap()), (200, "public, max-age=300"));
    assert_eq!(s.rpc_with(None, "message/send", json!({"message": user("hi")})).await.0, 401);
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
    let get = || s.client.get(format!("{}/.well-known/agent-card.json", s.url)).bearer_auth(&s.token);
    let r = get().send().await.unwrap();
    // It can be kept for a while, by the one who has the token, and is not sent again while it is the same.
    assert_eq!(r.headers()["cache-control"], "private, max-age=300");
    let tag = r.headers()["etag"].clone();
    let again = get().header("if-none-match", format!("\"x\", {}", tag.to_str().unwrap())).send().await.unwrap();
    assert_eq!((again.status().as_u16(), &again.headers()["etag"]), (304, &tag));
    assert_eq!(again.text().await.unwrap(), "");
    assert_eq!(get().header("if-none-match", "\"x\"").send().await.unwrap().status().as_u16(), 200);
    let card: Value = r.json().await.unwrap();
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
        ("GetExtendedAgentCard", json!({}), -32004, "UNSUPPORTED_OPERATION"),
        ("SendMessage", json!({"message": msg(json!([{"text": "x"}])), "configuration": {"taskPushNotificationConfig": {"url": "https://x.test/"}}}), -32003, "PUSH_NOTIFICATION_NOT_SUPPORTED"),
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

/// One request a receiver got.
struct Got {
    head: String,
    body: Value,
}

/// A receiver on loopback. It answers with the given statuses, then with 200.
async fn receiver(statuses: Vec<&'static str>) -> (String, tokio::sync::mpsc::UnboundedReceiver<Got>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook?key=hush", l.local_addr().unwrap());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut statuses = statuses.into_iter();
        loop {
            let (mut c, _) = l.accept().await.unwrap();
            let mut raw = vec![];
            let (head, body) = loop {
                let mut buf = [0; 4096];
                let n = c.read(&mut buf).await.unwrap();
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().parse().unwrap();
                if body.len() >= len {
                    break (head.to_string(), serde_json::from_str(body).unwrap());
                }
            };
            let status = statuses.next().unwrap_or("200 OK");
            c.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
            if tx.send(Got { head, body }).is_err() {
                return;
            }
        }
    });
    (url, rx)
}

async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Got>) -> Got {
    tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv()).await.expect("no push came").unwrap()
}

async fn pushing(model: Arc<Scripted>, allow_internal: bool) -> Srv {
    let push = stewpot_adapters::PushOptions { sender: Arc::new(stewpot_server::HttpWebhooks::default()), allow_internal };
    serve(model, A2aOptions { operator_enabled: true, push: Some(push), ..Default::default() }).await
}

fn v1_message(text: &str, more: Value) -> Value {
    let mut m = json!({"messageId": uuid(), "role": "ROLE_USER", "parts": [{"text": text}]});
    m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    m
}

#[tokio::test]
async fn updates_are_pushed_in_order_and_until_the_task_ends() {
    // The first try fails, so the first update comes twice.
    let (url, mut rx) = receiver(vec!["503 Busy"]).await;
    let s = pushing(Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("It says hello.")]), true).await;
    let card: Value = s.client.get(format!("{}/.well-known/agent-card.json", s.url)).bearer_auth(&s.token).send().await.unwrap().json().await.unwrap();
    assert_eq!(card["capabilities"]["pushNotifications"], true);

    let config = json!({"id": "mine", "url": url, "token": "tok-1", "authentication": {"scheme": "Bearer", "credentials": "cred-1"}});
    let r = s.rpc("SendMessage", json!({"message": v1_message("read it", json!({})), "configuration": {"taskPushNotificationConfig": config}})).await;
    let task = r["result"]["task"]["id"].clone();
    assert_eq!(r["result"]["task"]["status"]["state"], "TASK_STATE_INPUT_REQUIRED", "{r}");

    // Read back without what is secret, and only by who may see the task.
    let shown = json!({"id": "mine", "url": url, "taskId": task, "authentication": {"scheme": "Bearer"}});
    let r = s.rpc("GetTaskPushNotificationConfig", json!({"taskId": task, "id": "mine"})).await;
    assert_eq!(r["result"], shown);
    let r = s.rpc("ListTaskPushNotificationConfigs", json!({"taskId": task})).await;
    assert_eq!(r["result"], json!({"configs": [shown], "nextPageToken": ""}));
    let (other, _) = s.issuer.issue("someone-else", &presets::automation(), None, None, None).unwrap();
    for (method, params) in [
        ("ListTaskPushNotificationConfigs", json!({"taskId": task})),
        ("DeleteTaskPushNotificationConfig", json!({"taskId": task, "id": "mine"})),
        ("CreateTaskPushNotificationConfig", json!({"taskId": task, "url": url})),
    ] {
        let (_, r) = s.rpc_with(Some(&other), method, params).await;
        assert_eq!(r["error"]["code"], -32001, "{method}: {r}");
    }

    // The approval, by the caller itself.
    let first = next(&mut rx).await;
    assert_eq!(first.body["statusUpdate"]["status"]["state"], "TASK_STATE_WORKING", "{}", first.body);
    for want in ["POST /hook?key=hush ", "content-type: application/a2a+json", "authorization: Bearer cred-1", "x-a2a-notification-token: tok-1"] {
        assert!(first.head.contains(want), "{want}: {}", first.head);
    }
    let again = next(&mut rx).await;
    assert_eq!(again.body, first.body, "tried again");
    let mut states = vec![];
    let mut text = String::new();
    let answer = json!({"message": v1_message("allow_once", json!({"taskId": task}))});
    let mut answered = false;
    while states.last().is_none_or(|s| s != "TASK_STATE_COMPLETED") {
        let got = next(&mut rx).await.body;
        assert_eq!(got.as_object().unwrap().len(), 1, "exactly one kind: {got}");
        if let Some(t) = got.pointer("/artifactUpdate/artifact/parts/0/text") {
            text.push_str(t.as_str().unwrap());
            continue;
        }
        let state = got["statusUpdate"]["status"]["state"].as_str().unwrap().to_string();
        assert_eq!(got["statusUpdate"]["taskId"], task);
        states.push(state.clone());
        if state == "TASK_STATE_INPUT_REQUIRED" && !std::mem::replace(&mut answered, true) {
            let r = s.rpc("SendMessage", answer.clone()).await;
            assert_eq!(r["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED", "{r}");
        }
    }
    assert!(answered && text == "It says hello.", "{states:?} {text}");

    // Over: nothing is kept, and nothing can be added.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let r = s.rpc("ListTaskPushNotificationConfigs", json!({"taskId": task})).await;
    assert_eq!(r["result"]["configs"], json!([]));
    let r = s.rpc("CreateTaskPushNotificationConfig", json!({"taskId": task, "url": url})).await;
    assert_eq!(r["error"]["code"], -32004, "{r}");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn a_deleted_push_config_gets_nothing_more_and_version_0_3_gets_the_task() {
    let (gone, mut gone_rx) = receiver(vec![]).await;
    let (old, mut old_rx) = receiver(vec![]).await;
    let s = pushing(Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("hello")]), true).await;
    let r = s.rpc("message/send", json!({"message": user("read it")})).await;
    let task = r["result"]["id"].clone();
    let r = s.rpc("CreateTaskPushNotificationConfig", json!({"taskId": task, "url": gone})).await;
    let id = r["result"]["id"].as_str().expect("an ID is given").to_string();
    for _ in 0..2 {
        let r = s.rpc("DeleteTaskPushNotificationConfig", json!({"taskId": task, "id": id})).await;
        assert_eq!(r["result"], json!({}), "deleting twice is fine");
    }
    assert_eq!(s.rpc("GetTaskPushNotificationConfig", json!({"taskId": task, "id": id})).await["error"]["code"], -32001);

    let config = json!({"id": "a", "url": old, "token": "t", "authentication": {"schemes": ["Bearer"], "credentials": "c"}});
    let r = s.rpc("tasks/pushNotificationConfig/set", json!({"taskId": task, "pushNotificationConfig": config})).await;
    let shown = json!({"taskId": task, "pushNotificationConfig": {"id": "a", "url": old, "authentication": {"schemes": ["Bearer"]}}});
    assert_eq!(r["result"], shown, "{r}");
    assert_eq!(s.rpc("tasks/pushNotificationConfig/get", json!({"id": task})).await["result"], shown);
    assert_eq!(s.rpc("tasks/pushNotificationConfig/list", json!({"id": task})).await["result"], json!([shown]));
    let mut answer = user("allow_once");
    answer["taskId"] = task.clone();
    s.rpc("message/send", json!({"message": answer})).await;
    loop {
        let got = next(&mut old_rx).await;
        assert!(got.head.contains("content-type: application/json") && got.head.contains("authorization: Bearer c"), "{}", got.head);
        assert_eq!((&got.body["kind"], &got.body["id"]), (&json!("task"), &task));
        if got.body["status"]["state"] == "completed" {
            break;
        }
    }
    assert!(gone_rx.try_recv().is_err(), "nothing went to the deleted one");
}

#[tokio::test]
async fn push_addresses_inside_the_network_are_refused_and_redirects_not_followed() {
    let (inside, mut inside_rx) = receiver(vec![]).await;
    let s = pushing(Scripted::new(vec![]), false).await;
    let send = |config: Value| json!({"message": v1_message("hi", json!({})), "configuration": {"taskPushNotificationConfig": config}});
    let mut messages = std::collections::BTreeSet::new();
    for url in [inside.as_str(), "https://127.0.0.1/", "https://localhost/", "https://10.0.0.1/", "https://169.254.169.254/latest", "https://[::1]/", "http://1.1.1.1/", "ftp://1.1.1.1/", "nonsense", "https://no-such-host.invalid/"] {
        let r = s.rpc("SendMessage", send(json!({"url": url}))).await;
        assert_eq!(r["error"]["code"], -32602, "{url}: {r}");
        messages.insert(r["error"]["message"].as_str().unwrap().to_string());
    }
    assert_eq!(messages.len(), 1, "the answer does not say what is behind an address: {messages:?}");
    assert_eq!(s.rpc("ListTasks", json!({})).await["result"]["totalSize"], 0, "no task was started");
    assert!(inside_rx.try_recv().is_err());

    let s = pushing(Scripted::new(vec![]), true).await;
    for bad in [
        json!({}),
        json!({"url": inside, "authentication": {"scheme": "Bearer"}}),
        json!({"url": inside, "authentication": {"scheme": "Digest", "credentials": "x"}}),
        json!({"url": inside, "authentication": {"scheme": "Bearer x\r\nhost: y", "credentials": "x"}}),
        json!({"url": inside, "authentication": {"scheme": "Bearer", "credentials": "x\r\nhost: y"}}),
        json!({"url": inside, "token": "x\ny"}),
    ] {
        assert_eq!(s.rpc("SendMessage", send(bad.clone())).await["error"]["code"], -32602, "{bad}");
    }
    let moved: &'static str = Box::leak(format!("302 Found\r\nlocation: {inside}").into_boxed_str());
    let (from, mut from_rx) = receiver(vec![moved]).await;
    s.rpc("SendMessage", send(json!({"url": from}))).await;
    next(&mut from_rx).await;
    next(&mut from_rx).await;
    assert!(inside_rx.try_recv().is_err(), "the redirect was not followed");
}

#[tokio::test]
async fn revoking_a_token_ends_its_push_updates_and_its_stream() {
    let (url, mut rx) = receiver(vec![]).await;
    let s = pushing(Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("hello")]), true).await;
    let owner = s.issuer.verify(&s.token).unwrap().owner;
    let (lost, info) = s.issuer.issue(&owner, &presets::automation(), None, None, None).unwrap();
    let send = json!({"message": v1_message("read it", json!({})), "configuration": {"taskPushNotificationConfig": {"url": url}}});
    let (_, r) = s.rpc_with(Some(&lost), "SendMessage", send).await;
    let task = r["result"]["task"]["id"].clone();
    while next(&mut rx).await.body.pointer("/statusUpdate/status/state") != Some(&json!("TASK_STATE_INPUT_REQUIRED")) {}
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "SubscribeToTask", "params": {"id": task}});
    let mut stream = s.client.post(format!("{}/a2a", s.url)).bearer_auth(&lost).json(&body).send().await.unwrap();
    assert!(stream.chunk().await.unwrap().is_some(), "the task as it is");

    s.issuer.revoke(&info.id).unwrap();
    // The task goes on for its owner, but nothing more leaves for the revoked token.
    let r = s.rpc("SendMessage", json!({"message": v1_message("allow_once", json!({"taskId": task}))})).await;
    assert_eq!(r["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED", "{r}");
    let rest = tokio::time::timeout(std::time::Duration::from_secs(10), stream.chunk()).await.expect("the stream ends").unwrap();
    assert!(rest.is_none(), "{rest:?}");
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(rx.try_recv().is_err(), "no update after the token was revoked");
    assert_eq!(s.rpc("ListTaskPushNotificationConfigs", json!({"taskId": task})).await["result"]["configs"], json!([]));
}

/// The caller can be a model. It hears that the owner is asked, not what, and its words are no answer.
#[tokio::test]
async fn questions_of_servers_wait_for_the_owner() {
    let s = start(Scripted::new(vec![call("c1", "test.ask", json!({})), Message::assistant_text("ok")]), true).await;
    let r = s.rpc("message/send", json!({"message": user("go"), "configuration": {"blocking": false}})).await;
    let (task, context) = (r["result"]["id"].as_str().unwrap().to_string(), r["result"]["contextId"].as_str().unwrap().to_string());
    let say = |data: Value| json!({"message": {"kind": "message", "messageId": uuid(), "role": "user", "taskId": task, "contextId": context, "parts": [data]}, "configuration": {"blocking": false}});
    let mut approved = false;
    let shown = loop {
        let r = s.rpc("tasks/get", json!({"id": task})).await;
        if r["result"]["status"]["state"] == "input-required" && !approved {
            approved = true;
            s.rpc("message/send", say(json!({"kind": "data", "data": {"decision": "allow_once"}}))).await;
        }
        if r.to_string().contains("for the owner") {
            break r;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(shown["result"]["status"]["state"], "working", "{shown}");
    assert!(shown.to_string().contains("docs has a question") && !shown.to_string().contains("Which branch"));
    s.rpc("message/send", say(json!({"kind": "text", "text": "main"}))).await;

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let owner = stewpot_core::ClientCtx {
        client_id: "c_owner".into(),
        owner: "tester".into(),
        scopes: stewpot_protocol::Scope::ALL.to_vec(),
        sessions: None, agent: None,
        capabilities: Default::default(),
        outbound: tx,
    };
    let log = s._env.engine.handle(&owner, "events/read", json!({"session_id": context, "from_seq": 1})).await.unwrap().to_string();
    assert!(log.contains("question.requested") && !log.contains("question.resolved"), "{log}");
    let id = log.split("question.requested").next().unwrap().rsplit("\"request_id\":\"").next().unwrap().split('"').next().unwrap().to_string();
    s._env.engine.handle(&owner, "question/respond", json!({"session_id": context, "request_id": id, "action": "decline"})).await.unwrap();
    for _ in 0..200 {
        if s.rpc("tasks/get", json!({"id": task})).await["result"]["status"]["state"] == "completed" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the task did not end");
}

#[tokio::test]
async fn a_task_from_another_agent_keeps_to_the_users_deny_rules() {
    let s = start(Scripted::new(vec![Message::assistant_text("hello")]), true).await;
    std::fs::write(s._env.data.join("config.toml"), "[[deny]]\nid = \"mine\"\nmatch = \"tool\"\ntool = \"core.shell\"\n[[allow]]\nid = \"loose\"\nmatch = \"tool\"\ntool = \"core.edit\"\n").unwrap();
    let r = s.rpc("message/send", json!({"message": user("hello")})).await;
    let owner = s.issuer.verify(&s.token).unwrap().owner;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let me = stewpot_core::ClientCtx { client_id: "c_test".into(), owner, scopes: stewpot_protocol::Scope::ALL.to_vec(), sessions: None, agent: None, capabilities: Default::default(), outbound: tx };
    let policy = s._env.engine.handle(&me, "policy/get", json!({"session_id": r["result"]["contextId"]})).await.unwrap();
    assert!(policy["deny"].to_string().contains("mine") && !policy["allow"].to_string().contains("loose"), "{policy}");
}

#[tokio::test]
async fn a_token_for_one_agent_works_with_that_agent_only() {
    let s = start(Scripted::new(vec![Message::assistant_text("hello"), Message::assistant_text("hello from ann")]), true).await;
    let other = s.rpc("message/send", json!({"message": user("hello")})).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let me = stewpot_core::ClientCtx { client_id: "c_test".into(), owner: "tester".into(), scopes: stewpot_protocol::Scope::ALL.to_vec(), sessions: None, agent: None, capabilities: Default::default(), outbound: tx };
    let ann = s._env.engine.handle(&me, "agent/create", json!({"name": "ann", "session": {"workspace": s._env.ws, "flags": [{"name": "protocol.a2a", "enabled": true, "source": "session"}]}})).await.unwrap()["session_id"].clone();
    let (token, _) = s.issuer.issue("tester", &presets::automation(), None, None, Some("ann".into())).unwrap();
    let ask = |method: &'static str, p: Value| s.rpc_with(Some(&token), method, p);
    // Somebody else's task, conversation and list, and a conversation of its own.
    let task = other["result"]["id"].clone();
    assert!(ask("tasks/get", json!({"id": task})).await.1["error"].is_object());
    assert!(!ask("tasks/list", json!({})).await.1.to_string().contains(task.as_str().unwrap()));
    let mut m = user("hello");
    assert!(ask("message/send", json!({"message": m})).await.1["error"].is_object(), "a new session is not the agent");
    m["contextId"] = other["result"]["contextId"].clone();
    assert!(ask("message/send", json!({"message": m})).await.1["error"].is_object());
    m = user("hello");
    m["contextId"] = ann;
    let r = ask("message/send", json!({"message": m})).await.1;
    assert!(r.to_string().contains("hello from ann"), "{r}");
    // What the program wrote does not count as the user's.
    let of = |id: Value| s._env.engine.handle(&me, "session/get", json!({"session_id": id}));
    assert_eq!(of(m["contextId"].clone()).await.unwrap()["untrusted"][0]["kind"], "input");
    // In dangerous mode nobody would look at what it asks for.
    let bold = s._env.engine.handle(&me, "agent/create", json!({"name": "bold", "session": {"workspace": s._env.ws, "mode": "dangerous", "confirm_dangerous": true, "acknowledge_no_sandbox": true, "flags": [{"name": "protocol.a2a", "enabled": true, "source": "session"}]}})).await.unwrap()["session_id"].clone();
    let (token, _) = s.issuer.issue("tester", &presets::automation(), None, None, Some("bold".into())).unwrap();
    m = user("hello");
    m["contextId"] = bold;
    let r = s.rpc_with(Some(&token), "message/send", json!({"message": m})).await.1;
    assert!(r["error"]["message"].as_str().unwrap().contains("dangerous mode"), "{r}");
}

/// Nor does a caller go on in a conversation of the user's.
#[tokio::test]
async fn a_caller_goes_on_only_with_what_a_caller_began() {
    let s = start(Scripted::new(vec![Message::assistant_text("hi")]), true).await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let me = stewpot_core::ClientCtx { client_id: "c_test".into(), owner: "tester".into(), scopes: stewpot_protocol::Scope::ALL.to_vec(), sessions: None, agent: None, capabilities: Default::default(), outbound: tx };
    let p = json!({"workspace": s._env.ws, "flags": [{"name": "protocol.a2a", "enabled": true, "source": "session"}]});
    let mut m = user("hello");
    m["contextId"] = s._env.engine.handle(&me, "session/create", p).await.unwrap()["session_id"].clone();
    let r = s.rpc("message/send", json!({"message": m})).await;
    assert!(r["error"]["message"].as_str().unwrap().contains("not started by a program"), "{r}");
}

/// The caller is not the user, so its sessions are strict from the first turn (SEC-5).
#[tokio::test]
async fn sessions_of_a_caller_count_as_having_read_untrusted_content() {
    let s = start(Scripted::new(vec![Message::assistant_text("hi")]), true).await;
    let r = s.rpc("message/send", json!({"message": user("hello")})).await;
    assert_eq!(r["result"]["status"]["state"], "completed", "{r}");
    let logs = std::fs::read_dir(s._env.data.join("sessions")).unwrap();
    let log = std::fs::read_to_string(logs.last().unwrap().unwrap().path().join("events.jsonl")).unwrap();
    let at = |what: &str| log.find(what).unwrap_or_else(|| panic!("no {what} in {log}"));
    assert!(at("\"context.untrusted\"") < at("\"turn.started\""));
}

/// The caller hears what is known about the change, apart from the answer (CHK-5).
#[tokio::test]
async fn the_answer_says_what_was_checked() {
    let edit = call("c1", "core.edit", json!({"path": "new.txt", "new_string": "x"}));
    let s = start(Scripted::new(vec![edit, Message::assistant_text("made")]), true).await;
    let r = s.rpc("message/send", json!({"message": user("make it")})).await;
    let answer = json!({"kind": "message", "messageId": uuid(), "role": "user", "taskId": r["result"]["id"], "contextId": r["result"]["contextId"],
        "parts": [{"kind": "data", "data": {"decision": "allow_once"}}]});
    let r = s.rpc("message/send", json!({"message": answer})).await;
    let parts = &r["result"]["status"]["message"]["parts"];
    assert_eq!(parts[0]["text"], "made", "{r}");
    assert!(parts[1]["text"].as_str().unwrap().starts_with("Not checked: "), "{r}");
}
