//! A computer without a sandbox, while the administrator limits the network: nothing could hold a
//! program to that, so none starts (NET-3). A program of its own, as the lists hold for a whole one.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use serde_json::json;
use stewpot_core::admin::Place;
use stewpot_core::sandbox::NoSandbox;
use stewpot_core::{ClientCtx, Engine, EngineConfig};

const PROGRAMS: [&str; 3] = ["hook", "server", "guardrail"];

#[tokio::test(flavor = "multi_thread")]
async fn without_a_sandbox_no_program_starts_past_the_administrators_lists() {
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    for d in ["ws", "data", "etc", "etc/stewpot"] {
        std::fs::create_dir_all(at(d)).unwrap();
        std::fs::set_permissions(at(d), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let touch = |name: &str| at(name).display().to_string();
    let config = format!(
        "[[hooks]]\nname = \"h\"\nevent = \"SessionStart\"\ncommand = \"touch '{}'\"\nsandbox = {{ off = true }}\n[mcp_servers.s]\ncommand = \"/usr/bin/touch\"\nargs = [\"{}\"]\n\
         [[guardrails.rule]]\nname = \"g\"\nat = [\"request\"]\nrun = \"touch '{}'\"\n",
        touch("hook"), touch("server"), touch("guardrail"),
    );
    std::fs::write(at("data/config.toml"), config).unwrap();
    std::fs::write(at("script.json"), json!({"steps": [{"text": "pong"}]}).to_string()).unwrap();
    let admin = at("etc/stewpot/config.toml");

    let ran = || PROGRAMS.map(|f| at(f).exists());
    // The first time shows that all start when nothing is limited.
    for (text, starts) in [("", true), ("[network]\nblock = [\"evil.test\"]\n", false)] {
        std::fs::write(&admin, text).unwrap();
        std::fs::set_permissions(&admin, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir) = (at("data"), at("scratch"), at("copies"));
        cfg.admin = Place::for_tests(&admin, dir.path());
        cfg.sandbox = Arc::new(NoSandbox);
        cfg.providers.add(Arc::new(stewpot_providers::FakeProvider::from_file(at("script.json")).unwrap()));
        cfg.providers.set_default("fake", "fake-model");
        cfg.mcp = Some(Arc::new(stewpot_mcp::McpBroker::new(Default::default())));
        let engine = Engine::new(cfg).unwrap();
        let (outbound, _keep) = tokio::sync::mpsc::unbounded_channel();
        let scopes = stewpot_protocol::Scope::ALL.to_vec();
        let me = ClientCtx { client_id: "c".into(), owner: "tester".into(), scopes, sessions: None, agent: None, capabilities: Default::default(), outbound };
        let made = engine.handle(&me, "session/create", json!({"workspace": at("ws"), "config_sources": [{"kind": "user"}]})).await.unwrap();
        engine.handle(&me, "turn/send", json!({"session_id": made["session_id"], "text": "ping"})).await.unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(if starts { 15 } else { 2 });
        while std::time::Instant::now() < until && !ran().iter().all(|r| *r) {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(ran(), [starts; 3], "hook, server, guardrail");
        engine.shutdown().await;
        for f in PROGRAMS {
            let _ = std::fs::remove_file(at(f));
        }
    }
}
