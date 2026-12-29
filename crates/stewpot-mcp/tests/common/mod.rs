//! Shared test helpers: the fake stdio server, a tool context and a mock HTTP server.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use stewpot_core::policy;
use stewpot_core::sandbox::{NetworkAccess, NoSandbox, ResourceLimits, SandboxProfile};
use stewpot_core::secrets::EnvSecrets;
use stewpot_core::tool::{PlanEnv, Tool, ToolContext, ToolError, ToolResult};
use stewpot_protocol::McpServerSpec;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

pub const FAKE: &str = env!("CARGO_BIN_EXE_stewpot-mcp-fake-server");

pub fn fake_spec(name: &str, args: &[&str]) -> McpServerSpec {
    McpServerSpec {
        name: name.into(),
        command: Some(FAKE.into()),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: BTreeMap::new(),
        url: None,
        cwd: None,
        headers: BTreeMap::new(),
        enabled_tools: vec![],
        trust: "untrusted".into(),
        instance: "shared".into(),
        skills: false,
        sandbox: None,
    }
}

pub fn http_spec(name: &str, url: &str) -> McpServerSpec {
    McpServerSpec { command: None, url: Some(url.into()), ..fake_spec(name, &[]) }
}

pub fn plan_env() -> PlanEnv {
    let tmp = std::env::temp_dir();
    PlanEnv { workspace: tmp.clone(), scratch: tmp.clone(), shared: Default::default(), home: tmp, project: None }
}

pub fn ctx() -> ToolContext {
    ToolContext {
        call_id: "call-1".into(),
        env: plan_env(),
        approved: policy::Action {
            call_id: "call-1".into(),
            tool: "mcp".into(),
            pipelines: vec![],
            reads: vec![],
            writes: vec![],
            hosts: vec![],
            mcp: None,
            effect: policy::Effect::Mutating,
        },
        sandbox: Arc::new(NoSandbox),
        profile: SandboxProfile {
            fixed: vec![],
            credentials: None,
            exceptions: vec![],
            refused: None,
            reached: None,
            read_roots: vec![],
            write_roots: vec![],
            deny_paths: vec![],
            denied: Default::default(),
            network: NetworkAccess::None,
            limits: ResourceLimits::default(),
        },
        cancel: CancellationToken::new(),
        output: None,
        secrets: Arc::new(EnvSecrets::new()),
        declared_secrets: vec![],
        env_allow: vec![],
        traceparent: None,
        ask: None,
        mask: None,
        shown: None,
        confined: None,
        opened: vec![],
    }
}

/// Call a tool with the time that a session gives a call of it.
#[allow(dead_code)]
pub async fn call(tool: &Arc<dyn Tool>, input: Value) -> Result<ToolResult, ToolError> {
    let mut c = ctx();
    c.profile.limits.wall = std::time::Duration::from_millis(tool.spec().capabilities.timeout_ms.unwrap());
    tool.run(input, c).await
}

pub fn find<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> &'a Arc<dyn Tool> {
    tools.iter().find(|t| t.spec().name == name).unwrap_or_else(|| panic!("no tool {name}"))
}

/// Run a wrapped tool and return its output text.
pub async fn run(tool: &Arc<dyn Tool>, input: Value) -> String {
    let r = call(tool, input).await.expect("tool run");
    assert!(!r.is_error, "unexpected error result: {}", r.output);
    r.output
}

/// The PID the fake server reports through its `stats` tool.
pub async fn pid_of(tools: &[Arc<dyn Tool>], server: &str) -> u64 {
    let out = run(find(tools, &format!("mcp.{server}.stats")), json!({})).await;
    let v: Value = serde_json::from_str(&out).expect("stats json");
    v["pid"].as_u64().expect("pid")
}

// ---------------------------------------------------------------------------
// Mock Streamable HTTP server.

#[derive(Clone, Copy, Debug, Default)]
pub struct HttpMode {
    /// Reply with text/event-stream instead of application/json.
    pub sse: bool,
    /// Support the 2026-07-28 discover; otherwise answer it with HTTP 400.
    pub stateless: bool,
    /// Assign an Mcp-Session-Id at initialize and require it afterwards.
    pub session: bool,
}

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

pub struct MockHttp {
    pub url: String,
    pub log: Arc<Mutex<Vec<Recorded>>>,
    /// Ends the server and every connection to it.
    pub server: tokio::task::AbortHandle,
}

impl MockHttp {
    pub fn requests(&self) -> Vec<Recorded> {
        self.log.lock().unwrap().clone()
    }
    pub fn rpc(&self, method: &str) -> Vec<Recorded> {
        self.requests().into_iter().filter(|r| r.body.get("method").and_then(Value::as_str) == Some(method)).collect()
    }
}

pub async fn mock_http(mode: HttpMode) -> MockHttp {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Arc<Mutex<Vec<Recorded>>> = Arc::default();
    let l2 = log.clone();
    let server = tokio::spawn(async move {
        let mut open = tokio::task::JoinSet::new();
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let log = l2.clone();
            open.spawn(async move {
                let _ = serve(sock, mode, log).await;
            });
        }
    })
    .abort_handle();
    MockHttp { url: format!("http://{addr}/mcp"), log, server }
}

async fn serve(mut sock: TcpStream, mode: HttpMode, log: Arc<Mutex<Vec<Recorded>>>) -> std::io::Result<()> {
    let mut buf = Vec::new();
    loop {
        // Read one request (head + body); keep-alive is supported.
        let head_end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            let mut chunk = [0u8; 4096];
            let n = sock.read(&mut chunk).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let mut lines = head.split("\r\n");
        let method = lines.next().unwrap_or("").split(' ').next().unwrap_or("").to_string();
        let headers: BTreeMap<String, String> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
        while buf.len() < head_end + 4 + len {
            let mut chunk = [0u8; 4096];
            let n = sock.read(&mut chunk).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let body_bytes: Vec<u8> = buf.drain(..head_end + 4 + len).skip(head_end + 4).collect();
        let body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
        log.lock().unwrap().push(Recorded { method: method.clone(), headers: headers.clone(), body: body.clone() });
        if body.pointer("/params/arguments/kind") == Some(&json!("slow")) {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        let (status, extra, ctype, payload) = handle(mode, &method, &headers, &body);
        let mut resp = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n", payload.len());
        if !ctype.is_empty() {
            resp.push_str(&format!("content-type: {ctype}\r\n"));
        }
        for (k, v) in extra {
            resp.push_str(&format!("{k}: {v}\r\n"));
        }
        resp.push_str("\r\n");
        resp.push_str(&payload);
        sock.write_all(resp.as_bytes()).await?;
        sock.flush().await?;
    }
}

type Reply = (&'static str, Vec<(&'static str, String)>, &'static str, String);

/// What a server of 2026-07-28 has to check on every request.
fn headers_match(headers: &BTreeMap<String, String>, body: &Value) -> bool {
    let meta = |k: &str| body.pointer("/params/_meta").and_then(|m| m.get(format!("io.modelcontextprotocol/{k}"))).cloned();
    let header = |k: &str| headers.get(k).map(|v| json!(v));
    let text = body.pointer("/params/arguments/text").cloned();
    let decoded = header("mcp-param-text").map(|v| if v == "=?base64?w6k=?=" { json!("é") } else { v });
    header("mcp-protocol-version") == Some(json!("2026-07-28"))
        && meta("protocolVersion") == Some(json!("2026-07-28"))
        && meta("clientCapabilities").is_some_and(|c| c["extensions"] == json!({"io.modelcontextprotocol/skills": {}, "io.modelcontextprotocol/tasks": {}}) && [Value::Null, json!({"form": {}, "url": {}})].contains(&c["elicitation"]))
        && header("mcp-method") == body.get("method").cloned()
        && header("mcp-name") == body.pointer("/params/name").cloned()
        && decoded == text
}

fn handle(mode: HttpMode, method: &str, headers: &BTreeMap<String, String>, body: &Value) -> Reply {
    let bad = |msg: &str| ("400 Bad Request", vec![], "text/plain", msg.to_string());
    if method == "DELETE" {
        return ("200 OK", vec![], "", String::new());
    }
    let id = body.get("id").cloned();
    let rpc = body.get("method").and_then(Value::as_str).unwrap_or("");
    if rpc.is_empty() {
        // A client response (to our ping inside an SSE stream).
        return ("202 Accepted", vec![], "", String::new());
    }
    let session_ok = !mode.session || headers.get("mcp-session-id").map(String::as_str) == Some("sess-123");
    let result = match rpc {
        "server/discover" => {
            if !mode.stateless {
                return bad("Bad Request: Server not initialized");
            }
            json!({"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}})
        }
        "initialize" => {
            if headers.contains_key("mcp-session-id") {
                return bad("initialize must not carry a session");
            }
            let r = json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock"}}});
            let extra = if mode.session { vec![("mcp-session-id", "sess-123".to_string())] } else { vec![] };
            return ("200 OK", extra, "application/json", r.to_string());
        }
        _ if id.is_none() => {
            return if session_ok { ("202 Accepted", vec![], "", String::new()) } else { bad("missing session") };
        }
        _ if !session_ok => return bad("missing session"),
        _ if mode.stateless && !headers_match(headers, body) => {
            let e = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32020, "message": "Header mismatch"}});
            return ("400 Bad Request", vec![], "application/json", e.to_string());
        }
        _ if headers.get("mcp-protocol-version").is_none() => return bad("missing MCP-Protocol-Version"),
        "tools/list" if mode.stateless => json!({"resultType": "complete", "ttlMs": 0, "cacheScope": "private", "tools": [
            {"name": "echo", "annotations": {"readOnlyHint": true}, "inputSchema": {"type": "object", "properties": {
                "text": {"type": "string", "x-mcp-header": "Text"}, "kind": {"type": "string"}}}},
            {"name": "broken", "inputSchema": {"type": "object", "properties": {"n": {"type": "number", "x-mcp-header": "N"}}}},
        ]}),
        "tools/call" if mode.stateless && body.pointer("/params/arguments/kind") == Some(&json!("later")) => {
            // Asks to come back twice, then answers.
            match body.pointer("/params/requestState").and_then(Value::as_str) {
                None => json!({"resultType": "input_required", "requestState": "one \u{1F600}"}),
                Some("one \u{1F600}") => json!({"resultType": "input_required", "requestState": "two"}),
                Some("two") => json!({"resultType": "complete", "content": [{"type": "text", "text": "at last"}]}),
                Some(_) => return bad("changed state"),
            }
        }
        "tools/call" if mode.stateless && body.pointer("/params/arguments/ask").is_some() => {
            // Asks whatever the test wants, round by round, then tells what it was sent.
            let ask = &body["params"]["arguments"]["ask"];
            let round: usize = body.pointer("/params/requestState").and_then(Value::as_str).and_then(|s| s.strip_prefix("round ")?.parse().ok()).unwrap_or(0);
            match ask.get(round) {
                Some(q) if q.get("inputRequests").is_some() => q.clone(),
                Some(q) if round == 0 || body.pointer("/params/inputResponses").is_some() => {
                    json!({"resultType": "input_required", "inputRequests": {"q": {"method": "elicitation/create", "params": q}}, "requestState": format!("round {}", round + 1)})
                }
                _ => json!({"resultType": "complete", "content": [{"type": "text", "text": format!("got {}", body["params"]["inputResponses"])}]}),
            }
        }
        "tools/call" if mode.stateless && body.pointer("/params/arguments/kind") == Some(&json!("task")) => json!({"resultType": "task", "taskId": "t1"}),
        "tools/list" => json!({"tools": [
            {"name": "echo", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}},
        ]}),
        "tools/call" => {
            let t = body.pointer("/params/arguments/text").and_then(Value::as_str).unwrap_or("");
            json!({"content": [{"type": "text", "text": format!("http:{t}")}]})
        }
        _ => {
            let r = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}});
            return ("200 OK", vec![], "application/json", r.to_string());
        }
    };
    let response = json!({"jsonrpc": "2.0", "id": id, "result": result});
    if mode.sse {
        // A comment, a notification, a server request, then the response with its
        // JSON split over two data lines.
        let text = response.to_string();
        let (a, b) = text.split_at(1);
        let stream = format!(
            ": keep-alive\n\nevent: message\ndata: {}\n\ndata: {}\n\nid: 7\ndata: {a}\ndata: {b}\n\n",
            json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": body.pointer("/params/_meta/progressToken"), "progress": 1, "message": "half way"}}),
            json!({"jsonrpc": "2.0", "id": "srv-ping", "method": "ping"}),
        );
        ("200 OK", vec![], "text/event-stream", stream)
    } else {
        ("200 OK", vec![], "application/json", response.to_string())
    }
}

pub async fn wait_for<F: Fn() -> bool>(what: &str, timeout: Duration, f: F) {
    let start = std::time::Instant::now();
    while !f() {
        if start.elapsed() > timeout {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
