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
}

impl ArtifactServer {
    /// Bind. Any address is allowed: only what the user published is served.
    pub async fn bind(engine: Engine, addr: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        Ok(ArtifactServer { addr: listener.local_addr()?, listener, engine })
    }

    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Answer visitors forever.
    pub async fn run(self) {
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        loop {
            // Waiting here leaves further visitors in the system's queue.
            let Ok(slot) = slots.clone().acquire_owned().await else { return };
            let Ok((stream, _)) = self.listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let engine = self.engine.clone();
            tokio::spawn(async move {
                let _ = answer(stream, engine).await;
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

fn reply(engine: &Engine, method: &str, path: &str) -> Reply {
    if !matches!(method, "GET" | "HEAD") {
        return plain("405 Method Not Allowed", "use GET");
    }
    let path = path.split('?').next().unwrap_or_default();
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

async fn answer(mut stream: TcpStream, engine: Engine) -> std::io::Result<()> {
    let Ok(Ok(Some(text))) = tokio::time::timeout(READ_TIMEOUT, request(&mut stream)).await else { return Ok(()) };
    let mut words = text.split(' ');
    let (method, path) = (words.next().unwrap_or("").to_string(), words.next().unwrap_or("").to_string());
    let head_only = method == "HEAD";
    let r = tokio::task::spawn_blocking(move || reply(&engine, &method, &path)).await.map_err(std::io::Error::other)?;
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
