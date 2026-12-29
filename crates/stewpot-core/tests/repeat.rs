//! A call sent twice under one key happens once (PROTO-12, CLD-4).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Asks to run a command in its first answer.
#[derive(Default)]
struct Asks(Mutex<u32>);

#[async_trait]
impl ModelProvider for Asks {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let n = {
            let mut n = self.0.lock().unwrap();
            *n += 1;
            *n
        };
        let call = ContentBlock::ToolUse { id: "c1".into(), name: "core__read".into(), input: json!({"path": "a.txt"}) };
        let (message, stop_reason) = match n {
            1 => (Message { role: Role::Assistant, content: vec![call] }, StopReason::ToolUse),
            _ => (Message::assistant_text("done"), StopReason::EndTurn),
        };
        Ok(ModelResponse { message, stop_reason, usage: Usage::default(), model: req.model.clone() })
    }
}

fn engine(dir: &Path) -> Engine {
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::write(dir.join("ws/a.txt"), "a").unwrap();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = dir.join("data");
    cfg.scratch_dir = dir.join("scratch");
    cfg.home = dir.join("home");
    let mut reg = ProviderRegistry::new();
    reg.add(Arc::new(Asks::default()));
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    Engine::new(cfg).unwrap()
}

fn client(owner: &str) -> ClientCtx {
    ClientCtx {
        client_id: "c_test".into(),
        owner: owner.into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None, agent: None,
        capabilities: Default::default(),
        outbound: mpsc::unbounded_channel().0,
    }
}

async fn session(e: &Engine, c: &ClientCtx, dir: &Path) -> Value {
    e.handle(c, "session/create", json!({"workspace": dir.join("ws")})).await.unwrap()["session_id"].clone()
}

async fn sessions(e: &Engine, c: &ClientCtx) -> usize {
    e.handle(c, "session/list", json!({})).await.unwrap()["sessions"].as_array().unwrap().len()
}

fn records(dir: &Path) -> Vec<PathBuf> {
    let days = std::fs::read_dir(dir.join("data/calls")).unwrap().flatten();
    days.flat_map(|d| std::fs::read_dir(d.path()).unwrap().flatten()).map(|f| f.path()).collect()
}

fn change(record: &Path, f: impl Fn(&mut Value)) {
    let mut v = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    f(&mut v);
    std::fs::write(record, v.to_string()).unwrap();
}

#[tokio::test]
async fn the_same_call_happens_once_also_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (mut e, c) = (engine(dir.path()), client("me"));
    let s = session(&e, &c, dir.path()).await;
    let fork = json!({"session_id": s, "idempotency_key": "k"});
    // At the same time, one after the other, and after a restart.
    let (a, b) = tokio::join!(e.handle(&c, "session/fork", fork.clone()), e.handle(&c, "session/fork", fork.clone()));
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    e.shutdown().await;
    drop(e);
    e = engine(dir.path());
    assert_eq!(e.handle(&c, "session/fork", fork.clone()).await.unwrap(), first);
    assert_eq!(sessions(&e, &c).await, 2);
    // Something else under the same key is refused, and nothing happens.
    let r = e.handle(&c, "session/fork", json!({"session_id": first["session_id"], "idempotency_key": "k"})).await.unwrap_err();
    assert_eq!(r.kind(), ErrorCode::Conflict);
    assert!(r.message.contains("something else"), "{}", r.message);
    assert_eq!(sessions(&e, &c).await, 2);
    // Other methods, owners and tokens have keys of their own.
    let task = json!({"workspace": dir.path().join("ws"), "title": "paint", "idempotency_key": "k"});
    e.handle(&c, "shared_task/add", task.clone()).await.unwrap();
    e.handle(&client("other"), "shared_task/add", task.clone()).await.unwrap();
    e.handle(&c, "shared_task/add", task).await.unwrap();
    for owner in ["me", "other"] {
        assert_eq!(e.handle(&client(owner), "shared_task/list", json!({})).await.unwrap()["tasks"].as_array().unwrap().len(), 1, "{owner}");
    }
    let limited = ClientCtx { sessions: Some(vec![serde_json::from_value(s).unwrap()]), ..client("me") };
    assert_ne!(e.handle(&limited, "session/fork", fork).await.map(|v| v["session_id"].clone()).ok(), Some(first["session_id"].clone()));
}

#[tokio::test]
async fn nothing_of_the_call_is_stored_in_the_clear() {
    let dir = tempfile::tempdir().unwrap();
    let (e, c) = (engine(dir.path()), client("me"));
    let s = session(&e, &c, dir.path()).await;
    e.handle(&c, "turn/steer", json!({"session_id": s, "text": "a private remark", "idempotency_key": "my-key"})).await.unwrap();
    let all = records(dir.path());
    assert_eq!(all.len(), 1);
    let text = std::fs::read_to_string(&all[0]).unwrap();
    assert!(!text.contains("private") && !text.contains("my-key"), "{text}");
}

/// The answer may have a comment or names of files in it, so it is with the session and goes with it.
#[tokio::test]
async fn the_answer_is_deleted_with_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let (e, c) = (engine(dir.path()), client("me"));
    let s = session(&e, &c, dir.path()).await;
    let fork = json!({"session_id": s, "idempotency_key": "k"});
    let first = e.handle(&c, "session/fork", fork.clone()).await.unwrap()["session_id"].as_str().unwrap().to_string();
    assert!(!std::fs::read_to_string(&records(dir.path())[0]).unwrap().contains(&first));
    let kept = dir.path().join("data/sessions").join(s.as_str().unwrap()).join("calls");
    let names = || std::fs::read_dir(&kept).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
    assert!(std::fs::read_to_string(kept.join(&names()[0])).unwrap().contains(&first));
    std::fs::write(kept.join("2026-01-01_a.json"), "{}").unwrap();
    e.handle(&c, "session/fork", json!({"session_id": s, "idempotency_key": "l"})).await.unwrap();
    assert!(names().len() == 2 && !names().contains(&"2026-01-01_a.json".to_string()), "old ones go: {:?}", names());
    e.handle(&c, "session/close", json!({"session_id": s})).await.unwrap();
    let gone = e.handle(&c, "session/delete", json!({"session_id": s, "idempotency_key": "d"})).await.unwrap();
    assert_eq!(e.handle(&c, "session/delete", json!({"session_id": s, "idempotency_key": "d"})).await.unwrap(), gone);
    assert!(!kept.exists());
    assert_eq!(e.handle(&c, "session/fork", fork).await.unwrap_err().kind(), ErrorCode::Conflict);
}

#[tokio::test]
async fn a_call_cut_short_by_a_crash_is_not_guessed_at() {
    let dir = tempfile::tempdir().unwrap();
    let (e, c) = (engine(dir.path()), client("me"));
    let s = session(&e, &c, dir.path()).await;
    let fork = json!({"session_id": s, "idempotency_key": "k"});
    e.handle(&c, "session/fork", fork.clone()).await.unwrap();
    // What a crash in the middle leaves.
    change(&records(dir.path())[0], |v| v["with"] = Value::Null);
    let r = e.handle(&c, "session/fork", fork).await.unwrap_err();
    assert_eq!(r.kind(), ErrorCode::Conflict);
    assert!(r.message.contains("may or may not"), "{}", r.message);
    assert_eq!(sessions(&e, &c).await, 2);
    // What does no harm twice is done again.
    let id = e.handle(&c, "shared_task/add", json!({"workspace": dir.path().join("ws"), "title": "t"})).await.unwrap()["id"].clone();
    std::fs::remove_file(&records(dir.path())[0]).unwrap();
    let remove = json!({"id": id, "idempotency_key": "r"});
    e.handle(&c, "shared_task/remove", remove.clone()).await.unwrap();
    e.handle(&c, "shared_task/remove", remove.clone()).await.unwrap();
    change(&records(dir.path())[0], |v| v["result"] = Value::Null);
    let r = e.handle(&c, "shared_task/remove", remove).await.unwrap_err();
    assert!(r.message.contains("there is no task"), "{}", r.message);
}

#[tokio::test]
async fn a_refused_call_leaves_its_key_free() {
    let dir = tempfile::tempdir().unwrap();
    let (e, c) = (engine(dir.path()), client("me"));
    let gone = json!({"session_id": "0190a000-0000-7000-8000-000000000000", "idempotency_key": "k"});
    assert_eq!(e.handle(&c, "session/fork", gone).await.unwrap_err().kind(), ErrorCode::NotFound);
    let s = session(&e, &c, dir.path()).await;
    e.handle(&c, "session/fork", json!({"session_id": s, "idempotency_key": "k"})).await.unwrap();
    for bad in [json!("x".repeat(201)), json!(""), json!(5)] {
        let r = e.handle(&c, "session/fork", json!({"session_id": s, "idempotency_key": bad})).await.unwrap_err();
        assert_eq!(r.kind(), ErrorCode::InvalidParams);
    }
}

#[tokio::test]
async fn keys_are_forgotten_after_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let (e, c) = (engine(dir.path()), client("me"));
    let s = session(&e, &c, dir.path()).await;
    let fork = json!({"session_id": s, "idempotency_key": "k"});
    let first = e.handle(&c, "session/fork", fork.clone()).await.unwrap();
    change(&records(dir.path())[0], |v| v["at"] = json!("2026-01-01T00:00:00.000Z"));
    assert_ne!(e.handle(&c, "session/fork", fork).await.unwrap(), first);
    let old = dir.path().join("data/calls/2026-01-01");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("a.json"), "{}").unwrap();
    e.shutdown().await;
    drop(e);
    let _e = engine(dir.path());
    assert!(!old.join("a.json").exists() && records(dir.path()).len() == 1);
}

#[tokio::test]
async fn turns_sessions_and_answers() {
    let dir = tempfile::tempdir().unwrap();
    let (e, c) = (engine(dir.path()), client("me"));
    let new = |name: &str| json!({"workspace": dir.path().join("ws"), "name": name, "idempotency_key": "s"});
    let s = e.handle(&c, "session/create", new("a")).await.unwrap()["session_id"].clone();
    assert_eq!(e.handle(&c, "session/create", new("a")).await.unwrap()["session_id"], s);
    assert_eq!(e.handle(&c, "session/create", new("b")).await.unwrap_err().kind(), ErrorCode::Conflict);
    let turn = |text: &str| json!({"session_id": s, "text": text, "idempotency_key": "t"});
    let t = e.handle(&c, "turn/send", turn("go")).await.unwrap();
    assert_eq!(e.handle(&c, "turn/send", turn("go")).await.unwrap(), t);
    let r = e.handle(&c, "turn/send", turn("stop")).await.unwrap_err();
    assert!(r.message.contains("something else"), "{}", r.message);
    let request = loop {
        let open = e.handle(&c, "approval/list", json!({})).await.unwrap();
        if let Some(a) = open["approvals"].get(0) {
            break a["request_id"].clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let answer = |d: &str, k: &str| json!({"session_id": s, "request_id": request, "decision": d, "idempotency_key": k});
    e.handle(&c, "approval/respond", answer("reject", "a")).await.unwrap();
    // The answer to the first try was lost: the same again, and not "no such request".
    e.handle(&c, "approval/respond", answer("reject", "a")).await.unwrap();
    assert_eq!(e.handle(&c, "approval/respond", answer("allow_once", "a")).await.unwrap_err().kind(), ErrorCode::Conflict);
    assert_eq!(e.handle(&c, "approval/respond", answer("allow_once", "b")).await.unwrap_err().kind(), ErrorCode::NotFound);
}
