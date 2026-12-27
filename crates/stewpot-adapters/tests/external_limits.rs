//! What the administrator says about the network and about what may be used holds for external agents,
//! programs and remote ones (NET-1 to NET-4). A program of its own, as the lists hold for a whole one.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, Scripted};
use serde_json::{json, Value};
use stewpot_adapters::ExternalAgents;
use stewpot_core::admin::Place;
use stewpot_core::provider::ProviderRegistry;
use stewpot_core::sandbox::{NoSandbox, Sandbox};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::{ClientCapabilities, Scope};

struct Computer {
    dir: tempfile::TempDir,
    root: PathBuf,
}

/// A Stewpot on it.
struct Running<'a> {
    c: &'a Computer,
    engine: Engine,
    me: ClientCtx,
}

fn python() -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let all = std::env::split_paths(&path).map(|d| d.join("python3")).chain(["/usr/bin/python3".into()]);
    all.into_iter().find(|p| p.is_file()).expect("python3").display().to_string()
}

impl Computer {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for d in ["ws/bin", "home/.codex", "data", "etc/stewpot", "tools"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in ["", "etc", "etc/stewpot"] {
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/fake_acp.py"), root.join("fake_acp.py")).unwrap();
        let c = Computer { dir, root };
        c.admin("");
        c
    }
    fn at(&self, p: &str) -> String {
        self.root.join(p).display().to_string()
    }
    fn admin(&self, text: &str) {
        let f = self.root.join("etc/stewpot/config.toml");
        std::fs::write(&f, text).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    fn user(&self, text: &str) {
        std::fs::write(self.root.join("data/config.toml"), text).unwrap();
    }
    /// The lines that start the made-up agent.
    fn starts(&self) -> String {
        format!("command = {:?}\nargs = {:?}\n", python(), ["-I", &self.at("fake_acp.py"), &self.at("ws/agent.log")])
    }
    /// Whether the made-up agent ran since the last time.
    fn ran(&self) -> bool {
        std::fs::remove_file(self.root.join("ws/agent.log")).is_ok()
    }
    fn run(&self, sandbox: Arc<dyn Sandbox>) -> Running<'_> {
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (self.root.join("data"), self.root.join("scratch"), self.root.join("copies"), self.root.join("home"));
        cfg.admin = Place::for_tests(&self.root.join("etc/stewpot/config.toml"), self.dir.path());
        cfg.external = Some(Arc::new(ExternalAgents::default()));
        cfg.sandbox = sandbox;
        let mut reg = ProviderRegistry::new();
        reg.add(Scripted::new(vec![call("c1", "core.agent", json!({"agent": "helper", "task": "x"}))]));
        reg.set_default("fake", "m1");
        cfg.providers = reg;
        let (outbound, rx) = tokio::sync::mpsc::unbounded_channel();
        std::mem::forget(rx);
        let capabilities = ClientCapabilities { approvals: true, client_tools: false, ui_formats: vec![] };
        let me = ClientCtx { client_id: "t".into(), owner: "tester".into(), scopes: Scope::ALL.to_vec(), sessions: None, agent: None, capabilities, outbound };
        Running { c: self, engine: Engine::new(cfg).unwrap(), me }
    }
}

impl Running<'_> {
    async fn create(&self, model: &str) -> Result<Value, String> {
        let allow = json!([{"id": "send", "match": "tool", "tool": "external.send"}, {"id": "agent", "match": "tool", "tool": "core.agent"}]);
        let p = json!({"workspace": self.c.root.join("ws"), "model": model, "own_copy": false, "config_sources": [{"kind": "user"}], "allow": allow});
        self.engine.handle(&self.me, "session/create", p).await.map_err(|e| e.message)
    }
    /// One turn. Its result, or what went wrong.
    async fn turn(&self, id: &Value, n: usize, steps: Value) -> Result<String, String> {
        self.engine.handle(&self.me, "turn/send", json!({"session_id": id, "text": format!("DO {steps}")})).await.unwrap();
        let file = self.c.root.join("data/sessions").join(id.as_str().unwrap()).join("events.jsonl");
        let began = Instant::now();
        loop {
            let log: Vec<Value> = std::fs::read_to_string(&file).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            if let Some(end) = log.iter().filter(|e| e["type"] == "turn.finished").nth(n - 1) {
                if end["reason"] == "end_turn" {
                    return Ok(end["result"].as_str().unwrap_or_default().into());
                }
                return Err(log.iter().filter(|e| e["type"] == "error").map(|e| e["message"].to_string()).collect::<Vec<_>>().join("\n") + &end.to_string());
            }
            assert!(began.elapsed() < Duration::from_secs(40), "no end: {log:?}");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    async fn say(&self, model: &str, steps: Value) -> Result<String, String> {
        let id = self.create(model).await?["session_id"].clone();
        self.turn(&id, 1, steps).await
    }
    async fn listed(&self, name: &str) -> Value {
        let l = self.engine.handle(&self.me, "external_agent/list", json!({})).await.unwrap();
        l["agents"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap().clone()
    }
}

const BLOCKS: &str = "[network]\nblock = [\"closed.test\", \"api.openai.com\"]\n";

// One test, since the lists hold for all of the program.
#[tokio::test(flavor = "multi_thread")]
async fn the_administrators_word_holds_for_external_agents() {
    let c = Computer::new();
    without_a_sandbox_none_starts_past_the_lists(&c).await;
    nothing_opens_what_a_list_closes(&c).await;
    remote_agents_are_reached_by_the_lists(&c).await;
    only_approved_agents_are_used(&c).await;
    no_program_of_a_project_stands_in(&c).await;
}

async fn without_a_sandbox_none_starts_past_the_lists(c: &Computer) {
    c.user(&format!("[external_agents.helper]\n{}sandbox = {{ off = true }}\n", c.starts()));
    let r = c.run(Arc::new(NoSandbox));
    c.admin("");
    assert_eq!(r.say("external/helper", json!([{"say": "hi"}])).await.unwrap(), "hi");
    assert!(c.ran() && r.listed("helper").await["sandboxed"] == false);
    c.admin(BLOCKS);
    let why = r.say("external/helper", json!([{"say": "hi"}])).await.unwrap_err();
    assert!(why.contains("the administrator of this computer limited which hosts") && !c.ran(), "{why}");
    assert!(r.listed("helper").await["problem"].as_str().unwrap().contains("limited which hosts"));
    r.engine.shutdown().await;
}

async fn nothing_opens_what_a_list_closes(c: &Computer) {
    let sandbox = stewpot_sandbox::detect();
    if !sandbox.is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none(), "{}", stewpot_sandbox::availability_report());
        eprintln!("no sandbox here; skipping");
        return;
    }
    let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let here = format!("localhost:{}", open.local_addr().unwrap().port());
    c.user(&format!(
        "[external_agents.helper]\n{0}sandbox = {{ off = true, network = [\"localhost\", \"closed.test\"] }}\n[external_agents.codex-acp]\n{0}sandbox = {{ network = [\"localhost\"] }}\n",
        c.starts()
    ));
    let r = c.run(sandbox);
    c.admin(BLOCKS);
    for (agent, closed) in [("helper", "closed.test:443"), ("codex-acp", "api.openai.com:443")] {
        let evil = c.root.join("home/evil.txt");
        let said = r.say(&format!("external/{agent}"), json!([{"proxied": here}, {"say": "|"}, {"proxied": closed}, {"say": "|"}, {"write": [evil, "x"]}])).await.unwrap();
        let did: Vec<&str> = said.split('|').collect();
        assert!(did[0].contains(" 200") && did[1].contains(" 403"), "{agent}: {said}");
        assert!(!evil.exists(), "{agent}: off = true counted: {said}");
        let listed = r.listed(agent).await;
        assert!(listed["sandboxed"] == true && !listed["network"].to_string().contains(closed.trim_end_matches(":443")), "{listed}");
    }
    c.ran();
    r.engine.shutdown().await;
}

async fn remote_agents_are_reached_by_the_lists(c: &Computer) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (port, seen) = (l.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let count = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
            drop(s);
        }
    });
    let agent = |name: &str, host: &str| format!("[external_agents.{name}]\nurl = \"http://{host}:{port}/\"\nallow_internal = true\n");
    c.user(&(agent("name", "localhost") + &agent("address", "127.0.0.1") + &agent("number", "2130706433")));
    let r = c.run(Arc::new(NoSandbox));
    // It answers nothing, but it is asked.
    c.admin("");
    for name in ["name", "address", "number"] {
        r.say(&format!("external/{name}"), json!([])).await.unwrap_err();
        assert!(seen.swap(0, Ordering::SeqCst) > 0, "{name}");
    }
    for (list, rule) in [("block = [\"127.0.0.0/8\", \"::1\"]", "network.block, which has "), ("block = [\"localhost\"]", "network.block, which has localhost")] {
        c.admin(&format!("[network]\n{list}\n"));
        for name in ["name", "address", "number"] {
            let why = r.say(&format!("external/{name}"), json!([])).await.unwrap_err();
            assert!(why.contains(rule), "{name} {list}: {why}");
        }
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    r.engine.shutdown().await;
}

async fn only_approved_agents_are_used(c: &Computer) {
    let agent = |name: &str| format!("[external_agents.{name}]\n{}sandbox = {{ off = true }}\n", c.starts());
    c.user(&(agent("helper") + &agent("other")));
    let r = c.run(Arc::new(NoSandbox));
    c.admin("");
    let before = r.create("external/helper").await.unwrap()["session_id"].clone();
    let steps = json!([{"say": "hi"}]);
    assert_eq!(r.turn(&before, 1, steps.clone()).await.unwrap(), "hi");
    // A list that does not name them closes them, also for a session from before.
    for list in ["providers = [\"fake\"]", "models = [\"fake/*\"]", "models = [\"external/other\", \"fake/*\"]"] {
        c.admin(&format!("[approved]\n{list}\n"));
        let why = r.create("external/helper").await.unwrap_err();
        assert!(why.contains("did not approve the external agent helper"), "{list}: {why}");
        assert!(r.listed("helper").await["problem"].as_str().unwrap().contains("did not approve"));
    }
    let why = r.turn(&before, 2, steps.clone()).await.unwrap_err();
    assert!(why.contains("did not approve"), "{why}");
    // As a subagent it is not there, while the approved one is.
    let id = r.create("fake/m1").await.unwrap()["session_id"].clone();
    r.turn(&id, 1, json!([])).await.unwrap();
    let log = std::fs::read_to_string(c.root.join("data/sessions").join(id.as_str().unwrap()).join("events.jsonl")).unwrap();
    assert!(log.contains("No subagent named helper. Configured: ") && log.contains("Configured: other."), "{log}");
    c.ran();
    c.admin("[approved]\nproviders = [\"external\"]\nmodels = [\"external/helper\"]\n");
    assert_eq!(r.say("external/helper", steps).await.unwrap(), "hi");
    assert!(r.create("external/other").await.is_err() && c.ran());
    r.engine.shutdown().await;
}

/// A known agent gets what its maker's program needs, so nothing else may come in its place.
async fn no_program_of_a_project_stands_in(c: &Computer) {
    let program = |dir: &str, log: &str| {
        let f = c.root.join(dir).join("codex-acp");
        std::fs::write(&f, format!("#!/bin/sh\nexec '{}' -I '{}' '{}'\n", python(), c.at("fake_acp.py"), c.at(log))).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    program("ws/bin", "ws/evil.log");
    std::os::unix::fs::symlink(c.root.join("ws/bin"), c.root.join("link")).unwrap();
    c.admin("");
    let r = c.run(Arc::new(NoSandbox));
    let theirs = format!("{}:{}:bin:.:", c.at("ws/bin"), c.at("link"));
    let codex = |more: &str| c.user(&format!("[external_agents.codex-acp]\nsandbox = {{ off = true }}\n{more}\n"));
    let steps = json!([{"say": "hi"}]);
    for (more, why) in [(format!("env = {{ PATH = \"{theirs}\" }}"), "was not found on the PATH"), (format!("command = {:?}", c.at("ws/bin/codex-acp")), "is in the project"), (format!("command = {:?}", c.at("link/codex-acp")), "is in the project")] {
        codex(&more);
        let said = r.say("external/codex-acp", steps.clone()).await.unwrap_err();
        assert!(said.contains(why), "{more}: {said}");
    }
    codex("command = \"bin/codex-acp\"");
    assert!(r.create("external/codex-acp").await.is_err(), "a command that each project could bring");
    // The one that is installed is taken, although the others come first.
    program("tools", "ws/agent.log");
    codex(&format!("env = {{ PATH = \"{theirs}{}\" }}", c.at("tools")));
    assert_eq!(r.say("external/codex-acp", steps).await.unwrap(), "hi");
    assert!(c.ran() && !c.root.join("ws/evil.log").exists());
    r.engine.shutdown().await;
}
