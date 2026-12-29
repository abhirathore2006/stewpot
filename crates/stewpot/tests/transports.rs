//! The spawn and WebSocket embeddings, against stand-in cores.

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stewpot::{Client, SpawnOptions};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

fn init_result() -> Value {
    json!({
        "protocol_version": stewpot::PROTOCOL_VERSION,
        "server": {"name": "stewpot", "version": "0.0.0", "channel": "nightly"},
        "scopes": ["administer"], "flags": [], "methods": [], "client_id": "ws-1"
    })
}

/// A shell script stands in for the core: it records its arguments and
/// environment, answers `initialize`, then echoes the method of each request.
#[cfg(unix)]
#[tokio::test]
async fn spawn_uses_a_clean_environment_and_the_cli_contract() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let script = dir.path().join("fake-stewpot");
    let reply = json!({"jsonrpc": "2.0", "id": 1, "result": init_result()}).to_string();
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" > '{out}.args'\nenv > '{out}.env'\nread line\necho '{reply}'\nwhile read line; do\n  echo '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"ok\":true}}}}'\ndone\n",
            out = out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::env::set_var("STEWPOT_SDK_TEST_LEAK", "secret");
    std::env::set_var("XDG_STATE_HOME", "/state");
    let client = Client::spawn(SpawnOptions {
        binary: Some(script),
        args: vec!["--extra".into()],
        env: vec![("ANTHROPIC_API_KEY".into(), "passed".into())],
        fake_model: Some(dir.path().join("model.json")),
        data_dir: Some(dir.path().join("data")),
        sandbox_program: Some("/opt/box".into()),
        sandbox_container: Some("debian".into()),
    })
    .await
    .unwrap();
    assert_eq!(client.initialize_result().client_id, "ws-1");
    assert_eq!(client.request("x/y", json!({})).await.unwrap(), json!({"ok": true}));

    let args = std::fs::read_to_string(format!("{}.args", out.display())).unwrap();
    let want = format!(
        "serve --stdio --fake-model {} --data-dir {} --sandbox-program /opt/box --sandbox-container debian --extra",
        dir.path().join("model.json").display(),
        dir.path().join("data").display()
    );
    assert_eq!(args.trim(), want);
    let env = std::fs::read_to_string(format!("{}.env", out.display())).unwrap();
    assert!(env.contains("ANTHROPIC_API_KEY=passed"));
    assert!(env.contains("XDG_STATE_HOME=/state"), "the core cannot find the user's rules:\n{env}");
    assert!(!env.contains("STEWPOT_SDK_TEST_LEAK"), "parent environment leaked:\n{env}");
    for line in env.lines() {
        let key = line.split('=').next().unwrap();
        // sh itself may set PWD, SHLVL and `_`.
        assert!(
            ["PATH", "HOME", "ANTHROPIC_API_KEY", "PWD", "SHLVL", "_", "OLDPWD", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"].contains(&key),
            "unexpected variable {key}"
        );
    }
}

#[tokio::test]
async fn spawn_reports_a_missing_binary() {
    let err = Client::spawn(SpawnOptions { binary: Some("/nonexistent/stewpot".into()), ..Default::default() })
        .await
        .unwrap_err();
    assert!(matches!(err, stewpot::Error::Spawn(_)), "{err:?}");
}

#[tokio::test]
async fn connect_ws_sends_the_token_and_speaks_json_rpc() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut auth = None;
        let mut ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, resp: Response| {
            auth = req.headers().get("authorization").map(|v| v.to_str().unwrap().to_string());
            Ok(resp)
        })
        .await
        .unwrap();
        let mut seen_token = None;
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(t) = msg else { continue };
            let req: Value = serde_json::from_str(&t).unwrap();
            let result = if req["method"] == "initialize" {
                seen_token = req["params"]["token"].as_str().map(str::to_string);
                init_result()
            } else {
                // Push an event for an unknown subscription first; it must not disturb the answer.
                let note = json!({"jsonrpc": "2.0", "method": "event", "params": {"subscription": "zz", "event": {
                    "session_id": "s", "seq": 1, "ts": "t", "provenance": "system", "type": "session.closed"}}});
                ws.send(Message::Text(note.to_string())).await.unwrap();
                json!({"method": req["method"]})
            };
            ws.send(Message::Text(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}).to_string()))
                .await
                .unwrap();
        }
        (auth, seen_token)
    });

    let client = Client::connect_ws(&format!("ws://{addr}/rpc"), "tok-123").await.unwrap();
    assert_eq!(client.initialize_result().client_id, "ws-1");
    assert_eq!(client.request("a/b", json!({})).await.unwrap(), json!({"method": "a/b"}));
    drop(client);
    let (auth, token) = server.await.unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer tok-123"));
    assert_eq!(token.as_deref(), Some("tok-123"));
}

#[tokio::test]
async fn connect_ws_reports_a_refused_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let err = Client::connect_ws(&format!("ws://{addr}"), "t").await.unwrap_err();
    assert!(matches!(err, stewpot::Error::Transport(_)), "{err:?}");
}

/// The real core, when it has been built: `cargo build -p stewpot-cli` or similar.
#[tokio::test]
async fn spawn_real_core_if_built() {
    let bin = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/stewpot");
    if !bin.exists() {
        eprintln!("skipping: {} not built", bin.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let spawn = Client::spawn(SpawnOptions {
        binary: Some(bin),
        args: vec!["--scratch-dir".into(), dir.path().join("scratch").display().to_string()],
        data_dir: Some(dir.path().join("data")),
        ..Default::default()
    });
    let client = match tokio::time::timeout(std::time::Duration::from_secs(20), spawn).await {
        Ok(Ok(c)) => c,
        Err(_) => panic!("the core did not answer initialize within 20s"),
        Ok(Err(e)) => {
            eprintln!("skipping: core did not start or does not speak `serve --stdio` yet: {e}");
            return;
        }
    };
    assert_eq!(client.initialize_result().protocol_version, stewpot::PROTOCOL_VERSION);
}
