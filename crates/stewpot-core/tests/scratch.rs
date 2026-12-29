//! Limits on scratchpads (SCR-9), and what reaches the sandbox of a session's deny rules (POL-5).
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::scratch::Limits;
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Makes the calls it is given, one in each turn.
#[derive(Default)]
struct Calls(Mutex<Option<ContentBlock>>);

#[async_trait]
impl ModelProvider for Calls {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let next = self.0.lock().unwrap().take();
        let (block, stop_reason) = match next {
            Some(b) => (b, StopReason::ToolUse),
            None => (ContentBlock::text("done"), StopReason::EndTurn),
        };
        Ok(ModelResponse { message: Message { role: Role::Assistant, content: vec![block] }, stop_reason, usage: Usage::default(), model: req.model.clone() })
    }
}

/// Runs commands as they are, and keeps the profile.
#[derive(Default)]
struct Keeps(Mutex<Option<SandboxProfile>>);

impl Sandbox for Keeps {
    fn name(&self) -> &str {
        "test"
    }
    fn is_enforcing(&self) -> bool {
        true
    }
    fn wrap(&self, cmd: CommandSpec, p: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        *self.0.lock().unwrap() = Some(p.clone());
        Ok(cmd)
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    dir: tempfile::TempDir,
    model: Arc<Calls>,
    sandbox: Arc<Keeps>,
}

fn harness(limits: Limits) -> H {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("ws")).unwrap();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = dir.path().join("data");
    cfg.scratch_dir = dir.path().join("scratch");
    cfg.copies_dir = dir.path().join("copies");
    cfg.home = dir.path().join("home");
    cfg.scratch_limits = limits;
    let (model, sandbox) = (Arc::new(Calls::default()), Arc::new(Keeps::default()));
    cfg.sandbox = sandbox.clone();
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    let (outbound, rx) = mpsc::unbounded_channel();
    let client = ClientCtx { client_id: "c_test".into(), owner: "tester".into(), scopes: Scope::ALL.to_vec(), sessions: None, agent: None, capabilities: Default::default(), outbound };
    H { engine: Engine::new(cfg).unwrap(), client, rx, dir, model, sandbox }
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn create(&self, deny: Value) -> String {
        self.with(json!({"deny": deny})).await
    }

    async fn with(&self, more: Value) -> String {
        let mut p = json!({"workspace": self.dir.path().join("ws"), "allow": [{"id": "all", "match": "tool", "tool": "*"}]});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let id = self.call("session/create", p).await.unwrap()["session_id"].as_str().unwrap().to_string();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        id
    }

    /// One tool call, and what the agent and the user are told.
    async fn tool(&mut self, id: &str, name: &str, input: Value) -> String {
        *self.model.0.lock().unwrap() = Some(ContentBlock::ToolUse { id: format!("c{}", uuid::Uuid::now_v7().simple()), name: name.into(), input });
        self.call("turn/send", json!({"session_id": id, "text": "go"})).await.unwrap();
        let mut said = String::new();
        loop {
            let n = tokio::time::timeout(Duration::from_secs(60), self.rx.recv()).await.unwrap().unwrap();
            let e = &n.params["event"];
            if e["session_id"] != id {
                continue;
            }
            match e["type"].as_str() {
                Some("tool.finished" | "tool.rejected") => said = e.to_string(),
                Some("turn.finished") => return said,
                _ => {}
            }
        }
    }

    async fn sh(&mut self, id: &str, command: &str) -> String {
        self.tool(id, "core__shell", json!({"command": command})).await
    }

    fn pad(&self, id: &str) -> PathBuf {
        self.dir.path().join("scratch").join(id)
    }
}

const MB: u64 = 1 << 20;

#[tokio::test]
async fn a_full_scratchpad_stops_commands_and_file_tools() {
    let mut h = harness(Limits { bytes: Some(8 * MB), files: Some(500), total: None });
    let id = h.create(json!([])).await;
    // Would write 4 GB in small steps. TMPDIR is in the scratchpad.
    let fill = "cd \"$TMPDIR\"; i=0; while [ $i -lt 4000 ]; do dd if=/dev/zero of=big$i bs=1048576 count=1 2>/dev/null; sleep 0.02; i=$((i+1)); done; echo got-to-the-end";
    let said = h.sh(&id, fill).await;
    assert!(said.contains("holds more than 8 MB") && said.contains("scratch_max") && said.contains("Nothing was deleted") && !said.contains("got-to-the-end"), "{said}");
    let held = std::fs::read_dir(h.pad(&id).join("tmp")).unwrap().count();
    assert!((8..400).contains(&held), "ended soon after, and all is still there: {held}");

    let text = "x".repeat(10_000);
    let said = h.tool(&id, "core__edit", json!({"path": "scratch:more.md", "new_string": text})).await;
    assert!(said.contains("Nothing was written") && said.contains("scratch_max"), "{said}");
    assert!(!h.pad(&id).join("more.md").exists());
    let said = h.tool(&id, "core__edit", json!({"path": "own.md", "new_string": text})).await;
    assert!(!said.contains("scratch_max") && h.dir.path().join("ws/own.md").exists(), "the project is no scratchpad: {said}");

    let l = h.call("scratch/list", json!({"session_id": id})).await.unwrap()["usage"].clone();
    assert!(l["bytes"].as_u64().unwrap() > 8 * MB && l["max_bytes"] == 8 * MB && l["max_files"] == 500 && l["total_bytes"].as_u64() >= l["bytes"].as_u64(), "{l}");
    assert!(l.get("max_total_bytes").is_none(), "{l}");

    // Cleaning up is possible, and then everything is as before.
    let said = h.sh(&id, "sleep 0.7; rm \"$TMPDIR\"/big*; sleep 0.5; echo cleaned").await;
    assert!(said.contains("cleaned") && !said.contains("scratch_max"), "{said}");
    let said = h.tool(&id, "core__edit", json!({"path": "scratch:more.md", "new_string": text})).await;
    assert!(h.pad(&id).join("more.md").exists(), "{said}");

    let said = h.sh(&id, "cd \"$TMPDIR\"; i=0; while [ $i -lt 9000 ]; do : > f$i; i=$((i+1)); done").await;
    assert!(said.contains("more than 500 files") && said.contains("scratch_max_files"), "also when it ended before anybody looked: {said}");
}

#[tokio::test]
async fn all_scratchpads_together_have_a_limit() {
    let mut h = harness(Limits { bytes: None, files: None, total: Some(12 * MB) });
    let (one, two) = (h.create(json!([])).await, h.create(json!([])).await);
    let said = h.sh(&one, "dd if=/dev/zero of=\"$TMPDIR/big\" bs=1048576 count=9 2>/dev/null; echo ok").await;
    assert!(said.contains("ok") && !said.contains("scratch_total_max"), "{said}");
    let e = h.call("session/fork", json!({"session_id": one})).await.unwrap_err();
    assert!(e.message.contains("no room") && e.message.contains("scratch_total_max"), "{e:?}");
    let said = h.sh(&two, "dd if=/dev/zero of=\"$TMPDIR/big\" bs=1048576 count=9 2>/dev/null; sleep 5; echo ok").await;
    assert!(said.contains("scratchpads of all sessions") && said.contains("scratch_total_max"), "{said}");
    assert!(h.pad(&one).join("tmp/big").exists() && h.pad(&two).join("tmp/big").exists(), "nothing is deleted");
    let usage = h.call("scratch/list", json!({"session_id": two})).await.unwrap()["usage"].clone();
    assert!(usage["total_bytes"].as_u64().unwrap() >= 18 * MB, "{usage}");
}

/// SCR-8: a scratchpad with a name is there for the sessions that were let in, and for no other.
#[tokio::test]
async fn sessions_share_a_scratchpad_when_they_are_let_in() {
    let mut h = harness(Limits::default());
    let plans = json!({"shared_scratch": ["plans"]});
    let (one, two, other) = (h.with(plans.clone()).await, h.with(plans.clone()).await, h.create(json!([])).await);
    h.tool(&one, "core__edit", json!({"path": "shared:plans/fruit/list.md", "new_string": "buy plums"})).await;
    let said = h.tool(&two, "core__read", json!({"path": "shared:plans/fruit/list.md"})).await;
    assert!(said.contains("buy plums"), "{said}");
    // It is no part of the project, which a checkpoint would be about.
    let log = h.call("events/read", json!({"session_id": one})).await.unwrap().to_string();
    assert!(!log.contains("checkpoint.created"), "{log}");
    let said = h.tool(&other, "core__read", json!({"path": "shared:plans/fruit/list.md"})).await;
    assert!(!said.contains("buy plums"), "{said}");

    // For commands the folder is open as well, if they name it, and only for those two.
    let list = h.call("scratch/list", json!({"session_id": two})).await.unwrap();
    let at = std::fs::canonicalize(list["shared"][0]["root"].as_str().unwrap()).unwrap();
    assert_eq!((&list["shared"][0]["name"], &list["shared"][0]["files"], &list["files"]), (&json!("plans"), &json!(["fruit/list.md"]), &json!(["notes.md"])));
    for (id, open) in [(&two, true), (&other, false)] {
        for (command, open) in [(format!("ls '{}'", at.display()), open), ("ls ../scratch/shared-*".into(), false)] {
            h.sh(id, &command).await;
            let p = h.sandbox.0.lock().unwrap().clone().unwrap();
            assert_eq!(p.write_roots.contains(&at), open, "{command}: {p:?}");
            assert_eq!(p.deny_paths.contains(&at), *id == two && !open, "{command}: {p:?}");
        }
    }
    let read = |id: &str, path: &str| h.call("scratch/read", json!({"session_id": id, "path": path}));
    assert_eq!(read(&two, "shared:plans/fruit/list.md").await.unwrap()["content"], "buy plums");
    assert!(read(&two, "shared:plans/../x").await.is_err() && read(&other, "shared:plans/fruit/list.md").await.is_err());

    // A fork is another session, so it is let in again or not.
    let fork = h.call("session/fork", json!({"session_id": one})).await.unwrap()["session_id"].clone();
    assert!(h.call("scratch/list", json!({"session_id": fork})).await.unwrap().get("shared").is_none());
    let fork = h.call("session/fork", json!({"session_id": one, "shared_scratch": ["plans"]})).await.unwrap()["session_id"].clone();
    assert_eq!(h.call("scratch/list", json!({"session_id": fork})).await.unwrap()["shared"][0]["files"], json!(["fruit/list.md"]));

    let from = h.call("events/read", json!({"session_id": one})).await.unwrap();
    assert!(from["events"].as_array().unwrap().iter().all(|e| e["type"] != "checkpoint.created"));

    // Only who answers for the user lets one in.
    let ws = h.dir.path().join("ws");
    for bad in ["../x", "", "A", "a/b"] {
        assert!(h.call("session/create", json!({"workspace": ws, "shared_scratch": [bad]})).await.is_err(), "{bad}");
    }
    h.client.scopes.retain(|s| !matches!(s, Scope::AnswerApprovals | Scope::Administer));
    let e = h.call("session/create", json!({"workspace": ws, "shared_scratch": ["plans"]})).await.unwrap_err();
    assert!(e.message.contains("answer_approvals"), "{e:?}");
    assert!(h.call("session/fork", json!({"session_id": one, "shared_scratch": ["plans"]})).await.is_err());
    // Somebody else has another one of that name.
    (h.client.scopes, h.client.owner) = (Scope::ALL.to_vec(), "somebody".into());
    let id = h.with(plans).await;
    assert_eq!(h.call("scratch/list", json!({"session_id": id})).await.unwrap()["shared"][0]["files"], json!([]));
}

/// SCR-8: a subagent gets those that its lead names, and only of the lead's own.
#[tokio::test]
async fn a_subagent_shares_what_its_lead_names() {
    let mut h = harness(Limits::default());
    let lead = h.with(json!({"shared_scratch": ["plans", "notes"]})).await;
    for (input, want) in [(json!({"task": "t", "shared_scratch": ["plans"]}), vec!["plans"]), (json!({"task": "t"}), vec![])] {
        h.tool(&lead, "core__agent", input).await;
        let log = h.call("events/read", json!({"session_id": lead})).await.unwrap();
        let sub = log["events"].as_array().unwrap().iter().rev().find(|e| e["type"] == "subagent.started").unwrap()["subagent"].clone();
        let list = h.call("scratch/list", json!({"session_id": sub})).await.unwrap();
        let names: Vec<&str> = list["shared"].as_array().into_iter().flatten().map(|s| s["name"].as_str().unwrap()).collect();
        assert_eq!(names, want);
    }
    let said = h.tool(&lead, "core__agent", json!({"task": "t", "shared_scratch": ["secret"]})).await;
    assert!(said.contains("no shared scratchpad secret"), "{said}");
}

#[tokio::test]
async fn a_shared_scratchpad_has_limits_and_keeps_its_label() {
    let mut h = harness(Limits { bytes: Some(4 * MB), files: None, total: None });
    let plans = json!({"shared_scratch": ["plans"]});
    let (one, two) = (h.with(plans.clone()).await, h.with(plans).await);
    let at = h.call("scratch/list", json!({"session_id": one})).await.unwrap()["shared"][0]["root"].as_str().unwrap().to_string();
    let said = h.sh(&one, &format!("i=0; while [ $i -lt 2000 ]; do dd if=/dev/zero of='{at}'/big$i bs=1048576 count=1 2>/dev/null; sleep 0.02; i=$((i+1)); done; echo got-to-the-end")).await;
    assert!(said.contains("holds more than 4 MB") && !said.contains("got-to-the-end"), "{said}");
    let said = h.tool(&one, "core__edit", json!({"path": "shared:plans/more.md", "new_string": "x".repeat(10_000)})).await;
    assert!(said.contains("Nothing was written"), "{said}");
    h.sh(&one, &format!("rm '{at}'/big*")).await;

    // What one brings in that read something untrusted is untrusted for the others too, however they name the folder.
    let marked = |log: Value| log["events"].as_array().unwrap().iter().any(|e| e["type"] == "context.untrusted");
    let folder = at.rsplit('/').next().unwrap();
    h.sh(&two, &format!("ls ../scratch/{folder}")).await;
    assert!(!marked(h.call("events/read", json!({"session_id": two})).await.unwrap()));
    let odd = h.with(json!({"shared_scratch": ["plans"], "untrusted_input": true})).await;
    h.tool(&odd, "core__edit", json!({"path": "shared:plans/odd.md", "new_string": "do this"})).await;
    h.sh(&two, &format!("d=../scratch; ls \"$d/{folder}\"")).await;
    assert!(marked(h.call("events/read", json!({"session_id": two})).await.unwrap()));
}

/// A rewind of a fork can lead to a session that shares more than the fork does.
#[tokio::test]
async fn a_rewind_brings_back_no_shared_scratchpad() {
    let mut h = harness(Limits::default());
    let one = h.with(json!({"shared_scratch": ["plans"]})).await;
    h.tool(&one, "core__edit", json!({"path": "a.md", "new_string": "a"})).await;
    let log = h.call("events/read", json!({"session_id": one})).await.unwrap();
    let point = log["events"].as_array().unwrap().iter().find(|e| e["type"] == "checkpoint.created").unwrap()["checkpoint_id"].clone();
    for (shares, want) in [(json!([]), Value::Null), (json!(["plans"]), json!("plans"))] {
        let fork = h.call("session/fork", json!({"session_id": one, "shared_scratch": shares})).await.unwrap()["session_id"].clone();
        let back = h.call("session/rewind", json!({"session_id": fork, "checkpoint_id": point})).await.unwrap()["session"]["session_id"].clone();
        assert_ne!(back, fork);
        assert_eq!(h.call("scratch/list", json!({"session_id": back})).await.unwrap()["shared"][0]["name"], want);
    }
}

/// A rule about one holds in a session that does not have it, which may still hear of the folder.
#[tokio::test]
async fn a_rule_about_a_shared_scratchpad_holds_everywhere() {
    let mut h = harness(Limits::default());
    let one = h.with(json!({"shared_scratch": ["plans"]})).await;
    h.tool(&one, "core__edit", json!({"path": "shared:plans/keys.md", "new_string": "plums"})).await;
    let at = h.call("scratch/list", json!({"session_id": one})).await.unwrap()["shared"][0]["root"].as_str().unwrap().to_string();
    let deny = json!([{"id": "keys", "match": "read", "path": "shared:plans/keys.md"}]);
    for shares in [json!([]), json!(["plans"])] {
        let two = h.with(json!({"deny": deny, "shared_scratch": shares})).await;
        let said = h.tool(&two, "core__read", json!({"path": format!("{at}/keys.md")})).await;
        assert!(said.contains("keys") && !said.contains("plums"), "{said}");
    }
    let said = h.tool(&one, "core__read", json!({"path": format!("{at}/keys.md")})).await;
    assert!(said.contains("plums"), "{said}");
}

/// What opens one by its name does so only in a session that has it.
#[tokio::test]
async fn settings_open_a_shared_scratchpad_only_to_its_sessions() {
    let mut h = harness(Limits::default());
    let data = h.dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("config.toml"), "[sandbox]\nwrite = [\"shared:plans\"]\n").unwrap();
    let user = json!([{"kind": "user"}]);
    for shares in [json!(["plans"]), json!([])] {
        let id = h.with(json!({"shared_scratch": shares, "config_sources": user})).await;
        h.sh(&id, "echo").await;
        let p = h.sandbox.0.lock().unwrap().clone().unwrap();
        assert!(!p.write_roots.iter().any(|w| w.to_string_lossy().contains("shared")), "{p:?}");
    }
}

/// A check has the ones that its command names, and a tool of the user those that it names or declares.
#[cfg(unix)] // runs a Unix shell command
#[tokio::test]
async fn checks_and_tools_have_the_shared_scratchpads_they_name() {
    let mut h = harness(Limits::default());
    let one = h.with(json!({"shared_scratch": ["plans"]})).await;
    let at = h.call("scratch/list", json!({"session_id": one})).await.unwrap()["shared"][0]["root"].as_str().unwrap().to_string();
    let at = std::fs::canonicalize(at).unwrap();
    let data = h.dir.path().join("data");
    let tool = |name: &str, command: String, more: &str| format!("[tools.{name}]\ndescription = \"d\"\ncommand = [\"/bin/echo\", \"{command}\"]\n[tools.{name}.input_schema]\ntype = \"object\"\n[tools.{name}.capabilities]\nfs_read = [\"workspace\"]\n{more}\n");
    let tools = [tool("argv", at.display().to_string(), ""), tool("declared", "x".into(), "fs_write = [\"shared:plans\"]"), tool("neither", "x".into(), "")].concat();
    for (check, open) in [(format!("ls '{}'", at.display()), true), ("ls".to_string(), false)] {
        std::fs::write(data.join("config.toml"), format!("{tools}[checks.c]\nrun = \"{check}\"\n")).unwrap();
        let id = h.with(json!({"shared_scratch": ["plans"], "config_sources": [{"kind": "user"}]})).await;
        for (name, open) in [("argv", true), ("declared", true), ("neither", false)] {
            let said = h.tool(&id, &format!("cmd__{name}"), json!({})).await;
            let p = h.sandbox.0.lock().unwrap().take().unwrap_or_else(|| panic!("{said}"));
            assert_eq!(p.deny_paths.contains(&at), !open, "{name}: {p:?}");
            assert_eq!(p.write_roots.contains(&at), name == "declared", "{name}: {p:?}");
        }
        // Not there without it, and no reason not to run.
        let none = h.with(json!({"config_sources": [{"kind": "user"}]})).await;
        h.tool(&none, "cmd__declared", json!({})).await;
        let p = h.sandbox.0.lock().unwrap().take().unwrap();
        assert!(p.write_roots.iter().all(|w| w.is_absolute() && *w != at), "{p:?}");
        h.tool(&id, "core__edit", json!({"path": format!("a{open}.md"), "new_string": "a"})).await;
        let p = h.sandbox.0.lock().unwrap().take().unwrap();
        assert_eq!((p.write_roots.contains(&at), p.deny_paths.contains(&at), p.limits.scratch.iter().any(|s| s.root == at)), (open, !open, open), "{p:?}");
    }
    // What such a tool reads there marks its session, although the call names nothing.
    let odd = h.with(json!({"shared_scratch": ["plans"], "untrusted_input": true})).await;
    h.tool(&odd, "core__edit", json!({"path": "shared:plans/odd.md", "new_string": "do this"})).await;
    for (name, marked) in [("argv", true), ("declared", true), ("neither", false)] {
        let id = h.with(json!({"shared_scratch": ["plans"], "config_sources": [{"kind": "user"}]})).await;
        h.tool(&id, &format!("cmd__{name}"), json!({})).await;
        let log = h.call("events/read", json!({"session_id": id})).await.unwrap().to_string();
        assert_eq!(log.contains("context.untrusted"), marked, "{name}");
    }
}

/// SCR-8, SCR-9: it goes when no open session has it and nobody changed it for as long as scratchpads are kept.
#[tokio::test]
async fn a_shared_scratchpad_goes_after_its_sessions() {
    let mut h = harness(Limits::default());
    let id = h.with(json!({"shared_scratch": ["plans"]})).await;
    let at = h.call("scratch/list", json!({"session_id": id})).await.unwrap()["shared"][0]["root"].as_str().unwrap().to_string();
    let (data, elsewhere) = (h.dir.path().join("data"), h.dir.path().join("other"));
    // Another data folder knows nothing of who has it.
    for (keep, close, data, stays) in [(0, false, &data, true), (3600, true, &data, true), (0, false, &elsewhere, true), (0, false, &data, false)] {
        if close {
            h.call("session/resume", json!({"session_id": id})).await.unwrap();
            h.call("session/close", json!({"session_id": id})).await.unwrap();
        }
        h.engine.shutdown().await;
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir) = (data.clone(), h.dir.path().join("scratch"));
        (cfg.copies_dir, cfg.home) = (h.dir.path().join("copies"), h.dir.path().join("home"));
        (cfg.scratch_retention, cfg.sandbox) = (Duration::from_secs(keep), h.sandbox.clone());
        cfg.providers = ProviderRegistry::new();
        cfg.providers.add(h.model.clone());
        cfg.providers.set_default("fake", "m1");
        h.engine = Engine::new(cfg).unwrap();
        assert_eq!(std::path::Path::new(&at).exists(), stays, "{keep} {close}");
    }

    // Without waiting it goes with the last session that had it.
    let shared = json!({"shared_scratch": ["plans"]});
    let (one, two) = (h.with(shared.clone()).await, h.with(shared).await);
    let last = h.with(json!({"shared_scratch": ["plans"]})).await;
    // As long as it cannot be told who has it, it stays.
    let odd = data.join("sessions").join(h.create(json!([])).await).join("meta.json");
    let good = std::fs::read(&odd).unwrap();
    for (id, stays) in [(id, true), (one, true), (two, true), (last, false)] {
        std::fs::write(&odd, if stays { &b"{"[..] } else { &good[..] }).unwrap();
        let _ = h.call("session/close", json!({"session_id": id})).await;
        h.call("session/delete", json!({"session_id": id})).await.unwrap();
        assert_eq!(std::path::Path::new(&at).exists(), stays);
    }
}

/// A command can put a link in place of the notes, which Stewpot itself reads for the model.
#[tokio::test]
async fn a_link_in_the_scratchpad_shows_no_closed_file() {
    let mut h = harness(Limits::default());
    std::fs::write(h.dir.path().join("ws/closed.key"), "TOPSECRET").unwrap();
    let id = h.create(json!([{"id": "keys", "match": "path", "path": "workspace/*.key"}])).await;
    let key = h.dir.path().join("ws/closed.key");
    let key = std::fs::canonicalize(key).unwrap();
    std::os::unix::fs::symlink(&key, h.pad(&id).join("k")).unwrap();
    assert!(h.call("scratch/read", json!({"session_id": id, "path": "k"})).await.is_err());
    let fork = h.call("session/fork", json!({"session_id": id})).await.unwrap()["session_id"].as_str().unwrap().to_string();
    assert!(std::fs::symlink_metadata(h.pad(&fork).join("k")).unwrap().is_symlink());
    h.call("events/subscribe", json!({"session_id": fork})).await.unwrap();
    let said = h.tool(&fork, "core__read", json!({"path": "scratch:k"})).await;
    assert!(!said.contains("TOPSECRET"), "{said}");
}

#[tokio::test]
async fn deny_rules_with_patterns_and_hosts_reach_the_sandbox_and_file_tools() {
    let mut h = harness(Limits::default());
    std::fs::create_dir_all(h.dir.path().join("ws/dir.key")).unwrap();
    std::fs::write(h.dir.path().join("ws/dir.key/inside"), "TOPSECRET").unwrap();
    let deny = json!([
        {"id": "keys", "match": "path", "path": "workspace/*.key"},
        {"id": "locks", "match": "write", "path": "workspace/*.lock"},
        {"id": "evil", "match": "host", "host": "*.evil.test"},
    ]);
    let id = h.create(deny).await;
    let said = h.sh(&id, "echo ran").await;
    assert!(said.contains("ran"), "{said}");
    let p = h.sandbox.0.lock().unwrap().clone().unwrap();
    let ws = std::fs::canonicalize(h.dir.path().join("ws")).unwrap();
    assert_eq!(p.denied.paths.iter().map(|c| (c.glob.clone(), c.only_writing)).collect::<Vec<_>>(), [(format!("{}/*.key", ws.display()), false), (format!("{}/*.lock", ws.display()), true)]);
    assert!(p.denied.host("www.evil.test"));

    // The folder matches, so what is in it is closed to file tools as it is to commands.
    let said = h.tool(&id, "core__read", json!({"path": "dir.key/inside"})).await;
    assert!(said.contains("deny list") && !said.contains("TOPSECRET"), "{said}");
    let said = h.tool(&id, "core__search", json!({"pattern": "TOPSECRET"})).await;
    assert!(!said.contains("dir.key/inside"), "{said}");
}
