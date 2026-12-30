//! Published artifacts over HTTP (CLD-43), on an address of their own.
//!
//! Pages here can be written by an agent, so nothing on this address is trusted: there is no
//! sign-in, no cookie and no API, and every answer is sandboxed by the browser. A page may run
//! its own scripts but has no origin, cannot reach the network and cannot be framed.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use stewpot_core::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_REQUEST: usize = 8 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CONNECTIONS: usize = 64;

const POLICY: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
                      img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; form-action 'none'; \
                      base-uri 'none'; frame-ancestors 'none'";

/// A bound listener for published artifacts.
pub struct ArtifactServer {
    listener: TcpListener,
    addr: SocketAddr,
    engine: Engine,
    /// The name of the address that visitors use.
    name: Option<String>,
}

impl ArtifactServer {
    /// Bind. Any address is allowed: only what the user published is served.
    pub async fn bind(engine: Engine, addr: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        Ok(ArtifactServer { addr: listener.local_addr()?, listener, engine, name: None })
    }

    /// Say at which address visitors come, such as that of a proxy.
    pub fn at(self, url: &str) -> Self {
        ArtifactServer { name: reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)), ..self }
    }

    /// Whether a visitor who names this host may see what there is. On this computer only, a page of the web can come
    /// here under a name of its own and read the list, which holds the links.
    fn lists_for(&self, host: &str) -> bool {
        let name = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(n, _)| n);
        !self.addr.ip().is_loopback()
            || name.eq_ignore_ascii_case("localhost")
            || name.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok()
            || self.name.as_ref().is_some_and(|n| n.eq_ignore_ascii_case(name))
    }

    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Answer visitors forever.
    pub async fn run(self) {
        let me = Arc::new(self);
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        loop {
            // Waiting here leaves further visitors in the system's queue.
            let Ok(slot) = slots.clone().acquire_owned().await else { return };
            let Ok((stream, _)) = me.listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let me = me.clone();
            tokio::spawn(async move {
                let _ = answer(stream, me).await;
                drop(slot);
            });
        }
    }
}

struct Reply {
    status: &'static str,
    media_type: String,
    /// Offered as a download under this name.
    download: Option<String>,
    body: Vec<u8>,
}

fn plain(status: &'static str, body: &str) -> Reply {
    Reply { status, media_type: "text/plain; charset=utf-8".into(), download: None, body: body.into() }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn reply(me: &ArtifactServer, method: &str, path: &str, host: &str) -> Reply {
    let engine = &me.engine;
    if !matches!(method, "GET" | "HEAD") {
        return plain("405 Method Not Allowed", "use GET");
    }
    let path = path.split('?').next().unwrap_or_default();
    if path == "/" && !me.lists_for(host) {
        return plain("404 Not Found", "not found: start the service with --artifacts-url to have a list at this address");
    }
    if path == "/" {
        let items: String = engine
            .public_artifacts()
            .iter()
            .map(|a| format!("<li><a href=\"{}\">{}</a> <small>{}</small></li>", escape(&a.path), escape(&a.title), escape(a.at.get(..10).unwrap_or_default())))
            .collect();
        let list = if items.is_empty() { "<p>Nothing is published here.</p>".to_string() } else { format!("<ul>{items}</ul>") };
        let page = format!(
            "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
             <title>Published</title><style>:root{{color-scheme:light dark}}body{{font:1rem/1.6 system-ui;max-width:40rem;margin:3rem auto;padding:0 1rem}}</style>\
             <h1>Published</h1>{list}</html>"
        );
        return Reply { status: "200 OK", media_type: "text/html; charset=utf-8".into(), download: None, body: page.into() };
    }
    let Some(a) = path.strip_prefix("/a/").filter(|l| l.len() <= 64).and_then(|l| engine.published_artifact(l)) else {
        return plain("404 Not Found", "not found");
    };
    let media_type = match a.media_type.as_str() {
        // Browsers offer Markdown as a download.
        "text/markdown" => "text/plain; charset=utf-8".to_string(),
        t if t.starts_with("text/") || t == "application/json" => format!("{t}; charset=utf-8"),
        t => t.to_string(),
    };
    // Browsers do not open PDFs inside the sandbox.
    let download = matches!(a.media_type.as_str(), "application/octet-stream" | "application/pdf").then(|| {
        let safe = |c: char| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' };
        a.name.chars().map(safe).collect()
    });
    Reply { status: "200 OK", media_type, download, body: a.bytes }
}

async fn request(stream: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut chunk = [0; 1024];
        let n = stream.read(&mut chunk).await?;
        if n == 0 || buf.len() + n > MAX_REQUEST {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

async fn answer(mut stream: TcpStream, me: Arc<ArtifactServer>) -> std::io::Result<()> {
    let Ok(Ok(Some(text))) = tokio::time::timeout(READ_TIMEOUT, request(&mut stream)).await else { return Ok(()) };
    let mut words = text.split(' ');
    let (method, path) = (words.next().unwrap_or("").to_string(), words.next().unwrap_or("").to_string());
    let host = text.lines().skip(1).find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host"))).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
    let head_only = method == "HEAD";
    let r = tokio::task::spawn_blocking(move || reply(&me, &method, &path, &host)).await.map_err(std::io::Error::other)?;
    let download = r.download.map(|n| format!("content-disposition: attachment; filename=\"{n}\"\r\n")).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {}\r\ncontent-type: {}\r\ncontent-length: {}\r\n{download}content-security-policy: {POLICY}\r\n\
         x-content-type-options: nosniff\r\nreferrer-policy: no-referrer\r\nx-robots-tag: noindex\r\n\
         permissions-policy: camera=(), microphone=(), geolocation=()\r\n\
         cross-origin-resource-policy: same-origin\r\ncache-control: no-store\r\nconnection: close\r\n\r\n",
        r.status,
        r.media_type,
        r.body.len()
    );
    let send = async {
        stream.write_all(head.as_bytes()).await?;
        if !head_only {
            stream.write_all(&r.body).await?;
        }
        stream.shutdown().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, send).await.unwrap_or(Ok(()))
}
