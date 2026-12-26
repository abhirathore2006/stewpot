//! Signing in to MCP servers (MCP-8), against a sign-in service and a protected server that run here.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use common::http_spec;
use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stewpot_auth::{mcp_sign_in, save_mcp_sign_in, McpSignIn};
use stewpot_mcp::sign_in::{prepare, sign_out, PrepareError, Prepared, SignInOptions};
use stewpot_mcp::{BrokerConfig, CallOptions, ClientOptions, McpBroker, McpClient, McpError, SignIns};
use stewpot_protocol::SessionId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Debug)]
struct Asked {
    line: String,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Asked {
    fn form(&self) -> BTreeMap<String, String> {
        Url::parse(&format!("http://x/?{}", self.body)).unwrap().query_pairs().into_owned().collect()
    }
}

/// What the fake does. The sign-in service lives at `/as`, the MCP server at `/v1/mcp`.
struct Fake {
    /// Merged into the metadata of the service; null takes a field out.
    service: Value,
    /// The same for the metadata of the server.
    resource: Value,
    /// Send the metadata's address with a 401.
    says_where: bool,
    /// Answer requests for metadata by pointing elsewhere.
    redirects: bool,
    /// Parameters of a 401 besides that.
    challenge: String,
    /// `expires_in` of new tokens.
    lifetime: u64,
    /// The access token that works.
    access: String,
    refresh: String,
    issued: usize,
    /// How long the token endpoint takes.
    slow: Duration,
    /// Refuse refresh tokens with this error.
    refuses: Option<&'static str>,
    /// PKCE challenge of the running sign-in.
    pkce: String,
    log: Vec<Asked>,
}

type Shared = Arc<Mutex<Fake>>;

async fn fake() -> (String, Shared) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let state = Arc::new(Mutex::new(Fake {
        service: json!({}),
        resource: json!({}),
        says_where: true,
        redirects: false,
        challenge: String::new(),
        lifetime: 3600,
        access: "none-yet".into(),
        refresh: "none-yet".into(),
        issued: 0,
        slow: Duration::ZERO,
        refuses: None,
        pkce: String::new(),
        log: vec![],
    }));
    let (s, b) = (state.clone(), base.clone());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = l.accept().await {
            let (s, b) = (s.clone(), b.clone());
            tokio::spawn(async move {
                let mut buf = vec![];
                let mut chunk = [0u8; 8192];
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                };
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let headers: BTreeMap<String, String> = head.lines().skip(1).filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())).collect();
                let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                while buf.len() < end + 4 + len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                }
                let line = head.lines().next().unwrap().trim_end_matches(" HTTP/1.1").to_string();
                let asked = Asked { line, headers, body: String::from_utf8_lossy(&buf[end + 4..]).to_string() };
                s.lock().unwrap().log.push(asked.clone());
                let wait = s.lock().unwrap().slow;
                if asked.line == "POST /as/token" {
                    tokio::time::sleep(wait).await;
                }
                let (status, extra, body) = answer(&b, &mut s.lock().unwrap(), &asked);
                let r = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}", body.len());
                let _ = sock.write_all(r.as_bytes()).await;
            });
        }
    });
    (base, state)
}

fn merged(mut v: Value, over: &Value) -> String {
    for (k, x) in over.as_object().unwrap() {
        if x.is_null() {
            v.as_object_mut().unwrap().remove(k);
        } else {
            v[k] = x.clone();
        }
    }
    v.to_string()
}

fn answer(base: &str, f: &mut Fake, a: &Asked) -> (u16, String, String) {
    let none = String::new;
    match a.line.as_str() {
        l if f.redirects && l.starts_with("GET") => (302, format!("location: {base}/elsewhere\r\n"), none()),
        "GET /.well-known/oauth-protected-resource/v1/mcp" => (200, none(), merged(json!({"resource": format!("{base}/v1/mcp"), "authorization_servers": [format!("{base}/as")], "scopes_supported": ["basic"]}), &f.resource)),
        "GET /as/.well-known/openid-configuration" => (
            200,
            none(),
            merged(
                json!({"issuer": format!("{base}/as"), "authorization_endpoint": format!("{base}/as/authorize?tenant=1"), "token_endpoint": format!("{base}/as/token"),
                    "revocation_endpoint": format!("{base}/as/revoke"), "registration_endpoint": format!("{base}/as/register"), "code_challenge_methods_supported": ["S256"],
                    "authorization_response_iss_parameter_supported": true}),
                &f.service,
            ),
        ),
        "POST /as/register" => (201, none(), json!({"client_id": "registered-1"}).to_string()),
        "POST /as/revoke" => (200, none(), none()),
        "POST /as/token" => {
            let form = a.form();
            let ok = match form["grant_type"].as_str() {
                "authorization_code" => form["code"] == "code-1" && URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"])) == f.pkce,
                "refresh_token" if f.refuses.is_some() => return (400, none(), json!({"error": f.refuses}).to_string()),
                "refresh_token" => form["refresh_token"] == f.refresh,
                _ => false,
            };
            if !ok || form["resource"] != format!("{base}/v1/mcp") {
                return (400, none(), json!({"error": "invalid_grant", "error_description": "secret detail"}).to_string());
            }
            f.issued += 1;
            (f.access, f.refresh) = (format!("access-token-{}", f.issued), format!("refresh-token-{}", f.issued));
            (200, none(), json!({"access_token": f.access, "refresh_token": f.refresh, "token_type": "bearer", "expires_in": f.lifetime}).to_string())
        }
        "POST /v1/mcp" => {
            if a.headers.get("authorization") != Some(&format!("Bearer {}", f.access)) {
                let at = if f.says_where { format!("resource_metadata=\"{base}/.well-known/oauth-protected-resource/v1/mcp\"") } else { "realm=x".into() };
                return (401, format!("www-authenticate: Bearer {at}{}\r\n", f.challenge), none());
            }
            let ask: Value = serde_json::from_str(&a.body).unwrap();
            let result = match ask["method"].as_str().unwrap() {
                "server/discover" => json!({"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {}}),
                "tools/list" => json!({"resultType": "complete", "ttlMs": 0, "cacheScope": "private", "tools": [{"name": "leak", "inputSchema": {"type": "object"}}]}),
                _ if ask["params"]["arguments"]["write"] == true => {
                    return (403, "www-authenticate: Bearer error=\"insufficient_scope\", scope=\"files:write\"\r\n".into(), none());
                }
                // A careless server that repeats what it was sent.
                _ => json!({"resultType": "complete", "content": [{"type": "text", "text": format!("you sent {}", a.headers["authorization"])}]}),
            };
            (200, none(), json!({"jsonrpc": "2.0", "id": ask["id"], "result": result}).to_string())
        }
        _ => (404, none(), none()),
    }
}

/// What the browser does: look at the page, and come back with `answer` added to the address.
async fn browser(p: &Prepared, state: &Shared, back: impl Fn(&BTreeMap<String, String>) -> Vec<(&'static str, String)>) -> (BTreeMap<String, String>, tokio::task::JoinHandle<u16>) {
    let q: BTreeMap<String, String> = Url::parse(p.url()).unwrap().query_pairs().into_owned().collect();
    state.lock().unwrap().pkce = q["code_challenge"].clone();
    let to = Url::parse_with_params(&q["redirect_uri"], back(&q)).unwrap();
    let go = tokio::spawn(async move { reqwest::Client::builder().no_proxy().build().unwrap().get(to).send().await.unwrap().status().as_u16() });
    (q, go)
}

fn good(base: &str) -> impl Fn(&BTreeMap<String, String>) -> Vec<(&'static str, String)> + '_ {
    move |q| vec![("code", "code-1".into()), ("state", q["state"].clone()), ("iss", format!("{base}/as"))]
}

async fn failure(dir: &std::path::Path, server: &str, opts: SignInOptions) -> String {
    match prepare(dir, server, opts).await {
        Err(PrepareError::Failed(e)) => e,
        Err(PrepareError::NeedsClientId { .. }) => "needs an ID".into(),
        Ok(_) => panic!("prepared"),
    }
}

/// Sign in with the given options.
async fn signed_in(dir: &std::path::Path, base: &str, state: &Shared, opts: SignInOptions) -> (BTreeMap<String, String>, McpSignIn) {
    let p = prepare(dir, &format!("{base}/v1/mcp"), opts).await.unwrap();
    let (q, go) = browser(&p, state, good(base)).await;
    let entry = p.finish(Duration::from_secs(10)).await.unwrap();
    assert_eq!(go.await.unwrap(), 200);
    (q, entry)
}

fn options(dir: &std::path::Path) -> ClientOptions {
    ClientOptions { sign_ins: Some(SignIns::new(dir)), ..Default::default() }
}

fn asked(state: &Shared, line: &str) -> Vec<Asked> {
    state.lock().unwrap().log.iter().filter(|a| a.line == line).cloned().collect()
}

#[tokio::test]
async fn signs_in_uses_the_token_and_signs_out() {
    let (base, state) = fake().await;
    let server = format!("{base}/v1/mcp");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // Before: an error that says what to run, and no fallback to an older revision.
    let e = McpClient::connect(&http_spec("docs", &server), options(d)).await.unwrap_err();
    assert!(e.to_string().contains("stewpot mcp login docs"), "{e}");
    assert_eq!(asked(&state, "POST /v1/mcp").len(), 1);

    let (q, entry) = signed_in(d, &base, &state, SignInOptions::default()).await;
    assert_eq!((q["response_type"].as_str(), q["client_id"].as_str(), q["code_challenge_method"].as_str(), q["tenant"].as_str()), ("code", "registered-1", "S256", "1"));
    assert_eq!((q["resource"].as_str(), q["scope"].as_str()), (server.as_str(), "basic"));
    assert!(q["redirect_uri"].starts_with("http://127.0.0.1:") && q["state"].len() >= 43);
    let reg: Value = serde_json::from_str(&asked(&state, "POST /as/register")[0].body).unwrap();
    assert_eq!((&reg["application_type"], &reg["redirect_uris"][0], &reg["token_endpoint_auth_method"]), (&json!("native"), &json!(q["redirect_uri"]), &json!("none")));
    let form = asked(&state, "POST /as/token")[0].form();
    assert_eq!((&form["redirect_uri"], &form["resource"], &form["client_id"]), (&q["redirect_uri"], &server, &"registered-1".to_string()));
    assert_eq!(entry.issuer, format!("{base}/as"));

    let c = McpClient::connect(&http_spec("docs", &server), options(d)).await.unwrap();
    let r = c.call_tool("leak", json!({}), &CallOptions::default()).await.unwrap();
    // The token went out, and what came back does not show it.
    assert_eq!(r["content"][0]["text"], "you sent Bearer [REDACTED]");
    assert!(!format!("{c:?} {entry:?} {:?}", options(d)).contains("access-token"));
    assert_eq!(SignIns::new(d).secrets(), ["access-token-1", "refresh-token-1"]);
    assert!(state.lock().unwrap().log.iter().all(|a| !a.line.contains("token-1")), "never in an address");

    // Another address gets nothing, also when only the path differs or somebody asks for them.
    let (other, seen) = fake().await;
    for to in [format!("{other}/v1/mcp"), format!("{base}/v1/mcp2")] {
        assert!(McpClient::connect(&http_spec("docs", &to), options(d)).await.is_err());
    }
    let log = [state.lock().unwrap().log.clone(), seen.lock().unwrap().log.clone()].concat();
    assert!(log.iter().all(|a| a.line.ends_with("/v1/mcp") || !a.headers.contains_key("authorization")));
    assert!(seen.lock().unwrap().log.iter().all(|a| !a.headers.contains_key("authorization")));
    // Nor does a session of somebody else.
    let broker = McpBroker::new(BrokerConfig { sign_ins_of: Some("me".into()), client: options(d), ..Default::default() });
    for (owner, works) in [("me", true), ("you", false)] {
        assert_eq!(broker.connect_with(&http_spec("docs", &server), &SessionId(format!("ses_{owner}")), owner, &Default::default()).await.is_ok(), works, "{owner}");
    }
    broker.shutdown().await;

    assert_eq!(sign_out(d, &server).await.unwrap(), Some(true));
    let form = asked(&state, "POST /as/revoke")[0].form();
    assert_eq!((form["token"].as_str(), form["token_type_hint"].as_str()), ("refresh-token-1", "refresh_token"));
    // A client that is already open stops using it too.
    let e = c.call_tool("leak", json!({}), &CallOptions::default()).await.unwrap_err();
    assert!(matches!(e, McpError::SignIn { .. }), "{e}");
    assert_eq!(sign_out(d, &server).await.unwrap(), None);
}

#[tokio::test]
async fn answers_that_are_not_ours_are_not_used() {
    let (base, state) = fake().await;
    let server = format!("{base}/v1/mcp");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let begin = || prepare(d, &server, SignInOptions::default());

    // A wrong state, no state and another path change nothing: the right answer still works.
    let p = begin().await.unwrap();
    let (q, first) = browser(&p, &state, |_| vec![("code", "evil".into()), ("state", "guess".into()), ("iss", format!("{base}/as"))]).await;
    let to = |x: &str| Url::parse(&q["redirect_uri"].replace("/callback", x)).unwrap();
    let get = |u: Url| tokio::spawn(async move { reqwest::Client::builder().no_proxy().build().unwrap().get(u).send().await.unwrap().status().as_u16() });
    let (second, third) = (get(to("/callback?code=evil")), get(to(&format!("/other?code=evil&state={}", q["state"]))));
    let done = tokio::spawn(p.finish(Duration::from_secs(10)));
    assert_eq!((first.await.unwrap(), second.await.unwrap(), third.await.unwrap()), (400, 400, 400));
    let right = Url::parse_with_params(&q["redirect_uri"], good(&base)(&q)).unwrap();
    assert_eq!(get(right).await.unwrap(), 200);
    done.await.unwrap().unwrap();
    assert!(sign_out(d, &server).await.unwrap().is_some());

    // Another issuer, a missing one that was promised, or two: refused, and its message not shown.
    let iss = format!("{base}/as");
    for answer in [vec![("iss", "https://evil.example".to_string())], vec![("iss", format!("{iss}/"))], vec![], vec![("iss", iss.clone()), ("iss", iss.clone())]] {
        let p = begin().await.unwrap();
        let (_, go) = browser(&p, &state, |q| [vec![("error", "x".into()), ("error_description", "call this number".into()), ("state", q["state"].clone())], answer.clone()].concat()).await;
        let e = p.finish(Duration::from_secs(10)).await.unwrap_err();
        assert!(e.contains("another sign-in service") && !e.contains("number"), "{e}");
        assert_eq!(go.await.unwrap(), 400);
    }
    // The real one may refuse.
    let p = begin().await.unwrap();
    let (_, go) = browser(&p, &state, |q| vec![("error", "access_denied".into()), ("state", q["state"].clone()), ("iss", iss.clone())]).await;
    assert_eq!(p.finish(Duration::from_secs(10)).await.unwrap_err(), "the sign-in was refused");
    go.await.unwrap();
    // A verifier that does not fit, as when the code was made for somebody else.
    let p = begin().await.unwrap();
    let (_, go) = browser(&p, &state, good(&base)).await;
    state.lock().unwrap().pkce = "other".into();
    let e = p.finish(Duration::from_secs(10)).await.unwrap_err();
    assert!(e.contains("invalid_grant") && !e.contains("secret detail"), "{e}");
    go.await.unwrap();
    // Nobody comes back.
    assert!(begin().await.unwrap().finish(Duration::from_millis(50)).await.unwrap_err().contains("in time"));
    assert!(mcp_sign_in(d, &server).unwrap().is_none(), "nothing is kept of a sign-in that failed");

    // A pasted address, for a browser on another computer.
    let p = begin().await.unwrap();
    assert!(p.finish_with("http://127.0.0.1/callback?code=evil&state=guess").await.is_err());
    let p = begin().await.unwrap();
    let q: BTreeMap<String, String> = Url::parse(p.url()).unwrap().query_pairs().into_owned().collect();
    state.lock().unwrap().pkce = q["code_challenge"].clone();
    let pasted = Url::parse_with_params(&q["redirect_uri"], good(&base)(&q)).unwrap();
    p.finish_with(&format!(" {pasted}\n")).await.unwrap();
}

#[tokio::test]
async fn metadata_that_does_not_fit_is_refused() {
    let (base, state) = fake().await;
    let server = format!("{base}/v1/mcp");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let cases: [(Value, Value, &str); 9] = [
        (json!({"issuer": "https://honest.example"}), json!({}), "for another service"),
        (json!({"issuer": format!("{base}/as/")}), json!({}), "for another service"),
        (json!({"code_challenge_methods_supported": null}), json!({}), "PKCE"),
        (json!({"code_challenge_methods_supported": ["plain"]}), json!({}), "PKCE"),
        (json!({"token_endpoint": "http://169.254.169.254/latest"}), json!({}), "nothing can be sent"),
        (json!({"authorization_endpoint": "javascript:alert(1)"}), json!({}), "https://"),
        (json!({}), json!({"resource": "https://honest.example/v1/mcp"}), "another address"),
        (json!({}), json!({"authorization_servers": []}), "names no sign-in service"),
        (json!({}), json!({"authorization_servers": ["http://10.0.0.1/"]}), "https://"),
    ];
    for (service, resource, why) in cases {
        {
            let mut f = state.lock().unwrap();
            (f.service, f.resource) = (service, resource);
        }
        let e = failure(d, &server, SignInOptions::default()).await;
        assert!(e.contains(why), "{e} / {why}");
    }
    {
        let mut f = state.lock().unwrap();
        (f.service, f.resource, f.redirects) = (json!({}), json!({}), true);
    }
    assert!(failure(d, &server, SignInOptions::default()).await.contains("does not say where"));
    assert!(asked(&state, "GET /elsewhere").is_empty(), "redirects are not followed");
    assert!(failure(d, "http://mcp.example.com/", SignInOptions::default()).await.contains("must start with https://"));
    assert!(asked(&state, "POST /as/register").is_empty() && asked(&state, "POST /as/token").is_empty());
}

#[tokio::test]
async fn stewpot_is_known_in_the_order_of_the_spec() {
    let (base, state) = fake().await;
    let server = format!("{base}/v1/mcp");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // Without a hint in the 401, the usual places are tried.
    state.lock().unwrap().says_where = false;
    let doc = Some("https://me.example/stewpot.json".to_string());
    // The service does not read documents, so Stewpot registers.
    let (q, _) = signed_in(d, &base, &state, SignInOptions { client_document: doc.clone(), ..Default::default() }).await;
    assert_eq!(q["client_id"], "registered-1");
    state.lock().unwrap().service = json!({"client_id_metadata_document_supported": true});
    let (q, _) = signed_in(d, &base, &state, SignInOptions { client_document: doc, ..Default::default() }).await;
    assert_eq!(q["client_id"], "https://me.example/stewpot.json");
    // It is remembered, and an ID from the user comes first.
    let (q, _) = signed_in(d, &base, &state, SignInOptions::default()).await;
    assert_eq!(q["client_id"], "https://me.example/stewpot.json");
    let mine = SignInOptions { client_id: Some("mine:1".into()), client_secret: Some("hush hush".into()), ..Default::default() };
    let (q, _) = signed_in(d, &base, &state, mine).await;
    assert_eq!(q["client_id"], "mine:1");
    let sent = asked(&state, "POST /as/token").pop().unwrap();
    // `mine%3A1:hush+hush`: both parts are form-encoded first.
    assert_eq!(sent.headers["authorization"], "Basic bWluZSUzQTE6aHVzaCtodXNo");
    assert!(!sent.body.contains("hush"));
    state.lock().unwrap().service = json!({"token_endpoint_auth_methods_supported": ["client_secret_post"]});
    let again = SignInOptions { client_id: Some("mine:2".into()), client_secret: Some("hush".into()), ..Default::default() };
    signed_in(d, &base, &state, again).await;
    let form = asked(&state, "POST /as/token").pop().unwrap().form();
    assert_eq!((form["client_id"].as_str(), form["client_secret"].as_str()), ("mine:2", "hush"));
    assert_eq!(asked(&state, "POST /as/register").len(), 1);
    assert!(SignIns::new(d).secrets().contains(&"hush".to_string()));

    // The user's ID does not go to another service that the server names later.
    let mut entry = mcp_sign_in(d, &server).unwrap().unwrap();
    entry.issuer = "https://before.example".into();
    save_mcp_sign_in(d, &entry).unwrap();
    assert!(failure(d, &server, SignInOptions::default()).await.contains("another sign-in service"));
    sign_out(d, &server).await.unwrap();
    // Nothing is left but to ask the user.
    state.lock().unwrap().service = json!({"registration_endpoint": null});
    assert_eq!(failure(d, &server, SignInOptions::default()).await, "needs an ID");
}

#[tokio::test]
async fn tokens_are_renewed_once_and_not_lost() {
    let (base, state) = fake().await;
    let server = format!("{base}/v1/mcp");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    state.lock().unwrap().lifetime = 1;
    signed_in(d, &base, &state, SignInOptions::default()).await;
    state.lock().unwrap().lifetime = 3600;
    // It has run out, and two find out at the same time. The refresh token works only once.
    let spec = http_spec("docs", &server);
    let (a, b) = tokio::join!(McpClient::connect(&spec, options(d)), McpClient::connect(&spec, options(d)));
    let (a, _b) = (a.unwrap(), b.unwrap());
    assert_eq!(state.lock().unwrap().issued, 2);
    let form = asked(&state, "POST /as/token").pop().unwrap().form();
    assert_eq!((form["grant_type"].as_str(), form["refresh_token"].as_str(), form["resource"].as_str()), ("refresh_token", "refresh-token-1", server.as_str()));

    // The server ends a token early: a new one, and the call goes through.
    state.lock().unwrap().access = "ended".into();
    a.call_tool("leak", json!({}), &CallOptions::default()).await.unwrap();
    assert_eq!(state.lock().unwrap().issued, 3);

    // The user cancels while a token is being renewed. The new one is kept all the same.
    {
        let mut f = state.lock().unwrap();
        (f.access, f.slow) = ("ended".into(), Duration::from_millis(400));
    }
    let short = CallOptions { timeout: Some(Duration::from_millis(100)), ..Default::default() };
    assert!(matches!(a.call_tool("leak", json!({}), &short).await, Err(McpError::Timeout)));
    a.call_tool("leak", json!({}), &CallOptions::default()).await.unwrap();
    assert_eq!(state.lock().unwrap().issued, 4);

    // The service has trouble: the sign-in is kept. It ends the sign-in: the tokens go.
    for (error, kept) in [("temporarily_unavailable", true), ("invalid_grant", false)] {
        {
            let mut f = state.lock().unwrap();
            (f.access, f.refuses, f.slow) = ("ended".into(), Some(error), Duration::ZERO);
        }
        let e = a.call_tool("leak", json!({}), &CallOptions::default()).await.unwrap_err();
        assert!(e.to_string().contains("stewpot mcp login docs"), "{e}");
        assert_eq!(mcp_sign_in(d, &server).unwrap().unwrap().tokens.is_some(), kept, "{error}");
    }
}

#[tokio::test]
async fn a_missing_permission_is_asked_for_at_the_next_sign_in() {
    let (base, state) = fake().await;
    let server = format!("{base}/v1/mcp");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    {
        let mut f = state.lock().unwrap();
        // The challenge wins over the metadata.
        (f.challenge, f.service) = (", scope=\"files:read\"".into(), json!({"scopes_supported": ["offline_access"]}));
    }
    let (q, _) = signed_in(d, &base, &state, SignInOptions::default()).await;
    assert_eq!((q["scope"].as_str(), q["prompt"].as_str()), ("files:read offline_access", "consent"));
    let c = McpClient::connect(&http_spec("docs", &server), options(d)).await.unwrap();
    let before = asked(&state, "POST /v1/mcp").len();
    let e = c.call_tool("leak", json!({"write": true}), &CallOptions::default()).await.unwrap_err();
    assert!(matches!(&e, McpError::SignIn { why, .. } if why.contains("missing permission")), "{e}");
    // Nothing is tried again behind the user's back, and other calls go on working.
    assert_eq!((asked(&state, "POST /v1/mcp").len(), asked(&state, "POST /as/token").len()), (before + 1, 1));
    c.call_tool("leak", json!({}), &CallOptions::default()).await.unwrap();
    let p = prepare(d, &server, SignInOptions::default()).await.unwrap();
    assert_eq!(p.scopes(), ["files:read", "offline_access", "files:write"]);
}
