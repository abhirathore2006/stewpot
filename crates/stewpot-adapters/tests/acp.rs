//! ACP adapter tests: a fake editor drives the agent over in-memory pipes.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::acp_schema::conforms;
use common::{call, env, Env, Scripted};
use serde_json::{json, Value};
use stewpot_adapters::{serve_acp, AcpConfig};
use stewpot_protocol::{Message, Scope};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

struct Editor {
    w: DuplexStream,
    r: Lines<BufReader<DuplexStream>>,
    next: i64,
    _env: Env,
}

/// The type of a method's result.
fn result_type(method: &str) -> &'static str {
    match method {
        "initialize" => "InitializeResponse",
        "session/new" => "NewSessionResponse",
        "session/load" => "LoadSessionResponse",
        "session/resume" => "ResumeSessionResponse",
        "session/list" => "ListSessionsResponse",
        "session/close" => "CloseSessionResponse",
        "session/delete" => "DeleteSessionResponse",
        "session/prompt" => "PromptResponse",
        "session/set_mode" => "SetSessionModeResponse",
        "session/set_config_option" => "SetSessionConfigOptionResponse",
        other => panic!("no result type for {other}"),
    }
}

fn start(model: Arc<Scripted>, operator_enabled: bool) -> Editor {
    connect(env(model), AcpConfig { operator_enabled, ..Default::default() })
}

fn connect(env: Env, cfg: AcpConfig) -> Editor {
    let (client_w, agent_r) = tokio::io::duplex(1 << 20);
    let (agent_w, client_r) = tokio::io::duplex(1 << 20);
    let cfg = AcpConfig { owner: Some("tester".into()), ..cfg };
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
        let v: Value = serde_json::from_str(&line).unwrap();
        match v["method"].as_str() {
            Some("session/update") => conforms("SessionNotification", &v["params"]),
            Some("session/request_permission") => conforms("RequestPermissionRequest", &v["params"]),
            Some(other) => panic!("unexpected {other}"),
            None => {}
        }
        if let Some(e) = v.get("error") {
            conforms("Error", e);
        }
        v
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
                if let Some(r) = m.get("result") {
                    conforms(result_type(method), r);
                }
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

/// An editor lists the commands made of a prompt, and one that it sends is started (PLG-13).
#[tokio::test]
async fn an_editor_sees_the_commands_and_starts_one() {
    let model = Scripted::new(vec![Message::assistant_text("Released.")]);
    let env = env(model);
    let commands = env.data.join("commands");
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(commands.join("release.md"), "---\ndescription: Makes a release\nargument-hint: VERSION\n---\nRelease $1 now.\n").unwrap();
    // Only when whoever starts the adapter wants the config.
    let mut cfg = AcpConfig { operator_enabled: true, ..Default::default() };
    let limits = common::env(Scripted::new(vec![]));
    std::fs::create_dir_all(limits.data.join("commands")).unwrap();
    std::fs::copy(commands.join("release.md"), limits.data.join("commands/release.md")).unwrap();
    let mut without = connect(limits, cfg.clone());
    let sid = without.init_and_new().await;
    let (_, notes) = without.request("session/load", json!({"sessionId": sid, "cwd": without.ws(), "mcpServers": []}), |_| None, |_| vec![]).await;
    assert!(notes.is_empty(), "{notes:?}");
    cfg.session.config = true;
    let mut ed = connect(env, cfg);
    let sid = ed.init_and_new().await;
    let told = ed.recv().await;
    assert_eq!(told["params"]["sessionId"], json!(sid));
    assert_eq!(updates(&[told])[0], json!({"sessionUpdate": "available_commands_update", "availableCommands": [{"name": "release", "description": "Makes a release", "input": {"hint": "VERSION"}}]}));
    let (r, _) = ed.request("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": "/release 1.4"}]}), |_| None, |_| vec![]).await;
    assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
    let (_, notes) = ed.request("session/load", json!({"sessionId": sid, "cwd": ed.ws(), "mcpServers": []}), |_| None, |_| vec![]).await;
    let said = serde_json::to_string(&updates(&notes)).unwrap();
    assert!(said.contains("/release 1.4") && said.contains("Release 1.4 now."), "{said}");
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
    assert!(!failed.to_string().contains("hello stewpot") && failed.to_string().contains("rejected by the user"), "{failed}");
}

/// An editor that cannot ask is not a user who said no.
#[tokio::test]
async fn a_permission_that_nobody_gave_is_not_a_no_of_the_user() {
    let mut ed = start(Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"})), Message::assistant_text("ok")]), true);
    let sid = ed.init_and_new().await;
    let gone = |m: &Value| (m["method"] == "session/request_permission").then(|| json!({"outcome": {"outcome": "cancelled"}}));
    let (_, notes) = ed.request("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": "read"}]}), gone, |_| vec![]).await;
    let all = json!(updates(&notes)).to_string();
    assert!(all.contains("nobody answered") && !all.contains("rejected by the user"), "{all}");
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
    // An editor shows only text, so what is known about the change comes as text (CHK-5).
    assert!(ups.iter().any(|u| u["sessionUpdate"] == "agent_message_chunk" && u["content"]["text"].as_str().unwrap().contains("[Not checked: ")), "{ups:?}");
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
    assert_eq!((&r["error"]["code"], &r["error"]["data"]["sessionId"]), (&json!(-32002), &json!("nope")));
    let r = ed.simple("session/new", json!({"cwd": "relative/path"})).await;
    assert_eq!(r["error"]["code"], -32602);
    let r = ed.simple("does/not/exist", json!({})).await;
    assert_eq!(r["error"]["code"], -32601);
}

fn deleting() -> AcpConfig {
    let mut scopes = AcpConfig::default().scopes;
    scopes.push(Scope::ManageConfig);
    AcpConfig { operator_enabled: true, scopes, ..Default::default() }
}

fn prompt(sid: &str, text: &str) -> Value {
    json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]})
}

#[tokio::test]
async fn sessions_are_listed_resumed_closed_and_deleted() {
    let mut ed = connect(env(Scripted::new(vec![])), deleting());
    let sid = ed.init_and_new().await;
    let ws = ed.ws();
    ed.simple("session/prompt", prompt(&sid, "\n  Fix the cart total\nand more")).await;

    let r = ed.simple("session/list", json!({"cwd": ws})).await;
    let found = &r["result"]["sessions"][0];
    assert_eq!((found["sessionId"].as_str(), found["title"].as_str()), (Some(&*sid), Some("Fix the cart total")), "{r}");
    assert!(found["updatedAt"].as_str().unwrap() > "2026", "{r}");
    let elsewhere = ed.simple("session/list", json!({"cwd": ed._env.dir.path()})).await;
    assert_eq!(elsewhere["result"]["sessions"], json!([]));
    assert_eq!(ed.simple("session/list", json!({"cursor": "made up"})).await["error"]["code"], -32602);
    assert_eq!(ed.simple("session/list", json!({"cwd": "relative"})).await["error"]["code"], -32602);

    // Closed: not active any more, but still there to continue, without a replay.
    assert_eq!(ed.simple("session/close", json!({"sessionId": sid})).await["result"], json!({}));
    assert_eq!(ed.simple("session/close", json!({"sessionId": sid})).await["result"], json!({}), "closing again is fine");
    assert_eq!(ed.simple("session/prompt", prompt(&sid, "x")).await["error"]["code"], -32002);
    let wrong = ed.simple("session/resume", json!({"sessionId": sid, "cwd": ed._env.dir.path(), "mcpServers": []})).await;
    assert_eq!(wrong["error"]["code"], -32602, "{wrong}");
    let (r, notes) = ed.request("session/resume", json!({"sessionId": sid, "cwd": ws, "mcpServers": []}), |_| None, |_| vec![]).await;
    assert_eq!(r["result"]["modes"]["currentModeId"], "manual", "{r}");
    assert!(updates(&notes).is_empty(), "nothing is replayed: {notes:?}");
    assert_eq!(ed.simple("session/prompt", prompt(&sid, "go on")).await["result"]["stopReason"], "end_turn");

    assert_eq!(ed.simple("session/delete", json!({"sessionId": sid})).await["result"], json!({}));
    assert_eq!(ed.simple("session/list", json!({})).await["result"]["sessions"], json!([]));
    assert_eq!(ed.simple("session/delete", json!({"sessionId": sid})).await["result"], json!({}), "deleting again is fine");
    assert_eq!(ed.simple("session/load", json!({"sessionId": sid, "cwd": ws, "mcpServers": []})).await["error"]["code"], -32002);
    let dir = ed._env.data.join("sessions").join(&sid);
    assert!(!dir.exists() && !ed._env.dir.path().join("scratch").join(&sid).exists());
}

#[tokio::test]
async fn deleting_is_offered_only_with_the_scope_and_never_removes_a_working_session() {
    let mut ed = start(Scripted::new(vec![]), true);
    let r = ed.simple("initialize", json!({"protocolVersion": 1})).await;
    assert_eq!(r["result"]["agentCapabilities"]["sessionCapabilities"], json!({"list": {}, "resume": {}, "close": {}}));
    assert_eq!(ed.simple("session/delete", json!({"sessionId": "x"})).await["error"]["code"], -32601);

    let mut ed = connect(env(Scripted::new(vec![call("c1", "core.read", json!({"path": "README.md"}))])), deleting());
    let r = ed.simple("initialize", json!({"protocolVersion": 1})).await;
    assert_eq!(r["result"]["agentCapabilities"]["sessionCapabilities"]["delete"], json!({}));
    let ws = ed.ws();
    let sid = ed.simple("session/new", json!({"cwd": ws, "mcpServers": []})).await["result"]["sessionId"].as_str().unwrap().to_string();
    // While the agent waits for permission, a delete is refused and a close ends the prompt.
    ed.send(json!({"jsonrpc": "2.0", "id": "p", "method": "session/prompt", "params": prompt(&sid, "read")})).await;
    while ed.recv().await["method"] != "session/request_permission" {}
    ed.send(json!({"jsonrpc": "2.0", "id": "d", "method": "session/delete", "params": {"sessionId": sid}})).await;
    let refused = ed.recv().await;
    assert_eq!((&refused["id"], &refused["error"]["data"]["code"]), (&json!("d"), &json!("conflict")), "{refused}");
    ed.send(json!({"jsonrpc": "2.0", "id": "c", "method": "session/close", "params": {"sessionId": sid}})).await;
    let mut answers = std::collections::HashMap::new();
    while answers.len() < 2 {
        let m = ed.recv().await;
        if let Some(id) = m["id"].as_str() {
            answers.insert(id.to_string(), m["result"].clone());
        }
    }
    assert_eq!((&answers["p"]["stopReason"], &answers["c"]), (&json!("cancelled"), &json!({})));
    assert_eq!(ed.simple("session/delete", json!({"sessionId": sid})).await["result"], json!({}));
}

#[tokio::test]
async fn mode_and_model_are_options() {
    let cfg = AcpConfig { operator_enabled: true, models: vec!["fake/m2".into()], ..Default::default() };
    let mut ed = connect(env(Scripted::new(vec![])), cfg);
    ed.simple("initialize", json!({"protocolVersion": 1})).await;
    let ws = ed.ws();
    let r = ed.simple("session/new", json!({"cwd": ws, "mcpServers": []})).await;
    let options = &r["result"]["configOptions"];
    assert_eq!((&options[0]["id"], &options[1]["id"], &options[1]["currentValue"]), (&json!("mode"), &json!("model"), &json!("fake/m1")), "{r}");
    let sid = r["result"]["sessionId"].clone();
    let set = |id: &str, v: Value| json!({"sessionId": sid, "configId": id, "value": v});
    let r = ed.simple("session/set_config_option", set("model", json!("fake/m2"))).await;
    assert_eq!(r["result"]["configOptions"][1]["currentValue"], "fake/m2", "{r}");
    let r = ed.simple("session/set_config_option", set("model", json!("fake/m1"))).await;
    assert_eq!(r["result"]["configOptions"][1]["currentValue"], "fake/m1", "the first one can be chosen again: {r}");
    ed.simple("session/set_config_option", set("model", json!("fake/m2"))).await;
    let (r, notes) = ed.request("session/set_config_option", set("mode", json!("plan")), |_| None, |_| vec![]).await;
    assert_eq!(r["result"]["configOptions"][0]["currentValue"], "plan", "{r}");
    assert_eq!(updates(&notes)[0]["currentModeId"], "plan");
    let (_, notes) = ed.request("session/set_mode", json!({"sessionId": sid, "modeId": "manual"}), |_| None, |_| vec![]).await;
    assert_eq!(updates(&notes)[0]["configOptions"][0]["currentValue"], "manual");
    for (id, v) in [("model", json!("fake/m3")), ("mode", json!("dangerous")), ("mode", json!(true)), ("speed", json!("x"))] {
        assert_eq!(ed.simple("session/set_config_option", set(id, v.clone())).await["error"]["code"], -32602, "{id} {v}");
    }
    // The next turn uses the model that was set.
    ed.simple("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": "hi"}]})).await;
    let log = std::fs::read_to_string(ed._env.data.join("sessions").join(sid.as_str().unwrap()).join("events.jsonl")).unwrap();
    assert!(log.contains("model: fake/m1 to fake/m2") && log.lines().any(|l| l.contains("\"model.message\"") && l.contains("m2")), "{log}");
}

#[tokio::test]
async fn long_lists_come_in_pages() {
    let mut ed = start(Scripted::new(vec![]), true);
    ed.simple("initialize", json!({"protocolVersion": 1})).await;
    let ws = ed.ws();
    let mut made = std::collections::BTreeSet::new();
    for _ in 0..27 {
        let r = ed.simple("session/new", json!({"cwd": ws, "mcpServers": []})).await;
        made.insert(r["result"]["sessionId"].as_str().unwrap().to_string());
    }
    let one = ed.simple("session/list", json!({})).await["result"].clone();
    let two = ed.simple("session/list", json!({"cursor": one["nextCursor"]})).await["result"].clone();
    assert!(two.get("nextCursor").is_none());
    let all: Vec<String> = [&one, &two].iter().flat_map(|p| p["sessions"].as_array().unwrap()).map(|s| s["sessionId"].as_str().unwrap().to_string()).collect();
    assert_eq!((all.len(), all.into_iter().collect::<std::collections::BTreeSet<_>>()), (27, made));
}

#[test]
#[should_panic(expected = "not a valid SessionNotification")]
fn the_schema_check_finds_mistakes() {
    conforms("SessionNotification", &json!({"sessionId": "s", "update": {"sessionUpdate": "tool_call", "title": "no id"}}));
}

/// An editor may answer its permission dialog by itself, so a server's question is not put there.
#[tokio::test]
async fn questions_of_servers_are_closed_and_the_user_is_told() {
    let mut ed = start(Scripted::new(vec![call("c1", "test.ask", json!({})), Message::assistant_text("ok")]), true);
    let sid = ed.init_and_new().await;
    let started = std::time::Instant::now();
    let prompt = json!({"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]});
    let (resp, notes) = ed.request("session/prompt", prompt, select("allow_once"), |_| vec![]).await;
    assert_eq!(resp["result"]["stopReason"], "end_turn", "{resp}");
    assert!(started.elapsed() < Duration::from_secs(5), "nobody waits for an answer");
    let all = json!(updates(&notes)).to_string();
    assert!(all.contains("docs asked you something") && all.contains("Cancel"), "{all}");
    let asked = notes.iter().filter(|n| n["method"] == "session/request_permission");
    assert!(asked.into_iter().all(|n| !n.to_string().contains("branch")));
}

/// An editor may send pictures. They are told of when the session is loaded again, and what is no
/// picture is refused.
#[tokio::test]
async fn pictures_of_an_editor_are_attached() {
    let mut ed = start(Scripted::new(vec![]), true);
    let hello = ed.simple("initialize", json!({"protocolVersion": 1})).await;
    assert_eq!(hello["result"]["agentCapabilities"]["promptCapabilities"]["image"], true);
    let ws = ed.ws();
    let sid = ed.simple("session/new", json!({"cwd": ws, "mcpServers": []})).await["result"]["sessionId"].as_str().unwrap().to_string();
    let with = |data: &str| json!({"sessionId": sid, "prompt": [{"type": "text", "text": "see"}, {"type": "image", "mimeType": "image/png", "data": data, "uri": "file:///x/shot.png"}]});
    assert_eq!(ed.simple("session/prompt", with("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABc3UBGAAAAABJRU5ErkJggg==")).await["result"]["stopReason"], "end_turn");
    let e = ed.simple("session/prompt", with("PHN2Zy8+")).await["error"]["message"].as_str().unwrap().to_string();
    assert!(e.contains("Not sent: shot.png is "), "{e}");
    ed.simple("session/close", json!({"sessionId": sid})).await;
    let (_, notes) = ed.request("session/load", json!({"sessionId": sid, "cwd": ws, "mcpServers": []}), |_| None, |_| vec![]).await;
    assert!(notes.iter().any(|n| n.to_string().contains("[Attached: shot.png")), "{notes:?}");
}
