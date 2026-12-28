//! The test kit, used as a program with this SDK would (SDK-9).

use serde_json::{json, Value};
use stewpot::protocol::{ErrorCode, Event, RpcError, SessionCreateParams};
use stewpot::testing::{collect, FakeCore, Recording};
use stewpot::Error;

fn event(seq: u64, kind: Value) -> Event {
    let mut e = json!({"session_id": "s1", "seq": seq, "ts": "2026-01-01T00:00:00.000Z", "turn_id": "t1", "provenance": "system"});
    e.as_object_mut().unwrap().extend(kind.as_object().unwrap().clone());
    serde_json::from_value(e).unwrap()
}

fn recording() -> Recording {
    let session = json!({"session_id": "s1", "workspace": "/w", "mode": "manual", "model": "fake/m", "created_at": "2026-01-01T00:00:00.000Z", "last_seq": 4, "state": "idle"});
    let events = vec![
        event(1, json!({"type": "turn.started", "text": "hi"})),
        event(1, json!({"type": "model.delta", "text": "hel", "ephemeral": true})),
        event(1, json!({"type": "model.delta", "text": "lo", "ephemeral": true})),
        event(2, json!({"type": "model.message", "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]}, "model": "fake/m", "stop_reason": "end_turn", "usage": {}})),
        event(3, json!({"type": "turn.finished", "reason": "end_turn", "result": "hello"})),
    ];
    Recording { session: serde_json::from_value(session).unwrap(), events }
}

#[tokio::test]
async fn a_recording_plays_the_same_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.json");
    recording().save(&file).unwrap();
    let r = Recording::load(&file).unwrap();
    assert_eq!(r, recording());
    for _ in 0..2 {
        let client = r.replay().connect().await.unwrap();
        let session = client.create_session(SessionCreateParams { workspace: "/w".into(), ..Default::default() }).await.unwrap();
        let out = session.run("hi", None).await.unwrap();
        assert_eq!((out.result.as_deref(), &out.messages[..], &*out.turn_id), (Some("hello"), &["hello".to_string()][..], "t1"));
        assert_eq!(out.events, r.events);
        assert_eq!(session.send("again", None).await.unwrap_err().code(), Some(ErrorCode::Conflict));
    }
}

#[tokio::test]
async fn the_stand_in_answers_as_told_and_can_go_away() {
    let core = recording().replay();
    core.on("schedule/list", |_| Err(RpcError::forbidden("not you")));
    let client = core.connect().await.unwrap();
    assert_eq!(client.request("schedule/list", json!({"a": 1})).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
    assert_eq!(client.request("agent/list", json!({})).await.unwrap_err().code(), Some(ErrorCode::MethodNotFound));
    assert_eq!((core.calls("schedule/list"), core.requests().len()), (vec![json!({"a": 1})], 3));

    let session = client.create_session(SessionCreateParams { workspace: "/w".into(), ..Default::default() }).await.unwrap();
    let (mut all, mut other) = (session.events(1).await.unwrap(), session.events(1).await.unwrap());
    recording().events.iter().for_each(|e| core.emit(e));
    assert_eq!(collect(&mut all).await, recording().events);
    collect(&mut other).await;
    core.disconnect();
    assert!(other.recv().await.is_none());
    assert!(matches!(client.request("schedule/list", json!({})).await, Err(Error::Closed)));
    // Another client of a core that is not told anything.
    assert!(FakeCore::new().connect().await.unwrap().connected());
}
