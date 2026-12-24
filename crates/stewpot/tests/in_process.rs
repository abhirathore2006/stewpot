//! The in-process embedding against a real engine. Only initialize, scope
//! enforcement and error typing are asserted: session methods are still being
//! written in the core.

use serde_json::json;
use stewpot::protocol::{Empty, ErrorCode, FlagsList, Scope, SessionCreateParams};
use stewpot::{Client, Error, PROTOCOL_VERSION};
use stewpot_core::{Engine, EngineConfig};

fn engine(dir: &tempfile::TempDir) -> Engine {
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = dir.path().join("data");
    cfg.scratch_dir = dir.path().join("scratch");
    cfg.home = dir.path().to_path_buf();
    Engine::new(cfg).expect("engine starts")
}

#[tokio::test]
async fn initialize_reports_version_and_all_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::in_process(engine(&dir)).await.unwrap();
    let init = client.initialize_result();
    assert_eq!(init.protocol_version, PROTOCOL_VERSION);
    assert_eq!(init.server.name, "stewpot");
    for s in Scope::ALL {
        assert!(init.scopes.contains(&s), "missing scope {s:?}");
    }
    assert!(init.methods.iter().any(|m| m == "session/create"));
    assert!(init.client_id.starts_with("in-process-"));
}

#[tokio::test]
async fn initialize_can_be_called_again_and_rejects_other_majors() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::in_process(engine(&dir)).await.unwrap();
    let again = client
        .request(
            "initialize",
            json!({"protocol_version": "0.9", "client": {"name": "t", "version": "0"}}),
        )
        .await
        .unwrap();
    assert_eq!(again["protocol_version"], PROTOCOL_VERSION);
    let err = client
        .request("initialize", json!({"protocol_version": "99.0", "client": {"name": "t", "version": "0"}}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::VersionMismatch));
    let err = client.request("initialize", json!({"nonsense": true})).await.unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::InvalidParams));
}

#[tokio::test]
async fn missing_scope_is_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::in_process_with_scopes(engine(&dir), vec![Scope::ReadEvents]).await.unwrap();
    assert_eq!(client.initialize_result().scopes, vec![Scope::ReadEvents]);
    assert!(!client.initialize_result().methods.iter().any(|m| m == "session/create"));
    let err = client
        .create_session(SessionCreateParams { workspace: dir.path().display().to_string(), ..Default::default() })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Rpc(_)));
    assert_eq!(err.code(), Some(ErrorCode::Forbidden));
    assert!(!err.retryable());
}

#[tokio::test]
async fn unknown_and_unimplemented_methods_are_typed_errors() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::in_process(engine(&dir)).await.unwrap();
    let err = client.request("no/such_method", json!({})).await.unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::MethodNotFound));
    assert!(!err.retryable());

    // Methods the engine does not implement yet answer MethodNotFound; once it
    // does, any answer that is not a transport failure is fine here.
    match client.call::<FlagsList>(Empty {}).await {
        Ok(_) => {}
        Err(e) => {
            assert!(e.code().is_some(), "expected a typed error, got {e}");
            if e.code() == Some(ErrorCode::MethodNotFound) {
                assert!(!e.retryable());
            }
        }
    }
}
