//! Signing in with ChatGPT and using the plan, against a stand-in for OpenAI's servers.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use common::{drain, sink};
use reqwest::Url;
use ring::signature::{RsaKeyPair, RsaPublicKeyComponents, RSA_PKCS1_SHA256};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stewpot_core::provider::{ModelProvider, ModelRequest, ProviderErrorKind, StreamDelta, ToolDef};
use stewpot_protocol::{ContentBlock, Message, Role, StopReason};
use stewpot_providers::chatgpt::{ChatGptProvider, Endpoints, SignedIn};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A key made for these tests. It protects nothing.
const KEY: &[u8] = include_bytes!("data/test-only-rsa.pk8");
const PLAN: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

#[derive(Default)]
struct State {
    nonce: String,
    challenge: String,
    scope: String,
    subject: String,
    audience: Option<String>,
    break_signature: bool,
    expires_in: u64,
    issued: u32,
    /// Answers for `/v1/responses`, in order.
    replies: Vec<(u16, String)>,
    refresh_error: Option<&'static str>,
    seen: Vec<(String, String, String)>,
}

struct Fake {
    url: String,
    st: Arc<Mutex<State>>,
}

fn id_token(st: &State, url: &str) -> String {
    let key = RsaKeyPair::from_pkcs8(KEY).unwrap();
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3600;
    let aud = st.audience.clone().unwrap_or("oaiapp_1".into());
    let claims = json!({"iss": url, "aud": aud, "sub": st.subject, "email": "user@example.com", "nonce": st.nonce, "exp": exp});
    let signed = format!("{}.{}", B64.encode(json!({"alg": "RS256", "kid": "k1"}).to_string()), B64.encode(claims.to_string()));
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), signed.as_bytes(), &mut sig).unwrap();
    if st.break_signature {
        sig[0] ^= 1;
    }
    format!("{signed}.{}", B64.encode(sig))
}

fn answer(st: &mut State, url: &str, path: &str, body: &str) -> (u16, String) {
    let form: HashMap<String, String> = Url::parse(&format!("http://x/?{body}")).unwrap().query_pairs().into_owned().collect();
    match path {
        "/jwks" => {
            let pk = RsaPublicKeyComponents::<Vec<u8>>::from(RsaKeyPair::from_pkcs8(KEY).unwrap().public());
            (200, json!({"keys": [{"kty": "RSA", "kid": "k1", "n": B64.encode(pk.n), "e": B64.encode(pk.e)}]}).to_string())
        }
        "/token" => {
            if form["grant_type"] == "authorization_code" {
                assert_eq!(B64.encode(Sha256::digest(&form["code_verifier"])), st.challenge);
                assert_eq!((form["code"].as_str(), form["client_id"].as_str()), ("the-code", "oaiapp_1"));
            } else if let Some(e) = st.refresh_error {
                return (400, json!({"error": e}).to_string());
            } else {
                assert_eq!(form["refresh_token"], format!("refresh-{}", st.issued));
            }
            st.issued += 1;
            let n = st.issued;
            (200, json!({"access_token": format!("access-{n}"), "refresh_token": format!("refresh-{n}"), "id_token": id_token(st, url),
                "token_type": "Bearer", "expires_in": st.expires_in, "scope": st.scope}).to_string())
        }
        "/v1/models" => (200, json!({"models": [{"slug": "hidden", "visibility": "hide"}, {"slug": "gpt-a", "display_name": "GPT A", "visibility": "list"}]}).to_string()),
        "/v1/responses" => st.replies.remove(0),
        _ => (200, String::new()),
    }
}

impl Fake {
    async fn start() -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let st = Arc::new(Mutex::new(State { scope: PLAN.into(), subject: "user-1".into(), expires_in: 3600, ..Default::default() }));
        let (u, s) = (url.clone(), st.clone());
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = l.accept().await {
                let (mut buf, mut tmp) = (vec![], [0u8; 4096]);
                let (head, body) = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some((h, b)) = text.split_once("\r\n\r\n") {
                        let want = h.to_lowercase().split("content-length: ").nth(1).and_then(|t| t.lines().next()?.trim().parse().ok()).unwrap_or(0);
                        if b.len() >= want {
                            break (h.to_string(), b.to_string());
                        }
                    }
                    if n == 0 {
                        break (text, String::new());
                    }
                };
                let path = head.split(' ').nth(1).unwrap_or_default().to_string();
                let (status, out) = {
                    let mut st = s.lock().unwrap();
                    st.seen.push((path.clone(), head.clone(), body.clone()));
                    answer(&mut st, &u, &path, &body)
                };
                let _ = sock.write_all(format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}", out.len()).as_bytes()).await;
            }
        });
        Fake { url, st }
    }

    fn provider(&self, dir: &std::path::Path) -> ChatGptProvider {
        let u = &self.url;
        let at = Endpoints { issuer: u.clone(), authorize: format!("{u}/authorize"), token: format!("{u}/token"), revoke: format!("{u}/revoke"), jwks: format!("{u}/jwks"), api: format!("{u}/v1") };
        ChatGptProvider::with_endpoints(dir, at)
    }

    /// Sign in as a browser would, after `tamper` changes the answer that comes back.
    async fn login(&self, p: &ChatGptProvider, tamper: fn(&mut Vec<(&'static str, String)>)) -> Result<(SignedIn, HashMap<String, String>), stewpot_core::provider::ProviderError> {
        let asked = Arc::new(Mutex::new(HashMap::new()));
        let (a, st) = (asked.clone(), self.st.clone());
        let r = p
            .login(Duration::from_secs(3), move |url| {
                let q: HashMap<String, String> = Url::parse(url).unwrap().query_pairs().into_owned().collect();
                {
                    let mut st = st.lock().unwrap();
                    st.nonce = q["nonce"].clone();
                    st.challenge = q["code_challenge"].clone();
                }
                let mut back = vec![("code", "the-code".to_string()), ("state", q["state"].clone()), ("client_id", "oaiapp_1".into())];
                tamper(&mut back);
                let mut cb = Url::parse(&q["redirect_uri"]).unwrap();
                cb.query_pairs_mut().extend_pairs(back);
                *a.lock().unwrap() = q;
                tokio::spawn(reqwest::get(cb));
            })
            .await?;
        let q = asked.lock().unwrap().clone();
        Ok((r, q))
    }

    fn reply(&self, status: u16, body: impl Into<String>) {
        self.st.lock().unwrap().replies.push((status, body.into()));
    }

    fn count(&self, path: &str) -> usize {
        self.st.lock().unwrap().seen.iter().filter(|s| s.0 == path).count()
    }
}

fn ask(messages: Vec<Message>) -> ModelRequest {
    let tool = ToolDef { name: "core__read".into(), description: "Read".into(), input_schema: json!({"type": "object"}) };
    ModelRequest { model: "gpt-a".into(), system: "sys".into(), messages, tools: vec![tool], max_tokens: 100, temperature: Some(0.1), thinking_budget: None }
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect()
}

fn hello() -> String {
    sse(&[
        json!({"type": "response.output_item.done", "item": {"type": "message", "content": [{"type": "output_text", "text": "hi"}]}}),
        json!({"type": "response.completed", "response": {"model": "gpt-a"}}),
    ])
}

#[tokio::test]
async fn signs_in_uses_the_plan_and_signs_out() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fake::start().await;
    let p = f.provider(dir.path());
    assert!(p.models().is_none());
    let (tx, mut rx) = sink();
    assert_eq!(p.complete(&ask(vec![]), &tx).await.unwrap_err().kind, ProviderErrorKind::Auth);

    let (r, q) = f.login(&p, |_| {}).await.unwrap();
    assert!(r.plan && r.first);
    assert_eq!((q["client_id"].as_str(), q["agent_name_hint"].as_str(), q["scope"].as_str()), ("dynamic_agent_client", "Stewpot", PLAN));
    assert!(q["ext_agent_host_id"].starts_with("urn:uuid:") && q["redirect_uri"].starts_with("http://127.0.0.1:"));
    assert_eq!(p.models().unwrap()[0].slug, "gpt-a");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.path().join("chatgpt.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // A reply with reasoning and a tool call.
    let reasoning = json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "SEALED"});
    f.reply(200, sse(&[
        json!({"type": "response.output_text.delta", "delta": "Look"}),
        json!({"type": "response.output_item.done", "item": reasoning}),
        json!({"type": "response.output_item.done", "item": {"type": "message", "content": [{"type": "output_text", "text": "Look"}]}}),
        json!({"type": "response.output_item.done", "item": {"type": "function_call", "call_id": "c1", "namespace": "stewpot", "name": "core__read", "arguments": "{\"path\":\"a\"}"}}),
        json!({"type": "response.completed", "response": {"model": "gpt-a-1", "usage": {"input_tokens": 100, "input_tokens_details": {"cached_tokens": 40}, "output_tokens": 7}}}),
    ]));
    let first = p.complete(&ask(vec![Message::user_text("go")]), &tx).await.unwrap();
    assert_eq!((first.stop_reason, first.model.as_str()), (StopReason::ToolUse, "gpt-a-1"));
    assert_eq!((first.usage.input_tokens, first.usage.cache_read_tokens, first.usage.output_tokens), (60, 40, 7));
    assert_eq!(drain(&mut rx), vec![StreamDelta::Text("Look".into())]);

    // The next request sends it all back, in order.
    f.reply(200, hello());
    let result = Message { role: Role::User, content: vec![ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "text".into(), is_error: false }] };
    p.complete(&ask(vec![Message::user_text("go"), first.message, result]), &tx).await.unwrap();
    let (_, head, body) = f.st.lock().unwrap().seen.last().unwrap().clone();
    assert!(head.to_lowercase().contains("authorization: bearer access-1"));
    let b: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((&b["store"], &b["stream"], &b["instructions"]), (&json!(false), &json!(true), &json!("sys")));
    assert!(b.get("temperature").is_none() && b.get("max_output_tokens").is_none());
    assert_eq!((&b["tools"][0]["type"], &b["tools"][0]["tools"][0]["name"]), (&json!("namespace"), &json!("core__read")));
    let kinds: Vec<_> = b["input"].as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["message", "reasoning", "message", "function_call", "function_call_output"]);
    assert_eq!((&b["input"][1]["encrypted_content"], &b["input"][3]["namespace"]), (&json!("SEALED"), &json!("stewpot")));

    assert!(p.logout(false).await.unwrap());
    assert!(p.models().is_none());
    assert!(!std::fs::read_to_string(dir.path().join("chatgpt.json")).unwrap().contains("refresh-1"));
    // Signing in again keeps the registration.
    let (r, q) = f.login(&p, |back| back.retain(|(k, _)| *k != "client_id")).await.unwrap();
    assert!(!r.first && q["client_id"] == "oaiapp_1" && !q.contains_key("agent_name_hint"));
}

#[tokio::test]
async fn a_forged_or_foreign_answer_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fake::start().await;
    let p = f.provider(dir.path());
    let e = f.login(&p, |b| b[1].1 = "guessed".into()).await.unwrap_err();
    assert!(e.message.contains("in time"), "{e}");
    assert_eq!(f.count("/token"), 0);
    let e = f.login(&p, |b| b[0] = ("error", "access_denied".into())).await.unwrap_err();
    assert!(e.message.contains("did not allow"), "{e}");
    f.st.lock().unwrap().break_signature = true;
    assert!(f.login(&p, |_| {}).await.unwrap_err().message.contains("signature"));
    f.st.lock().unwrap().break_signature = false;
    f.st.lock().unwrap().audience = Some("someone-else".into());
    assert!(f.login(&p, |_| {}).await.unwrap_err().message.contains("audience"));
    assert!(!dir.path().join("chatgpt.json").exists());
    // Another person's account does not replace the saved one.
    f.st.lock().unwrap().audience = None;
    f.login(&p, |_| {}).await.unwrap();
    f.st.lock().unwrap().subject = "user-2".into();
    assert!(f.login(&p, |_| {}).await.unwrap_err().message.contains("different ChatGPT account"));
    assert!(std::fs::read_to_string(dir.path().join("chatgpt.json")).unwrap().contains("user-1"));
}

#[tokio::test]
async fn tokens_are_renewed_once_and_a_dead_sign_in_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fake::start().await;
    f.st.lock().unwrap().expires_in = 10;
    let p = f.provider(dir.path());
    f.login(&p, |_| {}).await.unwrap();
    f.st.lock().unwrap().expires_in = 3600;
    // Two at the same moment, as two processes would be: the token works only once.
    for _ in 0..2 {
        f.reply(200, hello());
    }
    let other = f.provider(dir.path());
    let ((t1, _r1), (t2, _r2)) = (sink(), sink());
    let q = ask(vec![Message::user_text("x")]);
    let (a, b) = tokio::join!(p.complete(&q, &t1), other.complete(&q, &t2));
    a.unwrap();
    b.unwrap();
    assert_eq!(f.count("/token"), 2, "one sign-in and one renewal");

    f.st.lock().unwrap().refresh_error = Some("refresh_token_expired");
    let path = dir.path().join("chatgpt.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["tokens"]["expires_at"] = json!(0);
    std::fs::write(&path, v.to_string()).unwrap();
    let e = p.complete(&q, &t1).await.unwrap_err();
    assert!(e.kind == ProviderErrorKind::Auth && e.message.contains("stewpot login chatgpt"), "{e}");
    assert!(p.models().is_none());
}

#[tokio::test]
async fn limits_and_missing_permission_are_explained_and_not_retried() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fake::start().await;
    let p = f.provider(dir.path());
    f.login(&p, |_| {}).await.unwrap();
    let (tx, _rx) = sink();
    let q = ask(vec![Message::user_text("x")]);
    let limit = json!({"code": "subscription_sharing_usage_limit_exceeded", "message": "m"});
    f.reply(429, json!({"error": limit}).to_string());
    f.reply(200, sse(&[json!({"type": "response.failed", "response": {"error": limit}})]));
    for _ in 0..2 {
        let e = p.complete(&q, &tx).await.unwrap_err();
        assert!(!e.retryable() && e.message.contains("chatgpt.com/settings/usage"), "{e}");
    }
    f.reply(200, sse(&[json!({"type": "response.output_text.delta", "delta": "cut"})]));
    assert!(p.complete(&q, &tx).await.unwrap_err().retryable());
    f.reply(400, json!({"error": {"code": "subscription_sharing_unsupported_capability", "message": "no", "param": "tools"}}).to_string());
    let e = p.complete(&q, &tx).await.unwrap_err();
    assert!(e.kind == ProviderErrorKind::InvalidRequest && e.message.contains("(tools)"), "{e}");

    f.st.lock().unwrap().scope = "openid profile email".into();
    let (r, _) = f.login(&p, |_| {}).await.unwrap();
    assert!(!r.plan);
    assert!(p.complete(&q, &tx).await.unwrap_err().message.contains("allow it"));
}
