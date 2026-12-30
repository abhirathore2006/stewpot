//! Connection-loop behaviour over in-memory streams.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{engine, err_code, init_params, Client};
use proptest::prelude::*;
use serde_json::json;
use stewpot_auth::TokenIssuer;
use stewpot_protocol::limits::Limits;
use stewpot_protocol::Scope;
use stewpot_server::{AuthMode, ConnConfig, Identity};

fn trusted(scopes: Vec<Scope>) -> AuthMode {
    AuthMode::Trusted(Identity {
        owner: "alice".into(),
        scopes,
        sessions: None, agent: None,
    })
}

fn token_mode(issuer: &Arc<TokenIssuer>) -> AuthMode {
    AuthMode::Token {
        issuer: issuer.clone(),
        preauth: None,
    }
}

#[tokio::test]
async fn malformed_frame_gets_parse_error_and_connection_survives() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::ReadEvents]),
        ConnConfig::default(),
    );
    c.send_raw("{not json").await;
    let r = c.recv().await.unwrap();
    assert_eq!(err_code(&r).as_deref(), Some("parse_error"));
    assert_eq!(r["id"], json!(null));
    assert_eq!(r["error"]["code"], json!(-32700));
    c.send_bytes(b"\xff\xfe\xfd\n").await;
    assert_eq!(
        err_code(&c.recv().await.unwrap()).as_deref(),
        Some("parse_error")
    );
    // Valid JSON, invalid request: the ID is recovered for correlation.
    c.send_raw(r#"{"jsonrpc":"1.0","id":41,"method":"x"}"#)
        .await;
    let r = c.recv().await.unwrap();
    assert_eq!(err_code(&r).as_deref(), Some("invalid_request"));
    assert_eq!(r["id"], json!(41));
    assert!(c.init(None).await.get("result").is_some());
}

#[tokio::test]
async fn oversized_and_deep_frames_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::ReadEvents]),
        ConnConfig::default(),
    );
    // Bigger than the default 16 MiB limit.
    let big = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"pad":"{}"}}}}"#,
        "a".repeat(17 << 20)
    );
    c.send_raw(&big).await;
    let r = c.recv().await.unwrap();
    assert_eq!(err_code(&r).as_deref(), Some("invalid_request"), "{r}");
    let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    c.send_raw(&deep).await;
    let r = c.recv().await.unwrap();
    assert_eq!(err_code(&r).as_deref(), Some("invalid_request"));
    let deep_obj = format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"initialize","params":{}1{}}}"#,
        "[".repeat(10_000),
        "]".repeat(10_000)
    );
    c.send_raw(&deep_obj).await;
    assert_eq!(
        err_code(&c.recv().await.unwrap()).as_deref(),
        Some("invalid_request")
    );
    assert!(c.init(None).await.get("result").is_some());
}

#[tokio::test]
async fn custom_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnConfig {
        limits: Limits {
            max_bytes: 1024,
            max_depth: 8,
        },
        ..ConnConfig::default()
    };
    let mut c = Client::spawn(engine(dir.path()), trusted(vec![Scope::ReadEvents]), cfg);
    c.send_raw(&"x".repeat(100_000)).await;
    assert_eq!(
        err_code(&c.recv().await.unwrap()).as_deref(),
        Some("invalid_request")
    );
    c.send_raw(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"a","params":{}{}}}"#,
        "[".repeat(9),
        "]".repeat(9)
    ))
    .await;
    assert_eq!(
        err_code(&c.recv().await.unwrap()).as_deref(),
        Some("invalid_request")
    );
    assert!(c.init(None).await.get("result").is_some());
}

#[tokio::test]
async fn requests_before_initialize_are_unauthenticated() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::Administer]),
        ConnConfig::default(),
    );
    let r = c.call("session/list", json!({})).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    assert_eq!(r["error"]["code"], json!(-32001));
    // Unknown methods too: nothing is dispatched before initialize.
    let r = c.call("no/such", json!({})).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    let init = c.init(None).await;
    assert!(init["result"]["client_id"]
        .as_str()
        .unwrap()
        .starts_with("c_"));
    let r = c.call("session/list", json!({})).await;
    assert_ne!(err_code(&r).as_deref(), Some("unauthenticated"));
    let r = c.call("initialize", init_params()).await;
    assert_eq!(err_code(&r).as_deref(), Some("conflict"));
}

#[tokio::test]
async fn bad_initialize_params_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::ReadEvents]),
        ConnConfig::default(),
    );
    let r = c.call("initialize", json!({"nope": 1})).await;
    assert_eq!(err_code(&r).as_deref(), Some("invalid_params"));
    let mut p = init_params();
    p["protocol_version"] = json!("9.0");
    let r = c.call("initialize", p).await;
    assert_eq!(err_code(&r).as_deref(), Some("version_mismatch"));
    assert!(c.init(None).await.get("result").is_some());
}

#[tokio::test]
async fn notifications_get_no_response() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::ReadEvents]),
        ConnConfig::default(),
    );
    // Before and after initialize.
    c.send_raw(r#"{"jsonrpc":"2.0","method":"session/list","params":{}}"#)
        .await;
    c.send_raw(r#"{"jsonrpc":"2.0","method":"initialize","params":{}}"#)
        .await;
    assert!(c.init(None).await.get("result").is_some());
    c.send_raw(r#"{"jsonrpc":"2.0","method":"session/list","params":{}}"#)
        .await;
    c.send_raw(r#"{"jsonrpc":"2.0","method":"bogus/method"}"#)
        .await;
    let r = c.call("flags/list", json!({})).await;
    assert_eq!(r["id"], json!(2));
}

#[tokio::test]
async fn token_failures_are_refused_and_connection_closes() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let issuer = Arc::new(TokenIssuer::open(&data).unwrap());
    let mut c = Client::spawn(
        engine(dir.path()),
        token_mode(&issuer),
        ConnConfig::default(),
    );

    // Garbage token.
    let r = c.init(Some("stp_garbage.token")).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    assert!(
        !r.to_string().contains("garbage"),
        "error must not echo the token"
    );

    // Expired: issued an hour ago with a one-minute lifetime.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let past = Arc::new(AtomicU64::new(now - 3600));
    let p2 = past.clone();
    let old =
        TokenIssuer::open_with_clock(&data, Arc::new(move || p2.load(Ordering::SeqCst))).unwrap();
    let (expired, _) = old
        .issue(
            "alice",
            &[Scope::ReadEvents],
            Some(Duration::from_secs(60)),
            None,
            None,
        )
        .unwrap();
    let r = c.init(Some(&expired)).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    assert!(r["error"]["message"].as_str().unwrap().contains("expired"));

    // Revoked.
    let (revoked, info) = issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    issuer.revoke(&info.id).unwrap();
    let r = c.init(Some(&revoked)).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));

    // Three failures: the server hangs up.
    assert!(c.recv().await.is_none());
    tokio::time::timeout(Duration::from_secs(5), &mut c.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn token_from_another_key_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let other = TokenIssuer::open(&dir.path().join("other")).unwrap();
    let (tok, _) = other
        .issue("alice", &[Scope::Administer], None, None, None)
        .unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        token_mode(&issuer),
        ConnConfig::default(),
    );
    assert_eq!(
        err_code(&c.init(Some(&tok)).await).as_deref(),
        Some("unauthenticated")
    );
}

#[tokio::test]
async fn revocation_takes_effect_on_open_connections() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let (tok, info) = issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        token_mode(&issuer),
        ConnConfig::default(),
    );
    assert!(c.init(Some(&tok)).await.get("result").is_some());
    let r = c.call("flags/list", json!({})).await;
    assert_ne!(err_code(&r).as_deref(), Some("unauthenticated"));
    // Revoked by "another process" (a separate issuer instance on the same dir).
    TokenIssuer::open(&dir.path().join("data"))
        .unwrap()
        .revoke(&info.id)
        .unwrap();
    let r = c.call("flags/list", json!({})).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    assert!(
        c.recv().await.is_none(),
        "connection closed after revocation"
    );
}

/// A client that only listens asks nothing, so its token is looked at all the same (CSEC-7).
#[tokio::test]
async fn revocation_ends_a_connection_that_only_listens() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let (tok, info) = issuer.issue("alice", &[Scope::ReadEvents], None, None, None).unwrap();
    let mut c = Client::spawn(engine(dir.path()), token_mode(&issuer), ConnConfig::default());
    assert!(c.init(Some(&tok)).await.get("result").is_some());
    issuer.revoke(&info.id).unwrap();
    assert!(c.recv().await.is_none());
}

/// Whoever does not sign in holds a place that others need (CSEC-4).
#[tokio::test]
async fn a_client_has_to_sign_in_soon() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let (tok, _) = issuer.issue("alice", &[Scope::ReadEvents], None, None, None).unwrap();
    let engine = engine(dir.path());
    let soon = || ConnConfig { sign_in_timeout: Duration::from_millis(300), ..ConnConfig::default() };
    let mut silent = Client::spawn(engine.clone(), token_mode(&issuer), soon());
    let mut signed_in = Client::spawn(engine.clone(), token_mode(&issuer), soon());
    // The program that started it is asked for no token, and has no hurry.
    let mut own = Client::spawn(engine, trusted(Scope::ALL.to_vec()), soon());
    assert!(signed_in.init(Some(&tok)).await.get("result").is_some());
    assert!(silent.recv().await.is_none());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(signed_in.call("flags/list", json!({})).await.get("result").is_some());
    assert!(own.init(None).await.get("result").is_some());
}

/// What a client does not read would fill the memory (CSEC-4).
#[tokio::test]
async fn a_client_that_does_not_read_is_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let (tok, _) = issuer.issue("alice", &[Scope::ReadEvents], None, None, None).unwrap();
    let mut c = Client::spawn(engine(dir.path()), token_mode(&issuer), ConnConfig { write_timeout: Duration::from_millis(300), ..ConnConfig::default() });
    assert!(c.init(Some(&tok)).await.get("result").is_some());
    for id in 10..60 {
        c.send_raw(&json!({"jsonrpc": "2.0", "id": id, "method": "flags/list", "params": {}}).to_string()).await;
    }
    tokio::time::timeout(Duration::from_secs(15), &mut c.task).await.expect("the connection ends").unwrap();
}

#[tokio::test]
async fn session_binding_and_owner_come_from_token() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let (tok, _) = issuer
        .issue(
            "bob",
            &stewpot_auth::presets::automation(),
            None,
            None,
            None,
        )
        .unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        token_mode(&issuer),
        ConnConfig::default(),
    );
    let r = c.init(Some(&tok)).await;
    let scopes = r["result"]["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 3);
    assert!(!scopes.contains(&json!("change_mode")));
    let methods = r["result"]["methods"].as_array().unwrap();
    assert!(methods.contains(&json!("approval/respond")));
    assert!(!methods.contains(&json!("config/get")));
}

#[tokio::test]
async fn rate_limit_applies_per_connection() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnConfig {
        rate_burst: 4,
        rate_per_sec: 0.01,
        ..ConnConfig::default()
    };
    let mut c = Client::spawn(engine(dir.path()), trusted(vec![Scope::ReadEvents]), cfg);
    assert!(c.init(None).await.get("result").is_some());
    let mut limited = 0;
    for _ in 0..10 {
        let r = c.call("flags/list", json!({})).await;
        if err_code(&r).as_deref() == Some("rate_limited") {
            assert!(r["error"]["data"]["retry_after_ms"].as_u64().unwrap() > 0);
            assert_eq!(r["error"]["data"]["retryable"], json!(true));
            limited += 1;
        }
    }
    assert_eq!(limited, 7);
}

/// SDK-8: a model of a program sends hundreds of pieces, and Stewpot may wait for an answer in a request of the same program.
#[tokio::test]
async fn answers_of_a_program_wait_for_no_place_and_no_limit() {
    let dir = tempfile::tempdir().unwrap();
    let slow = ConnConfig { rate_burst: 4, rate_per_sec: 0.01, ..ConnConfig::default() };
    for (scope, limited) in [(Scope::Administer, 0), (Scope::ReadEvents, 5)] {
        let mut c = Client::spawn(engine(dir.path()), trusted(vec![scope]), slow.clone());
        c.init(None).await;
        let mut n = 0;
        for _ in 0..8 {
            n += u32::from(err_code(&c.call("program/stream", json!({"id": "a", "text": "x"})).await).as_deref() == Some("rate_limited"));
        }
        assert_eq!(n, limited, "{scope:?}");
    }
    let one = ConnConfig { max_in_flight: 1, ..ConnConfig::default() };
    let mut c = Client::spawn(engine(dir.path()), trusted(vec![Scope::Administer]), one);
    c.init(None).await;
    c.call("program/serve", json!({"parts": [{"part": "memory", "name": "shelf"}, {"part": "provider", "name": "mine"}]})).await;
    for i in 0..3 {
        c.send_raw(&json!({"jsonrpc": "2.0", "id": format!("s{i}"), "method": "session/create", "params": {"workspace": dir.path(), "memory": "shelf", "model": "client.mine/m"}}).to_string()).await;
    }
    let (mut open, mut taken) = (0, 0);
    while open < 3 {
        let m = c.recv().await.unwrap();
        if m["method"] == "program.asked" {
            let id = &m["params"]["id"];
            c.send_raw(&json!({"jsonrpc": "2.0", "id": "a", "method": "program/answer", "params": {"id": id, "output": {"entries": []}}}).to_string()).await;
        } else if m["id"] == "a" {
            assert!(m["error"].is_null(), "{m}");
            taken += 1;
        } else if m["id"].as_str().is_some_and(|i| i.starts_with('s')) {
            assert!(m["error"].is_null(), "{m}");
            open += 1;
        }
    }
    assert!(taken >= 3);
}

/// While a large request waits for its place, too.
#[tokio::test]
async fn a_revoked_token_ends_a_connection_that_waits_for_a_place() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("auth")).unwrap());
    let (token, info) = issuer.issue("local", &[Scope::Administer, Scope::SendTurns, Scope::ReadEvents], None, None, None).unwrap();
    let mut c = Client::spawn(engine(dir.path()), token_mode(&issuer), ConnConfig { max_in_flight: 1, ..ConnConfig::default() });
    c.init(Some(&token)).await;
    c.call("program/serve", json!({"parts": [{"part": "memory", "name": "shelf"}, {"part": "provider", "name": "mine"}]})).await;
    c.send_raw(&json!({"jsonrpc": "2.0", "id": "s", "method": "session/create", "params": {"workspace": dir.path(), "memory": "shelf", "model": "client.mine/m"}}).to_string()).await;
    while c.recv().await.unwrap()["method"] != "program.asked" {}
    c.send_raw(&json!({"jsonrpc": "2.0", "id": "big", "method": "flags/list", "params": {"x": "y".repeat(100_000)}}).to_string()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    issuer.revoke(&info.id).unwrap();
    tokio::time::timeout(Duration::from_secs(4), async { while c.recv().await.is_some() {} }).await.expect("it ends");
}

#[tokio::test]
async fn one_connection_has_only_so_many_subscriptions() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(engine(dir.path()), trusted(Scope::ALL.to_vec()), ConnConfig { rate_burst: 1_000_000, rate_per_sec: 1e6, ..ConnConfig::default() });
    c.init(None).await;
    c.call("program/serve", json!({"parts": [{"part": "provider", "name": "mine"}]})).await;
    let made = c.call("session/create", json!({"workspace": dir.path(), "model": "client.mine/m"})).await;
    let id = made["result"]["session_id"].as_str().or(made["result"]["session"]["session_id"].as_str()).unwrap_or_else(|| panic!("{made}")).to_string();
    for i in 0..1001 {
        let r = c.call("events/subscribe", json!({"session_id": id, "from_seq": 1_000_000})).await;
        assert_eq!(err_code(&r).as_deref(), (i >= 1000).then_some("rate_limited"), "{i}: {r}");
    }
}

#[tokio::test]
async fn disconnect_ends_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::ReadEvents]),
        ConnConfig::default(),
    );
    assert!(c.init(None).await.get("result").is_some());
    // Requests sent just before EOF are still answered.
    c.send_raw(r#"{"jsonrpc":"2.0","id":"last","method":"flags/list","params":{}}"#)
        .await;
    c.close().await;
    let r = c.recv().await.unwrap();
    assert_eq!(r["id"], json!("last"));
    assert!(c.recv().await.is_none());
    tokio::time::timeout(Duration::from_secs(5), &mut c.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn unknown_method_after_initialize() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::spawn(
        engine(dir.path()),
        trusted(vec![Scope::Administer]),
        ConnConfig::default(),
    );
    assert!(c.init(None).await.get("result").is_some());
    let r = c.call("no/such/method", json!({})).await;
    assert_eq!(err_code(&r).as_deref(), Some("method_not_found"));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    /// Random bytes, line by line, never panic the loop; it always answers a valid
    /// request afterwards and shuts down cleanly on EOF.
    #[test]
    fn random_lines_never_panic(lines in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..200), 0..20)) {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let mut c = Client::spawn(engine(dir.path()), trusted(vec![Scope::ReadEvents]), ConnConfig::default());
            for mut l in lines {
                l.retain(|b| *b != b'\n');
                l.push(b'\n');
                c.send_bytes(&l).await;
            }
            c.send_raw(r#"{"jsonrpc":"2.0","id":"probe","method":"initialize","params":{"protocol_version":"0.1","client":{"name":"t","version":"0"}}}"#).await;
            c.close().await;
            let mut saw_probe = false;
            while let Some(v) = c.recv().await {
                if v["id"] == json!("probe") {
                    saw_probe = true;
                }
            }
            assert!(saw_probe);
            tokio::time::timeout(Duration::from_secs(10), c.task).await.unwrap().unwrap();
        });
    }

    /// JSON-ish noise exercises the parser paths more than raw bytes do.
    #[test]
    fn jsonish_lines_never_panic(lines in proptest::collection::vec(r#"[\[\]{}",:a-z0-9\\ ]{0,120}"#, 1..10)) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let mut c = Client::spawn(engine(dir.path()), trusted(vec![Scope::ReadEvents]), ConnConfig::default());
            for l in lines {
                c.send_raw(&l).await;
            }
            c.close().await;
            while c.recv().await.is_some() {}
            tokio::time::timeout(Duration::from_secs(10), c.task).await.unwrap().unwrap();
        });
    }
}
