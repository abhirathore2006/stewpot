//! A tiny HTTP/1.1 mock server for provider tests. It serves canned responses in
//! order, one per connection, writing the body in separate chunks so the client
//! sees arbitrary split points. No real network is used.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use stewpot_core::provider::{DeltaSink, StreamDelta};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// One canned response.
pub struct MockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub chunks: Vec<Vec<u8>>,
}

impl MockResponse {
    /// A 200 SSE response whose body is written in the given chunks.
    pub fn sse(chunks: Vec<String>) -> Self {
        let chunks = chunks.into_iter().map(String::into_bytes).collect();
        MockResponse { status: 200, headers: vec![("content-type".into(), "text/event-stream".into())], chunks }
    }

    /// An SSE body split into pieces of `n` bytes, so lines, events and even
    /// UTF-8 characters break in the middle.
    pub fn sse_split(body: &str, n: usize) -> Self {
        let chunks = body.as_bytes().chunks(n).map(<[u8]>::to_vec).collect();
        MockResponse { status: 200, headers: vec![("content-type".into(), "text/event-stream".into())], chunks }
    }

    /// A JSON error response.
    pub fn error(status: u16, body: &str) -> Self {
        MockResponse { status, headers: vec![("content-type".into(), "application/json".into())], chunks: vec![body.as_bytes().to_vec()] }
    }

    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

/// A received request.
#[derive(Clone, Debug)]
pub struct Captured {
    pub request_line: String,
    pub headers: Vec<(String, String)>,
    pub body: serde_json::Value,
}

impl Captured {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub struct MockServer {
    pub url: String,
    pub captured: Arc<Mutex<Vec<Captured>>>,
}

impl MockServer {
    pub async fn start(responses: Vec<MockResponse>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let cap = captured.clone();
        tokio::spawn(async move {
            for resp in responses {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let req = read_request(&mut sock).await;
                cap.lock().unwrap().push(req);
                let mut head = format!("HTTP/1.1 {} Mock\r\nconnection: close\r\n", resp.status);
                for (k, v) in &resp.headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = sock.write_all(head.as_bytes()).await;
                for c in &resp.chunks {
                    let _ = sock.write_all(c).await;
                    let _ = sock.flush().await;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                let _ = sock.shutdown().await;
            }
        });
        MockServer { url: format!("http://{addr}"), captured }
    }

    pub fn requests(&self) -> Vec<Captured> {
        self.captured.lock().unwrap().clone()
    }
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Captured {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    let len: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end.min(buf.len())..].to_vec();
    while body.len() < len {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    let body = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    Captured { request_line, headers, body }
}

/// Build an SSE body from `(event, data)` pairs. `None` events are data-only.
pub fn sse_body(events: &[(Option<&str>, serde_json::Value)]) -> String {
    let mut s = String::new();
    for (ev, data) in events {
        if let Some(e) = ev {
            s.push_str(&format!("event: {e}\n"));
        }
        s.push_str(&format!("data: {data}\n\n"));
    }
    s
}

/// A delta sink and its receiver.
pub fn sink() -> (DeltaSink, mpsc::UnboundedReceiver<StreamDelta>) {
    mpsc::unbounded_channel()
}

/// Everything received so far.
pub fn drain(rx: &mut mpsc::UnboundedReceiver<StreamDelta>) -> Vec<StreamDelta> {
    let mut v = Vec::new();
    while let Ok(d) = rx.try_recv() {
        v.push(d);
    }
    v
}

pub fn request(model: &str) -> stewpot_core::provider::ModelRequest {
    stewpot_core::provider::ModelRequest {
        model: model.into(),
        system: "You are a test.".into(),
        messages: vec![stewpot_protocol::Message::user_text("hello")],
        tools: vec![stewpot_core::provider::ToolDef {
            name: "core__read".into(),
            description: "Read a file".into(),
            input_schema: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }],
        max_tokens: 1024,
        temperature: None,
        thinking_budget: None,
    }
}
