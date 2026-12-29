//! Who may let a session use a credential, and what is asked and recorded when it does (CLD-7).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::credentials::{CredentialGate, CredentialRule, CredentialStore, CredentialUse, CredentialValue};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::secrets::SecretsBroker;
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

const VALUE: &str = "made-up-value-0123456789";

struct Model(Mutex<VecDeque<Message>>, Mutex<Vec<ModelRequest>>);

#[async_trait]
impl ModelProvider for Model {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        self.1.lock().unwrap().push(req.clone());
        let message = self.0.lock().unwrap().pop_front().unwrap_or_else(|| Message::assistant_text("done"));
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage::default(), model: req.model.clone() })
    }
}

struct Store(Mutex<HashMap<String, CredentialRule>>);

impl CredentialStore for Store {
    fn rules(&self) -> Result<Vec<CredentialRule>, String> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }
    fn value(&self, id: &str) -> Option<CredentialValue> {
        self.0.lock().unwrap().values().find(|r| r.id == id).map(|_| CredentialValue { header: format!("Bearer {VALUE}"), hide: vec![VALUE.into()] })
    }
}

struct Known;

impl SecretsBroker for Known {
    fn get(&self, _: &str) -> Option<String> {
        None
    }
    fn known_values(&self) -> Vec<String> {
        vec![VALUE.into()]
    }
}

/// Stands for a backend: hands out the gate that its proxy would use.
struct Box_(bool, mpsc::UnboundedSender<Option<Arc<dyn CredentialGate>>>);

impl Sandbox for Box_ {
    fn name(&self) -> &str {
        "test"
    }
    fn is_enforcing(&self) -> bool {
        self.0
    }
    fn wrap(&self, cmd: CommandSpec, p: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        let _ = self.1.send(p.credentials.as_ref().map(|c| c.gate.clone()));
        Ok(cmd)
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    gates: mpsc::UnboundedReceiver<Option<Arc<dyn CredentialGate>>>,
    store: Arc<Store>,
    model: Arc<Model>,
    dir: tempfile::TempDir,
}

/// A command that takes this many seconds, in the shell of this system.
fn pause(seconds: u32) -> String {
    if cfg!(windows) {
        format!("ping -n {} 127.0.0.1 >NUL", seconds + 1)
    } else {
        format!("sleep {seconds}")
    }
}

fn shell(command: &str) -> Message {
    Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: "c1".into(), name: "core.shell".into(), input: json!({"command": command, "timeout_ms": 2000}) }] }
}

fn harness(steps: Vec<Message>, ask: bool, scopes: Vec<Scope>, enforcing: bool) -> H {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("ws")).unwrap();
    let rule = CredentialRule { id: "id1".into(), name: "forge".into(), hosts: vec![("api.example.com".into(), 443)], header: "Authorization".into(), ask, ..Default::default() };
    let store = Arc::new(Store(Mutex::new([("forge".to_string(), rule)].into())));
    let model = Arc::new(Model(Mutex::new(steps.into()), Mutex::default()));
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    let (gate, gates) = mpsc::unbounded_channel();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = dir.path().join("data");
    cfg.scratch_dir = dir.path().join("scratch");
    cfg.home = dir.path().join("home");
    cfg.providers = reg;
    cfg.sandbox = Arc::new(Box_(enforcing, gate));
    cfg.secrets = Arc::new(Known);
    cfg.credentials = Some(store.clone());
    cfg.approval_timeout = Duration::from_secs(10);
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(),
        owner: "tester".into(),
        scopes,
        sessions: None, agent: None,
        capabilities: ClientCapabilities { approvals: true, client_tools: false, ui_formats: vec![] },
        outbound: tx,
    };
    H { engine: Engine::new(cfg).unwrap(), client, rx, gates, store, model, dir }
}

fn plain(steps: Vec<Message>, ask: bool) -> H {
    harness(steps, ask, Scope::ALL.to_vec(), true)
}

fn a_use() -> CredentialUse {
    CredentialUse { method: "GET".into(), host: "api.example.com".into(), path: format!("/x/{VALUE}") }
}

impl H {
    async fn call(&self, method: &str, p: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, p).await
    }

    async fn create(&self, extra: Value) -> Result<String, RpcError> {
        let mut p = json!({"workspace": self.dir.path().join("ws"), "mode": "dangerous", "acknowledge_no_sandbox": true});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        let id = self.call("session/create", p).await?["session_id"].as_str().unwrap().to_string();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await?;
        Ok(id)
    }

    async fn start(&mut self, id: &str) -> Option<Arc<dyn CredentialGate>> {
        self.call("turn/send", json!({"session_id": id, "text": "go"})).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), self.gates.recv()).await.expect("no command ran").unwrap()
    }

    async fn next(&mut self, id: &str) -> Event {
        loop {
            let n = tokio::time::timeout(Duration::from_secs(20), self.rx.recv()).await.expect("no event").unwrap();
            if n.method != "event" && n.params.get("event").is_none() {
                continue;
            }
            let e = serde_json::from_value::<EventNotification>(n.params).unwrap().event;
            if e.session_id.0 == id {
                return e;
            }
        }
    }

    /// Read on until the turn ends; answer each request with the next of `answers`.
    async fn finish(&mut self, id: &str, answers: &[&str]) -> Vec<Event> {
        let mut answers = answers.iter();
        let mut out = vec![];
        loop {
            let e = self.next(id).await;
            if let EventKind::ApprovalRequested { request_id, .. } = &e.kind {
                let a = answers.next().expect("asked too often");
                self.call("approval/respond", json!({"session_id": id, "request_id": request_id, "decision": a, "reason": (*a == "reject").then_some("use the other one")})).await.unwrap();
            }
            let done = matches!(e.kind, EventKind::TurnFinished { .. });
            out.push(e);
            if done {
                return out;
            }
        }
    }
}

fn count(events: &[Event], t: &str) -> usize {
    events.iter().filter(|e| e.kind.type_name() == t).count()
}

#[tokio::test]
async fn only_an_administrator_with_a_sandbox_can_name_one_that_exists() {
    let with = json!({"credentials": ["forge"]});
    let scopes: Vec<Scope> = Scope::ALL.iter().copied().filter(|s| *s != Scope::Administer).collect();
    let h = harness(vec![], true, scopes, true);
    let e = h.create(with.clone()).await.unwrap_err();
    assert!(e.message.contains("administer"), "{}", e.message);
    h.create(json!({})).await.unwrap();

    let h = harness(vec![], true, Scope::ALL.to_vec(), false);
    let e = h.create(with.clone()).await.unwrap_err();
    assert!(e.message.contains("sandbox"), "{}", e.message);

    let h = plain(vec![], true);
    let e = h.create(json!({"credentials": ["other"]})).await.unwrap_err();
    assert!(e.message.contains("no credential named"), "{}", e.message);
    h.create(with).await.unwrap();
}

/// AON-8: an agent has credentials of its own, which can be changed later, like what it is for. The model gets that in place of
/// what it was told before.
#[tokio::test]
async fn an_agent_gets_and_loses_credentials_of_its_own() {
    let mut h = plain(vec![shell("true"), Message::assistant_text("a"), shell("true"), Message::assistant_text("b"), shell("true"), Message::assistant_text("c")], false);
    let ws = h.dir.path().join("ws");
    let call = |m: &'static str, p: Value| h.engine.handle(&h.client, m, p);
    let made = call("agent/create", json!({"name": "baker", "description": "bread", "session": {"workspace": ws, "mode": "dangerous", "confirm_dangerous": true, "acknowledge_no_sandbox": true, "system_prompt": "Rye only."}})).await.unwrap();
    let id = made["session_id"].as_str().unwrap().to_string();
    call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
    let mut limited = h.client.clone();
    limited.scopes.retain(|s| *s != Scope::Administer);
    let with = json!({"name": "baker", "credentials": ["forge"]});
    assert!(h.engine.handle(&limited, "agent/update", with.clone()).await.unwrap_err().message.contains("administer"));
    assert!(call("agent/update", json!({"name": "baker", "credentials": ["other"]})).await.unwrap_err().message.contains("no credential named"));
    assert!(h.start(&id).await.is_none());
    h.finish(&id, &[]).await;

    let call = |m: &'static str, p: Value| h.engine.handle(&h.client, m, p);
    let now = call("agent/update", with).await.unwrap();
    assert_eq!((&now["spec"]["session"]["credentials"], &now["spec"]["description"], &now["session_id"]), (&json!(["forge"]), &json!("bread"), &json!(id)));
    let last = h.engine.handle(&h.client, "events/read", json!({"session_id": id, "from_seq": 1})).await.unwrap()["events"].as_array().unwrap().len();
    h.call("events/subscribe", json!({"session_id": id, "from_seq": last + 1})).await.unwrap();
    assert!(h.start(&id).await.is_some());
    h.finish(&id, &[]).await;

    let call = |m: &'static str, p: Value| h.engine.handle(&h.client, m, p);
    call("agent/update", json!({"name": "baker", "credentials": [], "description": "cakes", "instructions": ""})).await.unwrap();
    let last = h.engine.handle(&h.client, "events/read", json!({"session_id": id, "from_seq": 1})).await.unwrap()["events"].as_array().unwrap().len();
    h.call("events/subscribe", json!({"session_id": id, "from_seq": last + 1})).await.unwrap();
    assert!(h.start(&id).await.is_none());
    let events = h.finish(&id, &[]).await;
    assert!(!events.is_empty());
    let seen = h.model.1.lock().unwrap().iter().map(|r| r.system.clone()).collect::<Vec<_>>();
    assert!(seen[0].contains("bread") && seen[0].contains("Rye only.") && !seen[0].contains("forge"));
    assert!(seen[2].contains("bread") && seen[2].contains("Rye only.") && seen[2].contains("forge"));
    let last = seen.last().unwrap();
    assert!(last.contains("cakes") && !last.contains("bread") && !last.contains("Rye") && !last.contains("forge"), "{last}");

    // CLD-24: back to a version, which is a new one. It does not give a credential back to somebody who may not hand it out.
    let call = |m: &'static str, p: Value| h.engine.handle(&h.client, m, p);
    let versions = call("agent/versions", json!({"name": "baker"})).await.unwrap()["versions"].as_array().unwrap().iter().map(|v| (v["version"].as_u64().unwrap(), v["description"] == "bread", v["credentials"] == json!(["forge"]))).collect::<Vec<_>>();
    assert_eq!(versions, [(1, true, false), (2, true, true), (3, false, false)]);
    let back = json!({"name": "baker", "version": 2});
    assert!(h.engine.handle(&limited, "agent/update", back.clone()).await.unwrap_err().message.contains("administer"));
    let now = call("agent/update", json!({"name": "baker", "version": 2, "credentials": []})).await.unwrap();
    assert_eq!((&now["spec"]["description"], &now["spec"]["session"]["system_prompt"], now["spec"]["session"].get("credentials")), (&json!("bread"), &json!("Rye only."), None));
    assert_eq!(call("agent/update", back).await.unwrap()["spec"]["session"]["credentials"], json!(["forge"]));
    assert_eq!(call("agent/versions", json!({"name": "baker"})).await.unwrap()["versions"].as_array().unwrap().len(), 5);
    assert!(call("agent/update", json!({"name": "baker", "version": 9})).await.unwrap_err().message.contains("no version 9"));

    let all = h.engine.handle(&h.client, "events/read", json!({"session_id": id, "from_seq": 1, "limit": 500})).await.unwrap().to_string();
    assert!(all.contains("credentials: forge") && all.contains("credentials: none"), "who changed what is in the log");
}

#[tokio::test]
async fn a_session_that_names_none_gets_none() {
    let mut h = plain(vec![shell("true")], false);
    let id = h.create(json!({})).await.unwrap();
    assert!(h.start(&id).await.is_none());
    h.finish(&id, &[]).await;
    assert!(!h.model.1.lock().unwrap()[0].system.contains("forge"));
}

#[tokio::test]
async fn the_first_use_asks_and_each_use_is_recorded_without_the_value() {
    let mut h = plain(vec![shell(&pause(1)), shell(&pause(1))], true);
    let id = h.create(json!({"credentials": ["forge"]})).await.unwrap();
    let gate = h.start(&id).await.unwrap();
    // Two at once: one question. As from the proxy, on another runtime.
    let ask = |g: Arc<dyn CredentialGate>| std::thread::spawn(move || tokio::runtime::Runtime::new().unwrap().block_on(g.open("id1", a_use())).map(|v| v.header));
    let uses = [ask(gate.clone()), ask(gate)];
    let second = async {
        let g = tokio::time::timeout(Duration::from_secs(10), h.gates.recv()).await.unwrap().unwrap().unwrap();
        g.open("id1", a_use()).await.map(|_| ())
    };
    // Answer the first question by hand, then let the second command use it without one.
    let mut events = vec![];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), h.rx.recv()).await.expect("nobody was asked").unwrap();
        let Ok(n) = serde_json::from_value::<EventNotification>(n.params) else { continue };
        let asked = match &n.event.kind {
            EventKind::ApprovalRequested { request_id, tool, summary, input, .. } => {
                assert_eq!((tool.as_str(), input["credential"].as_str()), ("credential", Some("forge")));
                assert!(summary.contains("GET https://api.example.com/x/") && !summary.contains(VALUE), "{summary}");
                // After a crash the call must not look as if it still waited to run.
                assert!(n.event.call_id.is_none());
                Some(request_id.clone())
            }
            _ => None,
        };
        events.push(n.event);
        if let Some(r) = asked {
            h.engine.handle(&h.client, "approval/respond", json!({"session_id": id, "request_id": r, "decision": "allow_session"})).await.unwrap();
            break;
        }
    }
    second.await.unwrap();
    for u in uses {
        assert_eq!(u.join().unwrap().unwrap(), format!("Bearer {VALUE}"));
    }
    events.extend(h.finish(&id, &[]).await);
    // On a busy machine a use can come after the command it began in has ended.
    while count(&events, "credential.used") < 3 {
        events.push(h.next(&id).await);
    }
    assert_eq!((count(&events, "approval.requested"), count(&events, "credential.used")), (1, 3));
    let all = serde_json::to_string(&events).unwrap();
    assert!(all.contains("\"forge\"") && !all.contains(VALUE), "{all}");
    let system = &h.model.1.lock().unwrap()[0].system;
    assert!(system.contains("https://api.example.com/") && !system.contains(VALUE), "{system}");
}

#[tokio::test]
async fn a_refusal_holds_for_the_command_and_the_next_one_asks_again() {
    let mut h = plain(vec![shell(&pause(1)), shell(&pause(1))], true);
    let id = h.create(json!({"credentials": ["forge"]})).await.unwrap();
    let gate = h.start(&id).await.unwrap();
    let first = tokio::spawn(async move { [gate.open("id1", a_use()).await.err().unwrap(), gate.open("id1", a_use()).await.err().unwrap()] });
    // Once: not for the next command.
    let mut gates = std::mem::replace(&mut h.gates, mpsc::unbounded_channel().1);
    let second = tokio::spawn(async move { gates.recv().await.unwrap().unwrap().open("id1", a_use()).await.is_ok() });
    let events = h.finish(&id, &["reject", "allow_once"]).await;
    let why = "the credential forge was not allowed: rejected by the user: use the other one";
    assert_eq!(first.await.unwrap(), [why, why]);
    assert!(second.await.unwrap());
    assert_eq!((count(&events, "approval.requested"), count(&events, "credential.used")), (2, 1));
}

#[tokio::test]
async fn time_spent_asking_is_not_the_commands() {
    let mut h = harness(vec![shell(&format!("{} && echo made it", pause(3)))], true, Scope::ALL.to_vec(), true);
    let id = h.create(json!({"credentials": ["forge"]})).await.unwrap();
    let gate = h.start(&id).await.unwrap();
    let used = tokio::spawn(async move { gate.open("id1", a_use()).await.is_ok() });
    let request = loop {
        if let EventKind::ApprovalRequested { request_id, .. } = h.next(&id).await.kind {
            break request_id;
        }
    };
    tokio::time::sleep(Duration::from_millis(2500)).await;
    h.call("approval/respond", json!({"session_id": id, "request_id": request, "decision": "allow_once"})).await.unwrap();
    let all = serde_json::to_string(&h.finish(&id, &[]).await).unwrap();
    assert!(used.await.unwrap() && all.contains("made it") && !all.contains("timed out"), "{all}");
}

#[tokio::test]
async fn removing_one_ends_its_use_and_a_new_one_of_that_name_is_another() {
    let mut h = plain(vec![shell(&pause(1))], false);
    let id = h.create(json!({"credentials": ["forge"]})).await.unwrap();
    let gate = h.start(&id).await.unwrap();
    assert!(gate.open("id1", a_use()).await.is_ok());
    let old = h.store.0.lock().unwrap().remove("forge").unwrap();
    assert!(gate.open("id1", a_use()).await.is_err());
    h.store.0.lock().unwrap().insert("forge".into(), CredentialRule { id: "id2".into(), ..old });
    assert!(gate.open("id1", a_use()).await.is_err() && gate.open("id2", a_use()).await.is_err());
    h.finish(&id, &[]).await;
}

#[tokio::test]
async fn copies_of_a_session_and_agents_it_starts_get_none() {
    let task = Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: "a1".into(), name: "core.agent".into(), input: json!({"task": "run true"}) }] };
    // The subagent's command is the first to run.
    let mut h = plain(vec![task, shell("true"), Message::assistant_text("child done"), Message::assistant_text("done"), shell("true")], false);
    let id = h.create(json!({"credentials": ["forge"]})).await.unwrap();
    assert!(h.start(&id).await.is_none(), "a subagent got its parent's credential");
    h.finish(&id, &[]).await;
    let fork = h.call("session/fork", json!({"session_id": id})).await.unwrap()["session_id"].as_str().unwrap().to_string();
    assert!(h.start(&fork).await.is_none(), "a fork got the credential");
}
