//! WebSocket transport: real sockets on 127.0.0.1:0.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use common::{engine, err_code, init_params};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stewpot_auth::TokenIssuer;
use stewpot_protocol::Scope;
use stewpot_server::{ServeError, WsConfig, WsServer};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, Request};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Fixture {
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    issuer: Arc<TokenIssuer>,
}

async fn start(cfg: WsConfig) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path());
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let cfg = WsConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        ..cfg
    };
    let server = WsServer::bind(engine, issuer.clone(), cfg).await.unwrap();
    let addr = server.local_addr();
    tokio::spawn(server.run());
    Fixture {
        _dir: dir,
        addr,
        issuer,
    }
}

fn request(addr: SocketAddr, headers: &[(&str, &str)]) -> Request<()> {
    let mut req = format!("ws://{addr}/").into_client_request().unwrap();
    for (k, v) in headers {
        let name =
            tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()).unwrap();
        req.headers_mut()
            .insert(name, HeaderValue::from_str(v).unwrap());
    }
    req
}

async fn connect(req: Request<()>) -> Result<Ws, u16> {
    match connect_async(req).await {
        Ok((ws, _)) => Ok(ws),
        Err(WsError::Http(resp)) => Err(resp.status().as_u16()),
        Err(e) => panic!("unexpected error: {e}"),
    }
}

async fn call(ws: &mut Ws, id: i64, method: &str, params: Value) -> Value {
    let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
    ws.send(Message::Text(msg)).await.unwrap();
    loop {
        match ws.next().await.expect("open").expect("frame") {
            Message::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["id"] == json!(id) {
                    return v;
                }
            }
            Message::Close(_) => panic!("closed"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn round_trip_with_authorization_header() {
    let f = start(WsConfig::default()).await;
    let (tok, _) = f
        .issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    let mut ws = connect(request(
        f.addr,
        &[("Authorization", &format!("Bearer {tok}"))],
    ))
    .await
    .unwrap();
    let r = call(&mut ws, 1, "initialize", init_params()).await;
    assert_eq!(r["result"]["scopes"], json!(["read_events"]), "{r}");
    assert!(r["result"]["client_id"].as_str().unwrap().starts_with("c_"));
    let r = call(&mut ws, 2, "config/get", json!({})).await;
    assert_eq!(err_code(&r).as_deref(), Some("forbidden"));
    // Malformed frame over WebSocket keeps the connection usable.
    ws.send(Message::Text("{oops".into())).await.unwrap();
    let r = call(&mut ws, 3, "flags/list", json!({})).await;
    assert_ne!(err_code(&r).as_deref(), Some("unauthenticated"));
}

#[tokio::test]
async fn token_in_initialize_params() {
    let f = start(WsConfig::default()).await;
    let (tok, _) = f
        .issuer
        .issue("alice", &[Scope::SendTurns], None, None, None)
        .unwrap();
    let mut ws = connect(request(f.addr, &[])).await.unwrap();
    let r = call(&mut ws, 1, "session/list", json!({})).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    let r = call(&mut ws, 2, "initialize", init_params()).await;
    assert_eq!(err_code(&r).as_deref(), Some("unauthenticated"));
    let mut p = init_params();
    p["token"] = json!(tok);
    let r = call(&mut ws, 3, "initialize", p).await;
    assert_eq!(r["result"]["scopes"], json!(["send_turns"]), "{r}");
}

#[tokio::test]
async fn token_in_subprotocol() {
    let f = start(WsConfig::default()).await;
    let (tok, _) = f
        .issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    let proto = format!("stewpot.v1, stewpot.bearer.{tok}");
    let req = request(f.addr, &[("Sec-WebSocket-Protocol", &proto)]);
    let (mut ws, resp) = connect_async(req).await.unwrap();
    let selected = resp
        .headers()
        .get("sec-websocket-protocol")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(selected, "stewpot.v1", "the token is never echoed back");
    let r = call(&mut ws, 1, "initialize", init_params()).await;
    assert_eq!(r["result"]["scopes"], json!(["read_events"]), "{r}");
}

#[tokio::test]
async fn bad_tokens_refused_at_upgrade() {
    let f = start(WsConfig::default()).await;
    assert_eq!(
        connect(request(
            f.addr,
            &[("Authorization", "Bearer stp_bad.token")]
        ))
        .await
        .err(),
        Some(401)
    );
    assert_eq!(
        connect(request(f.addr, &[("Authorization", "Basic dXNlcjpwYXNz")]))
            .await
            .err(),
        Some(401)
    );
    let (tok, info) = f
        .issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    f.issuer.revoke(&info.id).unwrap();
    assert_eq!(
        connect(request(
            f.addr,
            &[("Authorization", &format!("Bearer {tok}"))]
        ))
        .await
        .err(),
        Some(401)
    );
    let proto = "stewpot.v1, stewpot.bearer.stp_bad.token";
    assert_eq!(
        connect(request(f.addr, &[("Sec-WebSocket-Protocol", proto)]))
            .await
            .err(),
        Some(401)
    );
}

#[tokio::test]
async fn host_and_origin_checked_at_upgrade() {
    let f = start(WsConfig {
        allowed_origins: vec!["http://localhost:3000".into()],
        ..WsConfig::default()
    })
    .await;
    let (tok, _) = f
        .issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    let auth = format!("Bearer {tok}");
    // DNS rebinding: Host is the attacker's name.
    assert_eq!(
        connect(request(
            f.addr,
            &[("Host", "evil.com"), ("Authorization", &auth)]
        ))
        .await
        .err(),
        Some(403)
    );
    let evil_port = format!("evil.com:{}", f.addr.port());
    assert_eq!(
        connect(request(
            f.addr,
            &[("Host", &evil_port), ("Authorization", &auth)]
        ))
        .await
        .err(),
        Some(403)
    );
    // Cross-site page.
    let r = connect(request(
        f.addr,
        &[("Origin", "https://evil.com"), ("Authorization", &auth)],
    ))
    .await;
    assert_eq!(r.err(), Some(403));
    assert_eq!(
        connect(request(
            f.addr,
            &[("Origin", "null"), ("Authorization", &auth)]
        ))
        .await
        .err(),
        Some(403)
    );
    // Host check runs even without a token.
    assert_eq!(
        connect(request(f.addr, &[("Host", "evil.com")]))
            .await
            .err(),
        Some(403)
    );
    // Allowed origin and loopback host names pass.
    let localhost = format!("localhost:{}", f.addr.port());
    let mut ws = connect(request(
        f.addr,
        &[
            ("Origin", "http://localhost:3000"),
            ("Host", &localhost),
            ("Authorization", &auth),
        ],
    ))
    .await
    .unwrap();
    let r = call(&mut ws, 1, "initialize", init_params()).await;
    assert!(r.get("result").is_some(), "{r}");
}

#[tokio::test]
async fn non_loopback_bind_without_tls_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path());
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    for bind in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        let cfg = WsConfig {
            bind: bind.parse().unwrap(),
            ..WsConfig::default()
        };
        let r = WsServer::bind(engine.clone(), issuer.clone(), cfg).await;
        assert!(
            matches!(r, Err(ServeError::NonLoopbackWithoutTls(_))),
            "{bind}"
        );
    }
}

#[tokio::test]
async fn ws_oversized_message_does_not_crash_server() {
    let f = start(WsConfig::default()).await;
    let (tok, _) = f
        .issuer
        .issue("alice", &[Scope::ReadEvents], None, None, None)
        .unwrap();
    let auth = format!("Bearer {tok}");
    let mut ws = connect(request(f.addr, &[("Authorization", &auth)]))
        .await
        .unwrap();
    // Far above the WebSocket message limit: the connection is dropped...
    let _ = ws.send(Message::Text("a".repeat(18 << 20))).await;
    loop {
        match ws.next().await {
            None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
            Some(Ok(_)) => {}
        }
    }
    // ...but the server keeps serving others.
    let mut ws = connect(request(f.addr, &[("Authorization", &auth)]))
        .await
        .unwrap();
    let r = call(&mut ws, 1, "initialize", init_params()).await;
    assert!(r.get("result").is_some());
    // Deep nesting is answered with an error, connection stays.
    let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    ws.send(Message::Text(deep)).await.unwrap();
    let r = call(&mut ws, 2, "flags/list", json!({})).await;
    assert_ne!(err_code(&r).as_deref(), Some("unauthenticated"));
}

mod tls {
    use super::*;
    use stewpot_server::rustls::pki_types::{
        CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName,
    };
    use stewpot_server::rustls::{self, ClientConfig, RootCertStore};
    use tokio_rustls::TlsConnector;

    fn self_signed() -> (CertificateDer<'static>, rcgen::CertifiedKey) {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        (ck.cert.der().clone(), ck)
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn tls_round_trip() {
        let (cert, ck) = self_signed();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.key_pair.serialize_der()));
        let tls = stewpot_server::tls_config(vec![cert.clone()], key).unwrap();
        let f = start(WsConfig {
            tls: Some(tls),
            ..WsConfig::default()
        })
        .await;
        let (tok, _) = f
            .issuer
            .issue("alice", &[Scope::ReadEvents], None, None, None)
            .unwrap();

        let mut roots = RootCertStore::empty();
        roots.add(cert).unwrap();
        let client_cfg =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(f.addr).await.unwrap();
        let stream = TlsConnector::from(Arc::new(client_cfg))
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        let mut req = format!("wss://localhost:{}/", f.addr.port())
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {tok}")).unwrap(),
        );
        let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
        let msg =
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": init_params()})
                .to_string();
        ws.send(Message::Text(msg)).await.unwrap();
        let Some(Ok(Message::Text(t))) = ws.next().await else {
            panic!("no reply")
        };
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["result"]["scopes"], json!(["read_events"]), "{v}");

        // Plain-text WebSocket to the TLS port fails.
        let plain = connect_async(request(
            f.addr,
            &[("Authorization", &format!("Bearer {tok}"))],
        ))
        .await;
        assert!(plain.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn pem_loading_checks_key_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (_, ck) = self_signed();
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        std::fs::write(&cert_path, ck.cert.pem()).unwrap();
        std::fs::write(&key_path, ck.key_pair.serialize_pem()).unwrap();
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(stewpot_server::load_tls_config(&cert_path, &key_path).is_err());
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(stewpot_server::load_tls_config(&cert_path, &key_path).is_ok());
        // Swapped files are refused.
        std::fs::set_permissions(&cert_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(stewpot_server::load_tls_config(&key_path, &cert_path).is_err());
    }
}
