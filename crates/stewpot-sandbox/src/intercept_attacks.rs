//! What a command could try to get a credential or to send it elsewhere, against servers on this
//! computer and with a made-up value. Each test fails without the protection that it is for.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stewpot_core::credentials::{CredentialAccess, CredentialGate, CredentialRule, CredentialUse, CredentialValue};
use stewpot_core::sandbox::{NetworkAccess, SandboxProfile};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::{self, pki_types};

use crate::proxy::ProxyHandle;

const VALUE: &str = "made-up-value-0123456789";

/// A server that keeps every request it gets, byte for byte.
struct Origin {
    port: u16,
    ca: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Origin {
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

async fn read_head(s: &mut (impl AsyncRead + Unpin)) -> Option<String> {
    let mut got = vec![];
    let mut b = [0u8; 1];
    while !got.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).await.ok()? == 0 {
            return None;
        }
        got.push(b[0]);
    }
    String::from_utf8(got).ok()
}

/// Answers `/echo` with the request's own head, in two pieces that cut the value.
async fn serve(mut s: impl AsyncRead + AsyncWrite + Unpin, seen: Arc<Mutex<Vec<String>>>) {
    let Some(mut head) = read_head(&mut s).await else { return };
    let echo = head.clone();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut body = vec![];
        while !body.ends_with(b"0\r\n\r\n") {
            let mut b = [0u8; 1];
            if !matches!(s.read(&mut b).await, Ok(1)) {
                break;
            }
            body.push(b[0]);
        }
        head.push_str(&String::from_utf8_lossy(&body));
    }
    seen.lock().unwrap().push(head.clone());
    let path = head.split(' ').nth(1).unwrap_or("").to_string();
    let extra = match path.as_str() {
        "/redirect" => format!("Location: https://127.0.0.1:1/?k={VALUE}\r\n"),
        "/cookie" => "Set-Cookie: a=b\r\nAlt-Svc: h3=\":443\"\r\n".into(),
        "/packed" => "Content-Encoding: gzip\r\n".into(),
        _ => String::new(),
    };
    let status = if path == "/redirect" { "302 Found" } else { "200 OK" };
    let body = if path == "/echo" { echo } else { "hello".into() };
    let _ = s.write_all(format!("HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
    let cut = body.find(VALUE).map_or(0, |i| i + 7);
    let _ = s.write_all(&body.as_bytes()[..cut]).await;
    let _ = s.flush().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = s.write_all(&body.as_bytes()[cut..]).await;
    let _ = s.shutdown().await;
}

#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// An HTTPS server with a certificate for `name`.
async fn origin_for(name: &str) -> Origin {
    let cert = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    let key = pki_types::PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());
    let cfg = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .unwrap();
    let tls = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let o = Origin { port: l.local_addr().unwrap().port(), ca: cert.cert.pem(), seen: Default::default() };
    let seen = o.seen.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let (tls, seen) = (tls.clone(), seen.clone());
            tokio::spawn(async move {
                if let Ok(s) = tls.accept(s).await {
                    serve(s, seen).await;
                }
            });
        }
    });
    o
}

struct FakeGate {
    rules: Vec<CredentialRule>,
    refuse: AtomicBool,
    uses: Mutex<Vec<CredentialUse>>,
}

#[async_trait::async_trait]
impl CredentialGate for FakeGate {
    fn rules(&self) -> &[CredentialRule] {
        &self.rules
    }
    async fn open(&self, _: &str, request: CredentialUse) -> Result<CredentialValue, String> {
        self.uses.lock().unwrap().push(request);
        if self.refuse.load(Ordering::SeqCst) {
            return Err("the user did not allow it".into());
        }
        Ok(CredentialValue { header: format!("Bearer {VALUE}"), hide: vec![VALUE.into()] })
    }
    fn waited(&self) -> Duration {
        Duration::ZERO
    }
}

struct Command {
    access: Option<CredentialAccess>,
    gate: Arc<FakeGate>,
    proxy: Arc<ProxyHandle>,
}

fn rule(o: &Origin) -> CredentialRule {
    CredentialRule {
        id: "1".into(),
        name: "made-up".into(),
        hosts: vec![("localhost".into(), o.port)],
        header: "Authorization".into(),
        allow_internal: true,
        ca_pem: Some(o.ca.clone()),
        ..Default::default()
    }
}

fn command(rules: Vec<CredentialRule>, network: NetworkAccess) -> Command {
    command_denied(rules, network, Default::default())
}

fn command_denied(rules: Vec<CredentialRule>, network: NetworkAccess, denied: stewpot_core::denied::Denied) -> Command {
    let gate = Arc::new(FakeGate { rules, refuse: AtomicBool::new(false), uses: Default::default() });
    let access = CredentialAccess::new(gate.clone());
    let profile = SandboxProfile {
        fixed: vec![],
        read_roots: vec![],
        write_roots: vec![],
        deny_paths: vec![],
        denied,
        exceptions: vec![],
        network,
        credentials: Some(access.clone()),
        refused: None,
        reached: None,
        limits: Default::default(),
    };
    let proxy = crate::ProxyPool::new().for_command(&profile, false).unwrap().unwrap();
    Command { access: Some(access), gate, proxy }
}

impl Command {
    fn env(&self, name: &str) -> String {
        self.proxy.proxy_env().into_iter().find(|(k, _)| k == name).unwrap_or_else(|| panic!("no {name}")).1
    }

    fn port(&self) -> u16 {
        self.env("HTTPS_PROXY").trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap()
    }

    async fn connect(&self, target: &str, auth: &str) -> (TcpStream, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port())).await.unwrap();
        s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: {auth}\r\n\r\n").as_bytes()).await.unwrap();
        let head = read_head(&mut s).await.unwrap_or_default();
        (s, head)
    }

    /// TLS to the proxy as the command would, trusting what the command is told to trust.
    async fn tls(&self, target: &str, name: &str, alpn: &[&[u8]]) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let (s, head) = self.connect(target, &self.proxy.proxy_authorization()).await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let mut roots = rustls::RootCertStore::empty();
        use pki_types::pem::PemObject;
        for c in pki_types::CertificateDer::pem_file_iter(self.env("NODE_EXTRA_CA_CERTS")).unwrap() {
            roots.add(c.unwrap()).unwrap();
        }
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
        tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(pki_types::ServerName::try_from(name.to_string()).unwrap(), s).await
    }

    /// Send these bytes to the origin's host and read all that comes back.
    async fn send(&self, o: &Origin, raw: &str) -> String {
        let mut s = self.tls(&format!("localhost:{}", o.port), "localhost", &[]).await.unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut out = vec![];
        let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn get(&self, o: &Origin, path: &str, more: &str) -> String {
        self.send(o, &format!("GET {path} HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n{more}\r\n", o.port)).await
    }
}

fn status(answer: &str) -> &str {
    answer.split(' ').nth(1).unwrap_or(answer)
}

#[tokio::test]
async fn the_server_gets_the_value_and_the_command_does_not() {
    let o = origin_for("localhost").await;
    let c = command(vec![CredentialRule { env: Some("API_KEY".into()), ..rule(&o) }], NetworkAccess::None);
    let answer = c.get(&o, "/echo", "Authorization: Bearer stewpot-adds-made-up\r\n").await;
    assert_eq!(status(&answer), "200", "{answer}");
    let seen = o.seen().remove(0);
    assert!(seen.contains(&format!("authorization: Bearer {VALUE}\r\n")) && !seen.contains("stewpot-adds"), "{seen}");
    // The answer repeats the header, cut in the middle of the value.
    assert!(answer.contains(&format!("Bearer {}", "*".repeat(VALUE.len()))) && !answer.contains(VALUE), "{answer}");
    let env = format!("{:?}", c.proxy.proxy_env());
    assert!(env.contains("stewpot-adds-made-up") && !env.contains(VALUE), "{env}");
    assert_eq!(c.gate.uses.lock().unwrap()[0].path, "/echo");
}

#[tokio::test]
async fn the_query_is_not_in_the_record() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::None);
    assert_eq!(status(&c.get(&o, "/a?token=x", "").await), "200");
    assert!(o.seen()[0].starts_with("GET /a?token=x "));
    assert_eq!(c.gate.uses.lock().unwrap()[0].path, "/a");
}

/// A deny rule wins over everything, so also over a credential that the user lets a command use.
#[tokio::test]
async fn a_denied_host_gets_no_credential() {
    use stewpot_core::policy::HostPattern;
    let o = origin_for("localhost").await;
    for name in ["LocalHost.", "127.0.0.1", "::1"] {
        for network in [NetworkAccess::None, NetworkAccess::Any, NetworkAccess::Hosts(vec!["localhost".into()])] {
            let denied = |h: &str| stewpot_core::denied::Denied { paths: vec![], hosts: vec![HostPattern::Exact(h.into())], ..Default::default() };
            let c = command_denied(vec![rule(&o)], network, denied(name));
            let mut s = TcpStream::connect(("127.0.0.1", c.proxy.port())).await.unwrap();
            let head = format!("CONNECT localhost:{} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n", o.port, c.proxy.proxy_authorization());
            s.write_all(head.as_bytes()).await.unwrap();
            let mut got = String::new();
            s.read_to_string(&mut got).await.unwrap();
            assert!(got.starts_with("HTTP/1.1 403") && got.contains("on the deny list"), "{name}: {got}");
            assert!(o.seen().is_empty() && c.gate.uses.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn a_request_for_another_host_is_refused() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::Any);
    for hosts in ["Host: evil.test\r\n", "", "Host: localhost\r\nHost: evil.test\r\n", "Host: localhost:1\r\n", "Host: localhost@evil.test\r\n"] {
        let a = c.send(&o, &format!("GET /a HTTP/1.1\r\n{hosts}Connection: close\r\n\r\n")).await;
        assert!(["421", "400"].contains(&status(&a)), "{hosts:?}: {a}");
    }
    for target in ["https://evil.test/a", "http://localhost/a", "*"] {
        let a = c.get(&o, target, "").await;
        assert!(["421", "400"].contains(&status(&a)), "{target}: {a}");
    }
    assert!(o.seen().is_empty() && c.gate.uses.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_tls_name_is_the_host_of_the_connection() {
    let (o, second) = (origin_for("localhost").await, origin_for("localhost").await);
    // Both names have a certificate, so only the comparison tells them apart.
    let two = CredentialRule { id: "2".into(), hosts: vec![("other.test".into(), 443)], ..rule(&second) };
    let c = command(vec![rule(&o), two], NetworkAccess::None);
    let mut s = c.tls(&format!("localhost:{}", o.port), "other.test", &[]).await.expect("the certificate exists");
    let _ = s.write_all(format!("GET /a HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n\r\n", o.port).as_bytes()).await;
    let mut out = vec![];
    let _ = s.read_to_end(&mut out).await;
    assert!(out.is_empty() && o.seen().is_empty(), "{}", String::from_utf8_lossy(&out));
    // Without a name there is no certificate at all.
    assert!(c.tls(&format!("localhost:{}", o.port), "127.0.0.1", &[]).await.is_err());
}

#[tokio::test]
async fn a_second_request_cannot_hide_in_the_first() {
    let o = origin_for("localhost").await;
    let c = command(vec![CredentialRule { path: Some("/mine".into()), ..rule(&o) }], NetworkAccess::None);
    let h = format!("POST /mine HTTP/1.1\r\nHost: localhost:{}\r\n", o.port);
    let hidden = "GET /theirs HTTP/1.1\r\nHost: localhost\r\n\r\n";
    // Two lengths: refused.
    let a = c.send(&o, &format!("{h}Content-Length: 5\r\nContent-Length: 50\r\n\r\n0\r\n\r\n{hidden}")).await;
    assert_eq!(status(&a), "400", "{a}");
    assert!(o.seen().is_empty(), "{:?}", o.seen());
    // The HTTP library makes one length of two equal ones, and takes the chunks where there is a length
    // too, as RFC 9112 says. The server gets a new request with one meaning, and never the hidden one.
    for lengths in ["Content-Length: 5\r\nContent-Length: 5\r\n", "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n", "Transfer-Encoding: chunked\r\nContent-Length: 5\r\n"] {
        c.send(&o, &format!("{h}{lengths}\r\n0\r\n\r\n{hidden}")).await;
        let seen = std::mem::take(&mut *o.seen.lock().unwrap()).concat().to_ascii_lowercase();
        let framed = seen.matches("content-length").count() + seen.matches("transfer-encoding").count();
        assert!(!seen.contains("theirs") && framed == 1, "{lengths:?}: {seen}");
    }
    // One after the other on a connection: each is judged for itself.
    let a = c.send(&o, &format!("GET /mine HTTP/1.1\r\nHost: localhost:{0}\r\n\r\nGET /theirs HTTP/1.1\r\nHost: localhost:{0}\r\nConnection: close\r\n\r\n", o.port)).await;
    assert!(a.starts_with("HTTP/1.1 200") && a.contains("HTTP/1.1 403"), "{a}");
    assert_eq!(o.seen().len(), 1);
}

#[tokio::test]
async fn trailers_and_hop_headers_stay_behind() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::None);
    let a = c
        .send(&o, &format!(
            "POST /a HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close, x-hop, authorization\r\nX-Hop: 1\r\nX-HTTP-Method-Override: DELETE\r\nX-Original-URL: /b\r\nRange: bytes=0-3\r\nAccept-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\nX-Late: 1\r\n\r\n",
            o.port
        ))
        .await;
    assert_eq!(status(&a), "200", "{a}");
    let seen = o.seen().remove(0).to_ascii_lowercase();
    for gone in ["x-hop", "override", "x-original-url", "range:", "gzip", "x-late", "proxy-"] {
        assert!(!seen.contains(gone), "{gone}: {seen}");
    }
    assert!(seen.contains(VALUE) && seen.contains("hi"), "{seen}");
}

#[tokio::test]
async fn only_the_method_and_path_it_is_for() {
    let o = origin_for("localhost").await;
    let r = CredentialRule { methods: vec!["GET".into()], path: Some("/mine".into()), ..rule(&o) };
    let c = command(vec![r.clone()], NetworkAccess::None);
    for p in ["/theirs", "/mine/../theirs", "/mine/%2e%2e/theirs", "/mine%2f..%2ftheirs", "/minefield", "/mine/..;/theirs"] {
        let a = c.get(&o, p, "").await;
        assert_eq!(status(&a), "403", "{p}: {a}");
    }
    let post = format!("POST /mine HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n", o.port);
    assert_eq!(status(&c.send(&o, &post).await), "403");
    assert!(o.seen().is_empty());
    // Where the host is allowed anyway, such a request goes through as it is.
    let c = command(vec![r], NetworkAccess::Hosts(vec!["localhost".into()]));
    assert_eq!(status(&c.get(&o, "/theirs", "").await), "200");
    assert_eq!(status(&c.send(&o, &post).await), "200");
    assert!(o.seen().len() == 2 && !o.seen().concat().contains(VALUE));
    // Written so that it changes on the way, it is not sent at all.
    assert_eq!(status(&c.get(&o, "/theirs/../mine", "").await), "400");
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_its_copy_is_covered() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::None);
    let a = c.get(&o, "/redirect", "").await;
    assert!(a.starts_with("HTTP/1.1 302") && a.contains("https://127.0.0.1:1/?k=***"), "{a}");
    assert!(!a.contains(VALUE) && o.seen().len() == 1);
}

#[tokio::test]
async fn answers_that_cannot_be_checked_or_lead_around_the_proxy() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::None);
    assert_eq!(status(&c.get(&o, "/packed", "").await), "502");
    let a = c.get(&o, "/cookie", "").await.to_ascii_lowercase();
    assert!(a.starts_with("http/1.1 200") && !a.contains("set-cookie") && !a.contains("alt-svc"), "{a}");
}

#[tokio::test]
async fn a_refusal_sends_nothing() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::Any);
    c.gate.refuse.store(true, Ordering::SeqCst);
    assert_eq!(status(&c.get(&o, "/a", "").await), "403");
    assert!(o.seen().is_empty());
}

#[tokio::test]
async fn a_server_that_cannot_prove_its_name_gets_nothing() {
    // Unknown authority, and a trusted one for another name.
    let (unknown, wrong) = (origin_for("localhost").await, origin_for("other.test").await);
    for r in [CredentialRule { ca_pem: None, ..rule(&unknown) }, rule(&wrong)] {
        let o = if r.ca_pem.is_none() { &unknown } else { &wrong };
        let c = command(vec![r], NetworkAccess::None);
        assert_eq!(status(&c.get(o, "/a", "").await), "502");
        assert!(o.seen().is_empty());
    }
}

/// A name that leads inside the network, as with DNS rebinding: the address is checked at the
/// connection itself, not before.
#[tokio::test]
async fn a_name_that_leads_inside_the_network_is_refused() {
    let o = origin_for("localhost").await;
    let c = command(vec![CredentialRule { allow_internal: false, ..rule(&o) }], NetworkAccess::Any);
    assert_eq!(status(&c.get(&o, "/a", "").await), "502");
    assert!(o.seen().is_empty());
}

#[tokio::test]
async fn an_address_in_numbers_or_another_port_is_not_the_host() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::None);
    for t in [format!("127.0.0.1:{}", o.port), format!("[::1]:{}", o.port), "localhost:1".into(), "evil.test:443".into()] {
        let (_, head) = c.connect(&t, &c.proxy.proxy_authorization()).await;
        assert!(head.starts_with("HTTP/1.1 403"), "{t}: {head}");
    }
    assert!(o.seen().is_empty());
}

#[tokio::test]
async fn nothing_is_added_without_tls() {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let mut o = origin_for("localhost").await;
    o.port = l.local_addr().unwrap().port();
    let keep = seen.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            serve(s, keep.clone()).await;
        }
    });
    let c = command(vec![rule(&o)], NetworkAccess::Hosts(vec!["localhost".into()]));
    let mut s = TcpStream::connect(("127.0.0.1", c.port())).await.unwrap();
    s.write_all(format!("GET http://localhost:{0}/a HTTP/1.1\r\nHost: localhost:{0}\r\nProxy-Authorization: {1}\r\n\r\n", o.port, c.proxy.proxy_authorization()).as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert_eq!(status(&out), "200", "{out}");
    let seen = seen.lock().unwrap().concat();
    assert!(seen.starts_with("GET /a") && !seen.contains(VALUE), "{seen}");
}

#[tokio::test]
async fn each_command_has_a_proxy_and_an_authority_of_its_own() {
    let o = origin_for("localhost").await;
    let mut c = command(vec![rule(&o)], NetworkAccess::None);
    let other = command(vec![rule(&o)], NetworkAccess::None);
    let target = format!("localhost:{}", o.port);
    for auth in [other.proxy.proxy_authorization(), "Basic eDp5".into(), String::new()] {
        let (_, head) = c.connect(&target, &auth).await;
        assert!(head.starts_with("HTTP/1.1 407"), "{head}");
    }
    let own = |c: &Command| std::fs::read_to_string(c.env("NODE_EXTRA_CA_CERTS")).unwrap();
    assert_ne!(own(&c), own(&other));
    let folder = std::path::PathBuf::from(c.env("CURL_CA_BUNDLE")).parent().unwrap().to_path_buf();
    for f in std::fs::read_dir(&folder).unwrap() {
        let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
        assert!(!text.contains("PRIVATE KEY") && !text.contains(VALUE));
    }

    // When the command ends, so do its proxy and files.
    let port = c.port();
    c.access = None;
    let Command { proxy, .. } = c;
    drop(proxy);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err() && !folder.exists());
}

#[tokio::test]
async fn http2_and_other_protocols_are_not_spoken() {
    let o = origin_for("localhost").await;
    let c = command(vec![rule(&o)], NetworkAccess::Any);
    let target = format!("localhost:{}", o.port);
    assert!(c.tls(&target, "localhost", &[b"h2"]).await.is_err());
    let s = c.tls(&target, "localhost", &[b"h2", b"http/1.1"]).await.unwrap();
    assert_eq!(s.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    drop(s);
    assert_ne!(status(&c.send(&o, "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await), "200");
    assert_eq!(status(&c.get(&o, "/a", "Upgrade: websocket\r\n").await), "405");
    let a = c.send(&o, &format!("CONNECT evil.test:443 HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", o.port)).await;
    assert_ne!(status(&a), "200");
    assert!(o.seen().is_empty());
}

#[tokio::test]
async fn two_that_fit_alike_are_refused_and_the_more_exact_one_wins() {
    let o = origin_for("localhost").await;
    let same = CredentialRule { id: "2".into(), name: "second".into(), ..rule(&o) };
    let c = command(vec![rule(&o), same.clone()], NetworkAccess::None);
    assert_eq!(status(&c.get(&o, "/a", "").await), "409");
    assert!(o.seen().is_empty());
    let c = command(vec![rule(&o), CredentialRule { path: Some("/a".into()), header: "X-Key".into(), ..same }], NetworkAccess::None);
    assert_eq!(status(&c.get(&o, "/a/b", "").await), "200");
    let seen = o.seen().concat();
    assert!(seen.contains("x-key: ") && !seen.contains("authorization"), "{seen}");
}
