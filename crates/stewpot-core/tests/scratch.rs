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
        let p = json!({"workspace": self.dir.path().join("ws"), "deny": deny, "allow": [{"id": "all", "match": "tool", "tool": "*"}]});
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
