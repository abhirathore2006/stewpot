//! Health checks for process managers and load balancers.
//!
//! A tiny HTTP listener with two paths and no authentication. It answers with a status code
//! and one word, and nothing about sessions, owners or configuration.
//!
//! - `GET /healthz`: 200 while the process can reach its store, otherwise 503.
//! - `GET /readyz`: the same, but also 503 once the engine is stopping.

use std::net::SocketAddr;
use std::time::Duration;

use stewpot_core::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_REQUEST: usize = 8 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 32;

/// A bound health listener.
pub struct HealthServer {
    listener: TcpListener,
    addr: SocketAddr,
    engine: Engine,
}

impl HealthServer {
    /// Bind. Any address is allowed: the answers carry nothing private.
    pub async fn bind(engine: Engine, addr: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        Ok(HealthServer { addr: listener.local_addr()?, listener, engine })
    }

    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Answer checks forever.
    pub async fn run(self) {
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        loop {
            let Ok((stream, _)) = self.listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
            let engine = self.engine.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(TIMEOUT, answer(stream, &engine)).await;
                drop(slot);
            });
        }
    }
}

async fn answer(mut stream: TcpStream, engine: &Engine) -> std::io::Result<()> {
    let mut buf = Vec::new();
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut chunk = [0; 1024];
        let n = stream.read(&mut chunk).await?;
        if n == 0 || buf.len() + n > MAX_REQUEST {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut words = text.split(' ');
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let (status, body) = match (method, path) {
        ("GET" | "HEAD", "/healthz" | "/readyz") => {
            if path == "/readyz" && engine.is_stopping() {
                ("503 Service Unavailable", "stopping")
            } else if !engine.store_ok().await {
                ("503 Service Unavailable", "store unavailable")
            } else {
                ("200 OK", "ok")
            }
        }
        (_, "/healthz" | "/readyz") => ("405 Method Not Allowed", "use GET"),
        _ => ("404 Not Found", "not found"),
    };
    let shown = if method == "HEAD" { "" } else { body };
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(format!("{head}{shown}").as_bytes()).await?;
    stream.shutdown().await
}
