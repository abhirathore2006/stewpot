//! A computer without a sandbox: the parts of a plugin that are promised one do not run (PLG-6).
#![cfg(unix)]

use std::sync::Arc;

use serde_json::json;
use stewpot_core::admin::Place;
use stewpot_core::sandbox::NoSandbox;
use stewpot_core::{ClientCtx, Engine, EngineConfig};

/// The parts of a plugin that say what they may use are promised a sandbox. Without one they do not run, unless
/// the user lets that very part run all the same (PLG-6).
#[tokio::test(flavor = "multi_thread")]
async fn without_a_sandbox_no_part_of_a_plugin_starts_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    for d in ["ws", "data", "kit"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    let touch = |name: &str| at(name).display().to_string();
    std::fs::write(
        at("kit/stewpot-plugin.toml"),
        format!(
            "api_version = 2\nname = \"acme\"\nversion = \"1\"\n[tools.t]\ndescription = \"t\"\ncommand = [\"touch\", \"{}\"]\neffect = \"read_only\"\n\
             [[hooks]]\nname = \"h\"\nevent = \"SessionStart\"\ncommand = \"touch\"\nargs = [\"{}\"]\n[mcp_servers.s]\ncommand = \"touch\"\nargs = [\"{}\"]\n",
            touch("tool"), touch("hook"), touch("server"),
        ),
    )
    .unwrap();
    std::fs::write(at("script.json"), json!({"steps": [{"text": "", "tool_calls": [{"name": "plugin.acme.t", "input": {}}]}, {"text": "done"}]}).to_string()).unwrap();
    let parts = ["tool", "hook", "server"];
    let names = [("tool", "t"), ("hook", "h"), ("server", "s")];
    let mut installed = false;
    for allowed in [None, Some(0), Some(1), Some(2)] {
        let more = allowed.map(|i: usize| format!("[[sandbox.allow]]\nfrom = \"plugin:acme\"\n{} = \"{}\"\noff = true\n", names[i].0, names[i].1)).unwrap_or_default();
        std::fs::write(at("data/config.toml"), format!("[[allow]]\nid = \"kit\"\nmatch = \"tool\"\ntool = \"plugin.acme.*\"\n{more}")).unwrap();
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir) = (at("data"), at("scratch"), at("copies"));
        cfg.admin = Place::for_tests(&at("none.toml"), dir.path());
        cfg.sandbox = Arc::new(NoSandbox);
        cfg.providers.add(Arc::new(stewpot_providers::FakeProvider::from_file(at("script.json")).unwrap()));
        cfg.providers.set_default("fake", "fake-model");
        cfg.mcp = Some(Arc::new(stewpot_mcp::McpBroker::new(Default::default())));
        let engine = Engine::new(cfg).unwrap();
        if !installed {
            engine.plugin_install(&at("kit"), None).unwrap();
            installed = true;
        }
        let (outbound, mut events) = tokio::sync::mpsc::unbounded_channel();
        let scopes = stewpot_protocol::Scope::ALL.to_vec();
        let me = ClientCtx { client_id: "c".into(), owner: "tester".into(), scopes, sessions: None, agent: None, capabilities: Default::default(), outbound };
        let made = engine.handle(&me, "session/create", json!({"workspace": at("ws"), "config_sources": [{"kind": "user"}]})).await.unwrap();
        engine.handle(&me, "events/subscribe", json!({"session_id": made["session_id"]})).await.unwrap();
        engine.handle(&me, "turn/send", json!({"session_id": made["session_id"], "text": "go"})).await.unwrap();
        let mut log = String::new();
        let ended = async {
            while !log.contains("turn.finished") {
                log += &format!("{:?}\n", events.recv().await.unwrap());
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), ended).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let ran: Vec<bool> = parts.iter().map(|p| at(p).exists()).collect();
        assert_eq!(ran, (0..3).map(|i| allowed == Some(i)).collect::<Vec<_>>(), "with {allowed:?} let out: {parts:?}\n{log}");
        engine.shutdown().await;
        parts.iter().for_each(|p| drop(std::fs::remove_file(at(p))));
    }
}
