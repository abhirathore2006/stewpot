//! Signing in to MCP servers over HTTP (MCP-8), as the authorization part of the 2026-07-28 revision
//! describes it.
//!
//! Only the user starts a sign-in ([`prepare`], [`Prepared::finish`]). While a session runs, tokens
//! are used and renewed, and a server that wants more gets an error that tells the user what to run.
//!
//! The server names the sign-in service, and the service names its own addresses, so none of them is
//! trusted: `stewpot-net` decides what may be reached, redirects are not followed, metadata counts
//! only from the issuer it names, and an answer in the browser counts only with our state and that
//! issuer. A token is kept for one server address and is sent there and nowhere else.
//!
//! Spec: <https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization>

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use futures::StreamExt;
use rand::RngCore;
use reqwest::header::{HeaderMap, WWW_AUTHENTICATE};
use reqwest::{Method, Url};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stewpot_auth::{McpClientId, McpSignIn, McpTokens};
use stewpot_net::{cause, guarded, is_loopback};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::revision;

/// How long a service has to answer.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Longest answer read from one.
const MAX_BODY: usize = 256 * 1024;
/// Renew an access token this long before it ends.
const EARLY: u64 = 60;
const MAX_SCOPES: usize = 64;
const CALLBACK: &str = "/callback";

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

/// The address a sign-in is kept under.
fn address(server: &str) -> Result<Url, String> {
    let mut url = Url::parse(server).map_err(|_| "the server has no usable address".to_string())?;
    url.set_fragment(None);
    Ok(url)
}

/// Whether a token may travel to this address at all.
fn is_private(url: &Url) -> bool {
    url.scheme() == "https" || url.scheme() == "http" && is_loopback(url)
}

/// Scopes in a list that a server sent. Only the characters that OAuth allows.
fn scopes_in(s: &str) -> Vec<String> {
    let ok = |w: &&str| w.len() <= 200 && w.bytes().all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e));
    s.split(' ').filter(|w| !w.is_empty()).filter(ok).take(MAX_SCOPES).map(String::from).collect()
}

fn add(to: &mut Vec<String>, more: &[String]) {
    for s in more {
        if !to.contains(s) && to.len() < MAX_SCOPES {
            to.push(s.clone());
        }
    }
}

/// Text from a service, for one line on the screen.
fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// The parameters of the `Bearer` challenge in `WWW-Authenticate`.
pub(crate) fn challenge(headers: &HeaderMap) -> Option<BTreeMap<String, String>> {
    headers.get_all(WWW_AUTHENTICATE).iter().filter_map(|v| v.to_str().ok()).find_map(bearer)
}

fn bearer(header: &str) -> Option<BTreeMap<String, String>> {
    let is_token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~/".contains(c);
    let mut it = header.chars().peekable();
    let mut found: Option<BTreeMap<String, String>> = None;
    loop {
        while it.next_if(|c| *c == ',' || c.is_whitespace()).is_some() {}
        let mut word = String::new();
        while let Some(c) = it.next_if(|c| is_token(*c)) {
            word.push(c);
        }
        if word.is_empty() {
            // The end, or something that is not a challenge.
            return found;
        }
        while it.next_if(|c| *c == ' ').is_some() {}
        if it.next_if_eq(&'=').is_none() {
            // A scheme. The next one ends ours.
            if found.is_some() {
                return found;
            }
            if word.eq_ignore_ascii_case("bearer") {
                found = Some(BTreeMap::new());
            }
            continue;
        }
        while it.next_if(|c| *c == ' ' || *c == '=').is_some() {}
        let mut value = String::new();
        if it.next_if_eq(&'"').is_some() {
            while let Some(c) = it.next().filter(|c| *c != '"') {
                value.extend(if c == '\\' { it.next() } else { Some(c) });
            }
        } else {
            while let Some(c) = it.next_if(|c| *c != ',' && !c.is_whitespace()) {
                value.push(c);
            }
        }
        if let Some(p) = &mut found {
            p.entry(word.to_ascii_lowercase()).or_insert(value);
        }
    }
}

fn failed(host: &str, e: reqwest::Error) -> String {
    if e.is_timeout() { format!("{host} did not answer in time") } else { format!("{host}: {}", cause(&e.without_url())) }
}

/// How requests to addresses that others named are made.
#[derive(Clone, Copy)]
struct Reach {
    internal: bool,
}

impl Reach {
    /// The guard, and encryption for everything that is not this computer.
    fn client(self, url: &str) -> Result<(Url, reqwest::Client), String> {
        let (url, client) = guarded(url, self.internal, TIMEOUT)?;
        if !is_private(&url) || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err("the address must start with https:// and hold no password".into());
        }
        Ok((url, client))
    }

    async fn open(self, method: Method, url: &str, build: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
        let (url, client) = self.client(url)?;
        let host = url.host_str().unwrap_or_default().to_string();
        build(client.request(method, url)).send().await.map_err(|e| failed(&host, e))
    }

    /// Status and body.
    async fn send(self, method: Method, url: &str, build: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder) -> Result<(u16, Vec<u8>), String> {
        let r = self.open(method, url, |r| build(r.header("accept", "application/json"))).await?;
        let (status, host) = (r.status().as_u16(), r.url().host_str().unwrap_or_default().to_string());
        let (mut body, mut stream) = (vec![], r.bytes_stream());
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk.map_err(|e| failed(&host, e))?);
            if body.len() > MAX_BODY {
                return Err(format!("{host} sent too much"));
            }
        }
        Ok((status, body))
    }

    /// A JSON document, or `None` when there is none at this address.
    async fn document(self, url: &str) -> Result<Option<Value>, String> {
        let (status, body) = self.send(Method::GET, url, |r| r).await?;
        match status {
            200 => serde_json::from_slice::<Value>(&body).ok().filter(Value::is_object).map(Some).ok_or_else(|| "a sign-in document is not JSON".to_string()),
            500.. => Err(format!("a sign-in document could not be read: HTTP {status}")),
            // A redirect counts as absent: it could lead anywhere.
            _ => Ok(None),
        }
    }
}

/// Why a sign-in could not be prepared.
#[derive(Debug)]
pub enum PrepareError {
    /// The service has to be told by hand who Stewpot is: the user registers it there and gives the ID.
    NeedsClientId {
        /// The service.
        issuer: String,
    },
    /// Anything else, for the user to read.
    Failed(String),
}

impl From<String> for PrepareError {
    fn from(s: String) -> Self {
        PrepareError::Failed(s)
    }
}

/// What the user chose for a sign-in.
#[derive(Clone, Default)]
pub struct SignInOptions {
    /// Allow addresses inside the user's network.
    pub allow_internal: bool,
    /// ID of a client that was registered by hand.
    pub client_id: Option<String>,
    /// Its secret.
    pub client_secret: Option<String>,
    /// Address of a client metadata document, for services that read those.
    pub client_document: Option<String>,
    /// Port for the answer; any free one by default.
    pub port: Option<u16>,
    /// More permissions to ask for.
    pub scopes: Vec<String>,
}

/// What the service says about itself.
struct Service {
    issuer: String,
    authorize: Url,
    token: String,
    revoke: Option<String>,
    register: Option<String>,
    reads_documents: bool,
    sends_issuer: bool,
    methods: Option<Vec<String>>,
    offline: bool,
}

/// A sign-in that waits for the user in the browser.
pub struct Prepared {
    dir: PathBuf,
    listener: TcpListener,
    redirect: String,
    state: String,
    verifier: String,
    url: Url,
    sends_issuer: bool,
    reach: Reach,
    entry: McpSignIn,
}

/// Where the resource metadata can be, in order, when the server does not say.
fn resource_documents(server: &Url) -> Vec<String> {
    let at = |path: &str| {
        let mut u = server.clone();
        u.set_query(None);
        u.set_path(&format!("/.well-known/oauth-protected-resource{path}"));
        u.to_string()
    };
    match server.path().trim_end_matches('/') {
        "" => vec![at("")],
        path => vec![at(path), at("")],
    }
}

/// Where the metadata of a sign-in service can be, in order.
fn issuer_documents(issuer: &Url) -> Vec<String> {
    let at = |path: String| {
        let mut u = issuer.clone();
        u.set_path(&path);
        u.to_string()
    };
    match issuer.path().trim_end_matches('/') {
        "" => vec![at("/.well-known/oauth-authorization-server".into()), at("/.well-known/openid-configuration".into())],
        p => vec![
            at(format!("/.well-known/oauth-authorization-server{p}")),
            at(format!("/.well-known/openid-configuration{p}")),
            at(format!("{p}/.well-known/openid-configuration")),
        ],
    }
}

/// Whether metadata for `resource` speaks for `server`: the same address, or a folder above it on
/// the same origin.
fn covers(resource: &str, server: &Url) -> bool {
    let Ok(r) = Url::parse(resource) else { return false };
    let (above, path) = (r.path().trim_end_matches('/'), server.path());
    r.origin() == server.origin()
        && r.fragment().is_none()
        && r.query().is_none_or(|q| Some(q) == server.query())
        && path.strip_prefix(above).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn strings(v: &Value, key: &str) -> Option<Vec<String>> {
    Some(v.get(key)?.as_array()?.iter().filter_map(Value::as_str).map(String::from).collect())
}

/// Read and check what one sign-in service says about itself.
async fn service(reach: Reach, issuer: &str) -> Result<Service, String> {
    let url = Url::parse(issuer).map_err(|_| "the server names a sign-in service without a usable address".to_string())?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("the address of the sign-in service has parts it may not have".into());
    }
    let mut doc = None;
    for at in issuer_documents(&url) {
        if let Some(d) = reach.document(&at).await? {
            doc = Some(d);
            break;
        }
    }
    let doc = doc.ok_or_else(|| format!("{} says nothing about how to sign in there", plain(issuer)))?;
    if doc["issuer"].as_str() != Some(issuer) {
        return Err(format!("the sign-in document of {} is for another service, so it is not used", plain(issuer)));
    }
    if !strings(&doc, "code_challenge_methods_supported").is_some_and(|m| m.iter().any(|m| m == "S256")) {
        return Err(format!("{} does not support PKCE with S256, which signing in needs", plain(issuer)));
    }
    let text = |k: &str| doc[k].as_str().map(String::from);
    let need = |k: &str| text(k).ok_or_else(|| format!("{} does not say where its {k} is", plain(issuer)));
    let token = need("token_endpoint")?;
    reach.client(&token)?;
    Ok(Service {
        issuer: issuer.into(),
        authorize: reach.client(&need("authorization_endpoint")?)?.0,
        token,
        revoke: text("revocation_endpoint"),
        register: text("registration_endpoint"),
        reads_documents: doc["client_id_metadata_document_supported"] == true,
        sends_issuer: doc["authorization_response_iss_parameter_supported"] == true,
        methods: strings(&doc, "token_endpoint_auth_methods_supported"),
        offline: strings(&doc, "scopes_supported").is_some_and(|s| s.iter().any(|s| s == "offline_access")),
    })
}

/// How a client secret is sent, of the ways the service has.
fn secret_method(methods: Option<&[String]>) -> String {
    let only_post = methods.is_some_and(|m| !m.iter().any(|m| m == "client_secret_basic") && m.iter().any(|m| m == "client_secret_post"));
    if only_post { "client_secret_post" } else { "client_secret_basic" }.into()
}

/// Dynamic registration, for services that have nothing newer.
async fn register(reach: Reach, at: &str, s: &Service, redirect: &str, scopes: &[String]) -> Result<McpClientId, String> {
    let public = s.methods.as_ref().is_none_or(|m| m.iter().any(|m| m == "none"));
    let mut ask = json!({
        "client_name": "Stewpot",
        "application_type": "native",
        "redirect_uris": [redirect],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": if public { "none".into() } else { secret_method(s.methods.as_deref()) },
    });
    if !scopes.is_empty() {
        ask["scope"] = json!(scopes.join(" "));
    }
    let (status, body) = reach.send(Method::POST, at, |r| r.json(&ask)).await?;
    let got: Value = serde_json::from_slice(&body).unwrap_or_default();
    if !matches!(status, 200 | 201) {
        return Err(format!("the sign-in service did not register Stewpot: HTTP {status} {}", error_code(&got)));
    }
    let id = got["client_id"].as_str().filter(|i| !i.is_empty()).ok_or("the sign-in service registered Stewpot without an ID")?;
    let secret = got["client_secret"].as_str().map(String::from);
    let method = match got["token_endpoint_auth_method"].as_str() {
        _ if secret.is_none() => "none".into(),
        Some(m @ ("none" | "client_secret_basic" | "client_secret_post")) => m.into(),
        Some(_) => return Err("the sign-in service wants a kind of client secret that Stewpot does not have".into()),
        None => secret_method(s.methods.as_deref()),
    };
    Ok(McpClientId { id: id.into(), secret, method, from: "registered".into() })
}

/// The `error` of an OAuth answer, if it looks like one.
fn error_code(v: &Value) -> String {
    let code = v["error"].as_str().unwrap_or_default();
    let ok = code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok { code.into() } else { String::new() }
}

/// Find out how to sign in to `server`, make Stewpot known there, and get ready for the answer.
/// Nothing is kept and no browser is opened yet.
pub async fn prepare(data_dir: &Path, server: &str, opts: SignInOptions) -> Result<Prepared, PrepareError> {
    let url = address(server)?;
    if !is_private(&url) {
        return Err(PrepareError::Failed("the server's address must start with https://, or a token could be read on its way there".into()));
    }
    let before = stewpot_auth::mcp_sign_in(data_dir, url.as_str()).map_err(|e| e.to_string())?;
    let reach = Reach { internal: opts.allow_internal || is_loopback(&url) };

    // Ask without a token. The refusal says where to look and what is needed.
    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": revision::DISCOVER_METHOD, "params": {"_meta": revision::request_meta(&Default::default())}});
    let refusal = reach
        .open(Method::POST, url.as_str(), |r| {
            r.header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", revision::STATELESS_REVISION)
                .header("mcp-method", revision::DISCOVER_METHOD)
                .json(&ask)
        })
        .await?;
    let status = refusal.status().as_u16();
    let asked = if status == 401 { challenge(refusal.headers()).unwrap_or_default() } else { BTreeMap::new() };
    drop(refusal);
    let mut about = None;
    let places = asked.get("resource_metadata").map_or_else(|| resource_documents(&url), |u| vec![u.clone()]);
    for at in places {
        about = reach.document(&at).await?;
        if about.is_some() {
            break;
        }
    }
    let Some(about) = about else {
        return Err(PrepareError::Failed(if status == 401 { "the server wants a sign-in but does not say where".into() } else { "this server does not ask for a sign-in".into() }));
    };
    let resource = about["resource"].as_str().filter(|r| covers(r, &url)).ok_or_else(|| "the server's sign-in document is for another address, so it is not used".to_string())?;
    let issuers = strings(&about, "authorization_servers").filter(|i| !i.is_empty()).ok_or_else(|| "the server names no sign-in service".to_string())?;

    let (mut found, mut why) = (None, None);
    for issuer in issuers.iter().take(5) {
        match service(reach, issuer).await {
            Ok(s) => {
                found = Some(s);
                break;
            }
            Err(e) => _ = why.get_or_insert(e),
        }
    }
    let Some(service) = found else { return Err(PrepareError::Failed(why.unwrap_or_default())) };
    // An ID that the user got from one service must not go to another.
    if opts.client_id.is_none() && before.as_ref().is_some_and(|b| b.client.from == "given" && b.issuer != service.issuer) {
        return Err(PrepareError::Failed(format!(
            "the server now names another sign-in service, {}, and your client ID is not for that one. If you expected this, sign out first and give the new ID",
            plain(&service.issuer)
        )));
    }
    let known = before.as_ref().map(|b| &b.client);
    let document = opts.client_document.or_else(|| known.filter(|c| c.from == "document").map(|c| c.id.clone()));

    let mut scopes = match asked.get("scope").map(|s| scopes_in(s)).filter(|s| !s.is_empty()) {
        Some(s) => s,
        None => scopes_in(&strings(&about, "scopes_supported").unwrap_or_default().join(" ")),
    };
    if let Some(b) = before.as_ref().filter(|b| b.issuer == service.issuer) {
        add(&mut scopes, &b.requested);
        add(&mut scopes, &b.missing);
    }
    add(&mut scopes, &scopes_in(&opts.scopes.join(" ")));
    if service.offline {
        add(&mut scopes, &["offline_access".into()]);
    }

    let listener = TcpListener::bind(("127.0.0.1", opts.port.unwrap_or(0))).await.map_err(|e| format!("could not listen for the answer: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");

    let client = if let Some(id) = opts.client_id {
        let method = if opts.client_secret.is_some() { secret_method(service.methods.as_deref()) } else { "none".into() };
        McpClientId { id, secret: opts.client_secret, method, from: "given".into() }
    } else if let Some(c) = known.filter(|c| c.from == "given") {
        c.clone()
    } else if let Some(doc) = document.filter(|_| service.reads_documents) {
        if !Url::parse(&doc).is_ok_and(|u| u.scheme() == "https" && u.path().len() > 1 && u.fragment().is_none()) {
            return Err(PrepareError::Failed("the client document must have an https:// address with a path".into()));
        }
        McpClientId { id: doc, secret: None, method: "none".into(), from: "document".into() }
    } else if let Some(at) = &service.register {
        register(reach, at, &service, &redirect, &scopes).await?
    } else {
        return Err(PrepareError::NeedsClientId { issuer: service.issuer });
    };
    let (state, verifier) = (random(), random());
    let mut to = service.authorize.clone();
    {
        let mut q = to.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", &client.id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("resource", resource)
            .append_pair("state", &state)
            .append_pair("code_challenge", &URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier)))
            .append_pair("code_challenge_method", "S256");
        if !scopes.is_empty() {
            q.append_pair("scope", &scopes.join(" "));
        }
        if service.offline {
            // OpenID Connect gives lasting access only when it asks the user for it.
            q.append_pair("prompt", "consent");
        }
    }
    let entry = McpSignIn {
        server: url.to_string(),
        resource: resource.into(),
        issuer: service.issuer,
        client,
        token_endpoint: service.token,
        revocation_endpoint: service.revoke,
        allow_internal: opts.allow_internal,
        requested: scopes,
        missing: vec![],
        tokens: None,
    };
    Ok(Prepared { dir: data_dir.into(), listener, redirect, state, verifier, url: to, sends_issuer: service.sends_issuer, reach, entry })
}

impl Prepared {
    /// The page the user has to open.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// The sign-in service.
    pub fn issuer(&self) -> &str {
        &self.entry.issuer
    }

    /// The permissions that are asked for.
    pub fn scopes(&self) -> &[String] {
        &self.entry.requested
    }

    /// Wait for the browser to come back, and keep the sign-in.
    pub async fn finish(self, wait: Duration) -> Result<McpSignIn, String> {
        let code = tokio::time::timeout(wait, self.answer()).await.map_err(|_| "nobody finished the sign-in in time".to_string())??;
        self.redeem(&code).await
    }

    /// The same with the address the browser ended at, for a browser on another computer.
    pub async fn finish_with(self, address: &str) -> Result<McpSignIn, String> {
        let query = address.trim().split_once('?').map(|(_, q)| q.split('#').next().unwrap_or_default());
        let code = query.and_then(|q| self.judge(q)).ok_or("that address does not belong to this sign-in")??;
        self.redeem(&code).await
    }

    /// `None` when the answer is not to our question; it is then as if it had never come.
    fn judge(&self, query: &str) -> Option<Result<String, String>> {
        let pairs: Vec<(String, String)> = Url::parse(&format!("http://x/?{query}")).ok()?.query_pairs().into_owned().collect();
        let get = |k: &str| {
            let mut all = pairs.iter().filter(|(n, _)| n == k).map(|(_, v)| v.as_str());
            let first = all.next();
            first.filter(|_| all.next().is_none())
        };
        if get("state")? != self.state {
            return None;
        }
        // Before anything else in the answer is believed or shown.
        let twice = pairs.iter().filter(|(n, _)| n == "iss").count() > 1;
        let from_us = match get("iss") {
            Some(iss) => iss == self.entry.issuer,
            None => !self.sends_issuer && !twice,
        };
        Some(if !from_us {
            Err("the answer came from another sign-in service, so it was not used".into())
        } else if let Some(e) = get("error") {
            let more = get("error_description").map(|d| format!(": {}", plain(d))).unwrap_or_default();
            Err(if e == "access_denied" { "the sign-in was refused".into() } else { format!("the sign-in service answered {}{more}", plain(e)) })
        } else {
            get("code").map(String::from).ok_or_else(|| "the sign-in service sent no code".into())
        })
    }

    async fn answer(&self) -> Result<String, String> {
        loop {
            let (mut sock, _) = self.listener.accept().await.map_err(|e| format!("could not listen for the answer: {e}"))?;
            let head = tokio::time::timeout(Duration::from_secs(5), head_of(&mut sock)).await.ok().flatten().unwrap_or_default();
            let query = head.lines().next().and_then(|l| l.strip_prefix("GET ")).and_then(|l| l.split(' ').next()).and_then(|t| t.split_once('?')).filter(|(p, _)| *p == CALLBACK);
            let own = self.redirect.trim_start_matches("http://").trim_end_matches(CALLBACK);
            let to_us = head.lines().any(|l| l.split_once(':').is_some_and(|(k, v)| k.eq_ignore_ascii_case("host") && v.trim() == own));
            let judged = query.filter(|_| to_us).and_then(|(_, q)| self.judge(q));
            let (status, text) = match &judged {
                None => ("400 Bad Request", "This page is only for the answer to a sign-in."),
                Some(Ok(_)) => ("200 OK", "Stewpot has the answer. Go back to your terminal; you can close this page."),
                Some(Err(_)) => ("400 Bad Request", "The sign-in did not work. Your terminal says why; you can close this page."),
            };
            let page = format!("<!doctype html><meta charset=utf-8><title>Stewpot</title><p style=\"font:18px system-ui;margin:4em\">{text}");
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncontent-length: {}\r\ncache-control: no-store\r\nreferrer-policy: no-referrer\r\ncontent-security-policy: default-src 'none'; style-src 'unsafe-inline'\r\nconnection: close\r\n\r\n{page}",
                page.len()
            );
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                sock.write_all(reply.as_bytes()).await?;
                sock.shutdown().await
            })
            .await;
            if let Some(j) = judged {
                return j;
            }
        }
    }

    async fn redeem(mut self, code: &str) -> Result<McpSignIn, String> {
        let form = [("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &self.redirect), ("code_verifier", &self.verifier)];
        let tokens = ask_token(self.reach, &self.entry, &form).await.map_err(|e| e.text)?;
        self.entry.tokens = Some(tokens);
        let _held = hold(&self.dir, &self.entry.server).await?;
        stewpot_auth::save_mcp_sign_in(&self.dir, &self.entry).map_err(|e| format!("could not keep the sign-in: {e}"))?;
        Ok(self.entry)
    }
}

/// The start line and headers of a request.
async fn head_of(sock: &mut TcpStream) -> Option<String> {
    let mut buf = vec![];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut chunk = [0u8; 4096];
        let n = sock.read(&mut chunk).await.ok().filter(|n| *n > 0 && buf.len() < 32 * 1024)?;
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(buf).ok()
}

/// Wait until no other process changes this sign-in: a refresh token works only once.
async fn hold(dir: &Path, server: &str) -> Result<std::fs::File, String> {
    for _ in 0..600 {
        if let Some(f) = stewpot_auth::lock_mcp_sign_in(dir, server).map_err(|e| format!("could not lock the sign-in: {e}"))? {
            return Ok(f);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("another process is still renewing the sign-in".into())
}

struct Refused {
    /// The service said that the grant itself is no good.
    ended: bool,
    text: String,
}

/// Send `form` with who we are, the way this service wants it.
fn authorized(r: reqwest::RequestBuilder, client: &McpClientId, form: &[(&str, &str)]) -> reqwest::RequestBuilder {
    let mut form: Vec<(&str, &str)> = form.to_vec();
    let secret = client.secret.as_deref().unwrap_or_default();
    if client.method == "client_secret_basic" {
        let enc = |s: &str| {
            let mut u = Url::parse("http://x/").expect("a fixed address");
            u.query_pairs_mut().append_pair("", s);
            u.query().unwrap_or_default().trim_start_matches('=').to_string()
        };
        let both = STANDARD.encode(format!("{}:{}", enc(&client.id), enc(secret)));
        return r.header("authorization", format!("Basic {both}")).form(&form);
    }
    form.push(("client_id", &client.id));
    if client.method == "client_secret_post" {
        form.push(("client_secret", secret));
    }
    r.form(&form)
}

async fn ask_token(reach: Reach, entry: &McpSignIn, form: &[(&str, &str)]) -> Result<McpTokens, Refused> {
    let refused = |ended: bool, text: String| Refused { ended, text };
    let mut form = form.to_vec();
    form.push(("resource", &entry.resource));
    let sent = reach.send(Method::POST, &entry.token_endpoint, |r| authorized(r, &entry.client, &form)).await;
    let (status, body) = sent.map_err(|e| refused(false, e))?;
    // The body holds tokens, so nothing of it may be quoted.
    let got: Value = serde_json::from_slice(&body).unwrap_or_default();
    if status != 200 {
        let code = error_code(&got);
        return Err(refused(matches!(code.as_str(), "invalid_grant" | "invalid_client" | "unauthorized_client"), format!("the sign-in service refused: HTTP {status} {code}").trim().into()));
    }
    // Only visible characters can go into a header.
    let usable = |k: &str| got[k].as_str().filter(|t| !t.is_empty() && t.len() <= 16 * 1024 && t.bytes().all(|b| b.is_ascii_graphic())).map(String::from);
    if !got["token_type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("bearer")) {
        return Err(refused(false, "the sign-in service gave a kind of token that Stewpot cannot use".into()));
    }
    Ok(McpTokens {
        access: usable("access_token").ok_or_else(|| refused(false, "the sign-in service gave no usable token".into()))?,
        refresh: usable("refresh_token"),
        expires_at: got["expires_in"].as_u64().or_else(|| got["expires_in"].as_str()?.parse().ok()).map(|s| now().saturating_add(s)),
        scopes: got["scope"].as_str().map_or_else(|| entry.requested.clone(), scopes_in),
    })
}

/// End a sign-in. `None` when there was none, else whether the service confirmed it. It is forgotten
/// here either way.
pub async fn sign_out(data_dir: &Path, server: &str) -> Result<Option<bool>, String> {
    let url = address(server)?;
    let _held = hold(data_dir, url.as_str()).await?;
    let entry = stewpot_auth::mcp_sign_in(data_dir, url.as_str()).unwrap_or_default();
    let had = stewpot_auth::forget_mcp_sign_in(data_dir, url.as_str()).map_err(|e| e.to_string())?;
    let Some(entry) = entry else { return Ok(had.then_some(false)) };
    let reach = Reach { internal: entry.allow_internal || is_loopback(&url) };
    let mut confirmed = entry.tokens.is_none();
    if let (Some(at), Some(t)) = (&entry.revocation_endpoint, &entry.tokens) {
        let (token, kind) = t.refresh.as_deref().map_or((t.access.as_str(), "access_token"), |r| (r, "refresh_token"));
        let form = [("token", token), ("token_type_hint", kind)];
        confirmed = reach.send(Method::POST, at, |r| authorized(r, &entry.client, &form)).await.is_ok_and(|(s, _)| s == 200);
    }
    Ok(Some(confirmed))
}

/// Uses the sign-ins kept in one data folder.
#[derive(Clone, Debug)]
pub struct SignIns {
    dir: PathBuf,
}

impl SignIns {
    /// Those in `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        SignIns { dir: data_dir.into() }
    }

    /// Everything secret in them, to be hidden wherever it turns up.
    pub fn secrets(&self) -> Vec<String> {
        let all = stewpot_auth::mcp_sign_ins(&self.dir).into_iter();
        all.flat_map(|s| {
            let (access, refresh) = s.tokens.map_or((None, None), |t| (Some(t.access), t.refresh));
            [access, refresh, s.client.secret]
        })
        .flatten()
        .collect()
    }

    /// The token for a server. `refused` is one that the server just turned down. `Ok(None)`: the
    /// user has not signed in. The error says why a sign-in no longer works.
    pub(crate) async fn token(&self, server: &str, refused: Option<&str>) -> Result<Option<String>, String> {
        let Some(url) = address(server).ok().filter(is_private) else { return Ok(None) };
        let read = |dir: &Path| stewpot_auth::mcp_sign_in(dir, url.as_str()).map_err(|e| e.to_string());
        let good = |t: &McpTokens| refused != Some(&t.access) && t.expires_at.is_none_or(|e| e > now() + EARLY);
        let Some(tokens) = read(&self.dir)?.and_then(|s| s.tokens) else { return Ok(None) };
        if good(&tokens) {
            return Ok(Some(tokens.access));
        }
        let me = self.clone();
        let (server, refused) = (url.to_string(), refused.map(String::from));
        // On its own, so that a cancelled call cannot lose the only copy of a new refresh token.
        tokio::spawn(async move { me.renew(&server, refused.as_deref()).await }).await.map_err(|_| "renewing the sign-in failed".to_string())?
    }

    async fn renew(&self, server: &str, refused: Option<&str>) -> Result<Option<String>, String> {
        let _held = hold(&self.dir, server).await?;
        // Another process may have done it, or the user may have signed out.
        let Some(mut entry) = stewpot_auth::mcp_sign_in(&self.dir, server).map_err(|e| e.to_string())? else { return Ok(None) };
        let Some(old) = entry.tokens.clone() else { return Ok(None) };
        let still = old.expires_at.is_none_or(|e| e > now());
        if refused != Some(&old.access) && old.expires_at.is_none_or(|e| e > now() + EARLY) {
            return Ok(Some(old.access));
        }
        let Some(refresh) = &old.refresh else {
            return if still && refused.is_none() { Ok(Some(old.access)) } else { Err("the sign-in has ended".into()) };
        };
        let internal = entry.allow_internal || Url::parse(server).is_ok_and(|u| is_loopback(&u));
        match ask_token(Reach { internal }, &entry, &[("grant_type", "refresh_token"), ("refresh_token", refresh)]).await {
            Ok(mut new) => {
                new.refresh = new.refresh.or(old.refresh);
                let access = new.access.clone();
                entry.tokens = Some(new);
                stewpot_auth::save_mcp_sign_in(&self.dir, &entry).map_err(|e| format!("could not keep the renewed sign-in: {e}"))?;
                Ok(Some(access))
            }
            Err(r) if r.ended => {
                entry.tokens = None;
                stewpot_auth::save_mcp_sign_in(&self.dir, &entry).map_err(|e| e.to_string())?;
                Err("the sign-in has ended".into())
            }
            // The service is out of reach for now, and the token is still good.
            Err(_) if still && refused.is_none() => Ok(Some(old.access)),
            Err(r) => Err(format!("the sign-in could not be renewed: {}", r.text)),
        }
    }

    /// Remember what the server wants on top, for the next time the user signs in.
    pub(crate) async fn missing(&self, server: &str, scopes: &str) -> Result<(), String> {
        let url = address(server)?;
        let _held = hold(&self.dir, url.as_str()).await?;
        let Some(mut entry) = stewpot_auth::mcp_sign_in(&self.dir, url.as_str()).map_err(|e| e.to_string())? else { return Ok(()) };
        add(&mut entry.missing, &scopes_in(scopes));
        stewpot_auth::save_mcp_sign_in(&self.dir, &entry).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges_are_read_as_written() {
        let p = bearer(r#"Basic realm="a, Bearer scope=\"x\"", Bearer resource_metadata="https://a.example/.well-known/x", scope = "files:read files:write" , error=insufficient_scope, Digest scope="no""#).unwrap();
        assert_eq!(p["resource_metadata"], "https://a.example/.well-known/x");
        assert_eq!((p["scope"].as_str(), p["error"].as_str()), ("files:read files:write", "insufficient_scope"));
        assert_eq!(bearer("bearer").unwrap().len(), 0);
        assert!(bearer("Negotiate abc==").is_none() && bearer("").is_none() && bearer("\"").is_none());
        assert_eq!(bearer(r#"Bearer scope="open"#).unwrap()["scope"], "open");
        assert_eq!(scopes_in("a  b\u{1b}[2J \"c\" d\\e files:read"), ["a", "files:read"]);
    }

    #[test]
    fn documents_are_looked_for_in_the_order_of_the_spec() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert_eq!(resource_documents(&u("https://a.example/public/mcp")), ["https://a.example/.well-known/oauth-protected-resource/public/mcp", "https://a.example/.well-known/oauth-protected-resource"]);
        assert_eq!(resource_documents(&u("https://a.example/")), ["https://a.example/.well-known/oauth-protected-resource"]);
        assert_eq!(
            issuer_documents(&u("https://b.example/tenant1")),
            ["https://b.example/.well-known/oauth-authorization-server/tenant1", "https://b.example/.well-known/openid-configuration/tenant1", "https://b.example/tenant1/.well-known/openid-configuration"]
        );
        assert_eq!(issuer_documents(&u("https://b.example")), ["https://b.example/.well-known/oauth-authorization-server", "https://b.example/.well-known/openid-configuration"]);
    }

    #[test]
    fn a_resource_speaks_only_for_what_is_below_it() {
        let server = Url::parse("https://a.example/v1/mcp").unwrap();
        for r in ["https://a.example/v1/mcp", "https://A.example/v1/", "https://a.example", "https://a.example:443/v1"] {
            assert!(covers(r, &server), "{r}");
        }
        for r in ["https://b.example/v1/mcp", "http://a.example/v1/mcp", "https://a.example:8443/", "https://a.example/v1/mc", "https://a.example/v1/mcp/x", "https://a.example/v1/mcp#x", "https://a.example/?x", "a.example"] {
            assert!(!covers(r, &server), "{r}");
        }
    }

    #[test]
    fn only_encrypted_public_addresses_are_reached() {
        let out = Reach { internal: false };
        assert!(out.client("https://1.1.1.1/token").is_ok());
        for u in ["http://1.1.1.1/", "https://127.0.0.1/", "https://169.254.169.254/", "https://u:p@1.1.1.1/", "https://1.1.1.1/#x", "javascript:alert(1)", "file:///etc/passwd"] {
            assert!(out.client(u).is_err(), "{u}");
        }
        let inside = Reach { internal: true };
        assert!(inside.client("http://127.0.0.1:1/").is_ok() && inside.client("https://10.0.0.1/").is_ok());
        assert!(inside.client("http://10.0.0.1/").is_err() && inside.client("https://169.254.169.254/").is_err());
    }
}
