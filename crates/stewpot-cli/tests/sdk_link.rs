//! The Rust SDK over a connection that breaks: a real service, and a relay in between that can cut it or lose
//! what the service says.

mod sdk;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sdk::{until, Pot};
use serde_json::{json, Value};
use stewpot::protocol::{ApprovalDecision, ErrorCode, Event, EventKind, SessionCreateParams, SessionForkParams};
use stewpot::{args, Client, Error, LinkState, Session, WsOptions};

fn edit() -> Value {
    json!({"tool_calls": [{"id": "c1", "name": "core.edit", "input": {"path": "new.txt", "new_string": "once"}}]})
}

async fn session(pot: &Pot, client: &Client) -> Session {
    client.sessions().create(SessionCreateParams { workspace: pot.ws().display().to_string(), acknowledge_no_sandbox: true, ..Default::default() }).await.unwrap()
}

async fn stored(s: &Session) -> Vec<Event> {
    s.read_events(args::ReadEvents::default()).await.unwrap().events
}

/// The stored events a client was given are all of them from the first on, in order.
fn complete(seen: &[Event], stored: &[Event]) {
    let seqs: Vec<u64> = seen.iter().filter(|e| !e.ephemeral).map(|e| e.seq).collect();
    let (first, last) = (seqs[0], *seqs.last().unwrap());
    assert_eq!(seqs, stored.iter().map(|e| e.seq).filter(|s| (first..=last).contains(s)).collect::<Vec<_>>());
}

#[tokio::test]
async fn an_approval_is_answered_over_a_new_connection_and_no_event_is_lost() {
    let pot = Pot::start(&json!([edit(), {"text": "written"}]), &[]).await;
    let states = Arc::new(Mutex::new(vec![]));
    let told = states.clone();
    let opts = WsOptions { on_link: Some(Arc::new(move |s| told.lock().unwrap().push(s))), ..Default::default() };
    let client = Client::connect_ws_with(&pot.url(), &pot.token, opts).await.unwrap();
    let s = session(&pot, &client).await;
    let asked = Arc::new(AtomicUsize::new(0));
    let (n, relay, c) = (asked.clone(), pot.relay.clone(), client.clone());
    s.answer_approvals(move |_| {
        n.fetch_add(1, Ordering::SeqCst);
        let (relay, c) = (relay.clone(), c.clone());
        async move {
            relay.cut();
            until(|| !c.connected()).await;
            ApprovalDecision::AllowOnce.into()
        }
    })
    .await
    .unwrap();
    let r = s.run("write it", None).await.unwrap();
    assert_eq!((r.reason.as_str(), r.result.as_deref(), asked.load(Ordering::SeqCst)), ("end_turn", Some("written"), 1));
    assert_eq!(std::fs::read_to_string(pot.ws().join("new.txt")).unwrap(), "once");
    complete(&r.events, &stored(&s).await);
    assert_eq!(*states.lock().unwrap(), [LinkState::Lost, LinkState::Back]);
}

#[tokio::test]
async fn what_was_sent_and_not_answered_happens_once() {
    let pot = Pot::start(&json!([{"text": "one"}, {"text": "two"}]), &[]).await;
    let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let s = session(&pot, &client).await;
    s.run("first", None).await.unwrap();
    let lose = || async {
        pot.relay.deaf.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(400)).await;
        pot.relay.deaf.store(false, Ordering::SeqCst);
        pot.relay.cut();
    };
    let (second, _) = tokio::join!(s.run("second", None), lose());
    assert_eq!(second.unwrap().result.as_deref(), Some("two"));
    let asked: Vec<String> = stored(&s).await.into_iter().filter_map(|e| if let EventKind::TurnStarted { text, .. } = e.kind { Some(text) } else { None }).collect();
    assert_eq!(asked, ["first", "second"]);

    // Everything that makes something has a key, so that it is made once.
    let (copy, _) = tokio::join!(s.fork(SessionForkParams::default()), lose());
    copy.unwrap();
    assert_eq!(client.sessions().list(Default::default()).await.unwrap().sessions.len(), 2);
}

#[tokio::test]
async fn a_killed_service_asks_again_and_the_turn_goes_on_to_its_end() {
    let mut pot = Pot::start(&json!([edit()]), &[]).await;
    let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let s = session(&pot, &client).await;
    let asked = Arc::new(AtomicUsize::new(0));
    let up = Arc::new(tokio::sync::Notify::new());
    let (n, ready) = (asked.clone(), up.clone());
    s.answer_approvals(move |_| {
        n.fetch_add(1, Ordering::SeqCst);
        let ready = ready.clone();
        async move {
            ready.notified().await;
            ApprovalDecision::AllowOnce.into()
        }
    })
    .await
    .unwrap();
    let n = asked.clone();
    let again = async {
        until(|| n.load(Ordering::SeqCst) == 1).await;
        pot.restart(&json!([{"text": "after the restart"}])).await;
        up.notify_one();
    };
    let (r, _) = tokio::join!(s.run("write it", None), again);
    let r = r.unwrap();
    assert_eq!((r.reason.as_str(), r.result.as_deref(), asked.load(Ordering::SeqCst)), ("end_turn", Some("after the restart"), 1));
    let log = stored(&s).await;
    complete(&r.events, &log);
    assert_eq!(log.iter().filter(|e| matches!(e.kind, EventKind::ToolStarted { .. })).count(), 1);
}

#[tokio::test]
async fn a_revoked_token_ends_it_for_good_and_so_does_a_connection_without_reconnect() {
    let pot = Pot::start(&json!([]), &[]).await;
    let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let once = Client::connect_ws_with(&pot.url(), &pot.token, WsOptions { reconnect: false, ..Default::default() }).await.unwrap();
    let mut events = session(&pot, &client).await.events(1).await.unwrap();
    pot.relay.cut();
    until(|| !once.connected()).await;
    assert!(matches!(once.sessions().list(Default::default()).await, Err(Error::Closed)));
    until(|| client.connected()).await;
    let id = pot.run(&["token", "list"]).await.split_whitespace().find(|w| w.starts_with("tok_")).unwrap().to_string();
    pot.run(&["token", "revoke", &id]).await;
    tokio::time::timeout(Duration::from_secs(20), async { while events.recv().await.is_some() {} }).await.expect("the events end");
    assert_eq!(client.sessions().list(Default::default()).await.unwrap_err().code(), Some(ErrorCode::Unauthenticated));
}

#[tokio::test]
async fn tokens_only_go_over_safe_connections() {
    for url in ["ws://pot.example.com:7341", "ws://127.0.0.1.example.com", "ws://192.168.1.5:7341", "http://127.0.0.1:1", "pot"] {
        let e = Client::connect_ws(url, "secret").await.unwrap_err();
        assert_eq!(e.code(), Some(ErrorCode::InvalidParams), "{url}: {e}");
        assert!(!e.to_string().contains("secret"), "{e}");
    }
    let dir = tempfile::tempdir().unwrap();
    let own = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    std::fs::write(&cert, own.cert.pem()).unwrap();
    std::fs::write(&key, own.key_pair.serialize_pem()).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let pot = Pot::start(&json!([]), &["--tls-cert", cert.to_str().unwrap(), "--tls-key", key.to_str().unwrap()]).await;
    let url = format!("wss://localhost:{}", pot.port);
    assert!(matches!(Client::connect_ws(&url, &pot.token).await, Err(Error::Transport(_))));
    let client = Client::connect_ws_with(&url, &pot.token, WsOptions { ca: Some(own.cert.pem()), ..Default::default() }).await.unwrap();
    assert!(client.sessions().list(Default::default()).await.unwrap().sessions.is_empty());
}
