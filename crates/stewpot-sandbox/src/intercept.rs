//! Adds a stored credential to a command's HTTPS requests (CLD-7).
//!
//! For the exact hosts of the credentials a command may use, the egress proxy ends the TLS
//! connection itself, reads the request, and makes a new one of its own to the real host. All other
//! hosts are tunnelled unopened, as ever.
//!
//! - The certificates are made for one command. The key of their authority is dropped as soon as they
//!   are signed, so nothing else can ever be signed with it, and it vouches for these hosts only.
//!   The command trusts it through variables that name a file; no trust store is touched.
//! - What goes out is built from the parsed request, one request to a connection, over verified TLS,
//!   to addresses that [`stewpot_net`] allows. Redirects are handed to the command, not followed.
//! - A value goes in only where host, port, method and path fit, and once the [`CredentialGate`]
//!   agrees. Exact copies of it are masked in what comes back.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, BodyStream, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use stewpot_core::credentials::{CredentialGate, CredentialRule, CredentialUse, CredentialValue};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::rustls;
use tokio_rustls::TlsAcceptor;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, BoxError>;

/// Where systems keep the public certificate authorities in one file.
const SYSTEM_CAS: [&str; 5] = [
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/certs/ca-bundle.crt",
];

/// Variables that name a file with every authority to trust.
const CA_VARS: [&str; 8] =
    ["SSL_CERT_FILE", "CURL_CA_BUNDLE", "GIT_SSL_CAINFO", "REQUESTS_CA_BUNDLE", "PIP_CERT", "AWS_CA_BUNDLE", "CARGO_HTTP_CAINFO", "DENO_CERT"];

/// Belongs to one connection, not to the request (RFC 9110, section 7.6.1).
const PER_HOP: [&str; 9] =
    ["connection", "keep-alive", "proxy-connection", "proxy-authorization", "proxy-authenticate", "te", "trailer", "transfer-encoding", "upgrade"];

/// Say that the request is another one than it seems, so a rule would have judged the wrong one.
const OVERRIDES: [&str; 8] = [
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
    "x-original-url",
    "x-rewrite-url",
    "x-original-uri",
    "x-forwarded-uri",
    "x-forwarded-host",
];

pub(crate) struct Interceptor {
    gate: Arc<dyn CredentialGate>,
    tls: TlsAcceptor,
    env: Vec<(String, String)>,
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// One authority, and a certificate for each host. Its key does not leave this function.
#[allow(deprecated)] // ring::default_provider: deprecated only for lacking PQ key exchange.
fn certificates(hosts: &[String]) -> io::Result<(String, rustls::ServerConfig)> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let now = time::OffsetDateTime::now_utc();
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, "Stewpot, for one command");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
    params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
    params.name_constraints = Some(rcgen::NameConstraints {
        permitted_subtrees: hosts.iter().map(|h| rcgen::GeneralSubtree::DnsName(h.clone())).collect(),
        excluded_subtrees: vec![],
    });
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + time::Duration::days(1);
    let ca_key = rcgen::KeyPair::generate().map_err(other)?;
    let ca = params.self_signed(&ca_key).map_err(other)?;

    let mut by_name = rustls::server::ResolvesServerCertUsingSni::new();
    for h in hosts {
        let mut p = rcgen::CertificateParams::new(vec![h.clone()]).map_err(other)?;
        p.distinguished_name = rcgen::DistinguishedName::new();
        p.distinguished_name.push(rcgen::DnType::CommonName, "Stewpot");
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        p.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        p.use_authority_key_identifier_extension = true;
        p.not_before = now - time::Duration::hours(1);
        p.not_after = now + time::Duration::days(1);
        let key = rcgen::KeyPair::generate().map_err(other)?;
        let cert = p.signed_by(&key, &ca, &ca_key).map_err(other)?;
        let der = rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der());
        let signer = provider.key_provider.load_private_key(der.into()).map_err(other)?;
        by_name.add(h, rustls::sign::CertifiedKey::new(vec![cert.der().clone()], signer)).map_err(other)?;
    }
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(other)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(by_name));
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((ca.pem(), tls))
}

impl Interceptor {
    /// The folder holds the certificate files, and removes them when it is dropped.
    pub(crate) fn new(gate: Arc<dyn CredentialGate>) -> io::Result<(Self, tempfile::TempDir)> {
        let mut hosts: Vec<String> = gate.rules().iter().flat_map(|r| &r.hosts).map(|(h, _)| h.to_ascii_lowercase()).collect();
        hosts.sort();
        hosts.dedup();
        let (ca, tls) = certificates(&hosts)?;

        // In a folder that commands can read and not change.
        let dir = tempfile::Builder::new().prefix("stewpot-ca-").tempdir()?;
        let own = dir.path().join("own.pem");
        std::fs::write(&own, &ca)?;
        let mut all = SYSTEM_CAS.iter().find_map(|p| std::fs::read(p).ok()).unwrap_or_else(|| {
            tracing::warn!("the system's certificate authorities were not found; commands will trust only the hosts of credentials");
            vec![]
        });
        all.extend_from_slice(b"\n");
        all.extend_from_slice(ca.as_bytes());
        let bundle = dir.path().join("all.pem");
        std::fs::write(&bundle, all)?;

        let text = |p: PathBuf| p.to_string_lossy().into_owned();
        let mut env: Vec<(String, String)> = CA_VARS.iter().map(|v| (v.to_string(), text(bundle.clone()))).collect();
        // Node adds this file to its own list, and looks at the proxy variables only when told to.
        env.push(("NODE_EXTRA_CA_CERTS".into(), text(own)));
        env.push(("NODE_USE_ENV_PROXY".into(), "1".into()));
        // Git would otherwise save the proxy's login, which ends with the command, in the user's keychain.
        env.extend([("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "credential.helper"), ("GIT_CONFIG_VALUE_0", "")].map(|(k, v)| (k.into(), v.into())));
        env.extend(gate.rules().iter().filter_map(|r| Some((r.env.clone()?, r.placeholder()))));
        Ok((Interceptor { gate, tls: TlsAcceptor::from(Arc::new(tls)), env }, dir))
    }

    /// What the command's environment needs.
    pub(crate) fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// Whether some credential is for this host and port.
    pub(crate) fn takes(&self, host: &str, port: u16) -> bool {
        self.gate.rules().iter().any(|r| is_for(r, host, port))
    }

    /// Serve the command's connection to `host`. `open` says whether the host is allowed anyway;
    /// if not, only requests that a credential fits go through.
    pub(crate) async fn serve<S>(self: Arc<Self>, stream: S, host: String, port: u16, open: bool) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let tls = tokio::time::timeout(Duration::from_secs(30), self.tls.accept(stream)).await.map_err(|_| io::ErrorKind::TimedOut)??;
        // The host asked of the proxy, the one in the handshake and the one in each request are one.
        if !tls.get_ref().1.server_name().is_some_and(|n| n.eq_ignore_ascii_case(&host)) {
            return Err(other("the TLS name is not the host that was asked for"));
        }
        let service = hyper::service::service_fn(move |req| {
            let me = self.clone();
            let host = host.clone();
            async move { Ok::<_, std::convert::Infallible>(me.answer(req, &host, port, open).await) }
        });
        hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(30))
            .serve_connection(TokioIo::new(tls), service)
            .await
            .map_err(other)
    }

    async fn answer(&self, req: Request<Incoming>, host: &str, port: u16, open: bool) -> Response<Body> {
        self.pass(req, host, port, open).await.unwrap_or_else(|(code, why)| {
            let body = Full::new(Bytes::from(format!("stewpot: {why}\n"))).map_err(|e| match e {}).boxed_unsync();
            let mut r = Response::new(body);
            *r.status_mut() = code;
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
            // The rest of a refused request is not read as the next one.
            r.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
            r
        })
    }

    async fn pass(&self, req: Request<Incoming>, host: &str, port: u16, open: bool) -> Result<Response<Body>, (StatusCode, String)> {
        let no = |code: StatusCode, why: &str| (code, why.to_string());
        let (parts, body) = req.into_parts();
        let bad = |why: &str| no(StatusCode::BAD_REQUEST, why);
        if parts.method == Method::CONNECT || parts.method == Method::TRACE || parts.headers.contains_key(header::UPGRADE) {
            return Err(no(StatusCode::METHOD_NOT_ALLOWED, "not possible with a host that a credential is for"));
        }
        // More than one way to tell where the request ends is how a second one is hidden in it.
        let lengths = parts.headers.get_all(header::CONTENT_LENGTH).iter().count();
        let chunked = parts.headers.contains_key(header::TRANSFER_ENCODING);
        if lengths > 1 || lengths == 1 && chunked {
            return Err(bad("the length of the request is not clear"));
        }
        let named: Vec<_> = parts.headers.get_all(header::HOST).iter().collect();
        let same = |v: &HeaderValue| {
            let v = v.as_bytes().to_ascii_lowercase();
            v == host.as_bytes() || v == format!("{host}:{port}").as_bytes()
        };
        if named.len() != 1 || !same(named[0]) || parts.uri.authority().is_some() {
            return Err(no(StatusCode::MISDIRECTED_REQUEST, "the request names another host than the connection"));
        }
        let path = parts.uri.path();
        let target = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        if !path.starts_with('/') {
            return Err(bad("the request has no path"));
        }

        let mut fitting: Vec<&CredentialRule> = self
            .gate
            .rules()
            .iter()
            .filter(|r| is_for(r, host, port) && (r.methods.is_empty() || r.methods.iter().any(|m| m == parts.method.as_str())))
            .filter(|r| r.path.as_deref().is_none_or(|p| below(p, path)))
            .collect();
        // The one that says most exactly where it goes.
        fitting.sort_by_key(|r| std::cmp::Reverse(r.path.as_ref().map_or(0, |p| p.len())));
        if let [a, b, ..] = fitting[..] {
            if a.path == b.path {
                return Err(no(StatusCode::CONFLICT, &format!("the credentials {} and {} both fit this request", a.name, b.name)));
            }
        }
        let rule = fitting.first().copied();
        if rule.is_none() && !open {
            return Err(no(StatusCode::FORBIDDEN, &format!("no credential fits {} {host}{path}, and the host is not allowed otherwise", parts.method)));
        }

        // One rule is enough to know how the host is reached.
        let reach = rule.or_else(|| self.gate.rules().iter().find(|r| is_for(r, host, port))).ok_or_else(|| bad("unknown host"))?;
        let address = format!("https://{host}:{port}{target}");
        let (url, client) = stewpot_net::guarded_stream(&address, reach.allow_internal, reach.ca_pem.as_deref()).map_err(|e| no(StatusCode::BAD_GATEWAY, &e))?;
        // Reading an address can change it: `/a/../b` becomes `/b`. What was judged is what goes out.
        let sent = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_string(),
        };
        if sent != target {
            return Err(bad("the path is written in an unusual way; use its plain form"));
        }

        let value = match rule {
            Some(r) => {
                let used = CredentialUse { method: parts.method.to_string(), host: host.to_string(), path: path.to_string() };
                Some((r, self.gate.open(&r.id, used).await.map_err(|e| (StatusCode::FORBIDDEN, e))?))
            }
            None => None,
        };
        let headers = outgoing(&parts.headers, value.as_ref().map(|(r, v)| (*r, v))).map_err(|e| bad(&e))?;
        let mut out = client.request(parts.method, url).headers(headers);
        if lengths == 1 || chunked {
            // Trailers stay behind: they are headers that nobody checked.
            let data = BodyStream::new(body).try_filter_map(|f| async move { Ok(f.into_data().ok()) });
            out = out.body(reqwest::Body::wrap_stream(data));
        }
        let answer = out.send().await.map_err(|e| no(StatusCode::BAD_GATEWAY, &format!("cannot reach {host}: {}", stewpot_net::cause(&e.without_url()))))?;
        incoming(answer, value.map(|(_, v)| v))
    }
}

fn is_for(r: &CredentialRule, host: &str, port: u16) -> bool {
    r.hosts.iter().any(|(h, p)| *p == port && h.eq_ignore_ascii_case(host))
}

/// Whether `path` is `prefix` or below it, in a form that every server reads alike.
fn below(prefix: &str, path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if ["%2f", "%5c", "%2e", "%25", "%00", "\\", "//"].iter().any(|x| lower.contains(x)) {
        return false;
    }
    // `/..;/` is a parent folder to some servers.
    if path.split('/').any(|s| matches!(s.split(';').next(), Some("." | ".."))) {
        return false;
    }
    let prefix = prefix.trim_end_matches('/');
    path.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The headers to send on, with the credential in place of whatever the command put there.
fn outgoing(from: &HeaderMap, credential: Option<(&CredentialRule, &CredentialValue)>) -> Result<HeaderMap, String> {
    let mut out = without_hops(from);
    out.remove(header::HOST);
    out.remove(header::EXPECT);
    if let Some((rule, value)) = credential {
        for h in OVERRIDES {
            out.remove(h);
        }
        // Pieces and packed answers would hide a copy of the value.
        for h in [header::ACCEPT_ENCODING, header::RANGE, header::IF_RANGE] {
            out.remove(h);
        }
        out.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        let name = HeaderName::from_bytes(rule.header.as_bytes()).map_err(|_| "the credential has an unusable header name")?;
        let mut v = HeaderValue::from_str(&value.header).map_err(|_| "the credential cannot be sent in a header")?;
        v.set_sensitive(true);
        out.insert(name, v);
    }
    Ok(out)
}

/// All but the headers of the connection, and those that `Connection` names.
fn without_hops(from: &HeaderMap) -> HeaderMap {
    let named: Vec<String> = from
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    let mut out = HeaderMap::new();
    for (k, v) in from {
        if !PER_HOP.contains(&k.as_str()) && !(named.iter().any(|n| n == k.as_str()) && *k != header::CONTENT_LENGTH) {
            out.append(k.clone(), v.clone());
        }
    }
    out
}

fn incoming(answer: reqwest::Response, value: Option<CredentialValue>) -> Result<Response<Body>, (StatusCode, String)> {
    let bad = |why: &str| (StatusCode::BAD_GATEWAY, why.to_string());
    if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
        return Err(bad("the host wants another protocol"));
    }
    let mut mask = Mask::new(value.iter().flat_map(|v| &v.hide));
    let mut headers = HeaderMap::new();
    for (k, v) in &without_hops(answer.headers()) {
        // Leads around the proxy.
        if *k == header::ALT_SVC || value.is_some() && *k == header::SET_COOKIE {
            continue;
        }
        let mut v = v.as_bytes().to_vec();
        mask.cover(&mut v);
        headers.append(k.clone(), HeaderValue::from_bytes(&v).map_err(|_| bad("the answer has an unusable header"))?);
    }
    let packed = headers.get_all(header::CONTENT_ENCODING).iter().any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
    if value.is_some() && packed {
        return Err(bad("the answer is compressed although that was not asked for, so it cannot be checked for the credential"));
    }
    let status = answer.status();
    let data = answer.bytes_stream().map(Some).chain(futures::stream::once(async { None })).filter_map(move |piece| {
        let next = match piece {
            Some(Ok(b)) => Some(Ok(mask.next(&b))),
            Some(Err(e)) => Some(Err(Box::new(e.without_url()) as BoxError)),
            None => Some(Ok(mask.rest())),
        };
        async move { next.filter(|n| !n.as_ref().is_ok_and(Bytes::is_empty)) }
    });
    let mut r = Response::new(StreamBody::new(data.map_ok(Frame::data)).boxed_unsync());
    *r.status_mut() = status;
    *r.headers_mut() = headers;
    Ok(r)
}

/// Covers copies of some texts in a stream, also where a copy is split. The length stays.
struct Mask {
    /// Longest first, so that a longer form is not left half covered.
    texts: Vec<Vec<u8>>,
    held: Vec<u8>,
}

impl Mask {
    fn new<'a>(texts: impl Iterator<Item = &'a String>) -> Self {
        let mut texts: Vec<Vec<u8>> = texts.filter(|t| !t.is_empty()).map(|t| t.as_bytes().to_vec()).collect();
        texts.sort_by_key(|t| std::cmp::Reverse(t.len()));
        Mask { texts, held: vec![] }
    }

    fn cover(&self, b: &mut [u8]) {
        for t in &self.texts {
            let mut at = 0;
            while at + t.len() <= b.len() {
                let Some(i) = b[at..=b.len() - t.len()].iter().position(|x| *x == t[0]) else { break };
                at += i;
                if b[at..].starts_with(t) {
                    b[at..at + t.len()].fill(b'*');
                    at += t.len();
                } else {
                    at += 1;
                }
            }
        }
    }

    /// What can go on already: all but an end that may be the start of a copy.
    fn next(&mut self, piece: &[u8]) -> Bytes {
        if self.texts.is_empty() {
            return Bytes::copy_from_slice(piece);
        }
        self.held.extend_from_slice(piece);
        let mut held = std::mem::take(&mut self.held);
        self.cover(&mut held);
        let start = |t: &Vec<u8>| (1..t.len().min(held.len() + 1)).rev().find(|n| held.ends_with(&t[..*n])).unwrap_or(0);
        let keep = self.texts.iter().map(start).max().unwrap_or(0);
        self.held = held.split_off(held.len() - keep);
        held.into()
    }

    fn rest(&mut self) -> Bytes {
        std::mem::take(&mut self.held).into()
    }
}

#[cfg(test)]
#[path = "intercept_attacks.rs"]
mod attacks;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_are_covered_wherever_the_stream_is_cut() {
        let texts = ["made-up-secret".to_string(), "secret-made".to_string()];
        let whole = b"x made-up-secret y made-up-secre made-up-secret-made z made-up-";
        for size in 1..whole.len() {
            let mut m = Mask::new(texts.iter());
            let mut out = vec![];
            for p in whole.chunks(size) {
                out.extend_from_slice(&m.next(p));
            }
            out.extend_from_slice(&m.rest());
            let s = String::from_utf8(out).unwrap();
            assert_eq!(s.len(), whole.len());
            assert!(!s.contains("made-up-secret") && s.contains(" made-up-secre ") && s.ends_with(" z made-up-"), "{size}: {s}");
        }
    }

    #[test]
    fn a_path_is_below_another_only_in_its_plain_form() {
        for p in ["/repos/me", "/repos/me/", "/repos/me/x", "/repos/me/x;v=1"] {
            assert!(below("/repos/me", p) && below("/repos/me/", p), "{p}");
        }
        for p in ["/", "/repos/meow", "/repos/me/../you", "/repos/me/..;/you", "/repos/me/%2e%2e/you", "/repos/me%2f..%2fyou", "/repos/me/%252e%252e/you", "/repos/me//x", "/repos/me/\\..\\you"] {
            assert!(!below("/repos/me", p), "{p}");
        }
    }
}
