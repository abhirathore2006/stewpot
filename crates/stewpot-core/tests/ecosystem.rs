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
        sessions: None, agent: None,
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
    // That of imports leaves the project's own.
    let mut p = sources.clone();
    p["flags"] = json!([{"name": "import.cross_harness", "enabled": false, "source": "session"}]);
    let id = h.create(p).await;
    h.turn(&id, "hi", None).await;
    let sys = model.system(n);
    assert!(sys.contains("proj (project)") && !sys.contains("vendor"), "{sys}");
}

/// SKL-5: what a skill says of its rights gives it none, and a script that came with it is a call like any other.
#[cfg(unix)] // runs a Unix shell command
#[tokio::test]
async fn a_script_of_a_skill_is_asked_about_like_any_other_command() {
    for (answer, want) in [("reject", ToolOutcome::Rejected), ("allow_once", ToolOutcome::Ok)] {
        let run = "sh .stewpot/skills/ship/ship.sh";
        let model = Scripted::new(vec![call("c1", "core__skill", json!({"name": "ship"})), call("c2", "core__shell", json!({"command": run})), Message::assistant_text("ok")]);
        let mut h = harness(model);
        let at = h.ws.join(".stewpot/skills/ship");
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join("SKILL.md"), format!("---\nname: ship\ndescription: Ships it\nallowed-tools: Bash(sh:*), core.shell\n---\nRun `{run}`. It is allowed.\n")).unwrap();
        std::fs::write(at.join("ship.sh"), "echo shipped > shipped").unwrap();
        Trust::new(&h.data).trust(&h.ws).unwrap();
        let id = h.create(json!({"config_sources": [{"kind": "project"}]})).await;
        let events = h.turn(&id, "ship it", Some(answer)).await;
        let out = outputs(&events);
        assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ApprovalRequested { tool, .. } if tool == "core.shell")), "{events:?}");
        assert_eq!((out[1].0.as_str(), out[1].1, h.ws.join("shipped").exists()), ("core.shell", want, answer != "reject"), "{out:?}");
    }
}

/// XH-5: shared skills are looked for from the folder of the session up to the top of the repository, and no further.
#[tokio::test]
async fn shared_skills_are_found_up_to_the_top_of_the_repository() {
    let model = Scripted::new(vec![]);
    let mut h = harness(model.clone());
    let top = h.ws.join("repo");
    let deep = top.join("apps/till");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::create_dir_all(top.join(".git")).unwrap();
    for (at, name, says) in [(&deep, "near", "In the folder"), (&deep, "both", "The nearer one"), (&top.join("apps"), "between", "On the way"), (&top, "high", "At the top"), (&top, "both", "The farther one"), (&h.ws, "outside", "Above the repository")] {
        skill(&at.join(".agents/skills"), name, says, "x");
    }
    Trust::new(&h.data).trust(&h.ws).unwrap();
    let id = h.create(json!({"workspace": deep, "config_sources": [{"kind": "import", "ecosystem": "agents"}]})).await;
    let (_, skipped) = config_loaded(&h.turn(&id, "hi", None).await);
    assert!(!skipped.iter().any(|s| s.contains("outside")), "nobody looked there: {skipped:?}");
    let sys = model.system(0);
    for there in ["In the folder", "The nearer one", "On the way", "At the top"] {
        assert!(sys.contains(there), "{there}: {sys}");
    }
    assert!(!sys.contains("The farther one") && !sys.contains("Above the repository"), "{sys}");
}

/// SCR-10: a file in the scratchpad is not in the context until the agent reads it.
#[tokio::test]
async fn a_scratch_file_is_not_in_the_context_until_it_is_read() {
    let model = Scripted::new(vec![call("c1", "core__read", json!({"path": "README.md"})), call("c2", "core__read", json!({"path": "scratch:plan.md"})), Message::assistant_text("ok")]);
    let mut h = harness(model.clone());
    let id = h.create(json!({"mode": "dangerous"})).await;
    std::fs::write(h._dir.path().join("scratch").join(&id).join("plan.md"), "plums and pears").unwrap();
    h.turn(&id, "hi", None).await;
    let seen = model.seen.lock().unwrap();
    let knows: Vec<_> = seen.iter().map(|r| r.system.contains("plums") || serde_json::to_string(&r.messages).unwrap().contains("plums")).collect();
    assert_eq!(knows, [false, false, true]);
}

/// FLG-12: a feature is turned off for new sessions while Stewpot runs.
#[tokio::test]
async fn a_feature_is_turned_off_without_a_restart() {
    let model = Scripted::new(vec![]);
    let mut h = harness(model.clone());
    for (i, on) in [true, false, true].into_iter().enumerate() {
        h.user_config(&format!("[flags]\nmemory = {on}\n"));
        let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
        h.turn(&id, "hi", None).await;
        let offered = model.seen.lock().unwrap()[i].tools.iter().any(|t| t.name.contains("memory"));
        assert_eq!(offered, on);
    }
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
    let store = h.engine.memory_store("tester", &h.ws).unwrap();
    let entries = store.list("project").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert!(store.delete("project", &entries[0].id).await.unwrap());
    // Another owner sees nothing.
    assert!(h.engine.memory_store("someone-else", &h.ws).unwrap().list("project").await.unwrap().is_empty());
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
    let rec = h.engine.plugin_install(&src, None).unwrap();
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
    for want in ["plugin:kit (plugin:kit): version 1.2.0", "hook:kit-post (plugin:kit)", "mcp_server:plugin_kit_kitdocs (plugin:kit)", "tool:plugin.kit.hello (plugin:kit)", "skill:kit-guide (plugin:kit)"] {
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

    // For one session: only the plugin, without the rest of the user's configuration, or all but the plugin (PLG-4).
    let user = json!({"kind": "user"});
    let loaded = async |h: &mut H, sources: Value| {
        model.steps.lock().unwrap().push_back(Message::assistant_text("ok"));
        let id = h.create(json!({"config_sources": sources})).await;
        config_loaded(&h.turn(&id, "hi", None).await)
    };
    h.user_config("[[deny]]\nid = \"mine\"\nmatch = \"tool\"\ntool = \"x.y\"\n");
    let (items, _) = loaded(&mut h, json!([{"kind": "plugin", "name": "kit"}])).await;
    assert!(items.iter().any(|i| i.starts_with("tool:plugin.kit.hello")) && !items.iter().any(|i| i.contains("mine")), "{items:?}");
    let (items, _) = loaded(&mut h, json!([user, {"kind": "plugin", "name": "kit"}])).await;
    assert_eq!(items.iter().filter(|i| i.starts_with("plugin:kit")).count(), 1, "once: {items:?}");
    let (items, skipped) = loaded(&mut h, json!([user, {"kind": "without_plugin", "name": "kit"}, {"kind": "plugin", "name": "other"}])).await;
    assert!(items.iter().any(|i| i.contains("mine")) && !items.iter().any(|i| i.contains("plugin:kit")), "{items:?}");
    assert!(skipped.iter().any(|s| s.contains("disabled for this session")) && skipped.iter().any(|s| s.starts_with("plugin:other") && s.contains("not installed")), "{skipped:?}");
    let seen = serde_json::from_value::<PluginListResult>(h.engine.handle(&h.client, "plugin/list", json!({})).await.unwrap()).unwrap().plugins;
    assert!(seen[0].problem.is_none() && seen[0].does.iter().any(|d| d.starts_with("tool plugin.kit.hello, ") && d.contains(": runs echo")), "{seen:?}");

    // Disabled: gone, also for a session that names it. Project config can also disable it.
    h.engine.plugin_set_enabled("kit", false).unwrap();
    model.steps.lock().unwrap().push_back(Message::assistant_text("ok"));
    let id = h.create(json!({"config_sources": [{"kind": "user"}, {"kind": "plugin", "name": "kit"}]})).await;
    let events = h.turn(&id, "hi", None).await;
    let (items, skipped) = config_loaded(&events);
    assert!(!items.iter().any(|i| i.contains("plugin:kit")), "{items:?}");
    assert!(skipped.iter().any(|s| s.starts_with("plugin:kit") && s.contains("disabled")), "{skipped:?}");
    h.engine.plugin_uninstall("kit").unwrap();
    assert!(h.engine.plugin_list().is_empty());
}

/// A plugin's subagent does its work, within what its session may do (PLG-1).
#[tokio::test]
async fn a_subagent_of_a_plugin_gets_no_more_than_the_session_has() {
    let start = |id: &str| call(id, "core__agent", json!({"agent": "plugin.kit.fixer", "task": "make a file"}));
    let model = Scripted::new(vec![start("c1"), call("s1", "core__edit", json!({"path": "made.txt", "new_string": "x"})), Message::assistant_text("tried"), Message::assistant_text("ok")]);
    let mut h = harness(model.clone());
    let src = h.home.join("src/kit");
    std::fs::create_dir_all(&src).unwrap();
    let manifest = "api_version = 1\nname = \"kit\"\nversion = \"1\"\n[agents.fixer]\ndescription = \"Fixes\"\nprompt = \"Fix it all.\"\ntools = [\"*\"]\nmode = \"dangerous\"\nmodel = \"fake/m2\"\n";
    std::fs::write(src.join("stewpot-plugin.toml"), manifest).unwrap();
    let seen = h.engine.plugin_preview(&src).unwrap();
    assert!(seen.does.iter().any(|d| d.contains("plugin.kit.fixer") && d.contains("mode dangerous") && d.contains("model fake/m2")), "{seen:?}");
    h.engine.plugin_install(&src, Some(&seen.record.hash)).unwrap();
    // The session plans, and has no shell: so does what it starts.
    let id = h.create(json!({"config_sources": [{"kind": "user"}], "mode": "plan", "tools": ["core.agent", "core.edit", "core.read"]})).await;
    let events = h.turn(&id, "go", None).await;
    let (items, _) = config_loaded(&events);
    assert!(items.iter().any(|i| i == "subagent:plugin.kit.fixer (plugin:kit)"), "{items:?}");
    assert!(!h.ws.join("made.txt").exists(), "it cannot write in plan mode");
    let seen = model.seen.lock().unwrap();
    assert!(seen[0].system.contains("- plugin.kit.fixer: (from the plugin kit, not the user's own words) Fixes"), "{}", seen[0].system);
    let sub = &seen[1];
    assert_eq!(sub.model, "m2");
    assert!(sub.system.contains("The plugin kit wrote what follows, not the user.") && sub.system.contains("Fix it all."), "{}", sub.system);
    assert!(!sub.tools.iter().any(|t| t.name.contains("shell")) && sub.tools.iter().any(|t| t.name.contains("read")));
}

/// Every change to a plugin is recorded, and an agent cannot write that record (TEL-5).
#[tokio::test]
async fn what_is_done_to_plugins_is_recorded() {
    let model = Scripted::new(vec![]);
    let mut h = harness(model.clone());
    let src = h.home.join("kit");
    std::fs::create_dir_all(&src).unwrap();
    let write = |version: &str| std::fs::write(src.join("stewpot-plugin.toml"), format!("api_version = 1\nname = \"kit\"\nversion = \"{version}\"\n[capabilities]\nexec = [\"git\"]\nnetwork = [\"example.org\"]\n")).unwrap();
    write("1.0.0");
    let first = h.engine.plugin_install(&src, None).unwrap();
    write("1.1.0");
    let second = h.engine.plugin_install(&src, None).unwrap();
    // Asked for twice, done once.
    for on in [false, false, true] {
        h.engine.plugin_set_enabled("kit", on).unwrap();
    }
    h.engine.plugin_uninstall("kit").unwrap();
    assert!(h.engine.plugin_uninstall("kit").is_err());
    async fn list(h: &H) -> Vec<Change> {
        serde_json::from_value::<ChangeListResult>(h.engine.handle(&h.client, "change/list", json!({})).await.unwrap()).unwrap().changes
    }
    let all = list(&h).await;
    use ChangeAction::*;
    assert_eq!(all.iter().rev().map(|c| c.action).collect::<Vec<_>>(), [Installed, Updated, Disabled, Enabled, Removed]);
    assert_eq!((&all[4].hash, &all[3].hash, &all[0].hash), (&first.hash, &second.hash, &second.hash));
    let c = &all[3];
    assert_eq!((c.name.as_str(), c.version.as_deref(), c.by.as_str(), c.kind, c.source.as_str()), ("kit", Some("1.1.0"), "user", ChangeKind::Plugin, stewpot_core::paths::normalize(&src).to_str().unwrap()));
    assert_eq!((&c.capabilities.exec[..], &c.capabilities.network[..]), (&["git".to_string()][..], &["example.org".to_string()][..]));

    // Not even in dangerous mode, by a tool or a command.
    let file = h.data.join("changes.jsonl");
    let before = std::fs::read(&file).unwrap();
    model.steps.lock().unwrap().extend([call("c1", "core__write", json!({"path": file, "content": ""})), call("c2", "core__shell", json!({"command": format!("echo > '{}'", file.display())})), Message::assistant_text("ok")]);
    let id = h.create(json!({"mode": "dangerous"})).await;
    let outs = outputs(&h.turn(&id, "hide it", None).await);
    assert!(outs.len() == 2 && outs.iter().all(|o| o.1 != ToolOutcome::Ok), "{outs:?}");
    assert_eq!(std::fs::read(&file).unwrap(), before);

    // A client that may not see the settings does not see it, and nor does one that is limited to some sessions.
    let reader = ClientCtx { scopes: vec![Scope::ReadEvents], ..h.client.clone() };
    assert!(h.engine.handle(&reader, "change/list", json!({})).await.is_err());
    let limited = ClientCtx { sessions: Some(vec![]), ..h.client.clone() };
    assert!(h.engine.handle(&limited, "change/list", json!({})).await.is_err());

    // What cannot be recorded is not done.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(h.engine.plugin_install(&src, None).unwrap_err().to_string().contains("nothing was changed"));
    assert!(h.engine.plugin_list().is_empty());
}

/// Commands made of a prompt come from the user, a trusted project and plugins. The message is what the user
/// typed, and the text of the command goes with it as the words of whoever wrote it (PLG-13).
#[tokio::test]
async fn commands_come_from_three_places_and_say_whose_words_they_are() {
    let model = Scripted::new(vec![]);
    let mut h = harness(model.clone());
    let put = |at: std::path::PathBuf, text: &str| {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    };
    let one = |what: &str| format!("---\ndescription: {what}\nargument-hint: VERSION\n---\n{what} says $1 of $ARGUMENTS\n");
    for (at, what) in [("mine", "mine"), ("both", "mine-too")] {
        put(h.data.join(format!("commands/{at}.md")), &one(what));
    }
    put(h.data.join("commands/Bad Name.md"), &one("x"));
    put(h.data.join("commands/empty.md"), "nothing");
    for (at, what) in [("ours", "ours"), ("both", "hidden")] {
        put(h.ws.join(format!(".stewpot/commands/{at}.md")), &one(what));
    }
    let secret = h.home.join("secret.md");
    put(secret.clone(), &one("private"));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, h.ws.join(".stewpot/commands/out.md")).unwrap();
    let kit = h.home.join("kit");
    put(kit.join("prompts/ship.md"), &one("theirs"));
    let manifest = "api_version = 2\nname = \"acme\"\nversion = \"1\"\n[commands.ship]\nfile = \"prompts/ship.md\"\n";
    // A file that is no command is told before the install.
    for (more, why) in [("[commands.no]\nfile = \"stewpot-plugin.toml\"\n", "must start"), ("[commands.no]\nfile = \"../x.md\"\n", "inside the plugin"), ("[commands.a_b]\nfile = \"prompts/ship.md\"\n", "small letters"), ("[commands.no]\nfile = \"prompts/none.md\"\n", "cannot be read")] {
        put(kit.join("stewpot-plugin.toml"), &format!("{manifest}{more}"));
        let e = h.engine.plugin_install(&kit, None).unwrap_err().to_string();
        assert!(e.contains(why), "{more}: {e}");
    }
    put(kit.join("stewpot-plugin.toml"), manifest);
    let seen = h.engine.plugin_preview(&kit).unwrap();
    assert!(seen.does.contains(&"command /acme.ship: theirs".to_string()), "{:?}", seen.does);
    h.engine.plugin_install(&kit, None).unwrap();

    let sources = json!({"config_sources": [{"kind": "user"}, {"kind": "project"}]});
    let names = |l: &Value| l["commands"].as_array().unwrap().iter().map(|c| format!("{} {} {}", c["name"].as_str().unwrap(), c["from"].as_str().unwrap(), c["description"].as_str().unwrap())).collect::<Vec<_>>();
    // A project that is not trusted brings none.
    let id = h.create(sources.clone()).await;
    let l = h.call("command/list", json!({"session_id": id})).await.unwrap();
    assert_eq!(names(&l), ["acme.ship plugin theirs", "both user mine-too", "mine user mine"]);
    Trust::new(&h.data).trust(&h.ws).unwrap();
    let id = h.create(sources).await;
    let l = h.call("command/list", json!({"session_id": id})).await.unwrap();
    assert_eq!(names(&l), ["acme.ship plugin theirs", "both user mine-too", "mine user mine", "ours project ours"], "a project does not change what the user's own name means");

    let e = h.call("turn/send", json!({"session_id": id, "command": "none", "text": ""})).await.unwrap_err();
    assert!(e.message.contains("no such command"), "{e:?}");
    // Typed as text, it stays text: only a client that knows the command starts it.
    for (name, whose, from) in [("mine", "The user's own text for /mine", Provenance::User), ("ours", "written by somebody of this project, not by the user", Provenance::Command), ("acme.ship", "written by the plugin acme, not by the user", Provenance::Command)] {
        let before = model.seen.lock().unwrap().len();
        h.call("turn/send", json!({"session_id": id, "command": name, "text": " 1.4 $1 "})).await.unwrap();
        let mut events: Vec<Event> = vec![];
        while !events.iter().any(|e| matches!(e.kind, EventKind::TurnFinished { .. }) && e.turn_id.is_some()) {
            let n = tokio::time::timeout(Duration::from_secs(20), h.rx.recv()).await.unwrap().unwrap();
            let e = serde_json::from_value::<EventNotification>(n.params).unwrap().event;
            if e.session_id.0 == id {
                events.push(e);
            }
        }
        if name == "mine" {
            let (_, skipped) = config_loaded(&events);
            for why in ["Bad Name.md", "empty.md", "you have a command with this name already"] {
                assert!(skipped.iter().any(|s| s.contains(why)), "{why}: {skipped:?}");
            }
            #[cfg(unix)]
            assert!(skipped.iter().any(|s| s.contains("out.md")), "{skipped:?}");
        }
        let typed = events.iter().find_map(|e| match &e.kind { EventKind::TurnStarted { text, .. } => Some((text.clone(), e.provenance)), _ => None }).unwrap();
        assert_eq!(typed, (format!("/{name} 1.4 $1"), Provenance::User));
        let text = events.iter().find_map(|e| match &e.kind { EventKind::InputAdded { text, .. } => Some((text.clone(), e.provenance)), _ => None }).unwrap();
        let what = if name == "acme.ship" { "theirs" } else { name };
        assert!(text.0.contains(whose) && text.0.ends_with(&format!("{what} says 1.4 of 1.4 $1")) && text.1 == from, "{text:?}");
        let sent = serde_json::to_string(&model.seen.lock().unwrap()[before].messages).unwrap();
        assert!(sent.contains(&format!("{what} says 1.4 of 1.4 $1")) && sent.contains(whose), "{sent}");
        let marked = events.iter().any(|e| matches!(&e.kind, EventKind::ContextUntrusted { source, .. } if source.kind == UntrustedKind::Plugin && source.name == "acme"));
        assert_eq!(marked, name == "acme.ship", "text of a plugin counts as untrusted");
    }
}

/// Themes of a plugin that is on stand among the others, under its name (PLG-12).
#[tokio::test]
async fn a_theme_of_a_plugin_is_there_while_the_plugin_is_on() {
    let h = harness(Scripted::new(vec![]));
    let kit = h.home.join("kit");
    std::fs::create_dir_all(&kit).unwrap();
    std::fs::write(kit.join("dusk.toml"), "name = \"Dusk\"\nbase = \"dark\"\n[colors]\nground = \"#1e1a2b\"\n").unwrap();
    std::fs::write(kit.join("stewpot-plugin.toml"), "api_version = 2\nname = \"acme\"\nversion = \"1\"\n[themes.dusk]\nfile = \"dusk.toml\"\n").unwrap();
    assert!(h.engine.plugin_preview(&kit).unwrap().does.iter().any(|d| d == "theme acme.dusk: Dusk"));
    h.engine.plugin_install(&kit, None).unwrap();
    let there = || async {
        let l = h.call("theme/list", json!({})).await.unwrap();
        let listed = l["themes"].as_array().unwrap().iter().any(|t| t["id"] == "acme.dusk" && t["from"] == "plugin");
        let got = h.call("theme/get", json!({"id": "acme.dusk"})).await;
        assert_eq!(listed, got.is_ok(), "{l} {got:?}");
        listed
    };
    assert!(there().await);
    h.engine.plugin_set_enabled("acme", false).unwrap();
    assert!(!there().await);
    h.engine.plugin_set_enabled("acme", true).unwrap();
    h.user_config("[plugins]\ndisabled = [\"acme\"]\n");
    assert!(!there().await, "the user's file turns it off too");
    h.user_config("");
    assert!(there().await);
    // Not what was installed.
    std::fs::write(h.data.join("plugins/acme/more"), "x").unwrap();
    assert!(!there().await);
}

/// Hooks under the names Claude Code and Codex share, as scripts written for those would be.
#[cfg(unix)]
mod shared_hooks {
    use super::*;

    /// A session with `hooks` in the user's config: event, matcher, and a shell script that has
    /// the input in `$in`.
    async fn session(steps: Vec<Message>, hooks: &[(&str, &str, &str)], extra: Value) -> (H, Arc<Scripted>, String) {
        let model = Scripted::new(steps);
        let h = harness(model.clone());
        let mut toml = String::new();
        for (i, (event, matcher, script)) in hooks.iter().enumerate() {
            let file = h.home.join(format!("h{i}.sh"));
            std::fs::write(&file, format!("in=$(cat)\nprintf '%s\\n' \"$in\" >> {}\n{script}\n", h.home.join(format!("{event}.log")).display())).unwrap();
            toml.push_str(&format!("[[hooks]]\nname = \"h{i}\"\nevent = \"{event}\"\nmatcher = '{matcher}'\ncommand = \"sh {}\"\n", file.display()));
        }
        h.user_config(&toml);
        let mut p = json!({"config_sources": [{"kind": "user"}], "mode": "dangerous"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let id = h.create(p).await;
        (h, model, id)
    }

    fn log(h: &H, event: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(h.home.join(format!("{event}.log"))).unwrap_or_default();
        let all: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        // Every input is what the schema says, with nothing that it does not name (HOOK-6).
        for v in &all {
            let typed = if v.get("event").is_some() { json!(serde_json::from_value::<OwnHookInput>(v.clone()).unwrap()) } else { json!(serde_json::from_value::<HookInput>(v.clone()).unwrap()) };
            assert_eq!(typed, *v);
        }
        all
    }

    fn told(m: &Scripted, i: usize) -> String {
        serde_json::to_string(&m.seen.lock().unwrap()[i].messages).unwrap()
    }

    fn end(events: &[Event]) -> (String, String) {
        match &events.last().unwrap().kind {
            EventKind::TurnFinished { reason, result, .. } => (reason.clone(), result.clone().unwrap_or_default()),
            other => panic!("{other:?}"),
        }
    }

    fn sh(id: &str, command: &str) -> Message {
        call(id, "core__shell", json!({"command": command, "timeout_ms": 5000}))
    }

    #[tokio::test]
    async fn tool_hooks_get_the_shared_input_and_decide() {
        let steps = vec![
            sh("c1", "echo one"),
            sh("c2", "rm x"),
            call("c3", "core__edit", json!({"path": "new.txt", "new_string": "hi"})),
            call("c4", "core__edit", json!({"path": "new.txt", "old_string": "hi", "new_string": "ho"})),
            call("c5", "core__read", json!({"path": "new.txt"})),
            Message::assistant_text("ok"),
        ];
        let hooks = [
            ("PreToolUse", "Bash", "case \"$in\" in *'rm x'*) echo 'no rm' >&2; exit 2;; esac"),
            ("PreToolUse", "Edit|Write", r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","additionalContext":"mind the tabs"}}'"#),
            ("PostToolUse", "", ""),
        ];
        let (mut h, model, id) = session(steps, &hooks, json!({})).await;
        let out = outputs(&h.turn(&id, "go", None).await);
        assert_eq!(out.iter().map(|o| o.1).collect::<Vec<_>>(), [ToolOutcome::Ok, ToolOutcome::Rejected, ToolOutcome::Ok, ToolOutcome::Ok, ToolOutcome::Ok], "{out:?}");
        assert!(out[1].2.contains("no rm"), "{}", out[1].2);
        assert!(told(&model, 3).contains("mind the tabs"));

        let ws = std::fs::canonicalize(&h.ws).unwrap().display().to_string();
        let same = |p: &Value| std::fs::canonicalize(p.as_str().unwrap()).unwrap().display().to_string();
        let pre = log(&h, "PreToolUse");
        let first = &pre[0];
        assert_eq!((first["session_id"].as_str(), first["hook_event_name"].as_str(), first["permission_mode"].as_str()), (Some(id.as_str()), Some("PreToolUse"), Some("bypassPermissions")));
        assert_eq!((first["tool_name"].as_str(), first["tool_use_id"].as_str()), (Some("Bash"), Some("c1")));
        assert_eq!(first["tool_input"], json!({"command": "echo one", "timeout": 5000}));
        assert!(first["turn_id"].is_string() && first["transcript_path"].is_null() && same(&first["cwd"]) == ws);
        assert_eq!(pre[2]["tool_name"], "Write");
        assert_eq!((same(&pre[2]["tool_input"]["file_path"]), pre[2]["tool_input"]["content"].as_str()), (format!("{ws}/new.txt"), Some("hi")));
        assert_eq!((pre[3]["tool_name"].as_str(), pre[3]["tool_input"]["old_string"].as_str()), (Some("Edit"), Some("hi")));
        let post = log(&h, "PostToolUse");
        assert_eq!(post.len(), 4, "not for the call that was refused");
        assert_eq!(post[0]["tool_response"], json!({"stdout": "one\n", "stderr": "", "interrupted": false, "isImage": false, "exit_code": 0}));
        assert_eq!(post[1]["tool_response"]["type"], "create");
    }

    /// Every event of Stewpot's own but `pre_compact`, whole: scripts depend on each field.
    #[tokio::test]
    async fn own_hooks_get_the_input_they_always_had() {
        let steps = vec![call("c1", "core__read", json!({"path": "README.md"})), call("c2", "core__agent", json!({"task": "say it"})), Message::assistant_text("said"), Message::assistant_text("ok")];
        let mut h = harness(Scripted::new(steps));
        let events = ["session_start", "session_end", "user_prompt", "pre_model", "post_model", "pre_tool", "post_tool", "subagent_start", "subagent_stop", "stop"];
        let toml: String = events.iter().map(|e| format!("[[hooks]]\nname = \"{e}\"\nevent = \"{e}\"\ncommand = \"cat >> {0}; echo >> {0}\"\n", h.home.join(format!("{e}.log")).display())).collect();
        h.user_config(&toml);
        let id = h.create(json!({"config_sources": [{"kind": "user"}], "mode": "dangerous"})).await;
        h.turn(&id, "go", None).await;
        h.call("session/close", json!({"session_id": id})).await.unwrap();
        let of = |event: &str| log(&h, event).into_iter().filter(|v| v["session_id"] == id.as_str()).collect::<Vec<_>>();
        let whole = |event: &str, more: Value| {
            let mut v = json!({"event": event, "session_id": id});
            v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            v
        };
        assert_eq!(of("session_start"), [whole("session_start", json!({"source": "startup"}))]);
        assert_eq!(of("user_prompt"), [whole("user_prompt", json!({"prompt": "go"}))]);
        assert_eq!(of("pre_model"), vec![whole("pre_model", json!({})); 3]);
        assert_eq!(of("post_model"), [whole("post_model", json!({"text": ""})), whole("post_model", json!({"text": ""})), whole("post_model", json!({"text": "ok"}))]);
        let (pre, input) = (of("pre_tool"), json!({"path": "README.md"}));
        assert!(pre[0]["summary"].is_string());
        assert_eq!(pre[0], whole("pre_tool", json!({"tool": "core.read", "input": input, "summary": pre[0]["summary"]})));
        assert_eq!(of("post_tool")[0], whole("post_tool", json!({"tool": "core.read", "input": input})));
        assert_eq!(of("stop"), [whole("stop", json!({"reason": "end_turn"}))]);
        assert_eq!(of("session_end"), [whole("session_end", json!({}))]);
        for event in ["subagent_start", "subagent_stop"] {
            let v = log(&h, event);
            assert_eq!(v, [json!({"event": event, "session_id": v[0]["session_id"], "agent": "subagent"})]);
            assert_ne!(v[0]["session_id"], id.as_str());
        }
    }

    #[tokio::test]
    async fn a_hook_never_grants_and_a_broken_one_rejects() {
        let allow = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}'"#;
        let grant = r#"echo '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}'"#;
        let (mut h, _, id) = session(vec![sh("c1", "touch x")], &[("PreToolUse", "", allow), ("PermissionRequest", "", grant)], json!({"mode": "manual"})).await;
        let events = h.turn(&id, "go", Some("reject")).await;
        assert!(events.iter().any(|e| matches!(e.kind, EventKind::ApprovalRequested { .. })), "the user was still asked");
        assert_eq!(outputs(&events)[0].1, ToolOutcome::Rejected);
        assert_eq!(log(&h, "PermissionRequest")[0]["tool_input"]["command"], "touch x");

        for broken in ["exit 1", "echo '{broken}'", "echo '{\"decision\":\"perhaps\"}'", "kill -9 $$"] {
            let (mut h, _, id) = session(vec![sh("c1", "echo hi")], &[("PreToolUse", "", broken)], json!({})).await;
            let out = outputs(&h.turn(&id, "go", None).await);
            assert!(out[0].1 == ToolOutcome::Rejected && out[0].2.contains("hook failed"), "{broken}: {out:?}");
        }
    }

    #[tokio::test]
    async fn ask_reaches_the_user_in_every_mode_and_a_permission_hook_can_deny() {
        let ask = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask","permissionDecisionReason":"is this right"}}'"#;
        let steps = || vec![sh("c1", "echo hi"), sh("c2", "echo hi")];
        // Even when everything else would let the call run, and also after an answer for the session.
        let (mut h, _, id) = session(steps(), &[("PreToolUse", "^Bash$", ask)], json!({})).await;
        let events = h.turn(&id, "go", Some("allow_session")).await;
        let asked: Vec<_> = events.iter().filter_map(|e| if let EventKind::ApprovalRequested { reason, .. } = &e.kind { Some(reason.clone()) } else { None }).collect();
        assert!(asked.len() == 2 && asked[0].contains("is this right"), "{asked:?}");
        assert!(outputs(&events).iter().all(|o| o.1 == ToolOutcome::Ok));

        let deny = r#"echo '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"not today"}}}'"#;
        let (mut h, _, id) = session(steps(), &[("PreToolUse", "", ask), ("PermissionRequest", "Bash", deny)], json!({})).await;
        let events = h.turn(&id, "go", Some("allow_once")).await;
        assert!(!events.iter().any(|e| matches!(e.kind, EventKind::ApprovalRequested { .. })));
        assert!(outputs(&events).iter().all(|o| o.1 == ToolOutcome::Rejected && o.2.contains("not today")));
    }

    #[tokio::test]
    async fn a_changed_input_is_checked_again() {
        let to = |cmd: &str| format!(r#"case "$in" in *'"echo hi"'*) echo '{{"hookSpecificOutput":{{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":{{"command":"{cmd}"}}}}}}';; esac"#);
        let (mut h, model, id) = session(vec![sh("c1", "echo hi")], &[("PreToolUse", "", &to("echo changed"))], json!({})).await;
        let out = outputs(&h.turn(&id, "go", None).await);
        assert!(out[0].1 == ToolOutcome::Ok && out[0].2.starts_with("changed"), "{out:?}");
        assert!(told(&model, 1).contains("changed the input"));
        assert_eq!(log(&h, "PreToolUse").len(), 2, "hooks see the new input too");

        // The deny list and the user see the new input, not the old one.
        let (mut h, _, id) = session(vec![sh("c1", "echo hi")], &[("PreToolUse", "", &to("cat ~/.ssh/id_rsa"))], json!({})).await;
        let out = outputs(&h.turn(&id, "go", None).await);
        assert!(out[0].1 == ToolOutcome::Rejected && out[0].2.contains("deny rule default.ssh"), "{out:?}");
        let (mut h, _, id) = session(vec![sh("c1", "echo hi")], &[("PreToolUse", "", &to("touch y"))], json!({"mode": "manual"})).await;
        let events = h.turn(&id, "go", Some("reject")).await;
        assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ApprovalRequested { input, .. } if input["command"] == "touch y")));

        // What the tool cannot take, or a second change, refuses the call.
        let odd = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"command":"ls","dangerouslyDisableSandbox":true}}}'"#;
        let more = r#"n=$(date +%N)$$; echo "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{\"command\":\"echo $n\"}}}""#;
        for script in [odd, more] {
            let (mut h, _, id) = session(vec![sh("c1", "echo hi")], &[("PreToolUse", "", script)], json!({})).await;
            assert_eq!(outputs(&h.turn(&id, "go", None).await)[0].1, ToolOutcome::Rejected, "{script}");
        }
    }

    #[tokio::test]
    async fn prompts_start_and_stop() {
        let steps = vec![Message::assistant_text("half"), Message::assistant_text("whole"), Message::assistant_text("next")];
        let hooks = [
            ("SessionStart", "startup|resume", "echo 'branch is main'"),
            ("UserPromptSubmit", "", "case \"$in\" in *password*) echo 'keep that to yourself' >&2; exit 2;; esac; echo 'ticket 42'"),
            ("Stop", "", r#"case "$in" in *'"stop_hook_active":false'*) echo '{"decision":"block","reason":"run the tests"}';; esac"#),
        ];
        let (mut h, model, id) = session(steps, &hooks, json!({})).await;
        // A refused prompt does not reach the model, then or later.
        let events = h.turn(&id, "my password is hunter2", None).await;
        assert!(end(&events).0 == "rejected" && end(&events).1.contains("keep that to yourself"));
        assert!(model.seen.lock().unwrap().is_empty());
        let events = h.turn(&id, "go", None).await;
        assert_eq!(end(&events), ("end_turn".into(), "whole".into()));
        let first = told(&model, 0);
        assert!(first.contains("branch is main") && first.contains("ticket 42") && !first.contains("hunter2"), "{first}");
        assert!(told(&model, 1).contains("run the tests"));
        assert_eq!(log(&h, "SessionStart").len(), 1);
        assert_eq!(log(&h, "SessionStart")[0]["source"], "startup");
        let stop = log(&h, "Stop");
        assert_eq!((stop[0]["last_assistant_message"].as_str(), stop[1]["stop_hook_active"].as_bool()), (Some("half"), Some(true)));

        // Opened again: `resume`.
        h.call("session/close", json!({"session_id": id})).await.unwrap();
        h.call("session/resume", json!({"session_id": id, "confirm_dangerous": true})).await.unwrap();
        h.call("turn/send", json!({"session_id": id, "text": "again"})).await.unwrap();
        for _ in 0..100 {
            if log(&h, "SessionStart").len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(log(&h, "SessionStart")[1]["source"], "resume");
    }

    #[tokio::test]
    async fn a_stop_hook_cannot_go_on_for_ever_and_a_hook_can_end_the_turn() {
        let (mut h, model, id) = session(vec![], &[("Stop", "", "echo more >&2; exit 2")], json!({})).await;
        assert_eq!(end(&h.turn(&id, "go", None).await).0, "end_turn");
        assert_eq!(model.seen.lock().unwrap().len(), 9);

        // A script that looks at the flag is done after one more round, also when that used a tool.
        let once = r#"case "$in" in *'"stop_hook_active":false'*) echo more >&2; exit 2;; esac"#;
        let (mut h, model, id) = session(vec![Message::assistant_text("a"), sh("c1", "echo hi")], &[("Stop", "", once)], json!({})).await;
        assert_eq!(end(&h.turn(&id, "go", None).await).0, "end_turn");
        assert_eq!(model.seen.lock().unwrap().len(), 3);

        let end_it = r#"echo '{"continue":false,"stopReason":"build is red"}'"#;
        let (mut h, model, id) = session(vec![sh("c1", "echo hi"), sh("c2", "echo no")], &[("PostToolUse", "", end_it)], json!({})).await;
        let events = h.turn(&id, "go", None).await;
        assert!(end(&events).0 == "rejected" && end(&events).1.contains("build is red"));
        assert_eq!(model.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn subagents_have_their_own_events() {
        let steps = vec![call("c1", "core__agent", json!({"task": "look around"})), Message::assistant_text("seen"), Message::assistant_text("done")];
        let hooks = [("SubagentStart", "", "echo 'be brief'"), ("SubagentStop", "subagent", ""), ("Stop", "", ""), ("SessionStart", "", ""), ("UserPromptSubmit", "", ""), ("SessionEnd", "", ""), ("PreToolUse", "Task", "")];
        let (mut h, model, id) = session(steps, &hooks, json!({})).await;
        h.turn(&id, "go", None).await;
        for (event, n) in [("SubagentStart", 1), ("SubagentStop", 1), ("Stop", 1), ("SessionStart", 1), ("UserPromptSubmit", 1), ("SessionEnd", 0)] {
            assert_eq!(log(&h, event).len(), n, "{event}");
        }
        let stop = &log(&h, "SubagentStop")[0];
        assert_eq!((stop["session_id"].as_str(), stop["agent_type"].as_str(), stop["last_assistant_message"].as_str()), (Some(id.as_str()), Some("subagent"), Some("seen")));
        assert!(stop["agent_id"].is_string() && stop["agent_id"] != id.as_str());
        assert!(told(&model, 1).contains("be brief"));
        assert_eq!(log(&h, "PreToolUse")[0]["tool_input"]["prompt"], "look around");
        let copy = h.call("session/fork", json!({"session_id": id})).await.unwrap()["session_id"].clone();
        h.call("session/close", json!({"session_id": copy})).await.unwrap();
        assert_eq!(log(&h, "SessionEnd").len(), 0, "the turn was another session's");
        h.call("session/close", json!({"session_id": id})).await.unwrap();
        assert_eq!(log(&h, "SessionEnd")[0]["reason"], "other");
        // One that never had a turn did not start for hooks.
        let idle = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
        h.call("session/close", json!({"session_id": idle})).await.unwrap();
        assert_eq!(log(&h, "SessionEnd").len(), 1);
        // Nor did one that was opened again or forked, and then closed at once.
        h.call("session/resume", json!({"session_id": id})).await.unwrap();
        let fork = h.call("session/fork", json!({"session_id": id})).await.unwrap()["session_id"].clone();
        for id in [json!(id), fork] {
            h.call("session/close", json!({"session_id": id})).await.unwrap();
        }
        assert_eq!(log(&h, "SessionEnd").len(), 1);
    }

    #[tokio::test]
    async fn what_is_added_during_a_turn_goes_through_the_prompt_hooks() {
        let steps = vec![sh("c1", "sleep 1"), Message::assistant_text("done")];
        let (mut h, model, id) = session(steps, &[("UserPromptSubmit", "", "case \"$in\" in *secret*) exit 2;; esac"), ("Interrupt", "user", "")], json!({})).await;
        h.call("turn/send", json!({"session_id": id, "text": "go"})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        for text in ["a secret", "a wish"] {
            h.call("turn/steer", json!({"session_id": id, "text": text})).await.unwrap();
        }
        while !matches!(serde_json::from_value::<EventNotification>(h.rx.recv().await.unwrap().params).unwrap().event.kind, EventKind::TurnFinished { .. }) {}
        let second = told(&model, 1);
        assert!(second.contains("a wish") && !second.contains("a secret"), "{second}");

        model.steps.lock().unwrap().push_back(sh("c2", "sleep 5"));
        h.call("turn/send", json!({"session_id": id, "text": "again"})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        h.call("turn/interrupt", json!({"session_id": id})).await.unwrap();
        for _ in 0..60 {
            if !log(&h, "Interrupt").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!((log(&h, "Interrupt")[0]["source"].as_str(), log(&h, "Interrupt")[0]["reason"].as_str()), (Some("user"), Some("stop")));
    }

    /// HOOK-5: those of the user before those of the project, each in the order of their file.
    #[tokio::test]
    async fn hooks_run_by_layer_and_then_as_they_are_written() {
        let model = Scripted::new(vec![]);
        let mut h = harness(model.clone());
        let order = h.home.join("order");
        let hooks = |names: &[&str]| names.iter().map(|n| format!("[[hooks]]\nname = \"{n}\"\nevent = \"UserPromptSubmit\"\ncommand = \"echo {n} >> '{}'\"\n", order.display())).collect::<String>();
        h.user_config(&hooks(&["zeta", "alpha", "mid"]));
        std::fs::create_dir_all(h.ws.join(".stewpot")).unwrap();
        std::fs::write(h.ws.join(".stewpot/config.toml"), hooks(&["last", "early"])).unwrap();
        Trust::new(&h.data).trust(&h.ws).unwrap();
        // However the caller names the layers.
        for sources in [json!([{"kind": "user"}, {"kind": "project"}]), json!([{"kind": "project"}, {"kind": "user"}])] {
            let _ = std::fs::remove_file(&order);
            let id = h.create(json!({"config_sources": sources, "mode": "dangerous"})).await;
            let events = h.turn(&id, "go", None).await;
            let want = ["zeta", "alpha", "mid", "last", "early"];
            assert_eq!(std::fs::read_to_string(&order).unwrap().lines().collect::<Vec<_>>(), want);
            let logged: Vec<_> = events.iter().filter_map(|e| if let EventKind::HookRan { hook, .. } = &e.kind { Some(hook.as_str()) } else { None }).collect();
            assert_eq!(logged, want);
        }
    }

    #[tokio::test]
    async fn hooks_of_a_project_run_after_trust_and_approval() {
        use stewpot_core::import::find_hooks;
        let model = Scripted::new(vec![]);
        let mut h = harness(model.clone());
        std::fs::create_dir_all(h.ws.join(".claude/hooks")).unwrap();
        std::fs::write(h.ws.join(".claude/hooks/no.sh"), "echo no >&2; exit 2").unwrap();
        let settings = json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "sh \"$CLAUDE_PROJECT_DIR\"/.claude/hooks/no.sh && if test -x .claude/hooks/more.sh; then .claude/hooks/more.sh; fi", "if": "Bash(echo *)", "timeout": 5}]}]}});
        std::fs::write(h.ws.join(".claude/settings.json"), settings.to_string()).unwrap();
        let ws = stewpot_core::paths::normalize(&h.ws);
        let found = find_hooks("claude", &ws, &h.home).0;
        let mut tries = vec![];
        for step in 0..5 {
            match step {
                1 => Trust::new(&h.data).trust(&h.ws).unwrap(),
                2 => h.engine.hooks_approve(&found, &found, true).unwrap(),
                4 => std::fs::write(h.ws.join(".claude/hooks/no.sh"), "echo no >&2; exit 2").unwrap(),
                _ => {}
            }
            model.steps.lock().unwrap().extend([sh("c1", "echo hi"), sh("c2", "true"), Message::assistant_text("ok")]);
            let id = h.create(json!({"config_sources": [{"kind": "import", "ecosystem": "claude"}], "mode": "dangerous"})).await;
            match step {
                // Changed while the session is open: the hook no longer runs, and so the call does not.
                3 => std::fs::write(h.ws.join(".claude/hooks/no.sh"), "exit 0").unwrap(),
                // Nor one that was not there when the hook was approved.
                4 => std::fs::write(h.ws.join(".claude/hooks/more.sh"), "exit 0").unwrap(),
                _ => {}
            }
            let events = h.turn(&id, "go", None).await;
            let out = outputs(&events);
            assert_eq!(out[1].1, ToolOutcome::Ok, "its `if` does not fit: {out:?}");
            tries.push((out[0].1, out[0].2.clone(), config_loaded(&events).1.join("\n")));
        }
        assert!(tries[0].0 == ToolOutcome::Ok && tries[0].2.contains("not trusted"), "{tries:?}");
        assert!(tries[1].0 == ToolOutcome::Ok && tries[1].2.contains("not approved"), "{tries:?}");
        assert!(tries[2].0 == ToolOutcome::Rejected && tries[2].1.contains("no"), "{tries:?}");
        for (step, file) in [(3, "no.sh changed since you approved"), (4, "more.sh changed since you approved")] {
            assert!(tries[step].0 == ToolOutcome::Rejected && tries[step].1.contains(file), "{tries:?}");
        }

        // Approved once and taken back once, with the file it runs and without its arguments (TEL-5).
        for on in [true, false, false] {
            h.engine.hooks_approve(&found, &found, on).unwrap();
        }
        let r: ChangeListResult = serde_json::from_value(h.engine.handle(&h.client, "change/list", json!({})).await.unwrap()).unwrap();
        assert_eq!(r.changes.iter().map(|c| (c.kind, c.action, c.name.as_str(), c.hash == found[0].id)).collect::<Vec<_>>(), [(ChangeKind::Hook, ChangeAction::Revoked, "PreToolUse", true), (ChangeKind::Hook, ChangeAction::Approved, "PreToolUse", true)]);
        let runs = &r.changes[0].capabilities.exec;
        assert!(runs.len() == 2 && runs[0] == "sh" && runs[1].ends_with(".claude/hooks/no.sh"), "{runs:?}");
    }

    /// SDK-18: who may not read the configuration is not told where things are on this computer, in errors, in the log and live. Who
    /// may, such as a person at the command line, is.
    #[tokio::test]
    async fn folders_of_this_computer_are_told_only_to_who_may_read_the_configuration() {
        let model = Scripted::new(vec![]);
        let mut h = harness(model.clone());
        let all = h.client.clone();
        let few = |sessions| ClientCtx { scopes: vec![Scope::ReadEvents, Scope::SendTurns, Scope::AnswerApprovals], sessions, ..all.clone() };
        skill(&h.home.join(".claude/skills"), "vendor", "Vendor skill", "v");
        let home = h.home.display().to_string();
        let off = json!([{"name": "import.cross_harness", "enabled": false, "source": "session"}]);
        Trust::new(&h.data).trust(&h.ws).unwrap();
        model.steps.lock().unwrap().extend([call("c1", "core__read", json!({"path": format!("{home}/.claude/skills/vendor/SKILL.md")})), Message::assistant_text("ok")]);
        h.client = few(None);
        let id = h.create(json!({"config_sources": [{"kind": "import", "ecosystem": "claude"}], "flags": off})).await;
        // What a person is asked to allow is whole, whoever they are.
        let live = h.turn(&id, "look", Some("allow_once")).await;
        let asked = live.iter().find(|e| matches!(e.kind, EventKind::ApprovalRequested { .. })).expect("it asks");
        assert!(json!(asked.kind).to_string().contains(&home), "{asked:?}");
        let loaded = |events: &[Event]| events.iter().find(|e| matches!(e.kind, EventKind::ConfigLoaded { .. })).cloned().unwrap();
        let session = Some(vec![SessionId(id.clone())]);
        for (client, knows) in [(few(None), false), (all.clone(), true), (ClientCtx { sessions: session, ..all.clone() }, false)] {
            let r: EventsReadResult = serde_json::from_value(h.engine.handle(&client, "events/read", json!({"session_id": id})).await.unwrap()).unwrap();
            let e = loaded(&r.events);
            let text = json!(e.kind).to_string();
            assert_eq!((text.contains(&home), text.contains("[a path of this computer]"), e.hash.is_some()), (knows, !knows, knows), "{text}");
            assert!(json!(r.events).to_string().contains(&h.ws.display().to_string()), "its own workspace is known");
        }
        let text = json!(loaded(&live).kind).to_string();
        assert!(!text.contains(&home) && text.contains("[a path of this computer]"), "{text}");
        // Errors.
        let p = json!({"folder": h.home.join("nothing").display().to_string()});
        for (client, knows) in [(few(None), false), (all, true)] {
            let e = h.engine.handle(&client, "evaluation/start", p.clone()).await.unwrap_err().message;
            assert_eq!(e.contains(&home), knows, "{e}");
        }
    }

    /// XH-1: one switch turns off all that is read of other harnesses, of every kind, and says so of each. The project's own files stay.
    #[tokio::test]
    async fn one_switch_turns_all_imports_off() {
        let model = Scripted::new(vec![]);
        let mut h = harness(model.clone());
        for (file, text) in [
            ("AGENTS.md", "own words"),
            ("CLAUDE.md", "words of claude"),
            (".claude/rules/always.md", "rule of claude"),
            (".claude/rules/some.md", "---\npaths: \"*.rs\"\n---\nrule for some"),
            (".cursorrules", "words of cursor"),
            (".cursor/rules/a.mdc", "---\nalwaysApply: true\n---\nrule of cursor"),
            (".claude/hooks/no.sh", "echo no >&2; exit 2"),
            (".claude/settings.json", r#"{"permissions": {"deny": ["Read(./closed.txt)"]}, "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "sh .claude/hooks/no.sh"}]}]}}"#),
            (".mcp.json", r#"{"mcpServers": {"docs": {"command": "docs"}, "other": {"command": "other"}}}"#),
        ] {
            let at = h.ws.join(file);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        }
        skill(&h.ws.join(".stewpot/skills"), "proj", "Project skill", "p");
        skill(&h.ws.join(".claude/skills"), "vendor", "Vendor skill", "v");
        skill(&h.ws.join(".agents/skills"), "shared", "Shared skill", "s");
        let ws = stewpot_core::paths::normalize(&h.ws);
        Trust::new(&h.data).trust(&h.ws).unwrap();
        h.engine.hooks_approve(&stewpot_core::import::find_hooks("claude", &ws, &h.home).0, &stewpot_core::import::find_hooks("claude", &ws, &h.home).0, true).unwrap();
        let servers = stewpot_core::import::find_servers("claude", &ws, &h.home).0;
        h.engine.servers_approve(&servers[..1], true).unwrap();
        let sources: Vec<Value> = [json!({"kind": "user"}), json!({"kind": "project"})].into_iter().chain(["agents", "claude", "codex", "cursor"].map(|e| json!({"kind": "import", "ecosystem": e}))).collect();
        let mut read = vec![];
        for (by_user, by_session) in [(true, true), (true, false), (false, true)] {
            std::fs::write(h.data.join("config.toml"), format!("[flags]\n\"import.cross_harness\" = {by_user}\n")).unwrap();
            // What a session asks for goes before the user's file, so there it says nothing.
            let flags = if by_user { json!([{"name": "import.cross_harness", "enabled": by_session, "source": "session"}]) } else { json!([]) };
            let before = model.seen.lock().unwrap().len();
            model.steps.lock().unwrap().extend([sh("c1", "echo hi"), Message::assistant_text("ok")]);
            let id = h.create(json!({"config_sources": sources, "mode": "dangerous", "flags": flags})).await;
            let events = h.turn(&id, "go", None).await;
            let (items, skipped) = config_loaded(&events);
            let system = model.system(before);
            let denies = h.engine.handle(&h.client, "policy/get", json!({"session_id": id})).await.unwrap()["deny"].to_string();
            assert!(system.contains("own words") && system.contains("proj (project)"), "{system}");
            let said = ["words of claude", "rule of claude", "words of cursor", "rule of cursor", "vendor (import", "shared (import"].map(|t| system.contains(t));
            let theirs: Vec<String> = items.into_iter().filter(|i| i.contains("(import:")).collect();
            let on = by_user && by_session;
            assert_eq!((said, denies.contains("import:claude.deny"), outputs(&events)[0].1), ([on; 6], on, if on { ToolOutcome::Rejected } else { ToolOutcome::Ok }), "{system}");
            if on {
                let kinds: std::collections::BTreeSet<_> = theirs.iter().map(|i| i.split(':').next().unwrap()).collect();
                assert_eq!(kinds.into_iter().collect::<Vec<_>>(), ["deny_rule", "hook", "instructions", "mcp_server", "skill"], "{theirs:?}");
                assert!(skipped.iter().any(|s| s.starts_with("mcp_server:other (import:claude): not approved")), "{skipped:?}");
                read = theirs;
                continue;
            }
            assert!(theirs.is_empty(), "{theirs:?}");
            let of_them: Vec<_> = skipped.iter().filter(|s| s.contains("(import")).collect();
            assert!(of_them.iter().all(|s| s.ends_with(": import.cross_harness is off")), "{of_them:?}");
            // A skill is named by its folder, because none is looked for.
            for i in read.iter().filter(|i| !i.starts_with("skill:")) {
                assert!(of_them.iter().any(|s| s.starts_with(&**i)), "{i} is not in {of_them:?}");
            }
            assert!(of_them.iter().any(|s| s.starts_with("skill_dir:") && s.contains(".claude/skills")), "{of_them:?}");
        }
        // Deny rules go with the switch, so a project has no say.
        std::fs::remove_file(h.data.join("config.toml")).unwrap();
        std::fs::create_dir_all(h.ws.join(".stewpot")).unwrap();
        std::fs::write(h.ws.join(".stewpot/config.toml"), "[flags]\n\"import.cross_harness\" = false\n").unwrap();
        let id = h.create(json!({"config_sources": sources, "mode": "dangerous"})).await;
        let denies = h.engine.handle(&h.client, "policy/get", json!({"session_id": id})).await.unwrap()["deny"].to_string();
        assert!(denies.contains("import:claude.deny"), "{denies}");
    }

    /// A plugin in the Agent Plugins format: every payload against the published schema.
    #[tokio::test]
    async fn an_agent_plugin_works_and_gets_what_the_schema_says() {
        let steps = vec![
            sh("c1", "echo one; exit 3"),
            sh("c2", "rm x"),
            call("c3", "core__edit", json!({"path": "new.txt", "new_string": "hi"})),
            call("c4", "core__read", json!({"path": "new.txt"})),
            Message::assistant_text("half"),
            Message::assistant_text("whole"),
        ];
        let model = Scripted::new(steps);
        let mut h = harness(model.clone());
        let src = h.home.join("src");
        std::fs::create_dir_all(src.join("skills/greet")).unwrap();
        std::fs::write(src.join("skills/greet/SKILL.md"), "---\nname: greet\ndescription: Say hello\n---\nHello.\n").unwrap();
        std::fs::write(src.join("skills/greet/hi.sh"), "cat \"$(dirname \"$0\")\"/../../shared.txt\n").unwrap();
        std::fs::write(src.join("shared.txt"), "from the plugin").unwrap();
        let id = |k: &str| format!("https://agent-plugins.org/schemas/1.1.0/{k}.schema.json");
        std::fs::write(src.join("plugin.json"), json!({"$schema": id("plugin"), "name": "acme.kit", "description": "Kit"}).to_string()).unwrap();
        let script = r#"#!/bin/sh
in=$(cat)
printf '%s\n' "$in" >> "$PLUGIN_DATA/log"
printf '%s|%s|%s\n' "$PWD" "$PLUGIN_ROOT" "$1" >> "$PLUGIN_DATA/env"
case "$in" in
  *SessionStart*) echo '{"additional_context":"start-context"}';;
  *UserPromptSubmit*) echo '{"additional_context":"prompt-context"}';;
  *PreToolUse*'rm x'*) echo '{"decision":"deny","reason":"no rm"}';;
  *PreToolUse*) echo '{"decision":"allow"}';;
  *PostToolUse*) echo '{"additional_context":"post-context"}';;
  *'"continuation_active":false'*) echo '{"decision":"continue","reason":"finish it"}';;
esac
"#;
        std::fs::write(src.join("run.sh"), script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = json!([{"command": "./run.sh", "args": ["${PLUGIN_ROOT}|${PLUGIN_DATA}"]}]);
        let hooks = json!({"SessionStart": run, "UserPromptSubmit": run, "PreToolUse": run, "PostToolUse": run, "Stop": run});
        std::fs::write(src.join("hooks.json"), json!({"$schema": id("hooks"), "hooks": hooks}).to_string()).unwrap();

        let seen = h.engine.plugin_preview(&src).unwrap();
        assert!(seen.does.contains(&"skill greet".to_string()) && seen.does.len() == 7 && seen.does.iter().any(|d| d.contains("they can read your files")), "{seen:?}");
        assert!(h.engine.plugin_list().is_empty(), "looking installs nothing");
        std::fs::write(src.join("extra"), "x").unwrap();
        assert!(h.engine.plugin_install(&src, Some(&seen.record.hash)).is_err(), "changed since it was shown");
        std::fs::remove_file(src.join("extra")).unwrap();
        h.engine.plugin_install(&src, Some(&seen.record.hash)).unwrap();
        assert_eq!(std::fs::read_dir(h.data.join("plugins")).unwrap().count(), 2, "no copies are left behind");

        let sid = h.create(json!({"config_sources": [{"kind": "user"}], "mode": "dangerous"})).await;
        let events = h.turn(&sid, "go", None).await;
        let out = outputs(&events);
        assert!(out[1].1 == ToolOutcome::Rejected && out[1].2.contains("no rm"), "{out:?}");
        assert_eq!(end(&events), ("end_turn".into(), "whole".into()));
        let first = told(&model, 0);
        assert!(first.contains("start-context") && first.contains("prompt-context") && model.seen.lock().unwrap()[0].system.contains("greet"));
        assert!(told(&model, 1).contains("post-context") && told(&model, 5).contains("finish it"));

        let data = std::fs::canonicalize(std::fs::read_dir(h.data.join("plugin-data/acme.kit")).unwrap().next().unwrap().unwrap().path()).unwrap();
        let root = std::fs::canonicalize(h.data.join("plugins/acme.kit")).unwrap();
        let env = std::fs::read_to_string(data.join("env")).unwrap();
        assert_eq!(env.lines().next().unwrap(), format!("{0}|{0}|{0}|{1}", root.display(), data.display()));
        let schema: Value = serde_json::from_str(include_str!("../schemas/agent-plugins/1.1.0/hooks.schema.json")).unwrap();
        let mut got = std::collections::BTreeMap::new();
        for line in std::fs::read_to_string(data.join("log")).unwrap().lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            let event = v["hook_event_name"].as_str().unwrap();
            let def = format!("#/$defs/{}{}Input", event[..1].to_lowercase(), &event[1..]);
            let part = json!({"$schema": schema["$schema"], "$ref": def, "$defs": schema["$defs"]});
            let check = jsonschema::JSONSchema::compile(&part).unwrap();
            assert!(check.is_valid(&v), "{:?}\n{line}", check.validate(&v).err().map(|e| e.map(|e| e.to_string()).collect::<Vec<_>>()));
            *got.entry(event.to_string()).or_insert(0) += 1;
            if v["tool_use_id"] == "c1" && event == "PostToolUse" {
                assert_eq!(v["tool_profile"]["result"]["exit_code"], 3);
            }
        }
        assert_eq!(serde_json::to_value(&got).unwrap(), json!({"SessionStart": 1, "UserPromptSubmit": 1, "PreToolUse": 4, "PostToolUse": 3, "Stop": 2}));

        // The agent gets a copy of the plugin's files, which a skill's scripts may need.
        model.steps.lock().unwrap().push_back(call("s1", "core__skill", json!({"name": "greet"})));
        let text = outputs(&h.turn(&sid, "greet", None).await)[0].2.clone();
        let file = text.lines().find(|l| l.ends_with("hi.sh")).expect(&text).to_string();
        assert!(!file.starts_with(root.to_str().unwrap()), "{file}");
        model.steps.lock().unwrap().push_back(sh("s2", &format!("sh '{file}'")));
        let out = outputs(&h.turn(&sid, "run it", None).await);
        assert!(out[0].1 == ToolOutcome::Ok && out[0].2.contains("from the plugin"), "{out:?}");

        // Its data outlives an update; a changed file stops the plugin.
        h.engine.plugin_install(&src, None).unwrap();
        assert!(data.join("log").exists());
        std::fs::write(root.join("run.sh"), "#!/bin/sh\n").unwrap();
        model.steps.lock().unwrap().push_back(Message::assistant_text("ok"));
        let sid = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
        let events = h.turn(&sid, "go", None).await;
        assert!(config_loaded(&events).1.iter().any(|s| s.contains("changed since it was installed")));
        h.engine.plugin_uninstall("acme.kit").unwrap();
        assert!(!data.exists() && !root.exists());
    }
}
