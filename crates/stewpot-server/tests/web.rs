//! The web app's address: sign-in, origin checks, revocation, and nothing for anyone else.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stewpot_auth::{Scope, TokenIssuer};
use stewpot_server::{ServeError, WebConfig, WebServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

struct Web {
    _dir: tempfile::TempDir,
    issuer: Arc<TokenIssuer>,
    addr: SocketAddr,
    /// What a browser sends as Host.
    host: String,
    origin: String,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn start(url: Option<&str>) -> Web {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let mut models = stewpot_core::provider::ProviderRegistry::new();
    models.add(Arc::new(common::Idle));
    let cfg = WebConfig { url: url.map(String::from), ..Default::default() };
    let any = "127.0.0.1:0".parse().unwrap();
    let server = WebServer::bind(common::engine_with(dir.path(), models), issuer.clone(), any, cfg).await.unwrap();
    let addr = server.local_addr();
    let origin = server.url().to_string();
    let host = origin.split_once("://").unwrap().1.to_string();
    tokio::spawn(server.run());
    Web { _dir: dir, issuer, addr, host, origin }
}

impl Web {
    async fn raw(&self, request: String) -> (u16, String, String) {
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let mut text = String::new();
        tokio::time::timeout(Duration::from_secs(20), s.read_to_string(&mut text)).await.unwrap().unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), head.to_string(), body.to_string())
    }

    async fn get(&self, path: &str, cookie: &str) -> (u16, String, String) {
        self.raw(format!("GET {path} HTTP/1.1\r\nHost: {}\r\nCookie: {cookie}\r\n\r\n", self.host)).await
    }

    async fn post_from(&self, origin: &str, path: &str, cookie: &str, body: Value) -> (u16, String, String) {
        let body = body.to_string();
        self.raw(format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{origin}Cookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.host,
            body.len()
        ))
        .await
    }

    async fn post(&self, path: &str, cookie: &str, body: Value) -> (u16, String, String) {
        self.post_from(&format!("Origin: {}\r\n", self.origin), path, cookie, body).await
    }

    /// Sign in the way a browser does. Returns the cookie and the device ID.
    async fn sign_in(&self, name: &str) -> (String, String) {
        let code = self.issuer.create_login_code("me").unwrap();
        let (status, head, body) = self.post("/auth/sign-in", "", json!({"code": code, "device": name})).await;
        assert_eq!(status, 200, "{body}");
        let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        (cookie.split(';').next().unwrap().to_string(), body["device"].as_str().unwrap().to_string())
    }

    async fn socket(&self, host: &str, origin: Option<&str>, cookie: &str) -> Result<Socket, u16> {
        let mut r = format!("ws://{}/ws", self.addr).into_client_request().unwrap();
        r.headers_mut().insert("host", host.parse().unwrap());
        r.headers_mut().insert("cookie", cookie.parse().unwrap());
        if let Some(o) = origin {
            r.headers_mut().insert("origin", o.parse().unwrap());
        }
        match tokio_tungstenite::connect_async(r).await {
            Ok((ws, _)) => Ok(ws),
            Err(WsError::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("{e}"),
        }
    }
}

async fn call(ws: &mut Socket, method: &str, params: Value) -> Value {
    ws.send(Message::Text(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string())).await.unwrap();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(20), ws.next()).await.unwrap().unwrap().unwrap();
        let v: Value = serde_json::from_str(m.to_text().unwrap()).unwrap();
        if v["id"] == 1 {
            return v;
        }
    }
}

#[tokio::test]
async fn someone_who_is_not_signed_in_gets_the_sign_in_page_and_nothing_else() {
    let w = start(None).await;
    // A valid token that was not made for a browser is no sign-in either.
    let (token, _) = w.issuer.issue("me", &[Scope::Administer], None, None, None).unwrap();
    let name = format!("stewpot-{}", w.addr.port());
    for cookie in ["", "x=y", &format!("{name}=stp_guess"), &format!("{name}={token}")] {
        let (status, head, body) = w.get("/", cookie).await;
        assert_eq!(status, 200);
        assert!(body.contains("signin.js") && !body.contains("app.js"), "{body}");
        assert!(head.contains("script-src 'self'; style-src 'self';") && !head.contains("unsafe"), "{head}");
        assert!(head.contains("frame-ancestors 'none'") && head.contains("nosniff"), "{head}");
        for path in ["/app.js", "/auth/devices"] {
            assert_eq!(w.get(path, cookie).await.0, 401, "{path}");
        }
        for path in ["/auth/revoke", "/auth/sign-out"] {
            assert_eq!(w.post(path, cookie, json!({"id": "tok_x"})).await.0, 401, "{path}");
        }
        assert_eq!(w.socket(&w.host, Some(&w.origin), cookie).await.unwrap_err(), 401);
    }
    assert_eq!(w.get("/../app.js", "").await.0, 404);
    assert_eq!(w.raw(format!("DELETE / HTTP/1.1\r\nHost: {}\r\n\r\n", w.host)).await.0, 405);
}

#[tokio::test]
async fn a_link_signs_one_browser_in_and_the_app_speaks_the_protocol() {
    let w = start(None).await;
    let code = w.issuer.create_login_code("me").unwrap();
    let (status, head, _) = w.post("/auth/sign-in", "", json!({"code": code, "device": "Phone"})).await;
    assert_eq!(status, 200);
    assert!(head.contains("; Path=/; HttpOnly; SameSite=Strict; Max-Age=") && !head.contains("Secure"), "{head}");
    assert_eq!(w.post("/auth/sign-in", "", json!({"code": code, "device": "Thief"})).await.0, 401, "works once");
    assert_eq!(w.post("/auth/sign-in", "", json!({"code": 7})).await.0, 401);
    let (cookie, _) = w.sign_in("Laptop").await;
    assert!(w.get("/", &cookie).await.2.contains("app.js"));
    assert_eq!(w.get("/app.js", &cookie).await.0, 200);
    let mut ws = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    assert!(call(&mut ws, "agent/team", json!({})).await["error"].is_object(), "initialize comes first here too");
    assert!(call(&mut ws, "initialize", common::init_params()).await["result"].is_object());
    assert_eq!(call(&mut ws, "agent/team", json!({})).await["result"]["members"], json!([]));
    let scopes = call(&mut w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap(), "initialize", common::init_params()).await["result"]["scopes"].clone();
    assert_eq!(scopes, json!(["read_events", "send_turns", "answer_approvals", "change_mode", "manage_config", "manage_schedules"]), "only the scopes the app needs");
    assert_eq!(call(&mut ws, "schedule/list", json!({})).await["result"]["schedules"], json!([]));
    // The app shows notices, but where they go is set on the computer itself.
    assert_eq!(call(&mut ws, "notice/list", json!({})).await["result"], json!({"web": false, "notices": []}));
    let set = call(&mut ws, "notice/set", json!({"webhook": {"url": "https://example.com/"}})).await;
    assert_eq!(common::err_code(&set).as_deref(), Some("forbidden"), "{set}");
}

#[tokio::test]
async fn other_sites_and_other_names_are_refused() {
    let w = start(None).await;
    let (cookie, id) = w.sign_in("Laptop").await;
    let port = w.addr.port();
    for origin in ["https://evil.example", "null", "http://127.0.0.1:1", &format!("https://127.0.0.1:{port}"), &format!("http://localhost:{port}")] {
        assert_eq!(w.socket(&w.host, Some(origin), &cookie).await.unwrap_err(), 403, "{origin}");
        let from = format!("Origin: {origin}\r\n");
        assert_eq!(w.post_from(&from, "/auth/revoke", &cookie, json!({"id": id})).await.0, 403, "{origin}");
    }
    assert_eq!(w.socket(&w.host, None, &cookie).await.unwrap_err(), 403, "no Origin");
    assert_eq!(w.post_from("", "/auth/sign-out", &cookie, json!({})).await.0, 403, "no Origin");
    // DNS rebinding: the page and the request agree, but on a name that is not ours.
    let evil = format!("evil.example:{port}");
    assert_eq!(w.socket(&evil, Some(&format!("http://{evil}")), &cookie).await.unwrap_err(), 403);
    assert_eq!(w.raw(format!("GET / HTTP/1.1\r\nHost: {evil}\r\n\r\n")).await.0, 403);
    assert_eq!(w.raw("GET / HTTP/1.1\r\n\r\n".into()).await.0, 403);
    // A form cannot send JSON.
    let form = format!("POST /auth/sign-out HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nCookie: {cookie}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}", w.host, w.origin);
    assert_eq!(w.raw(form).await.0, 415);
    assert_eq!(w.get("/auth/devices", &cookie).await.0, 200, "still signed in after all that");
    let also = format!("localhost:{port}");
    assert!(w.socket(&also, Some(&format!("http://{also}")), &cookie).await.is_ok());
}

#[tokio::test]
async fn revoking_a_device_ends_its_open_connection_and_leaves_the_others() {
    let w = start(None).await;
    let (phone, phone_id) = w.sign_in("Phone").await;
    let (laptop, laptop_id) = w.sign_in("Laptop").await;
    let list: Value = serde_json::from_str(&w.get("/auth/devices", &laptop).await.2).unwrap();
    assert_eq!(list["this"], json!(laptop_id));
    assert_eq!(list["devices"].as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("stp_"), "never a token");
    let mut on_phone = w.socket(&w.host, Some(&w.origin), &phone).await.unwrap();
    call(&mut on_phone, "initialize", common::init_params()).await;
    let mut on_laptop = w.socket(&w.host, Some(&w.origin), &laptop).await.unwrap();
    call(&mut on_laptop, "initialize", common::init_params()).await;

    assert_eq!(w.post("/auth/revoke", &laptop, json!({"id": phone_id})).await.0, 200);
    // The phone sends nothing and is cut off all the same.
    let end = tokio::time::timeout(Duration::from_secs(15), async { while let Some(Ok(m)) = on_phone.next().await { assert!(!m.is_text()) } });
    end.await.expect("the connection ends");
    assert_eq!(w.socket(&w.host, Some(&w.origin), &phone).await.unwrap_err(), 401);
    assert_eq!(w.post("/auth/revoke", &laptop, json!({"id": phone_id})).await.0, 404);
    assert!(call(&mut on_laptop, "agent/team", json!({})).await["result"].is_object());

    let (status, head, _) = w.post("/auth/sign-out", &laptop, json!({})).await;
    assert!(status == 200 && head.contains("Max-Age=0"), "{head}");
    assert_eq!(w.get("/auth/devices", &laptop).await.0, 401);
}

#[tokio::test]
async fn a_service_proves_which_data_it_runs_with() {
    let w = start(None).await;
    let nonce = "0123456789abcdef";
    let (status, _, body) = w.get(&format!("/auth/proof/{nonce}"), "").await;
    let said: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((status, said["proof"].as_str().unwrap()), (200, &*w.issuer.proof_of(&w.origin, nonce)));
    assert_ne!(w.issuer.proof_of("http://127.0.0.1:1", nonce), w.issuer.proof_of(&w.origin, nonce));
    for bad in ["", "short", "0123456789abcde%00", &"a".repeat(65)] {
        assert_eq!(w.get(&format!("/auth/proof/{bad}"), "").await.0, 404, "{bad}");
    }
    let public = start(Some("https://pot.example.com")).await;
    assert_eq!(public.get(&format!("/auth/proof/{nonce}"), "").await.0, 404);
}

#[tokio::test]
async fn an_https_address_makes_the_cookie_secure_and_is_the_only_name() {
    let w = start(Some("https://Pot.Example.com/")).await;
    assert_eq!(w.host, "pot.example.com");
    let code = w.issuer.create_login_code("me").unwrap();
    let head = w.post("/auth/sign-in", "", json!({"code": code})).await.1;
    assert!(head.contains("set-cookie: __Host-stewpot=") && head.contains("; Secure"), "{head}");
    assert_eq!(w.raw(format!("GET / HTTP/1.1\r\nHost: {}\r\n\r\n", w.addr)).await.0, 403);
}

#[tokio::test]
async fn unsafe_addresses_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let engine = common::engine(dir.path());
    let bind = |addr: &str, url: Option<&str>| {
        let cfg = WebConfig { url: url.map(String::from), ..Default::default() };
        WebServer::bind(engine.clone(), issuer.clone(), addr.parse().unwrap(), cfg)
    };
    assert!(matches!(bind("0.0.0.0:0", Some("https://pot.example.com")).await, Err(ServeError::NonLoopbackWithoutTls(_))));
    assert!(matches!(bind("127.0.0.1:0", Some("http://pot.example.com")).await, Err(ServeError::WebUrl(_))));
    assert!(matches!(bind("127.0.0.1:0", Some("https://pot.example.com/app")).await, Err(ServeError::WebUrl(_))));
    // Behind a published port or a proxy, a plain address needs saying so, and the rest still holds.
    let behind = |url: Option<&str>| {
        let cfg = WebConfig { url: url.map(String::from), behind_proxy: true, ..Default::default() };
        WebServer::bind(engine.clone(), issuer.clone(), "0.0.0.0:0".parse().unwrap(), cfg)
    };
    assert!(matches!(behind(None).await, Err(ServeError::WebUrl(_))));
    assert!(matches!(behind(Some("http://pot.example.com")).await, Err(ServeError::WebUrl(_))));
    let w = behind(Some("http://localhost:7343")).await.unwrap();
    assert_eq!(w.url(), "http://localhost:7343");
    assert!(w.has_origin("http://127.0.0.1:7343") && !w.has_origin("http://127.0.0.1:7344"));
    let w = bind("127.0.0.1:0", Some("https://pot.example.com")).await.unwrap();
    assert!(w.has_origin("https://pot.example.com:443/pages") && !w.has_origin("https://pages.example.com"));
}

#[tokio::test]
async fn a_session_started_in_the_browser_follows_the_users_settings_and_brings_no_programs() {
    let w = start(None).await;
    std::fs::write(w._dir.path().join("data/config.toml"), "[[deny]]\nid = \"mine\"\nmatch = \"tool\"\ntool = \"core.shell\"\n").unwrap();
    let ws = w._dir.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    let (cookie, _) = w.sign_in("laptop").await;
    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    call(&mut s, "initialize", json!({"protocol_version": "0.1", "client": {"name": "web", "version": "1"}, "capabilities": {}})).await;

    // What the app itself asks for.
    let app = include_str!("../web/app.js");
    let sources = "config_sources: [{ kind: 'user' }, { kind: 'project' }]";
    let creates: Vec<&str> = app.lines().filter(|l| l.contains("'session/create'")).collect();
    assert!(!creates.is_empty() && creates.iter().all(|l| l.contains(sources)), "{creates:?}");

    let base = json!({"workspace": ws, "model": "idle/x", "mode": "manual", "config_sources": [{"kind": "user"}, {"kind": "project"}]});
    let r = call(&mut s, "session/create", base.clone()).await;
    let policy = call(&mut s, "policy/get", json!({"session_id": r["result"]["session_id"]})).await;
    assert!(policy["result"]["deny"].to_string().contains("mine"), "{r} {policy}");

    let mut bad = base.clone();
    bad["mcp_servers"] = json!([{"name": "x", "command": "/usr/bin/true"}]);
    let r = call(&mut s, "session/create", bad.clone()).await;
    assert_eq!(r["error"]["data"]["code"], "forbidden", "{r}");

    // Named agents made there are held to the same.
    let agent = app.split("call('agent/create'").nth(1).unwrap().split("});").next().unwrap();
    assert!(agent.contains(sources) && !agent.contains("mcp_servers") && !agent.contains("allow"), "{agent}");
    let r = call(&mut s, "agent/create", json!({"name": "bad", "description": "d", "session": bad})).await;
    assert_eq!(r["error"]["data"]["code"], "forbidden", "{r}");
    let r = call(&mut s, "agent/create", json!({"name": "good", "description": "d", "session": base, "daily": {"max_tokens": 5}})).await;
    let policy = call(&mut s, "policy/get", json!({"session_id": r["result"]["session_id"]})).await;
    assert!(policy["result"]["deny"].to_string().contains("mine"), "{r} {policy}");

    // A schedule cannot bring any, and its runs keep to the user's deny rules.
    let mut spec = json!({"name": "n", "when": "every:9h", "time_zone": "UTC", "prompt": "go", "workspace": ws, "mode": "manual", "missed": "skip", "overlap": "skip", "model": "idle/x"});
    spec["mcp_servers"] = json!([{"name": "x", "command": "/usr/bin/true"}]);
    spec["allow"] = json!([{"id": "a", "match": "tool", "tool": "*"}]);
    let r = call(&mut s, "schedule/create", spec).await;
    let list = call(&mut s, "schedule/list", json!({})).await.to_string();
    assert!(!list.contains("mcp_servers") && !list.contains("allow"), "{r} {list}");
}
