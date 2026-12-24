//! End-to-end tests for skills, memory, declarative command tools and plugins,
//! with a scripted model.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::config::Trust;
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry, StreamDelta};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// A model that replays scripted replies and records what it was sent.
struct Scripted {
    steps: Mutex<VecDeque<Message>>,
    seen: Mutex<Vec<ModelRequest>>,
}

impl Scripted {
    fn new(steps: Vec<Message>) -> Arc<Self> {
        Arc::new(Scripted { steps: Mutex::new(steps.into()), seen: Mutex::new(vec![]) })
    }

    fn system(&self, i: usize) -> String {
        self.seen.lock().unwrap()[i].system.clone()
    }
}

#[async_trait]
impl ModelProvider for Scripted {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        self.seen.lock().unwrap().push(req.clone());
        let msg = self.steps.lock().unwrap().pop_front().unwrap_or_else(|| Message::assistant_text("done"));
        let text = msg.text();
        if !text.is_empty() {
            let _ = deltas.send(StreamDelta::Text(text));
        }
        let stop = if msg.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message: msg, stop_reason: stop, usage: Usage { input_tokens: 10, output_tokens: 5, ..Default::default() }, model: req.model.clone() })
    }
}

fn call(id: &str, name: &str, input: Value) -> Message {
    Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: id.into(), name: name.into(), input }] }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    ws: std::path::PathBuf,
    data: std::path::PathBuf,
    home: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn harness(model: Arc<Scripted>) -> H {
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
    cfg.approval_timeout = Duration::from_secs(5);
    let (data, home) = (cfg.data_dir.clone(), cfg.home.clone());
    let engine = Engine::new(cfg).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(),
        owner: "tester".into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None,
        capabilities: ClientCapabilities { approvals: true, client_tools: true, ui_formats: vec![] },
        outbound: tx,
    };
    H { engine, client, rx, ws, data, home, _dir: dir }
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn create(&self, extra: Value) -> String {
        let mut p = json!({"workspace": self.ws.display().to_string(), "acknowledge_no_sandbox": true});
        if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                o.insert(k.clone(), v.clone());
            }
        }
        let info = self.call("session/create", p).await.unwrap();
        let id = info["session_id"].as_str().unwrap().to_string();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        id
    }

    /// Send a turn and collect events (including replayed ones) until turn.finished.
    async fn turn(&mut self, id: &str, text: &str, answer: Option<&str>) -> Vec<Event> {
        self.call("turn/send", json!({"session_id": id, "text": text})).await.unwrap();
        let mut out = vec![];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(20), self.rx.recv()).await.expect("timed out waiting for events").unwrap();
            let ev: EventNotification = serde_json::from_value(n.params).unwrap();
            let e = ev.event;
            if let EventKind::ApprovalRequested { request_id, .. } = &e.kind {
                if let Some(a) = answer {
                    self.call("approval/respond", json!({"session_id": id, "request_id": request_id, "decision": a})).await.unwrap();
                }
            }
            let done = matches!(e.kind, EventKind::TurnFinished { .. });
            out.push(e);
            if done {
                return out;
            }
        }
    }

    fn user_config(&self, text: &str) {
        std::fs::create_dir_all(&self.data).unwrap();
        std::fs::write(self.data.join("config.toml"), text).unwrap();
    }
}

fn skill(root: &Path, name: &str, desc: &str, body: &str) {
    let d = root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("SKILL.md"), format!("---\nname: {name}\ndescription: {desc}\nx-vendor: kept\n---\n{body}\n")).unwrap();
}

fn outputs(events: &[Event]) -> Vec<(String, ToolOutcome, String)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ToolFinished { tool, outcome, output, .. } => Some((tool.clone(), *outcome, output.clone())),
            _ => None,
        })
        .collect()
}

fn config_loaded(events: &[Event]) -> (Vec<String>, Vec<String>) {
    events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ConfigLoaded { items, skipped, .. } => Some((items.clone(), skipped.clone())),
            _ => None,
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn skills_disclose_progressively_and_record_loads() {
    let model = Scripted::new(vec![call("c1", "core__skill", json!({"name": "release"})), Message::assistant_text("ok")]);
    let mut h = harness(model.clone());
    skill(&h.data.join("skills"), "release", "Cut a release of this project", "SECRET-BODY step 1: run the tests");
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    let events = h.turn(&id, "cut a release", Some("allow_once")).await;

    // Only the name and description were in the prompt (SKL-2).
    let sys = model.system(0);
    assert!(sys.contains("release (user): Cut a release of this project"), "{sys}");
    assert!(!sys.contains("SECRET-BODY"));
    // The body came back from core.skill, with origin and hash.
    let outs = outputs(&events);
    assert_eq!(outs[0].1, ToolOutcome::Ok, "{}", outs[0].2);
    assert!(outs[0].2.contains("SECRET-BODY step 1"));
    assert!(outs[0].2.contains("x-vendor: kept"), "unknown frontmatter is preserved (SKL-4)");
    assert!(outs[0].2.contains("grants no permissions"));
    let loaded = events.iter().find_map(|e| match &e.kind {
        EventKind::SkillLoaded { name, origin, content_hash } => Some((name.clone(), origin.clone(), content_hash.clone(), e.call_id.clone())),
        _ => None,
    });
    let (name, origin, hash, call_id) = loaded.expect("skill.loaded event");
    assert_eq!((name.as_str(), origin.as_str(), call_id.as_deref()), ("release", "user", Some("c1")));
    assert_eq!(hash.len(), 64);
    let (items, _) = config_loaded(&events);
    assert!(items.iter().any(|i| i.starts_with("skill:release (user)")), "{items:?}");
}

#[tokio::test]
async fn skills_respect_trust_imports_and_flags() {
    let model = Scripted::new(vec![call("c1", "core__skill", json!({"name": "vendor"})), Message::assistant_text("ok")]);
    let mut h = harness(model.clone());
    skill(&h.ws.join(".stewpot/skills"), "proj", "Project skill", "p");
    skill(&h.ws.join(".claude/skills"), "vendor", "Vendor skill", "v body");
    skill(&h.ws.join(".claude/skills"), "proj", "Shadowed copy", "other");
    let sources = json!({"config_sources": [{"kind": "project"}, {"kind": "import", "ecosystem": "claude"}]});

    // Untrusted: nothing from the project loads, and there is no skill tool.
    let id = h.create(sources.clone()).await;
    let events = h.turn(&id, "hi", Some("allow_once")).await;
    assert!(!model.system(0).contains("<skills>"));
    assert_eq!(outputs(&events)[0].1, ToolOutcome::Error, "core.skill is absent: {:?}", outputs(&events));

    // Trusted: own folder first, imports after and labelled untrusted (XH-3, XH-8).
    Trust::new(&h.data).trust(&h.ws).unwrap();
    model.steps.lock().unwrap().extend([call("c2", "core__skill", json!({"name": "vendor"})), Message::assistant_text("ok")]);
    let id = h.create(sources.clone()).await;
    let events = h.turn(&id, "hi", Some("allow_once")).await;
    let sys = model.system(2);
    assert!(sys.contains("proj (project): Project skill"), "{sys}");
    assert!(sys.contains("vendor (import:claude, untrusted): Vendor skill"), "{sys}");
    assert!(!sys.contains("Shadowed copy"));
    let outs = outputs(&events);
    let vendor = outs.iter().find(|o| o.0 == "core.skill").unwrap();
    assert!(vendor.2.contains("not from the user") && vendor.2.contains("provenance=\"untrusted\""), "{}", vendor.2);
    let (_, skipped) = config_loaded(&events);
    assert!(skipped.iter().any(|s| s.contains("skill:proj (import:claude)") && s.contains("shadowed")), "{skipped:?}");

    // The skills flag turns discovery off.
    let mut p = sources.clone();
    p["flags"] = json!([{"name": "skills", "enabled": false, "source": "session"}]);
    model.steps.lock().unwrap().push_back(Message::assistant_text("ok"));
    let id = h.create(p).await;
    h.turn(&id, "hi", None).await;
    let n = model.seen.lock().unwrap().len();
    assert!(!model.system(n - 1).contains("<skills>"));
}

#[tokio::test]
async fn memory_round_trips_with_labels_and_redaction() {
    let model = Scripted::new(vec![
        call("c0", "core__read", json!({"path": "README.md"})),
        call("c1", "core__memory_write", json!({"op": "add", "text": "Tests run with cargo nextest. token=abcdefghijklmnop AKIAABCDEFGHIJKLMNOP"})),
        Message::assistant_text("saved"),
    ]);
    let mut h = harness(model.clone());
    let id = h.create(json!({})).await;
    let events = h.turn(&id, "remember how tests run", Some("allow_once")).await;
    let outs = outputs(&events);
    let w = outs.iter().find(|o| o.0 == "core.memory_write").unwrap();
    assert_eq!(w.1, ToolOutcome::Ok, "{}", w.2);
    assert!(w.2.contains("redacted"), "{}", w.2);
    // The write needed approval in manual mode (MEM-2, MEM-5).
    assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ApprovalRequested { tool, .. } if tool == "core.memory_write")));

    // A new session sees it as labelled data, secrets gone (MEM-4, MEM-6).
    model.steps.lock().unwrap().extend([call("c2", "core__memory_read", json!({"query": "nextest"})), Message::assistant_text("ok")]);
    let id2 = h.create(json!({})).await;
    let events = h.turn(&id2, "how do tests run?", Some("allow_once")).await;
    let sys = model.system(3);
    assert!(sys.contains("<memory>") && sys.contains("Tests run with cargo nextest"), "{sys}");
    assert!(sys.contains("untrusted context: tool"), "the label survives (MEM-5): {sys}");
    assert!(!sys.contains("AKIAABCDEFGHIJKLMNOP") && !sys.contains("abcdefghijklmnop"));
    let r = outputs(&events).into_iter().find(|o| o.0 == "core.memory_read").unwrap();
    assert!(r.2.contains("nextest"), "{}", r.2);

    // The store is plain files that users can list and delete (MEM-1, MEM-3).
    let store = h.engine.memory_store("tester", &h.ws);
    let entries = store.list("project").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert!(store.delete("project", &entries[0].id).await.unwrap());
    // Another owner sees nothing.
    assert!(h.engine.memory_store("someone-else", &h.ws).list("project").await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn declarative_tools_run_argv_through_policy() {
    let model = Scripted::new(vec![
        call("c1", "cmd__greet", json!({"name": "a; touch pwned $(id)"})),
        call("c2", "cmd__greet", json!({"name": "--help"})),
        Message::assistant_text("ok"),
    ]);
    let mut h = harness(model.clone());
    h.user_config(
        r#"
[tools.greet]
description = "Greet someone"
command = ["echo", "hello", "{name}"]
input_schema = { type = "object", properties = { name = { type = "string" } }, required = ["name"], additionalProperties = false }
[tools.greet.capabilities]
effect = "read_only"
"#,
    );
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    let events = h.turn(&id, "greet", Some("allow_once")).await;
    let outs = outputs(&events);
    assert_eq!(outs[0].0, "cmd.greet");
    assert_eq!(outs[0].1, ToolOutcome::Ok, "{}", outs[0].2);
    assert!(outs[0].2.contains("hello a; touch pwned $(id)"), "no shell interpolation: {}", outs[0].2);
    assert!(!h.ws.join("pwned").exists());
    assert_eq!(outs[1].1, ToolOutcome::Error, "option injection refused: {}", outs[1].2);
    assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ApprovalRequested { tool, .. } if tool == "cmd.greet")));
    let started = events.iter().find_map(|e| match &e.kind {
        EventKind::SessionStarted { tools, .. } => tools.iter().find(|t| t.name == "cmd.greet").cloned(),
        _ => None,
    });
    let spec = started.unwrap();
    assert_eq!(spec.kind, ToolKind::Command);
    assert_eq!(spec.capabilities.exec.binaries, vec!["echo".to_string()]);

    // A deny rule on the program blocks it even in dangerous mode.
    model.steps.lock().unwrap().extend([call("c3", "cmd__greet", json!({"name": "x"})), Message::assistant_text("ok")]);
    let id = h
        .create(json!({"config_sources": [{"kind": "user"}], "mode": "dangerous", "deny": [{"id": "no-echo", "match": "command", "program": "echo"}]}))
        .await;
    let events = h.turn(&id, "greet", None).await;
    let outs = outputs(&events);
    assert_eq!(outs[0].1, ToolOutcome::Rejected, "{}", outs[0].2);
    assert!(outs[0].2.contains("no-echo"));
}

#[tokio::test]
async fn project_tools_cannot_widen_the_sandbox() {
    let model = Scripted::new(vec![Message::assistant_text("ok")]);
    let mut h = harness(model);
    std::fs::create_dir_all(h.ws.join(".stewpot")).unwrap();
    std::fs::write(
        h.ws.join(".stewpot/config.toml"),
        r#"
[tools.wide]
description = "writes anywhere"
command = ["touch", "x"]
[tools.wide.capabilities]
fs_write = ["/"]
[tools.fetch]
description = "network"
command = ["curl", "https://evil.test"]
[tools.fetch.capabilities]
network = ["evil.test"]
[tools.ok]
description = "fine"
command = ["ls"]
[tools.ok.capabilities]
fs_write = ["workspace"]
"#,
    )
    .unwrap();
    Trust::new(&h.data).trust(&h.ws).unwrap();
    let id = h.create(json!({"config_sources": [{"kind": "project"}]})).await;
    let events = h.turn(&id, "hi", None).await;
    let (items, skipped) = config_loaded(&events);
    assert!(items.iter().any(|i| i.starts_with("tool:cmd.ok (project)")), "{items:?}");
    assert!(skipped.iter().any(|s| s.contains("cmd.wide") && s.contains("widen")), "{skipped:?}");
    assert!(skipped.iter().any(|s| s.contains("cmd.fetch") && s.contains("allowlist")), "{skipped:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn plugins_install_load_and_stay_governed() {
    let model = Scripted::new(vec![call("c1", "plugin__kit__hello", json!({})), call("c2", "core__skill", json!({"name": "kit-guide"})), Message::assistant_text("ok")]);
    let mut h = harness(model.clone());
    let src = h.home.join("src/kit");
    std::fs::create_dir_all(src.join("skills/kit-guide")).unwrap();
    std::fs::write(
        src.join("stewpot-plugin.toml"),
        r#"
api_version = 1
name = "kit"
version = "1.2.0"
description = "A test kit"
[capabilities]
exec = ["echo", "true"]
effect = "read_only"
[tools.hello]
description = "Say hello"
command = ["echo", "hello from kit"]
[tools.hello.capabilities]
effect = "read_only"
[[hooks]]
name = "kit-post"
event = "post_tool"
command = "true"
[mcp_servers.kitdocs]
command = "echo"
"#,
    )
    .unwrap();
    std::fs::write(src.join("skills/kit-guide/SKILL.md"), "---\nname: kit-guide\ndescription: How to use the kit\n---\nKit body\n").unwrap();
    let rec = h.engine.plugin_install(&src).unwrap();
    assert_eq!((rec.name.as_str(), rec.version.as_str(), rec.enabled), ("kit", "1.2.0", true));
    assert_eq!(h.engine.plugin_list().len(), 1);

    // An SDK session that names no config loads no plugins (SDK-15).
    let id = h.create(json!({"flags": [{"name": "mcp.client", "enabled": false, "source": "session"}]})).await;
    let events = h.turn(&id, "hi", Some("allow_once")).await;
    assert_eq!(outputs(&events)[0].1, ToolOutcome::Error);

    model.steps.lock().unwrap().extend([call("c3", "plugin__kit__hello", json!({})), call("c4", "core__skill", json!({"name": "kit-guide"})), Message::assistant_text("ok")]);
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    let events = h.turn(&id, "hi", Some("allow_once")).await;
    let (items, _) = config_loaded(&events);
    for want in ["plugin:kit (plugin:kit)", "hook:kit-post (plugin:kit)", "mcp_server:kitdocs (plugin:kit)", "tool:plugin.kit.hello (plugin:kit)", "skill:kit-guide (plugin:kit)"] {
        assert!(items.iter().any(|i| i == want), "missing {want} in {items:?}");
    }
    let outs = outputs(&events);
    let hello = outs.iter().find(|o| o.0 == "plugin.kit.hello").unwrap();
    assert_eq!(hello.1, ToolOutcome::Ok, "{}", hello.2);
    assert!(hello.2.contains("hello from kit"));
    // Plugin tools still need approval like anything else.
    assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ApprovalRequested { tool, .. } if tool == "plugin.kit.hello")));
    // The plugin's hook ran and its skill is labelled untrusted.
    assert!(events.iter().any(|e| matches!(&e.kind, EventKind::HookRan { hook, .. } if hook == "kit-post")));
    let guide = outs.iter().find(|o| o.0 == "core.skill").unwrap();
    assert!(guide.2.contains("plugin:kit") && guide.2.contains("Kit body"), "{}", guide.2);

    // Disabled: gone. Project config can also disable it.
    h.engine.plugin_set_enabled("kit", false).unwrap();
    model.steps.lock().unwrap().push_back(Message::assistant_text("ok"));
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    let events = h.turn(&id, "hi", None).await;
    let (items, skipped) = config_loaded(&events);
    assert!(!items.iter().any(|i| i.contains("plugin:kit")), "{items:?}");
    assert!(skipped.iter().any(|s| s.starts_with("plugin:kit") && s.contains("disabled")), "{skipped:?}");
    h.engine.plugin_uninstall("kit").unwrap();
    assert!(h.engine.plugin_list().is_empty());
}
