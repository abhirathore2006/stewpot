//! Authentication and authorisation matrix (CSEC-17).
//!
//! For every method, every single-scope token and no token, the call is refused
//! with `forbidden` (or `unauthenticated` without a token) exactly when the scope
//! does not grant it. Driven through the real connection loop.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{engine, err_code, Client};
use serde_json::json;
use stewpot_auth::TokenIssuer;
use stewpot_protocol::{grants, Scope, METHODS};
use stewpot_server::{AuthMode, ConnConfig, Identity};

fn cfg() -> ConnConfig {
    ConnConfig {
        rate_burst: 10_000,
        rate_per_sec: 10_000.0,
        ..ConnConfig::default()
    }
}

async fn check_scope(c: &mut Client, scope: Scope, token: Option<&str>) {
    let init = c.init(token).await;
    assert!(
        init.get("result").is_some(),
        "initialize with {scope:?}: {init}"
    );
    assert_eq!(init["result"]["scopes"], json!([scope]));
    let advertised: BTreeSet<String> =
        serde_json::from_value(init["result"]["methods"].clone()).expect("methods list");
    for m in METHODS {
        let needed = m.scope;
        let allowed = needed.is_none() || needed.is_some_and(|s| grants(&[scope], s));
        assert_eq!(
            advertised.contains(m.name),
            allowed,
            "{} advertised to {scope:?}",
            m.name
        );
        if m.name == "initialize" {
            continue;
        }
        let resp = c.call(m.name, json!({})).await;
        let code = err_code(&resp);
        if m.name.starts_with("program/") {
            // Only for the program of a plugin, which does not come this way.
            assert_eq!(code.as_deref(), Some("forbidden"), "{resp}");
        } else if allowed {
            assert!(
                !matches!(code.as_deref(), Some("forbidden") | Some("unauthenticated")),
                "{} should be allowed for {scope:?}: {resp}",
                m.name
            );
        } else {
            assert_eq!(
                code.as_deref(),
                Some("forbidden"),
                "{} should be forbidden for {scope:?}: {resp}",
                m.name
            );
        }
    }
}

#[tokio::test]
async fn token_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path());
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    for scope in Scope::ALL {
        let (tok, _) = issuer.issue("alice", &[scope], None, None, None).unwrap();
        let mut c = Client::spawn(
            engine.clone(),
            AuthMode::Token {
                issuer: issuer.clone(),
                preauth: None,
            },
            cfg(),
        );
        check_scope(&mut c, scope, Some(&tok)).await;
    }
}

#[tokio::test]
async fn trusted_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path());
    for scope in Scope::ALL {
        let id = Identity {
            owner: "alice".into(),
            scopes: vec![scope],
            sessions: None, agent: None,
        };
        let mut c = Client::spawn(engine.clone(), AuthMode::Trusted(id), cfg());
        check_scope(&mut c, scope, None).await;
    }
}

#[tokio::test]
async fn no_token_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path());
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let mut c = Client::spawn(
        engine,
        AuthMode::Token {
            issuer,
            preauth: None,
        },
        cfg(),
    );
    for m in METHODS {
        if m.name == "initialize" {
            continue;
        }
        let resp = c.call(m.name, json!({})).await;
        assert_eq!(
            err_code(&resp).as_deref(),
            Some("unauthenticated"),
            "{}: {resp}",
            m.name
        );
    }
    let resp = c.init(None).await;
    assert_eq!(
        err_code(&resp).as_deref(),
        Some("unauthenticated"),
        "{resp}"
    );
    // Still unauthenticated afterwards.
    let resp = c.call("session/list", json!({})).await;
    assert_eq!(err_code(&resp).as_deref(), Some("unauthenticated"));
}
