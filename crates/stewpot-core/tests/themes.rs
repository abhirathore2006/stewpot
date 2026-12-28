//! `theme/list` and `theme/get` (PLG-12).

use serde_json::{json, Value};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;

fn client(sessions: Option<Vec<SessionId>>) -> ClientCtx {
    ClientCtx { client_id: "c".into(), owner: "me".into(), scopes: vec![Scope::ReadEvents], sessions, agent: None, capabilities: Default::default(), outbound: tokio::sync::mpsc::unbounded_channel().0 }
}

#[tokio::test]
async fn clients_get_the_users_themes_and_hear_what_is_wrong() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("data/themes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dusk.toml"), "name = \"Dusk\"\nbase = \"dark\"\n[colors]\nground = \"#1e1a2b\"\nadded = \"#ffffff\"\n").unwrap();
    std::fs::write(dir.join("fog.toml"), "name = \"Fog\"\nbase = \"dark\"\n[colors]\nground = \"#999999\"\n").unwrap();
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir) = (t.path().join("data"), t.path().join("scratch"), t.path().join("copies"));
    let engine = Engine::new(cfg).unwrap();
    let ask = |method: &'static str, p: Value| {
        let engine = engine.clone();
        async move { engine.handle(&client(None), method, p).await }
    };
    let l: ThemeListResult = serde_json::from_value(ask("theme/list", json!({})).await.unwrap()).unwrap();
    assert_eq!((l.themes.len(), l.themes[4].id.as_str(), l.refused.len(), l.refused[0].file.as_str()), (5, "dusk", 1, "fog.toml"));
    let g: ThemeGetResult = serde_json::from_value(ask("theme/get", json!({"id": "dusk"})).await.unwrap()).unwrap();
    assert_eq!((g.page["ground"].as_str(), g.page_states["added"].as_str(), g.page.len(), g.page_states.len()), ("#1e1a2b", "#ffffff", 1, 1));
    // Gone and not usable are told apart, and the second says why.
    assert_eq!(ask("theme/get", json!({"id": "dawn"})).await.unwrap_err().kind(), ErrorCode::NotFound);
    let e = ask("theme/get", json!({"id": "fog"})).await.unwrap_err();
    assert!(e.kind() == ErrorCode::Conflict && e.message.contains("on ground has a contrast of"), "{e}");
    // Who may see only some sessions learns nothing about the user's computer.
    for (method, p) in [("theme/list", json!({})), ("theme/get", json!({"id": "dusk"}))] {
        assert_eq!(engine.handle(&client(Some(vec![])), method, p).await.unwrap_err().kind(), ErrorCode::Forbidden);
    }
}
