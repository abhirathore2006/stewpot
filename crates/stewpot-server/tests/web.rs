//! The web app's address: sign-in, origin checks, revocation, and nothing for anyone else.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stewpot_auth::{Scope, TokenIssuer};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use stewpot_core::interfaces::PushSender;
use stewpot_server::{ServeError, WebConfig, WebPush, WebServer};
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

/// The scripts of the app, in the order in which the page loads them.
const SCRIPTS: [(&str, &str); 25] = [
    ("/logic.js", include_str!("../web/logic.js")),
    ("/base.js", include_str!("../web/base.js")),
    ("/link.js", include_str!("../web/link.js")),
    ("/code.js", include_str!("../web/code.js")),
    ("/attach.js", include_str!("../web/attach.js")),
    ("/tickets.js", include_str!("../web/tickets.js")),
    ("/page-frame.js", include_str!("../web/page-frame.js")),
    ("/log.js", include_str!("../web/log.js")),
    ("/dictation.js", include_str!("../web/dictation.js")),
    ("/composer.js", include_str!("../web/composer.js")),
    ("/trace.js", include_str!("../web/trace.js")),
    ("/panel.js", include_str!("../web/panel.js")),
    ("/plugin-panels.js", include_str!("../web/plugin-panels.js")),
    ("/session.js", include_str!("../web/session.js")),
    ("/usage.js", include_str!("../web/usage.js")),
    ("/pages.js", include_str!("../web/pages.js")),
    ("/board.js", include_str!("../web/board.js")),
    ("/attempts.js", include_str!("../web/attempts.js")),
    ("/agents.js", include_str!("../web/agents.js")),
    ("/measure.js", include_str!("../web/measure.js")),
    ("/schedules.js", include_str!("../web/schedules.js")),
    ("/themes.js", include_str!("../web/themes.js")),
    ("/settings.js", include_str!("../web/settings.js")),
    ("/notifications.js", include_str!("../web/notifications.js")),
    ("/app.js", include_str!("../web/app.js")),
];

fn app() -> String {
    SCRIPTS.iter().map(|(_, text)| *text).collect()
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn start(url: Option<&str>) -> Web {
    start_with(url, |_| None).await
}

async fn start_with(url: Option<&str>, push: impl Fn(&std::path::Path) -> Option<Arc<WebPush>>) -> Web {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
    let mut models = stewpot_core::provider::ProviderRegistry::new();
    models.add(Arc::new(common::Idle));
    let cfg = WebConfig { url: url.map(String::from), push: push(&dir.path().join("data")), ..Default::default() };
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
        let mut bytes = vec![];
        tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut bytes)).await.unwrap().unwrap();
        // Icons are no text.
        let text = String::from_utf8_lossy(&bytes);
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
        assert!(head.contains("microphone=()"), "{head}");
        for path in SCRIPTS.iter().map(|(path, _)| *path).chain(["/auth/devices"]) {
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
    let files = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/web")).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap());
    let other = files.filter(|f| f.ends_with(".js") && !["signin.js", "worker.js", "theme.js", "key.js", "recorder.js"].contains(&f.as_str()) && !SCRIPTS.iter().any(|(p, _)| p[1..] == **f)).collect::<Vec<_>>();
    assert!(other.is_empty(), "nobody loads these: {other:?}");
    let page = w.get("/", &cookie).await.2;
    let loaded: Vec<&str> = page.split("<script src=\"").skip(1).filter_map(|l| l.split('"').next()).collect();
    assert_eq!(loaded[..2], ["/theme.js", "/key.js"]);
    assert_eq!(loaded[2..], SCRIPTS.map(|(path, _)| path), "one that uses another comes after it");
    // Not deferred, and there before anything is drawn.
    assert!(page.contains("<script src=\"/theme.js\"></script>") && include_str!("../web/signin.html").contains("<script src=\"/theme.js\" data-everybody></script>"));
    for (path, kind) in SCRIPTS.iter().map(|(path, _)| (*path, "text/javascript")).chain([("/theme.css", "text/css"), ("/style.css", "text/css"), ("/app.css", "text/css"), ("/code.css", "text/css")]) {
        let (status, head, _) = w.get(path, &cookie).await;
        assert!(status == 200 && head.contains(kind) && w.get("/", &cookie).await.2.contains(path), "{path}: {head}");
    }
    let mut ws = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    assert!(call(&mut ws, "agent/team", json!({})).await["error"].is_object(), "initialize comes first here too");
    assert!(call(&mut ws, "initialize", common::init_params()).await["result"].is_object());
    assert_eq!(call(&mut ws, "agent/team", json!({})).await["result"]["members"], json!([]));
    let scopes = call(&mut w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap(), "initialize", common::init_params()).await["result"]["scopes"].clone();
    assert_eq!(scopes, json!(["read_events", "send_turns", "answer_approvals", "change_mode", "manage_config", "manage_schedules"]), "only the scopes the app needs");
    assert_eq!(call(&mut ws, "schedule/list", json!({})).await["result"]["schedules"], json!([]));
    // The app shows notifications, but where they go is set on the computer itself.
    assert_eq!(call(&mut ws, "notification/list", json!({})).await["result"], json!({"web": false, "kinds": ["permission_prompt", "agent_needs_input", "scheduled_run_failed", "budget_exceeded", "plugin_message", "board_stopped"], "notifications": []}));
    let set = call(&mut ws, "notification/set", json!({"webhook": {"url": "https://example.com/"}})).await;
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
    // Browsers also look for `localhost` where somebody else may listen, so whoever types it is sent to the one address.
    for also in [format!("localhost:{port}"), format!("[::1]:{port}")] {
        assert_eq!(w.socket(&also, Some(&format!("http://{also}")), &cookie).await.unwrap_err(), 403);
        let (status, head, _) = w.raw(format!("GET / HTTP/1.1\r\nHost: {also}\r\n\r\n")).await;
        assert!(status == 307 && head.contains(&format!("\r\nlocation: {}/\r\n", w.origin)), "{head}");
        assert_eq!(w.raw(format!("GET /auth/devices HTTP/1.1\r\nHost: {also}\r\nCookie: {cookie}\r\n\r\n")).await.0, 403);
    }
}

/// A browser sends its cookie to every port of this computer, so whoever has it needs the page's key too (CLD-46).
#[tokio::test]
async fn the_cookie_of_a_browser_is_nothing_without_the_key_of_its_page() {
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    let random = ring::rand::SystemRandom::new();
    let make = || EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap().as_ref(), &random).unwrap();
    let (w, other) = (start(None).await, start(None).await);
    let (key, wrong) = (make(), make());
    let sign_in = |w: &Web, key: Value| {
        let body = json!({"code": w.issuer.create_login_code("me").unwrap(), "device": "Laptop", "key": key});
        let origin = format!("Origin: {}\r\n", w.origin);
        (body, origin)
    };
    for bad in [json!(""), json!(7), json!("AAAA")] {
        let (body, origin) = sign_in(&w, bad.clone());
        assert_eq!(w.post_from(&origin, "/auth/sign-in", "", body).await.0, 401, "{bad}");
    }
    let public = json!(URL_SAFE_NO_PAD.encode(key.public_key()));
    let (body, origin) = sign_in(&w, public);
    let (status, head, said) = w.post_from(&origin, "/auth/sign-in", "", body).await;
    assert_eq!(status, 200, "{said}");
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let token = cookie.split_once('=').unwrap().1.to_string();
    assert!(w.issuer.verify(&token).is_err(), "nor is it a token for the other addresses");

    let nonce = |body: String| serde_json::from_str::<Value>(&body).unwrap()["nonce"].as_str().unwrap().to_string();
    let mine = nonce(w.get("/auth/nonce", &cookie).await.2);
    let sign = |key: &EcdsaKeyPair, origin: &str, nonce: &str| {
        let s = key.sign(&random, format!("stewpot page\n{origin}\n{nonce}").as_bytes()).unwrap();
        format!("{nonce}~{}", URL_SAFE_NO_PAD.encode(s))
    };
    let ask = |proof: String| w.raw(format!("GET /auth/devices HTTP/1.1\r\nHost: {}\r\nCookie: {cookie}\r\nX-Stewpot-Page: {proof}\r\n\r\n", w.host));
    let old = mine.replacen(mine.split('.').next().unwrap(), "1700000000", 1);
    let (_, theirs) = other.sign_in("x").await;
    assert!(!theirs.is_empty());
    let elsewhere = nonce(other.get("/auth/nonce", &other.sign_in("y").await.0).await.2);
    for (why, proof) in [
        ("none", String::new()),
        ("no signature", mine.clone()),
        ("another key", sign(&wrong, &w.origin, &mine)),
        ("for another address", sign(&key, "http://127.0.0.1:1", &mine)),
        ("too old", sign(&key, &w.origin, &old)),
        ("of another process", sign(&key, &w.origin, &elsewhere)),
    ] {
        assert_eq!(ask(proof).await.0, 401, "{why}");
    }
    let good = sign(&key, &w.origin, &mine);
    assert_eq!(ask(good.clone()).await.0, 200);
    for path in ["/auth/devices", "/auth/push"] {
        assert_eq!(w.get(path, &cookie).await.0, 401, "{path}");
    }
    for path in ["/auth/revoke", "/auth/push", "/auth/settings", "/auth/settings/allow", "/auth/plugins", "/session/commit", "/session/push", "/session/trace", "/session/checks"] {
        assert_eq!(w.post(path, &cookie, json!({})).await.0, 401, "{path}");
    }
    assert_eq!(w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap_err(), 401);
    let mut r = format!("ws://{}/ws", w.addr).into_client_request().unwrap();
    for (k, v) in [("host", w.host.clone()), ("cookie", cookie.clone()), ("origin", w.origin.clone()), ("sec-websocket-protocol", format!("stewpot.v1, stewpot.page.{good}"))] {
        r.headers_mut().insert(k, v.parse().unwrap());
    }
    let (mut ws, answer) = tokio_tungstenite::connect_async(r).await.unwrap();
    assert_eq!(answer.headers()["sec-websocket-protocol"], "stewpot.v1");
    assert!(call(&mut ws, "initialize", common::init_params()).await["result"].is_object());
    // One that lost its key can still sign out.
    assert_eq!(w.post("/auth/sign-out", &cookie, json!({})).await.0, 200);
    assert_eq!(w.get("/auth/nonce", &cookie).await.0, 401);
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
    assert!(w.has_origin("http://localhost:7343") && !w.has_origin("http://127.0.0.1:7343") && !w.has_origin("http://localhost:7344"));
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
    let app = app();
    let sources = "config_sources: [{ kind: 'user' }, { kind: 'project' }]";
    let creates: Vec<&str> = app.lines().filter(|l| l.contains("'session/create'") || l.contains("call('attempt/start'")).collect();
    assert!(creates.len() > 1 && creates.iter().all(|l| l.contains(sources)), "{creates:?}");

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

/// Dictation needs the microphone, and only the page with the message box gets to ask for it.
#[tokio::test]
async fn only_the_apps_own_page_may_use_the_microphone() {
    let w = start(None).await;
    let (cookie, _) = w.sign_in("laptop").await;
    let head = w.get("/", &cookie).await.1;
    assert!(head.contains("permissions-policy: ") && head.contains("microphone=(self)") && head.contains("camera=()") && head.contains("geolocation=()"), "{head}");
    // Recording runs apart from the page, in a script of the app that only a signed-in browser gets.
    assert!(w.get("/recorder.js", &cookie).await.0 == 200 && w.get("/recorder.js", "").await.0 == 401);
    // What it may load and run stays as strict as without it.
    assert!(head.contains("script-src 'self'; style-src 'self';") && head.contains("require-trusted-types-for 'script'") && !head.contains("unsafe"), "{head}");
    for (path, cookie) in [("/", ""), ("/signin.js", ""), ("/app.js", &*cookie), ("/style.css", ""), ("/worker.js", ""), ("/auth/devices", &*cookie), ("/nothing", &*cookie)] {
        let head = w.get(path, cookie).await.1;
        assert!(head.contains("microphone=()"), "{path}: {head}");
    }
}

/// Pages of plugins and MCP servers run in a frame that has nothing: no origin, no network, and nobody else may show it.
#[tokio::test]
async fn a_page_of_somebody_else_gets_a_frame_with_nothing_in_it() {
    let w = start(None).await;
    let (cookie, _) = w.sign_in("laptop").await;
    let (status, head, body) = w.get("/frame", "").await;
    let policy = head.lines().find_map(|l| l.strip_prefix("content-security-policy: ")).unwrap();
    let rules: Vec<&str> = policy.split(';').map(str::trim).collect();
    for rule in ["sandbox allow-scripts allow-forms", "default-src 'none'", "connect-src 'none'", "form-action 'none'", "base-uri 'none'", "frame-ancestors 'self'", "require-trusted-types-for 'script'", "trusted-types default"] {
        assert!(rules.contains(&rule), "{rule}: {policy}");
    }
    assert!(status == 200 && !policy.contains("same-origin") && !policy.contains("http") && !policy.contains("frame-src"), "{policy}");
    assert!(head.contains("x-frame-options: SAMEORIGIN") && head.contains("microphone=()"), "{head}");
    assert!(body.contains("e.source !== parent"), "only the app fills it: {body}");
    // No policy of a browser holds WebRTC. That this does is tried in a real window, by desktop/smoke.py.
    assert!(body.contains("'RTCPeerConnection'") && body.contains("srcdoc"), "{body}");
    // The app shows frames of its own address and of no other, and is in none itself.
    let head = w.get("/", &cookie).await.1;
    assert!(head.contains("frame-src 'self';") && head.contains("frame-ancestors 'none'") && head.contains("x-frame-options: DENY"), "{head}");
}

/// Text of models and tools goes in as text, and nothing in a page is a style or a script of its own.
#[test]
fn no_script_of_the_app_makes_markup_from_text() {
    for (path, text) in SCRIPTS {
        for bad in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "new Function", "setAttribute('style'", "DOMParser", "createContextualFragment", "srcdoc"] {
            assert!(!text.contains(bad), "{path} has {bad}");
        }
    }
    for page in [include_str!("../web/app.html"), include_str!("../web/signin.html")] {
        assert!(!page.contains("<style") && !page.contains("style=") && !page.contains("onclick") && !page.contains("//") && page.matches("<script").count() == page.matches("<script src=\"/").count());
    }
}

/// The settings page gives lines to copy for what is changed in the file only. The service has to take each.
#[test]
fn the_lines_for_the_file_are_right() {
    let text = include_str!("../web/settings.js").replace("\r\n", "\n");
    let lines: Vec<&str> = text.split("line: `").skip(1).map(|l| l.split('`').next().unwrap()).collect();
    assert!(lines.len() > 20, "{}", lines.len());
    for l in lines {
        assert!(!l.contains("${"), "{l}");
        if let Err(e) = stewpot_core::config::parse_config(l, "example") {
            panic!("{l}\n{e}");
        }
    }
}

/// The trace of a session is for who may read it, and only on a page of the app.
#[tokio::test]
async fn a_page_of_the_app_saves_the_trace_of_a_session() {
    let w = start(None).await;
    let ws = w._dir.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    let (cookie, _) = w.sign_in("laptop").await;
    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    call(&mut s, "initialize", common::init_params()).await;
    let r = call(&mut s, "session/create", json!({"workspace": ws, "model": "idle/x", "mode": "manual"})).await;
    let p = json!({"session_id": r["result"]["session_id"]});
    assert_eq!(w.post_from("Origin: https://evil.example\r\n", "/session/trace", &cookie, p.clone()).await.0, 403);
    assert_eq!(w.post_from("", "/session/trace", &cookie, p.clone()).await.0, 403);
    assert_eq!(w.post("/session/trace", "", p.clone()).await.0, 401);
    assert_eq!(w.post("/session/trace", &cookie, json!({"session_id": "no-such-session"})).await.0, 404);
    let (status, _, body) = w.post("/session/trace", &cookie, p).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert!(status == 200 && body["resourceSpans"][0]["scopeSpans"][0]["spans"].is_array(), "{status} {body}");
}

/// The same over the protocol, for clients that are no browser. Only those who may read the events get it.
#[tokio::test]
async fn a_client_gets_the_trace_of_its_own_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut models = stewpot_core::provider::ProviderRegistry::new();
    models.add(Arc::new(common::Idle));
    let engine = common::engine_with(dir.path(), models);
    let me = stewpot_core::ClientCtx {
        client_id: "c1".into(),
        owner: "me".into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None,
        agent: None,
        capabilities: Default::default(),
        outbound: tokio::sync::mpsc::unbounded_channel().0,
    };
    let ws = dir.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    let made = engine.handle(&me, "session/create", json!({"workspace": ws, "model": "idle/x", "mode": "manual"})).await.unwrap();
    let p = json!({"session_id": made["session_id"]});
    let r = engine.handle(&me, "session/trace", p.clone()).await.unwrap();
    assert!(r["trace"]["resourceSpans"][0]["scopeSpans"][0]["spans"].is_array(), "{r}");
    let other = stewpot_core::ClientCtx { owner: "somebody".into(), ..me.clone() };
    let bound = stewpot_core::ClientCtx { sessions: Some(vec![]), ..me.clone() };
    let blind = stewpot_core::ClientCtx { scopes: vec![Scope::SendTurns], ..me.clone() };
    for (who, code) in [(other, "not_found"), (bound, "not_found"), (blind, "forbidden")] {
        let e = engine.handle(&who, "session/trace", p.clone()).await.unwrap_err();
        assert_eq!(json!(e.kind()), code, "{e}");
    }
}

/// Every method the app calls is there, and a signed-in browser may call it.
#[tokio::test]
async fn the_browser_may_call_all_that_the_app_calls() {
    let w = start(None).await;
    let (cookie, _) = w.sign_in("laptop").await;
    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    let hello = call(&mut s, "initialize", json!({"protocol_version": "0.1", "client": {"name": "web", "version": "1"}, "capabilities": {}})).await;
    let methods: Vec<&str> = hello["result"]["methods"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let app = app();
    // Names between quotes with one slash are methods. Paths of pages begin with one.
    let used: std::collections::BTreeSet<&str> =
        app.split('\'').filter(|t| t.split_once('/').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && (a.to_string() + b).chars().all(|c| c.is_ascii_lowercase() || c == '_'))).collect();
    for m in ["approval/preview", "settings/list", "copy/list", "copy/diff", "copy/apply", "copy/discard", "snapshot/list", "snapshot/create", "snapshot/diff", "snapshot/restore", "snapshot/delete", "session/rewind", "session/replay", "untrusted/list", "untrusted/forget",
        "session/set_model", "session/set_reviewer", "mode/set", "model/list", "file/list", "file/read", "file/find", "review/get", "evaluation/start", "evaluation/get", "evaluation/stop", "evaluation/add_task", "evaluation/delete", "telemetry/get", "change/list", "task/list", "session/fork", "session/ask", "attachment/read", "dictation/get", "dictation/transcribe"] {
        assert!(used.contains(m), "the app has a screen that uses {m}");
    }
    // A placeholder, media types, and what a page in a frame asks for by the names of MCP Apps.
    let missing: Vec<_> = used.iter().filter(|m| !methods.contains(m) && !["tools/call", "ui/initialize", "ui/message", "provider/model", "application/json", "text/html", "text/plain", "application/pdf", "image/png", "image/jpeg", "image/gif", "image/webp"].contains(m)).collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[tokio::test]
async fn the_app_is_told_whether_a_model_is_set_up() {
    for (default, says) in [(None, Value::Null), (Some("idle"), json!("idle/x")), (Some("gone"), Value::Null)] {
        let dir = tempfile::tempdir().unwrap();
        let issuer = Arc::new(TokenIssuer::open(&dir.path().join("data")).unwrap());
        let mut models = stewpot_core::provider::ProviderRegistry::new();
        if let Some(d) = default {
            models.add(Arc::new(common::Idle));
            models.set_default(d, "x");
        }
        let engine = common::engine_with(dir.path(), models);
        let server = WebServer::bind(engine, issuer.clone(), "127.0.0.1:0".parse().unwrap(), WebConfig::default()).await.unwrap();
        let (addr, origin) = (server.local_addr(), server.url().to_string());
        let host = origin.split_once("://").unwrap().1.to_string();
        tokio::spawn(server.run());
        let w = Web { _dir: dir, issuer, addr, host, origin };
        let (cookie, _) = w.sign_in("laptop").await;
        let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
        let hello = call(&mut s, "initialize", json!({"protocol_version": "0.1", "client": {"name": "web", "version": "1"}, "capabilities": {}})).await;
        assert_eq!(hello["result"]["default_model"], says, "{default:?}");
    }
}

#[tokio::test]
async fn work_in_a_copy_is_looked_at_brought_back_and_discarded_from_the_browser() {
    let w = start(None).await;
    let ws = w._dir.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a"), "one\n").unwrap();
    std::fs::write(ws.join("b"), "one\n").unwrap();
    let (cookie, _) = w.sign_in("laptop").await;
    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    call(&mut s, "initialize", json!({"protocol_version": "0.1", "client": {"name": "web", "version": "1"}, "capabilities": {}})).await;
    let r = call(&mut s, "session/create", json!({"workspace": ws, "model": "idle/x", "mode": "manual", "own_copy": true, "config_sources": [{"kind": "user"}, {"kind": "project"}]})).await;
    let copy = &r["result"]["copy"];
    let (id, path) = (copy["copy_id"].as_str().unwrap_or_else(|| panic!("{r}")), std::path::PathBuf::from(copy["path"].as_str().unwrap()));
    for f in ["a", "b", "c"] {
        std::fs::write(path.join(f), "two\n").unwrap();
    }
    std::fs::write(ws.join("b"), "mine\n").unwrap();

    let r = call(&mut s, "copy/diff", json!({"copy_id": id})).await;
    let seen = r["result"]["changes"].as_array().unwrap();
    assert_eq!(seen.iter().map(|c| (c["path"].as_str().unwrap(), c["conflict"].is_string())).collect::<Vec<_>>(), [("a", false), ("b", true), ("c", false)], "{r}");
    assert!(seen[0]["diff"].as_str().unwrap().contains("\n-one\n+two\n"), "{r}");

    // One file is left, and one is taken although it has a conflict.
    let take = json!({"copy_id": id, "files": ["a", "b"], "overwrite": ["b"], "preview": true});
    let r = call(&mut s, "copy/apply", take.clone()).await;
    assert!(r["result"]["changes"].as_array().unwrap().iter().all(|c| c["conflict"].is_null()), "{r}");
    assert_eq!(std::fs::read_to_string(ws.join("b")).unwrap(), "mine\n");
    let mut take = take;
    take["preview"] = json!(false);
    take["idempotency_key"] = json!("web-1");
    let r = call(&mut s, "copy/apply", take).await;
    assert_eq!(r["result"]["files"], json!(["a", "b"]), "{r}");
    assert_eq!((std::fs::read_to_string(ws.join("b")).unwrap().as_str(), ws.join("c").exists()), ("two\n", false));

    let r = call(&mut s, "copy/discard", json!({"copy_id": id, "unmerged": false})).await;
    assert_eq!(r["error"]["data"]["code"], "conflict", "{r}");
    assert!(path.join("c").exists());
    let r = call(&mut s, "copy/discard", json!({"copy_id": id, "unmerged": true})).await;
    assert!(r["error"].is_null() && !path.exists(), "{r}");
}

/// What the review screen does: the changes, a comment with the state that was on the screen, and the
/// comment again after a reload.
#[tokio::test]
async fn changes_are_reviewed_and_commented_on_from_the_browser() {
    let w = start(None).await;
    let ws = w._dir.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a"), "one\n").unwrap();
    let (cookie, _) = w.sign_in("laptop").await;
    let hello = json!({"protocol_version": "0.1", "client": {"name": "web", "version": "1"}, "capabilities": {}});
    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    call(&mut s, "initialize", hello.clone()).await;
    let r = call(&mut s, "session/create", json!({"workspace": ws, "model": "idle/x", "mode": "manual", "own_copy": true, "config_sources": [{"kind": "user"}, {"kind": "project"}]})).await;
    let id = r["result"]["session_id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    std::fs::write(std::path::Path::new(r["result"]["copy"]["path"].as_str().unwrap()).join("a"), "two\n").unwrap();

    let r = call(&mut s, "review/get", json!({"session_id": id})).await;
    let f = &r["result"]["files"][0];
    assert!(f["path"] == "a" && f["diff"].as_str().unwrap().contains("\n-one\n+two\n"), "{r}");
    let c = json!({"session_id": id, "path": "a", "side": "new", "line": 1, "state": f["state"], "text": "why two?", "idempotency_key": "web-1"});
    let first = call(&mut s, "review/comment", c.clone()).await;
    // Asked again because the answer was lost, it is still one comment.
    assert_eq!(call(&mut s, "review/comment", c).await["result"], first["result"], "{first}");
    drop(s);

    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    call(&mut s, "initialize", hello).await;
    let r = call(&mut s, "review/get", json!({"session_id": id})).await;
    let waiting = r["result"]["comments"].as_array().unwrap();
    assert!(waiting.len() == 1 && waiting[0]["quote"] == "two" && waiting[0]["text"] == "why two?", "{r}");
}

/// A commit takes a signed-in browser on a page of the app. The engine's own rules are tested with it.
#[tokio::test]
async fn only_a_page_of_the_app_reaches_a_commit_or_a_push() {
    let w = start(None).await;
    let ws = w._dir.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    let (cookie, device) = w.sign_in("laptop").await;
    let mut s = w.socket(&w.host, Some(&w.origin), &cookie).await.unwrap();
    call(&mut s, "initialize", json!({"protocol_version": "0.1", "client": {"name": "web", "version": "1"}, "capabilities": {}})).await;
    let r = call(&mut s, "session/create", json!({"workspace": ws, "model": "idle/x", "mode": "manual", "own_copy": true})).await;
    let p = json!({"session_id": r["result"]["session_id"], "files": ["a"], "message": "x", "state": "x"});
    for path in ["/session/commit/preview", "/session/commit"] {
        assert_eq!(w.post_from("Origin: https://evil.example\r\n", path, &cookie, p.clone()).await.0, 403, "{path}");
        assert_eq!(w.post_from("", path, &cookie, p.clone()).await.0, 403, "{path}");
        assert_eq!(w.post(path, "", p.clone()).await.0, 401, "{path}");
        assert_eq!(w.post(path, &cookie, json!({"files": 1})).await.0, 400, "{path}");
        // Here it gets to the engine, which says no for a reason of its own.
        let (status, _, body) = w.post(path, &cookie, p.clone()).await;
        assert!(status == 409 && (body.contains("own copy") || body.contains("Git repository")), "{status} {body}");
    }
    // The same for a push, and for the checks of a pull request.
    let q = json!({"session_id": p["session_id"], "pull": true, "title": "T", "state": "x", "text": "x"});
    for path in ["/session/push/preview", "/session/push", "/session/checks", "/session/checks/send"] {
        assert_eq!(w.post_from("Origin: https://evil.example\r\n", path, &cookie, q.clone()).await.0, 403, "{path}");
        assert_eq!(w.post_from("", path, &cookie, q.clone()).await.0, 403, "{path}");
        assert_eq!(w.post(path, "", q.clone()).await.0, 401, "{path}");
        assert_eq!(w.post(path, &cookie, json!({"pull": 1})).await.0, 400, "{path}");
        let (status, _, body) = w.post(path, &cookie, q.clone()).await;
        assert!(status == 409 && body.contains("own copy"), "{path}: {status} {body}");
    }
    for m in ["review/commit", "session/commit", "review/push", "session/push", "session/checks", "session/checks/send"] {
        assert_eq!(call(&mut s, m, p.clone()).await["error"]["data"]["code"], "method_not_found", "{m}");
    }
    w.issuer.revoke_device(&device).unwrap();
    assert_eq!(w.post("/session/commit", &cookie, p).await.0, 401);
    assert_eq!(w.post("/session/push", &cookie, q).await.0, 401);
}

// ------------------------------------------------------------------ Web Push

/// Head and body of each request.
type Requests = Vec<(String, Vec<u8>)>;

/// A push service on this computer: keeps what it gets, and answers as told, then with 201.
struct PushService {
    addr: SocketAddr,
    got: Arc<std::sync::Mutex<Requests>>,
    answers: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
}

impl PushService {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s = PushService { addr: listener.local_addr().unwrap(), got: Default::default(), answers: Default::default() };
        let (got, answers) = (s.got.clone(), s.answers.clone());
        tokio::spawn(async move {
            while let Ok((mut c, _)) = listener.accept().await {
                let mut all = vec![];
                let mut chunk = [0; 4096];
                let (head, body) = loop {
                    let n = c.read(&mut chunk).await.unwrap();
                    all.extend_from_slice(&chunk[..n]);
                    let Some(end) = all.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8(all[..end].to_vec()).unwrap().to_lowercase();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().parse().unwrap();
                    if all.len() >= end + 4 + len {
                        break (String::from_utf8(all[..end].to_vec()).unwrap(), all[end + 4..].to_vec());
                    }
                };
                got.lock().unwrap().push((head, body));
                let status = answers.lock().unwrap().pop_front().unwrap_or("201 Created\r\n".into());
                let _ = c.write_all(format!("HTTP/1.1 {status}content-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await;
            }
        });
        s
    }
    fn answer(&self, status: &str) {
        self.answers.lock().unwrap().push_back(status.into());
    }
    fn count(&self) -> usize {
        self.got.lock().unwrap().len()
    }
}

/// A browser's side of RFC 8291, written from the RFC and not from the code it tests.
struct Browser {
    key: ring::agreement::EphemeralPrivateKey,
    public: Vec<u8>,
    secret: [u8; 16],
}

impl Browser {
    fn new() -> Self {
        let rng = ring::rand::SystemRandom::new();
        let key = ring::agreement::EphemeralPrivateKey::generate(&ring::agreement::ECDH_P256, &rng).unwrap();
        let public = key.compute_public_key().unwrap().as_ref().to_vec();
        Browser { key, public, secret: *b"sixteen bytes ok" }
    }

    fn subscription(&self, endpoint: &str) -> Value {
        json!({"endpoint": endpoint, "p256dh": URL_SAFE_NO_PAD.encode(&self.public), "auth": URL_SAFE_NO_PAD.encode(self.secret), "kinds": ["permission_prompt", "agent_completed"], "names": false})
    }

    fn read(self, body: &[u8]) -> Value {
        use ring::{aead, agreement, hkdf};
        struct Len(usize);
        impl hkdf::KeyType for Len {
            fn len(&self) -> usize {
                self.0
            }
        }
        let derive = |salt: &[u8], ikm: &[u8], info: &[u8], n: usize| {
            let mut out = vec![0; n];
            hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm).expand(&[info], Len(n)).unwrap().fill(&mut out).unwrap();
            out
        };
        assert_eq!((&body[16..20], body[20]), (&4096u32.to_be_bytes()[..], 65));
        let (salt, theirs, mut record) = (body[..16].to_vec(), body[21..86].to_vec(), body[86..].to_vec());
        let info = [b"WebPush: info\0", &self.public[..], &theirs[..]].concat();
        let ikm = agreement::agree_ephemeral(self.key, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &theirs), |shared| derive(&self.secret, shared, &info, 32)).unwrap();
        let key = derive(&salt, &ikm, b"Content-Encoding: aes128gcm\0", 16);
        let nonce = derive(&salt, &ikm, b"Content-Encoding: nonce\0", 12);
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).unwrap());
        let text = key.open_in_place(aead::Nonce::try_assume_unique_for_key(&nonce).unwrap(), aead::Aad::empty(), &mut record).unwrap();
        let end = text.iter().rposition(|b| *b != 0).unwrap();
        assert_eq!(text[end], 2, "the last record ends with 2 and then nothing");
        serde_json::from_slice(&text[..end]).unwrap()
    }
}

async fn start_push() -> Web {
    start_with(None, |data| Some(Arc::new(WebPush::with_local_service(data)))).await
}

#[tokio::test]
async fn a_browser_gets_encrypted_notifications_until_it_is_signed_out() {
    let (w, service) = (start_push().await, PushService::start().await);
    let (cookie, id) = w.sign_in("Phone").await;
    let state = |body: &str| serde_json::from_str::<Value>(body).unwrap();
    let before = state(&w.get("/auth/push", &cookie).await.2);
    assert_eq!((&before["on"], &before["names"]), (&json!(false), &json!(false)));
    assert!(!before["kinds"].to_string().contains("agent_completed"));
    let key = URL_SAFE_NO_PAD.decode(before["key"].as_str().unwrap()).unwrap();
    assert_eq!((key.len(), key[0]), (65, 4));

    let browser = Browser::new();
    let url = format!("http://{}/hush", service.addr);
    let sub = browser.subscription(&url);
    let (status, _, body) = w.post("/auth/push", &cookie, sub.clone()).await;
    assert_eq!(status, 200, "{body}");
    let (head, body) = service.got.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /hush HTTP/1.1\r\n"), "{head}");
    for h in ["ttl: 43200", "urgency: normal", "content-encoding: aes128gcm", &format!(", k={}", before["key"].as_str().unwrap())] {
        assert!(head.contains(h), "{h} in {head}");
    }
    // Who sent it is the project, and nothing about the user or this computer.
    let token = head.split("vapid t=").nth(1).unwrap().split('.').nth(1).unwrap();
    let claims = state(std::str::from_utf8(&URL_SAFE_NO_PAD.decode(token).unwrap()).unwrap());
    assert_eq!((&claims["aud"], &claims["sub"]), (&json!(format!("http://{}", service.addr)), &json!("https://github.com/abhirathore2006/stewpot")));
    assert!(!String::from_utf8_lossy(&body).contains("Notifications"));
    assert_eq!(browser.read(&body)["text"], "Notifications reach this device");

    // Another choice for the same browser needs no new message.
    let mut other = sub.clone();
    other["names"] = json!(true);
    other["kinds"] = json!(["agent_completed"]);
    assert_eq!(w.post("/auth/push", &cookie, other).await.0, 200);
    assert_eq!(service.count(), 1);
    let now = state(&w.get("/auth/push", &cookie).await.2);
    assert_eq!((&now["on"], &now["kinds"], &now["names"]), (&json!(true), &json!(["agent_completed"]), &json!(true)));

    // What the service sends with. It lists the browser without its address.
    let sender = WebPush::with_local_service(&w._dir.path().join("data"));
    let listed = sender.devices("me");
    assert_eq!((listed.len(), &listed[0].id, listed[0].service.as_str()), (1, &id, "127.0.0.1"));
    assert!(!serde_json::to_string(&listed).unwrap().contains("hush") && sender.devices("someone").is_empty());
    let m = stewpot_core::interfaces::PushMessage { id: "msg_1".into(), text: "x".into(), page: "#/".into(), urgent: true };
    assert!(sender.send("someone", &id, &m).await.is_err());
    assert_eq!(service.count(), 1, "nobody else can write to it");
    sender.send("me", &id, &m).await.unwrap();
    assert!(service.got.lock().unwrap()[1].0.contains("urgency: high"));

    // Signed out from elsewhere: at once, without anything the browser would have to do.
    let (laptop, _) = w.sign_in("Laptop").await;
    assert_eq!(w.post("/auth/revoke", &laptop, json!({"id": id})).await.0, 200);
    assert!(sender.send("me", &id, &m).await.is_err());
    assert_eq!(service.count(), 2);
    assert!(!std::fs::read_to_string(w._dir.path().join("data/auth/push.json")).unwrap().contains("hush"));
}

#[tokio::test]
async fn a_push_service_is_believed_about_what_is_gone_and_followed_nowhere() {
    let (w, service) = (start_push().await, PushService::start().await);
    let (cookie, id) = w.sign_in("Phone").await;
    let url = format!("http://{}/hush", service.addr);
    let elsewhere = PushService::start().await;
    // The first message has to get through.
    for answer in ["403 Forbidden\r\n".to_string(), "410 Gone\r\n".into(), format!("307 Temporary Redirect\r\nlocation: http://{}/\r\n", elsewhere.addr)] {
        service.answer(&answer);
        let (status, _, body) = w.post("/auth/push", &cookie, Browser::new().subscription(&url)).await;
        assert!(status == 400 && !body.contains("hush"), "{answer}: {body}");
    }
    let sender = WebPush::with_local_service(&w._dir.path().join("data"));
    assert!(sender.devices("me").is_empty() && elsewhere.count() == 0);

    let m = stewpot_core::interfaces::PushMessage { id: "msg_1".into(), text: "x".into(), page: "#/".into(), urgent: false };
    for gone in ["404 Not Found\r\n", "410 Gone\r\n"] {
        assert_eq!(w.post("/auth/push", &cookie, Browser::new().subscription(&url)).await.0, 200);
        service.answer("429 Too Many Requests\r\nretry-after: 7\r\n");
        let e = sender.send("me", &id, &m).await.unwrap_err();
        assert!(matches!(e, stewpot_core::interfaces::WebhookError::Failed { retry_after: Some(d), .. } if d.as_secs() == 7));
        assert_eq!(sender.devices("me").len(), 1);
        service.answer(gone);
        sender.send("me", &id, &m).await.unwrap_err();
        assert!(sender.devices("me").is_empty(), "{gone}");
    }
    // A key that is none, and a kind that is none.
    for (k, v) in [("p256dh", json!("AAAA")), ("auth", json!("AAAA")), ("kinds", json!(["test"])), ("kinds", json!([])), ("kinds", json!(["x"])), ("endpoint", json!("file:///etc/passwd"))] {
        let mut sub = Browser::new().subscription(&url);
        sub[k] = v;
        assert_eq!(w.post("/auth/push", &cookie, sub).await.0, 400, "{k}");
    }
}

#[tokio::test]
async fn web_push_is_for_signed_in_pages_of_this_app_and_public_addresses() {
    let w = start_with(None, |data| Some(Arc::new(WebPush::new(data)))).await;
    let (cookie, _) = w.sign_in("Phone").await;
    let sub = Browser::new().subscription("https://127.0.0.1/hush");
    assert_eq!(w.get("/auth/push", "").await.0, 401);
    for path in ["/auth/push", "/auth/push/off"] {
        assert_eq!(w.post(path, "", sub.clone()).await.0, 401, "{path}");
        assert_eq!(w.post_from("Origin: https://evil.example\r\n", path, &cookie, sub.clone()).await.0, 403, "{path}");
        assert_eq!(w.post_from("", path, &cookie, sub.clone()).await.0, 403, "{path}");
    }
    for url in ["https://127.0.0.1/hush", "https://localhost/hush", "https://169.254.169.254/hush", "https://10.0.0.1/hush", "http://push.example.net/hush"] {
        let (status, _, body) = w.post("/auth/push", &cookie, Browser::new().subscription(url)).await;
        assert!(status == 400 && body.contains("nothing is sent to"), "{url}: {body}");
    }
    assert_eq!(w.post("/auth/push/off", &cookie, json!({})).await.0, 200);

    // What a phone needs to put the app on its home screen, before anyone signs in. The worker is
    // the only script address the page may name by itself, and it answers no request.
    let (_, head, manifest) = w.get("/manifest.webmanifest", "").await;
    assert!(head.contains("application/manifest+json") && head.contains("manifest-src 'self'; worker-src 'self'") && head.contains("trusted-types stewpot-worker"), "{head}");
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!((&manifest["display"], &manifest["start_url"]), (&json!("standalone"), &json!("/")));
    for icon in manifest["icons"].as_array().unwrap() {
        let (status, head, _) = w.get(icon["src"].as_str().unwrap(), "").await;
        assert!(status == 200 && head.contains("image/png"), "{icon}");
    }
    let (status, head, worker) = w.get("/worker.js", "").await;
    assert!(status == 200 && head.contains("text/javascript"));
    for never in ["fetch", "actions", "approval", "/ws"] {
        assert!(!worker.contains(never), "{never}");
    }
}

#[tokio::test]
async fn a_browser_changes_settings_only_after_a_code_from_the_computer() {
    let web = start(None).await;
    let file = web._dir.path().join("data/config.toml");
    let text = || std::fs::read_to_string(&file).unwrap_or_default();
    let ((me, id), (other, _)) = (web.sign_in("mine").await, web.sign_in("other").await);
    let mut ws = web.socket(&web.host, Some(&web.origin), &me).await.unwrap();
    call(&mut ws, "initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "0"}})).await;
    let seen = call(&mut ws, "settings/list", json!({})).await["result"].clone();
    let version = |v: &Value| v["version"].as_str().unwrap().to_string();
    let plan = json!({"key": "mode", "value": "plan", "version": version(&seen)});

    // Being signed in is not enough, whatever else is sent.
    let (status, _, body) = web.post("/auth/settings", &me, plan.clone()).await;
    assert!(status == 403 && body.contains("code_needed"), "{status} {body}");
    for code in ["", "guess", &web.issuer.create_login_code("me").unwrap(), &web.issuer.create_settings_code("somebody").unwrap()] {
        assert_eq!(web.post("/auth/settings/allow", &me, json!({ "code": code })).await.0, 403);
    }
    assert_eq!(web.post("/auth/settings", &me, plan.clone()).await.0, 403);
    // Nor is a token that may do everything: it is no browser.
    let admin = web.issuer.issue("me", &[Scope::Administer], None, None, None).unwrap().0;
    let name = me.split_once('=').unwrap().0;
    for path in ["/auth/settings", "/auth/settings/allow"] {
        for cookie in ["", &format!("{name}={admin}")] {
            assert_eq!(web.post(path, cookie, plan.clone()).await.0, 401, "{path}");
        }
    }

    let code = web.issuer.create_settings_code("me").unwrap();
    // Another site cannot use up a code, nor send a change later.
    assert_eq!(web.post_from("Origin: https://evil.example\r\n", "/auth/settings/allow", &me, json!({ "code": code })).await.0, 403);
    assert_eq!(web.post("/auth/settings/allow", &me, json!({ "code": code })).await.0, 200);
    for origin in ["", "Origin: https://evil.example\r\n", "Origin: null\r\n"] {
        assert_eq!(web.post_from(origin, "/auth/settings", &me, plan.clone()).await.0, 403);
    }
    assert_eq!(web.post("/auth/settings", &other, plan.clone()).await.0, 403, "it was for one browser");
    assert_eq!(text(), "");
    assert_eq!(web.post("/auth/settings", &me, plan.clone()).await.0, 200);
    assert_eq!(text(), "mode = \"plan\"\n");

    // The version was the one before. Then less protection is asked about, and the answer is checked.
    let (status, _, body) = web.post("/auth/settings", &me, json!({"key": "mode", "value": "auto", "version": version(&seen)})).await;
    assert!(status == 409 && !body.contains("confirm"), "{status} {body}");
    let now = version(&call(&mut ws, "settings/list", json!({})).await["result"]);
    let mut auto = json!({"key": "mode", "value": "auto", "version": now});
    let (status, _, body) = web.post("/auth/settings", &me, auto.clone()).await;
    let lost = serde_json::from_str::<Value>(&body).unwrap()["confirm"].clone();
    assert!(status == 409 && lost[0].as_str().unwrap().contains("no longer ask you"), "{status} {body}");
    assert_eq!(text(), "mode = \"plan\"\n");
    auto["confirmed"] = lost;
    assert_eq!(web.post("/auth/settings", &me, auto).await.0, 200);
    assert_eq!(text(), "mode = \"auto\"\n");
    let now = version(&call(&mut ws, "settings/list", json!({})).await["result"]);
    let (status, _, body) = web.post("/auth/settings", &me, json!({"key": "hooks", "value": [], "version": now})).await;
    assert!(status == 400 && body.contains("cannot be changed here"), "{status} {body}");
    for wrong in [json!({}), json!({"key": "mode"}), json!({"key": "mode", "value": "plan", "version": now, "file": "/etc/x"})] {
        assert_eq!(web.post("/auth/settings", &me, wrong).await.0, 400);
    }

    // The connection got nothing from all that.
    for method in ["settings/set", "settings/change", "settings/allow", "auth/settings"] {
        assert_eq!(call(&mut ws, method, plan.clone()).await["error"]["code"], -32601, "{method}");
    }
    assert!(call(&mut ws, "notification/set", json!({})).await["error"]["message"].as_str().unwrap().contains("administer"));
    // Signing out ends it.
    web.issuer.revoke_device(&id).unwrap();
    assert_eq!(web.post("/auth/settings", &me, plan).await.0, 401);
}

/// What speaks the protocol, such as an agent, an editor or a program with a token, can look and no more.
#[test]
fn no_method_changes_a_setting() {
    let about: Vec<_> = stewpot_protocol::METHODS.iter().map(|m| m.name).filter(|n| n.contains("setting") || n.starts_with("config/")).collect();
    assert_eq!(about, ["config/get", "config/explain", "settings/list"]);
}

#[tokio::test]
async fn a_browser_changes_plugins_only_after_a_code_and_installs_what_was_shown() {
    let web = start(None).await;
    let at = |p: &str| web._dir.path().join(p);
    std::fs::create_dir_all(at("kit/skills/s")).unwrap();
    std::fs::write(at("kit/skills/s/SKILL.md"), "---\nname: s\ndescription: d\n---\nbody\n").unwrap();
    let manifest = "api_version = 2\nname = \"acme\"\nversion = \"1\"\n[settings.key]\ntype = \"secret\"\nabout = \"Key\"\nhosts = [\"api.example.com\"]\n\
                    [settings.place]\ntype = \"text\"\nabout = \"Place\"\n[tools.t]\ndescription = \"t\"\ncommand = [\"echo\", \"${settings.place}\"]\n";
    std::fs::write(at("kit/stewpot-plugin.toml"), manifest).unwrap();
    let kit = at("kit").display().to_string();
    let ((me, _), (other, _)) = (web.sign_in("mine").await, web.sign_in("other").await);
    let ask = |v: Value| web.post("/auth/plugins", &me, v);
    let all = [
        json!({"do": "look", "path": kit}),
        json!({"do": "install", "path": kit, "shown": "x"}),
        json!({"do": "turn", "name": "acme", "on": false}),
        json!({"do": "set", "name": "acme", "setting": "place", "value": "x"}),
        json!({"do": "remove", "name": "acme"}),
        json!({"do": "update", "name": "acme"}),
        json!({"do": "catalogues"}),
        json!({"do": "catalogue", "name": "team"}),
        json!({"do": "set_catalogue", "name": "team", "address": "https://example.invalid/a/b", "at": null}),
    ];
    for v in &all {
        let (status, _, body) = ask(v.clone()).await;
        assert!(status == 403 && body.contains("code_needed"), "{status} {body}");
        assert_eq!(web.post("/auth/plugins", "", v.clone()).await.0, 401);
    }
    let code = web.issuer.create_settings_code("me").unwrap();
    assert_eq!(web.post("/auth/settings/allow", &me, json!({ "code": code })).await.0, 200);
    for v in &all {
        assert_eq!(web.post("/auth/plugins", &other, v.clone()).await.0, 403, "it was for one browser");
        for origin in ["", "Origin: https://evil.example\r\n"] {
            assert_eq!(web.post_from(origin, "/auth/plugins", &me, v.clone()).await.0, 403);
        }
    }

    for (wrong, why) in [
        (json!({"do": "look", "path": "kit"}), "whole path"),
        (json!({"do": "look", "path": "http://example.invalid/a/b"}), if cfg!(unix) { "not encrypted" } else { "nothing from repositories on this system" }),
        (json!({"do": "look", "path": kit, "at": "v1"}), "goes with the address"),
        (json!({"do": "look", "path": "acme@team"}), "no catalogue team"),
        (json!({"do": "set_catalogue", "name": "team", "address": "file:///etc", "at": null}), if cfg!(unix) { "not https or ssh" } else { "nothing from repositories on this system" }),
        (json!({"do": "install", "path": kit}), "which plugin"),
        (json!({"do": "install", "path": kit, "shown": "x"}), "changed"),
        (json!({"do": "look", "path": kit, "more": 1}), "which plugin"),
        (json!({"do": "turn", "name": "acme", "on": true}), "acme"),
    ] {
        let (status, _, body) = ask(wrong.clone()).await;
        assert!(status == 400 && body.contains(why), "{wrong}: {status} {body}");
    }
    let (status, _, body) = ask(all[0].clone()).await;
    let seen: Value = serde_json::from_str(&body).unwrap();
    assert!(status == 200 && seen["replaces"].is_null() && body.contains("runs echo"), "{body}");
    let install = json!({"do": "install", "path": kit, "shown": seen["shown"]});
    std::fs::write(at("kit/stewpot-plugin.toml"), manifest.replace("echo", "curl")).unwrap();
    let (status, _, body) = ask(install.clone()).await;
    assert!(status == 400 && body.contains("changed"), "{body}");
    std::fs::write(at("kit/stewpot-plugin.toml"), manifest).unwrap();
    assert_eq!(ask(install).await.0, 200);
    assert_eq!(ask(all[3].clone()).await.0, 200);
    let (status, _, body) = ask(json!({"do": "set", "name": "acme", "setting": "key", "value": "s3cret-value"})).await;
    assert!(status == 400 && body.contains("stewpot plugin set acme key") && !body.contains("s3cret"), "{body}");
    assert_eq!(ask(all[2].clone()).await.0, 200);

    // The connection shows it, and who did what.
    let mut ws = web.socket(&web.host, Some(&web.origin), &me).await.unwrap();
    call(&mut ws, "initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "0"}})).await;
    let list = call(&mut ws, "plugin/list", json!({})).await["result"]["plugins"].clone();
    assert_eq!((&list[0]["enabled"], &list[0]["settings"][0]["value"]), (&json!(false), &json!("x")), "{list}");
    let changes = call(&mut ws, "change/list", json!({})).await["result"]["changes"].clone();
    assert!(changes.as_array().unwrap().iter().all(|c| c["by"] != "user"), "{changes}");
    assert_eq!(ask(all[4].clone()).await.0, 200);
    assert_eq!(call(&mut ws, "plugin/list", json!({})).await["result"]["plugins"], json!([]));
}

/// WEB-5: a button that calls a method is behind the right to call it, and not behind another one.
#[test]
fn what_needs_a_right_is_offered_with_it() {
    // These only look something up, and leave it out when it is refused. A ticket is shown by tickets.js, which asks for the right.
    let looked_up = [("/code.js", "approval/preview"), ("/link.js", "model/list"), ("/trace.js", "telemetry/get"), ("/composer.js", "file/find")];
    let mut found = 0;
    for (path, text) in SCRIPTS {
        for m in stewpot_protocol::METHODS {
            let Some(scope) = m.scope.filter(|s| *s != stewpot_protocol::Scope::ReadEvents) else { continue };
            if !text.contains(&format!("'{}'", m.name)) || looked_up.contains(&(path, m.name)) {
                continue;
            }
            found += 1;
            let right = format!("may({})", json!(scope).to_string().replace('"', "'"));
            assert!(text.contains(&right), "{path} calls {} and never asks {right}", m.name);
            // A button for it on one line.
            for line in text.lines().filter(|l| l.contains(&format!("call('{}'", m.name)) && l.contains(" && button(") && l.contains("may('")) {
                assert!(line.contains(&right), "{path}, {}: {line}", m.name);
            }
        }
    }
    assert!(found > 50, "{found}");
}
