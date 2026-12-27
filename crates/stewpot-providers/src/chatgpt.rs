//! `chatgpt`: models paid for by the user's own ChatGPT plan, through OpenAI's documented
//! "Sign in with ChatGPT" flow for open-source and locally hosted apps (a preview).
//!
//! Stewpot registers itself as an app the user approves in the browser. It never reads or reuses
//! the login of Codex or any other program. Requests go to the public Responses API, with
//! Stewpot's own tools, so every call still passes the policy pipeline.
//!
//! See <https://developers.openai.com/siwc/token-sharing-open-source>.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use rand::RngCore;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, StreamDelta, Takes};
use stewpot_protocol::{ContentBlock, Message, Role, StopReason, Usage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::http;

/// Where the user sees and limits what Stewpot uses.
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
/// Marks reasoning blocks that only this provider can send back.
pub(crate) const REASONING_PREFIX: &str = "openai:";

const REGISTER_CLIENT: &str = "dynamic_agent_client";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const NAMESPACE: &str = "stewpot";
const CALLBACK: &str = "/auth/callback";
const PORT: u16 = 1455;
/// Refresh this long before a token runs out.
const EARLY: u64 = 300;
const SIGN_IN: &str = "sign in with `stewpot login chatgpt`";

/// OpenAI's addresses; tests use their own.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// Token issuer.
    pub issuer: String,
    /// Sign-in page.
    pub authorize: String,
    /// Code exchange and refresh.
    pub token: String,
    /// Ends a sign-in.
    pub revoke: String,
    /// Keys that sign ID tokens.
    pub jwks: String,
    /// The API, which is also the audience tokens are asked for.
    pub api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        let auth = "https://auth.openai.com";
        Endpoints {
            issuer: auth.into(),
            authorize: format!("{auth}/api/accounts/authorize"),
            token: format!("{auth}/api/accounts/oauth/token"),
            revoke: format!("{auth}/api/accounts/oauth/revoke"),
            jwks: format!("{auth}/.well-known/jwks.json"),
            api: "https://api.openai.com/v1".into(),
        }
    }
}

/// A model the plan offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanModel {
    /// Name to use after `chatgpt/`.
    pub slug: String,
    /// Name to show.
    #[serde(default)]
    pub display_name: String,
}

/// The saved sign-in. Tokens are absent after signing out.
#[derive(Clone, Serialize, Deserialize)]
struct Account {
    email: Option<String>,
    issuer: String,
    subject: String,
    client_id: String,
    #[serde(default)]
    tokens: Option<Tokens>,
    #[serde(default)]
    models: Vec<PlanModel>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    /// Unix seconds.
    expires_at: u64,
    scopes: Vec<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    #[serde(default)]
    id_token: Option<String>,
    expires_in: u64,
    #[serde(default)]
    scope: Option<String>,
}

impl TokenResponse {
    fn tokens(&self, before: &[String]) -> Tokens {
        Tokens {
            access_token: self.access_token.clone(),
            refresh_token: self.refresh_token.clone(),
            expires_at: unix_now() + self.expires_in,
            scopes: self.scope.as_ref().map_or(before.to_vec(), |s| s.split_whitespace().map(String::from).collect()),
        }
    }
}

/// What signing in gave.
#[derive(Clone, Debug)]
pub struct SignedIn {
    /// The account's email, if OpenAI sent it.
    pub email: Option<String>,
    /// Whether the user let Stewpot use their plan.
    pub plan: bool,
    /// Models the plan offers.
    pub models: Vec<PlanModel>,
    /// Whether this was the first sign-in.
    pub first: bool,
}

fn auth_error(m: impl Into<String>) -> ProviderError {
    ProviderError::new(ProviderErrorKind::Auth, m)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    B64.encode(b)
}

/// The files of one Stewpot data folder. Agents cannot read that folder.
#[derive(Clone)]
struct Files {
    dir: PathBuf,
}

impl Files {
    fn account_path(&self) -> PathBuf {
        self.dir.join("chatgpt.json")
    }

    fn load(&self) -> Option<Account> {
        serde_json::from_slice(&fs::read(self.account_path()).ok()?).ok()
    }

    fn save(&self, a: &Account) -> Result<(), ProviderError> {
        let bytes = serde_json::to_vec_pretty(a).map_err(io::Error::other);
        bytes.and_then(|b| self.write("chatgpt.json", &b)).map_err(|e| auth_error(format!("could not save the ChatGPT sign-in: {e}")))
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{name}.{}", random()));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, self.dir.join(name))
    }

    /// This machine's ID. It is a file of its own, so copying a sign-in to a server leaves the
    /// server's ID alone.
    fn host_id(&self) -> Result<String, ProviderError> {
        if let Ok(id) = fs::read_to_string(self.dir.join("chatgpt-host")) {
            return Ok(id.trim().to_string());
        }
        let mut b = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut b);
        b[6] = b[6] & 0x0f | 0x40;
        b[8] = b[8] & 0x3f | 0x80;
        let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let id = format!("urn:uuid:{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]);
        self.write("chatgpt-host", id.as_bytes()).map_err(|e| auth_error(format!("could not save this machine's ID: {e}")))?;
        Ok(id)
    }

    /// One process at a time refreshes: the refresh token changes with every use.
    async fn lock(&self) -> Result<fs::File, ProviderError> {
        let fail = |e: io::Error| auth_error(format!("could not lock the ChatGPT sign-in: {e}"));
        fs::create_dir_all(&self.dir).map_err(fail)?;
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.dir.join("chatgpt.lock")).map_err(fail)?;
        for _ in 0..600 {
            match f.try_lock() {
                Ok(()) => return Ok(f),
                Err(fs::TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(100)).await,
                Err(fs::TryLockError::Error(e)) => return Err(fail(e)),
            }
        }
        Err(ProviderError::new(ProviderErrorKind::Transient, "another process is still renewing the ChatGPT sign-in"))
    }
}

/// Models on the user's ChatGPT plan.
pub struct ChatGptProvider {
    files: Files,
    at: Endpoints,
    client: reqwest::Client,
}

impl fmt::Debug for ChatGptProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatGptProvider").field("dir", &self.files.dir).finish()
    }
}

impl ChatGptProvider {
    /// The provider for the sign-in kept in `data_dir`, whether or not there is one yet.
    pub fn new(data_dir: &Path) -> Self {
        Self::with_endpoints(data_dir, Endpoints::default())
    }

    /// [`ChatGptProvider::new`] with other addresses.
    pub fn with_endpoints(data_dir: &Path, at: Endpoints) -> Self {
        ChatGptProvider { files: Files { dir: data_dir.into() }, at, client: http::build_client() }
    }

    /// The signed-in account's models, best first, or `None` when signed out or when the user did
    /// not allow use of the plan.
    pub fn models(&self) -> Option<Vec<PlanModel>> {
        let a = self.files.load()?;
        a.tokens.as_ref().filter(|t| t.scopes.iter().any(|s| s == PLAN_SCOPE))?;
        Some(a.models)
    }

    /// Sign in. `show` receives the address to open in a browser on this machine.
    pub async fn login(&self, wait: Duration, show: impl FnOnce(&str)) -> Result<SignedIn, ProviderError> {
        let before = self.files.load();
        let host = self.files.host_id()?;
        let listener = match TcpListener::bind(("127.0.0.1", PORT)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| auth_error(format!("could not listen for the sign-in: {e}")))?,
        };
        let port = listener.local_addr().map_err(|e| auth_error(e.to_string()))?.port();
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");
        let (state, nonce, verifier) = (random(), random(), random());
        let challenge = B64.encode(Sha256::digest(&verifier));

        let mut url = Url::parse(&self.at.authorize).map_err(|e| auth_error(e.to_string()))?;
        {
            let mut q = url.query_pairs_mut();
            match &before {
                Some(a) => {
                    q.append_pair("client_id", &a.client_id);
                    if let Some(e) = &a.email {
                        q.append_pair("login_hint", e);
                    }
                }
                None => {
                    q.append_pair("client_id", REGISTER_CLIENT).append_pair("agent_name_hint", "Stewpot");
                }
            }
            q.append_pair("ext_agent_host_id", &host)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", &redirect)
                .append_pair("scope", SCOPES)
                .append_pair("resource", &self.at.api)
                .append_pair("state", &state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge_method", "S256")
                .append_pair("code_challenge", &challenge);
        }
        show(url.as_str());

        let back = tokio::time::timeout(wait, callback(&listener, &state, &self.at.issuer))
            .await
            .map_err(|_| auth_error("nobody finished the sign-in in time"))??;
        let client_id = match (&before, back.client_id) {
            (Some(a), Some(new)) if a.client_id != new => return Err(auth_error("the sign-in answered for a different registration")),
            (Some(a), _) => a.client_id.clone(),
            (None, Some(new)) if new != REGISTER_CLIENT => new,
            (None, _) => return Err(auth_error("OpenAI did not register Stewpot; try again")),
        };
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("code", back.code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("resource", self.at.api.as_str()),
        ];
        let got = self.token_request(&form).await?;
        let id_token = got.id_token.as_deref().ok_or_else(|| auth_error("OpenAI sent no ID token"))?;
        let claims = self.verify(id_token, &client_id, &nonce).await?;
        let subject = claims["sub"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| auth_error("the ID token names nobody"))?.to_string();
        if before.as_ref().is_some_and(|a| a.subject != subject) {
            return Err(auth_error("that is a different ChatGPT account; run `stewpot logout chatgpt --forget` first to switch"));
        }
        let mut account = Account {
            email: claims["email"].as_str().map(String::from),
            issuer: self.at.issuer.clone(),
            subject,
            client_id,
            tokens: Some(got.tokens(&[])),
            models: vec![],
        };
        let plan = got.scope.as_deref().unwrap_or_default().split_whitespace().any(|s| s == PLAN_SCOPE);
        let _guard = self.files.lock().await?;
        self.files.save(&account)?;
        if plan {
            account.models = self.fetch_models(&got.access_token).await?;
            self.files.save(&account)?;
        }
        Ok(SignedIn { email: account.email, plan, models: account.models, first: before.is_none() })
    }

    /// Sign out. Returns whether OpenAI confirmed it. With `forget`, the registration goes too, so
    /// another account can sign in.
    pub async fn logout(&self, forget: bool) -> Result<bool, ProviderError> {
        let _guard = self.files.lock().await?;
        let Some(mut a) = self.files.load() else { return Ok(true) };
        let mut confirmed = true;
        if let Some(t) = a.tokens.take() {
            let form = [("token", t.refresh_token.as_str()), ("token_type_hint", "refresh_token"), ("client_id", a.client_id.as_str())];
            confirmed = false;
            for wait in [0, 1, 3] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                if http::reach(self.client.post(&self.at.revoke).form(&form).timeout(Duration::from_secs(20))).await.is_ok_and(|r| r.status().is_success()) {
                    confirmed = true;
                    break;
                }
            }
        }
        if forget {
            fs::remove_file(self.files.account_path()).map_err(|e| auth_error(format!("could not remove the sign-in: {e}")))?;
        } else {
            self.files.save(&a)?;
        }
        Ok(confirmed)
    }

    async fn token_request(&self, form: &[(&str, &str)]) -> Result<TokenResponse, ProviderError> {
        let resp = http::reach(self.client.post(&self.at.token).form(form).timeout(Duration::from_secs(30))).await?;
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(http::network_error)?;
        if status == 200 {
            // The body holds tokens, so a parse error must not quote it.
            return serde_json::from_str(&body).map_err(|_| auth_error("OpenAI's answer to the sign-in could not be read"));
        }
        let code = error_code(&body);
        let kind = if status >= 500 || status == 429 { ProviderErrorKind::Transient } else { ProviderErrorKind::Auth };
        Err(ProviderError::new(kind, format!("OpenAI refused the sign-in: HTTP {status} {code}")))
    }

    /// Check an ID token's signature and claims.
    async fn verify(&self, token: &str, client_id: &str, nonce: &str) -> Result<Value, ProviderError> {
        let bad = |why: &str| auth_error(format!("the ID token is not valid: {why}"));
        let decode = |s: &str| B64.decode(s).map_err(|_| bad("encoding"));
        let parts: Vec<&str> = token.split('.').collect();
        let [head, claims, sig] = parts[..] else { return Err(bad("shape")) };
        let head: Value = serde_json::from_slice(&decode(head)?).map_err(|_| bad("header"))?;
        if head["alg"] != "RS256" {
            return Err(bad("algorithm"));
        }
        let keys = http::reach(self.client.get(&self.at.jwks).timeout(Duration::from_secs(30))).await?;
        let keys: Value = keys.json().await.map_err(http::network_error)?;
        let key = keys["keys"].as_array().into_iter().flatten().find(|k| k["kid"] == head["kid"] && k["kty"] == "RSA").ok_or_else(|| bad("unknown key"))?;
        let part = |k: &str| decode(key[k].as_str().unwrap_or_default());
        let signed = &token[..token.len() - sig.len() - 1];
        ring::signature::RsaPublicKeyComponents { n: part("n")?, e: part("e")? }
            .verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &decode(sig)?)
            .map_err(|_| bad("signature"))?;
        let c: Value = serde_json::from_slice(&decode(claims)?).map_err(|_| bad("claims"))?;
        let aud = c["aud"] == client_id || c["aud"].as_array().is_some_and(|a| a.iter().any(|x| x == client_id));
        if c["iss"] != self.at.issuer.as_str() || !aud || c["nonce"] != nonce || c["exp"].as_u64().unwrap_or(0) + 60 < unix_now() {
            return Err(bad("issuer, audience, nonce or expiry"));
        }
        Ok(c)
    }

    async fn fetch_models(&self, token: &str) -> Result<Vec<PlanModel>, ProviderError> {
        let req = self.client.get(format!("{}/models", self.at.api)).bearer_auth(token).timeout(Duration::from_secs(30));
        let v: Value = http::send(req, Some(token)).await?.json().await.map_err(http::network_error)?;
        let shown = v["models"].as_array().into_iter().flatten().filter(|m| m["visibility"] == "list");
        Ok(shown.filter_map(|m| serde_json::from_value(m.clone()).ok()).collect())
    }

    /// An access token that is good for a few minutes at least.
    async fn token(&self) -> Result<String, ProviderError> {
        let usable = |a: &Account| -> Result<Option<String>, ProviderError> {
            let t = a.tokens.as_ref().ok_or_else(|| auth_error(format!("signed out of ChatGPT; {SIGN_IN}")))?;
            if !t.scopes.iter().any(|s| s == PLAN_SCOPE) {
                return Err(auth_error(format!("Stewpot may not use your ChatGPT plan yet; {SIGN_IN} and allow it")));
            }
            Ok((t.expires_at > unix_now() + EARLY).then(|| t.access_token.clone()))
        };
        let load = || self.files.load().ok_or_else(|| auth_error(format!("not signed in to ChatGPT; {SIGN_IN}")));
        if let Some(t) = usable(&load()?)? {
            return Ok(t);
        }
        let _guard = self.files.lock().await?;
        // Another process may have renewed it while this one waited.
        let mut a = load()?;
        if let Some(t) = usable(&a)? {
            return Ok(t);
        }
        let Some(old) = a.tokens.clone() else { return Err(auth_error(SIGN_IN)) };
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", a.client_id.as_str()),
            ("refresh_token", old.refresh_token.as_str()),
            ("resource", self.at.api.as_str()),
        ];
        match self.token_request(&form).await {
            Ok(r) => {
                a.tokens = Some(r.tokens(&old.scopes));
                self.files.save(&a)?;
                Ok(r.access_token)
            }
            Err(e) => {
                let ended = ["invalid_grant", "invalid_refresh_token", "token_expired", "refresh_token_expired", "refresh_token_invalidated", "refresh_token_reused"];
                if e.kind == ProviderErrorKind::Auth && ended.iter().any(|c| e.message.ends_with(&format!(" {c}"))) {
                    a.tokens = None;
                    self.files.save(&a)?;
                    return Err(auth_error(format!("your ChatGPT sign-in has ended; {SIGN_IN}")));
                }
                Err(e)
            }
        }
    }
}

/// The machine-readable code of an OAuth error, never the text around it.
fn error_code(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let code = v["error"].as_str().or_else(|| v["error"]["code"].as_str()).or_else(|| v["code"].as_str()).unwrap_or("unknown_error");
    code.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(80).collect()
}

struct Callback {
    code: String,
    client_id: Option<String>,
}

/// Wait for the browser to come back. Requests without the right `state` are turned away and do
/// not end the wait, so another program on this machine cannot break the sign-in.
async fn callback(listener: &TcpListener, state: &str, issuer: &str) -> Result<Callback, ProviderError> {
    loop {
        let (mut sock, _) = listener.accept().await.map_err(|e| auth_error(e.to_string()))?;
        let Ok(Some(url)) = tokio::time::timeout(Duration::from_secs(5), request_url(&mut sock)).await else { continue };
        let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
        if url.path() != CALLBACK || get("state").as_deref() != Some(state) || get("iss").is_some_and(|i| i != issuer) {
            reply(&mut sock, "404 Not Found", "Nothing here.").await;
            continue;
        }
        if let Some(e) = get("error") {
            reply(&mut sock, "200 OK", "Stewpot was not connected. You can close this tab.").await;
            return Err(auth_error(if e == "access_denied" { "you did not allow the sign-in".into() } else { format!("OpenAI refused the sign-in: {}", error_code(&json!({"error": e}).to_string())) }));
        }
        let Some(code) = get("code") else {
            reply(&mut sock, "400 Bad Request", "The sign-in answer is incomplete.").await;
            continue;
        };
        reply(&mut sock, "200 OK", "Almost done. You can close this tab and go back to Stewpot.").await;
        return Ok(Callback { code, client_id: get("client_id") });
    }
}

async fn request_url(sock: &mut TcpStream) -> Option<Url> {
    let mut buf = vec![];
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 32 * 1024 {
        match sock.read(&mut chunk).await {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let target = text.lines().next()?.strip_prefix("GET ")?.split(' ').next()?;
    Url::parse(&format!("http://127.0.0.1{target}")).ok()
}

async fn reply(sock: &mut TcpStream, status: &str, text: &str) {
    let page = format!("<!doctype html><meta charset=utf-8><title>Stewpot</title><p style=\"font:18px system-ui;margin:3em\">{text}</p>");
    let head = format!("HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nreferrer-policy: no-referrer\r\nconnection: close\r\n\r\n", page.len());
    let _ = sock.write_all(format!("{head}{page}").as_bytes()).await;
    let _ = sock.shutdown().await;
}

// ------------------------------------------------------------------ Responses API

/// The request body. The plan route takes no output limit or temperature, and wants tools inside
/// a namespace.
fn build_body(req: &ModelRequest) -> Value {
    let mut body = json!({"model": req.model, "input": to_input(&req.messages), "store": false, "stream": true});
    if !req.system.is_empty() {
        body["instructions"] = json!(req.system);
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": t.input_schema, "strict": false}))
            .collect();
        body["tools"] = json!([{"type": "namespace", "name": NAMESPACE, "description": "Everything you can do on this machine.", "tools": tools}]);
    }
    body
}

fn to_input(messages: &[Message]) -> Vec<Value> {
    let mut out = vec![];
    for m in messages {
        let (role, kind) = match m.role {
            Role::Assistant => ("assistant", "output_text"),
            _ => ("user", "input_text"),
        };
        let mut content: Vec<Value> = vec![];
        let flush = |content: &mut Vec<Value>, out: &mut Vec<Value>| {
            if !content.is_empty() {
                out.push(json!({"type": "message", "role": role, "content": std::mem::take(content)}));
            }
        };
        for (i, b) in m.content.iter().enumerate() {
            match b {
                ContentBlock::Text { text } if text.is_empty() => {}
                ContentBlock::Text { text } => content.push(json!({"type": kind, "text": text})),
                ContentBlock::Image { media_type, data } => {
                    content.push(json!({"type": "input_image", "image_url": format!("data:{media_type};base64,{data}")}));
                }
                ContentBlock::Document { name, data } => content.push(json!({"type": "input_file", "filename": name, "file_data": format!("data:application/pdf;base64,{data}")})),
                ContentBlock::Attached { attachment, .. } => content.push(json!({"type": kind, "text": format!("[{} is not shown]", attachment.name)})),
                ContentBlock::Thinking { signature, .. } => {
                    // Reasoning is only accepted together with what it led to.
                    let item = signature.as_deref().and_then(|s| s.strip_prefix(REASONING_PREFIX)).and_then(|s| serde_json::from_str(s).ok());
                    if let Some(item) = item.filter(|_| i + 1 < m.content.len()) {
                        flush(&mut content, &mut out);
                        out.push(item);
                    }
                }
                ContentBlock::ToolUse { id, name, input } => {
                    flush(&mut content, &mut out);
                    out.push(json!({"type": "function_call", "call_id": id, "namespace": NAMESPACE, "name": name, "arguments": input.to_string()}));
                }
                ContentBlock::ToolResult { tool_use_id, content: text, is_error } => {
                    flush(&mut content, &mut out);
                    let text = if *is_error { format!("[error] {text}") } else { text.clone() };
                    out.push(json!({"type": "function_call_output", "call_id": tool_use_id, "output": text}));
                }
            }
        }
        flush(&mut content, &mut out);
    }
    out
}

#[derive(Default)]
struct Stream {
    content: Vec<ContentBlock>,
    end: Option<Value>,
    refused: bool,
}

impl Stream {
    fn handle(&mut self, data: &str, deltas: &DeltaSink, secret: &str) -> Result<bool, ProviderError> {
        if data.trim().is_empty() || data.trim() == "[DONE]" {
            return Ok(false);
        }
        let v: Value = serde_json::from_str(data).map_err(|_| ProviderError::new(ProviderErrorKind::Transient, "malformed stream event: invalid JSON"))?;
        match v["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" => {
                let _ = deltas.send(StreamDelta::Text(v["delta"].as_str().unwrap_or_default().into()));
            }
            "response.reasoning_summary_text.delta" => {
                let _ = deltas.send(StreamDelta::Thinking(v["delta"].as_str().unwrap_or_default().into()));
            }
            "response.output_item.done" => self.item(&v["item"]),
            "response.completed" | "response.incomplete" => {
                self.end = Some(v["response"].clone());
                return Ok(true);
            }
            "response.failed" => return Err(api_error(None, &v["response"]["error"], secret)),
            "error" => return Err(api_error(None, if v["error"].is_object() { &v["error"] } else { &v }, secret)),
            _ => {}
        }
        Ok(false)
    }

    fn item(&mut self, item: &Value) {
        let texts = |list: &Value, key: &str| -> String { list.as_array().into_iter().flatten().filter_map(|p| p[key].as_str()).collect() };
        match item["type"].as_str().unwrap_or_default() {
            "message" => {
                let refusal = texts(&item["content"], "refusal");
                self.refused |= !refusal.is_empty();
                let text = texts(&item["content"], "text") + &refusal;
                if !text.is_empty() {
                    self.content.push(ContentBlock::Text { text });
                }
            }
            "reasoning" => {
                // Without the encrypted part nothing could be sent back: the server keeps no copy.
                let signature = item["encrypted_content"].is_string().then(|| {
                    let keep = json!({"type": "reasoning", "summary": item["summary"], "encrypted_content": item["encrypted_content"]});
                    format!("{REASONING_PREFIX}{keep}")
                });
                let thinking = texts(&item["summary"], "text");
                if signature.is_some() || !thinking.is_empty() {
                    self.content.push(ContentBlock::Thinking { thinking, signature });
                }
            }
            "function_call" => self.content.push(ContentBlock::ToolUse {
                id: item["call_id"].as_str().unwrap_or_default().into(),
                name: item["name"].as_str().unwrap_or_default().into(),
                input: http::parse_tool_input(item["arguments"].as_str().unwrap_or_default()),
            }),
            _ => {}
        }
    }

    fn finish(self, model: &str) -> Result<ModelResponse, ProviderError> {
        let end = self.end.ok_or_else(|| ProviderError::new(ProviderErrorKind::Transient, "stream ended before completion"))?;
        let stop_reason = match end["incomplete_details"]["reason"].as_str() {
            Some("max_output_tokens") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Refusal,
            Some(_) => StopReason::Other,
            None if self.refused => StopReason::Refusal,
            None if self.content.iter().any(|b| matches!(b, ContentBlock::ToolUse { .. })) => StopReason::ToolUse,
            None => StopReason::EndTurn,
        };
        let u = &end["usage"];
        let cached = u["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
        let usage = Usage {
            input_tokens: u["input_tokens"].as_u64().unwrap_or(0).saturating_sub(cached),
            cache_read_tokens: cached,
            output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
            ..Default::default()
        };
        let model = end["model"].as_str().unwrap_or(model).to_string();
        Ok(ModelResponse { message: Message { role: Role::Assistant, content: self.content }, stop_reason, usage, model })
    }
}

/// Explain an API error. `status` is absent for errors inside a stream.
fn api_error(status: Option<u16>, err: &Value, secret: &str) -> ProviderError {
    use ProviderErrorKind as K;
    let code = err["code"].as_str().or_else(|| err["type"].as_str()).unwrap_or_default();
    let (kind, message) = match code {
        // Not a rate limit to wait out: only the user can change it.
        "subscription_sharing_usage_limit_exceeded" => {
            (K::Other, format!("the limit for using your ChatGPT plan here is reached. See or change it at {USAGE_URL}, or use another model"))
        }
        "subscription_sharing_user_not_eligible" => (K::Auth, "this ChatGPT account or workspace may not use its plan in other apps".into()),
        "subscription_sharing_invalid_user" => (K::Auth, format!("ChatGPT did not accept the sign-in; {SIGN_IN}")),
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => (K::Transient, "ChatGPT plan usage is unavailable for the moment".into()),
        _ => {
            let e = match status {
                Some(s) => http::status_error(s, None, &json!({"error": err}).to_string(), Some(secret)),
                None => http::stream_error(Some(code).filter(|c| !c.is_empty()), err["message"].as_str().unwrap_or("unknown error"), Some(secret)),
            };
            let param = err["param"].as_str().map(|p| format!(" ({p})")).unwrap_or_default();
            (e.kind, e.message + &param)
        }
    };
    ProviderError::new(kind, message)
}

#[async_trait]
impl ModelProvider for ChatGptProvider {
    fn takes(&self, _: &str) -> Takes {
        // Its models all see pictures. Whether this route takes a PDF is not written down, so it gets the text.
        Takes { pictures: true, pdfs: false }
    }

    fn id(&self) -> &str {
        "chatgpt"
    }

    fn secrets(&self) -> Vec<String> {
        self.files.load().and_then(|a| a.tokens).map_or(vec![], |t| vec![t.access_token, t.refresh_token])
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let token = self.token().await?;
        let resp = http::reach(self.client.post(format!("{}/responses", self.at.api)).bearer_auth(&token).json(&build_body(req))).await?;
        let status = resp.status();
        if !status.is_success() {
            let retry = http::retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            let body: Value = serde_json::from_str(&text).unwrap_or_default();
            let detail = if body["error"].is_object() { body["error"].clone() } else { json!({"message": body["detail"].as_str().unwrap_or(&text)}) };
            let mut e = api_error(Some(status.as_u16()), &detail, &token);
            e.retry_after = retry;
            return Err(e);
        }
        let mut state = Stream::default();
        http::read_sse(resp, http::DEFAULT_IDLE_TIMEOUT, |ev| state.handle(&ev.data, deltas, &token)).await?;
        state.finish(&req.model)
    }
}
