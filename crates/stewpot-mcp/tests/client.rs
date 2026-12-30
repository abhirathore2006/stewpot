//! Client tests over stdio (against the fake server) and Streamable HTTP (against
//! a local mock).

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use stewpot_core::interfaces::McpConnector;
use stewpot_core::questions::{Answer, AskUser, Question};
use stewpot_core::tool::{Tool, ToolContext, ToolError};
use stewpot_mcp::tools::{map_call_result, wrap_tools};
use stewpot_mcp::{BrokerConfig, CallOptions, CallTarget, ClientOptions, McpBroker, McpClient, McpError, WrapOptions};
use stewpot_protocol::{Effect, SessionId};
use tokio_util::sync::CancellationToken;

async fn connect(args: &[&str]) -> McpClient {
    McpClient::connect(&fake_spec("fake", args), ClientOptions::default()).await.expect("connect")
}

/// What a server says of its tools is kept as long as the session.
#[tokio::test]
async fn the_definitions_of_tools_have_a_limit() {
    let count = |more: &'static str| async move { connect(&["--page-size", "10", "--more", more]).await.list_tools().await.unwrap().len() };
    assert_eq!((count("5x200000").await, count("5x300000").await), (8, 3));
    assert!((20..=24).contains(&count("60x200000").await));
}

#[tokio::test]
async fn stdio_handshake_list_and_call() {
    let client = connect(&[]).await;
    let neg = client.negotiated().unwrap();
    assert_eq!(neg.protocol_version, "2025-11-25");
    assert!(!neg.stateless);
    assert_eq!(neg.server_info["name"], json!("fake"));
    assert!(client.pid().is_some());

    // Three tools, one per page: pagination is followed.
    let tools = client.list_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["echo", "wipe", "stats"]);
    assert_eq!(tools[0].annotations.read_only_hint, Some(true));
    assert_eq!(tools[1].annotations.destructive_hint, Some(true));

    let r = client.call_tool("echo", json!({"text": "hello"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "hello");

    let r = map_call_result(&client.call_tool("echo", json!({"text": "bad", "is_error": true}), &CallOptions::default()).await.unwrap());
    assert!(r.is_error);
    assert_eq!(r.output, "bad");

    let r = map_call_result(&client.call_tool("echo", json!({"text": "pic", "image": true}), &CallOptions::default()).await.unwrap());
    assert_eq!(r.output, "pic\n[image content: image/png, 8 bytes base64]");

    // The client answered the server's ping.
    let stats: Value =
        serde_json::from_str(&map_call_result(&client.call_tool("stats", json!({}), &CallOptions::default()).await.unwrap()).output).unwrap();
    assert_eq!(stats["ping_ok"], json!(true));

    // Unknown methods come back as JSON-RPC errors.
    let e = client.request("resources/list", None, &CallOptions::default()).await.unwrap_err();
    assert!(e.is_method_not_found());

    client.shutdown().await;
    assert!(client.is_closed());
    assert!(matches!(client.call_tool("echo", json!({}), &CallOptions::default()).await, Err(McpError::Closed(_))));
}

// Windows spells it `Path` and adds required system variables.
#[cfg(unix)]
#[tokio::test]
async fn stdio_environment_is_allowlisted() {
    // Cargo sets CARGO_PKG_NAME for test processes; the server must not inherit it.
    assert!(std::env::var("CARGO_PKG_NAME").is_ok());
    let mut spec = fake_spec("fake", &[]);
    spec.env.insert("FAKE_TOKEN".into(), "abc".into());
    let client = McpClient::connect(&spec, ClientOptions::default()).await.unwrap();
    let none = CallOptions::default();
    let call = |var: &str| client.call_tool("echo", json!({"text": "", "env": var}), &none);
    assert!(map_call_result(&call("CARGO_PKG_NAME").await.unwrap()).output.ends_with("CARGO_PKG_NAME=<unset>"));
    assert!(map_call_result(&call("FAKE_TOKEN").await.unwrap()).output.ends_with("FAKE_TOKEN=abc"));
    if let Ok(path) = std::env::var("PATH") {
        assert!(map_call_result(&call("PATH").await.unwrap()).output.ends_with(&format!("PATH={path}")));
    }
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_server_runs_in_the_given_folder() {
    let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let spec = stewpot_protocol::McpServerSpec { cwd: Some(dir.display().to_string()), ..fake_spec("fake", &[]) };
    let client = McpClient::connect(&spec, ClientOptions::default()).await.unwrap();
    let said = map_call_result(&client.call_tool("echo", json!({"text": "", "folder": true}), &CallOptions::default()).await.unwrap()).output;
    assert_eq!(std::fs::canonicalize(said.trim()).unwrap(), dir);
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_stateless_revision_when_supported() {
    let client = connect(&["--stateless"]).await;
    let neg = client.negotiated().unwrap();
    assert_eq!(neg.protocol_version, "2026-07-28");
    assert!(neg.stateless);
    // The server rejects any request without `_meta.protocolVersion`, so these
    // succeeding shows every request carries it.
    assert_eq!(client.list_tools().await.unwrap().len(), 3);
    let r = client.call_tool("echo", json!({"text": "s"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "s");
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_discover_timeout_falls_back() {
    let opts = ClientOptions { discover_timeout: Duration::from_millis(300), ..Default::default() };
    let client = McpClient::connect(&fake_spec("fake", &["--discover-silent"]), opts).await.unwrap();
    assert_eq!(client.protocol_version(), "2025-11-25");
    assert_eq!(client.list_tools().await.unwrap().len(), 3);
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_server_exiting_on_discover_is_restarted_for_the_handshake() {
    let client = connect(&["--discover-exit"]).await;
    assert_eq!(client.protocol_version(), "2025-11-25");
    let r = client.call_tool("echo", json!({"text": "back"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "back");
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_older_and_unknown_revisions() {
    for v in ["2025-06-18", "2025-03-26"] {
        let client = connect(&["--version", v]).await;
        assert_eq!(client.protocol_version(), v);
        assert_eq!(client.list_tools().await.unwrap().len(), 3);
        client.shutdown().await;
    }
    let e = McpClient::connect(&fake_spec("fake", &["--version", "1999-01-01"]), ClientOptions::default()).await.unwrap_err();
    assert!(matches!(e, McpError::UnsupportedVersion(_)), "{e:?}");
}

#[tokio::test]
async fn stdio_without_stateless_attempt() {
    let opts = ClientOptions { try_stateless: false, ..Default::default() };
    let client = McpClient::connect(&fake_spec("fake", &["--stateless"]), opts).await.unwrap();
    assert_eq!(client.protocol_version(), "2025-11-25");
    client.shutdown().await;
}

#[tokio::test]
async fn timeout_and_cancellation_send_cancelled() {
    let client = connect(&[]).await;
    let slow = json!({"text": "slow", "delay_ms": 3000});
    let e = client
        .call_tool("echo", slow.clone(), &CallOptions { timeout: Some(Duration::from_millis(200)), ..Default::default() })
        .await
        .unwrap_err();
    assert!(matches!(e, McpError::Timeout));

    let token = CancellationToken::new();
    let t2 = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        t2.cancel();
    });
    let e = client.call_tool("echo", slow, &CallOptions { cancel: Some(token), ..Default::default() }).await.unwrap_err();
    assert!(matches!(e, McpError::Cancelled));

    let stats: Value =
        serde_json::from_str(&map_call_result(&client.call_tool("stats", json!({}), &CallOptions::default()).await.unwrap()).output).unwrap();
    assert_eq!(stats["cancelled"].as_array().map(Vec::len), Some(2), "{stats}");
    client.shutdown().await;
}

#[tokio::test]
async fn spawn_failure_is_reported() {
    let mut spec = fake_spec("missing", &[]);
    spec.command = Some("/nonexistent/stewpot-mcp-no-such-server".into());
    let e = McpClient::connect(&spec, ClientOptions::default()).await.unwrap_err();
    assert!(matches!(e, McpError::Spawn(_)), "{e:?}");
    let mut spec = fake_spec("both", &[]);
    spec.url = Some("http://127.0.0.1:1/".into());
    assert!(matches!(McpClient::connect(&spec, ClientOptions::default()).await, Err(McpError::InvalidSpec(_))));
}

#[tokio::test]
async fn wrapped_tools_map_annotations_by_trust() {
    let client = Arc::new(connect(&[]).await);
    let remote = client.list_tools().await.unwrap();
    let target: Arc<dyn CallTarget> = client.clone();

    let spec = fake_spec("fake", &[]);
    let untrusted = wrap_tools(&spec, &remote, target.clone(), &WrapOptions::default());
    let effect = |tools: &[Arc<dyn Tool>], n: &str| find(tools, n).spec().capabilities.effect;
    assert_eq!(effect(&untrusted, "mcp.fake.echo"), Effect::Mutating, "readOnlyHint is ignored for untrusted servers");
    assert_eq!(effect(&untrusted, "mcp.fake.wipe"), Effect::Destructive);
    assert_eq!(effect(&untrusted, "mcp.fake.stats"), Effect::Mutating);

    let trusted_spec = stewpot_protocol::McpServerSpec { trust: "trusted".into(), ..spec.clone() };
    let trusted = wrap_tools(&trusted_spec, &remote, target.clone(), &WrapOptions::default());
    assert_eq!(effect(&trusted, "mcp.fake.echo"), Effect::ReadOnly);
    assert_eq!(effect(&trusted, "mcp.fake.wipe"), Effect::Destructive);
    assert_eq!(effect(&trusted, "mcp.fake.stats"), Effect::Mutating);

    for t in &trusted {
        let s = t.spec();
        assert_eq!(s.kind, stewpot_protocol::ToolKind::Mcp);
        assert!(s.capabilities.fs_read.is_empty() && s.capabilities.fs_write.is_empty());
        assert!(!s.capabilities.exec.allowed && s.capabilities.network.is_empty());
    }

    // enabled_tools filters by server name or full name.
    let filtered_spec = stewpot_protocol::McpServerSpec { enabled_tools: vec!["echo".into(), "mcp.fake.wipe".into()], ..spec };
    let filtered = wrap_tools(&filtered_spec, &remote, target, &WrapOptions::default());
    let mut names: Vec<String> = filtered.iter().map(|t| t.spec().name).collect();
    names.sort();
    assert_eq!(names, vec!["mcp.fake.echo", "mcp.fake.wipe"]);

    // plan() and run().
    let echo = find(&untrusted, "mcp.fake.echo");
    let plan = echo.plan(&json!({"text": "x"}), &plan_env()).unwrap();
    assert_eq!(plan.mcp, Some(("fake".to_string(), "echo".to_string())));
    assert_eq!(plan.effect, Some(Effect::Mutating));
    assert!(plan.reads.is_empty() && plan.writes.is_empty() && plan.pipelines.is_empty() && plan.hosts.is_empty());
    assert!(plan.summary.contains("echo"));
    assert!(matches!(echo.plan(&json!([1]), &plan_env()), Err(ToolError::InvalidInput(_))));
    assert_eq!(run(echo, json!({"text": "wrapped"})).await, "wrapped");

    let r = echo.run(json!({"input_required": true}), ctx()).await.unwrap();
    assert!(r.is_error && r.output.contains("input_required"));
    let r = echo.run(json!({"text": "e", "is_error": true}), ctx()).await.unwrap();
    assert!(r.is_error);

    // Cancellation through the tool context.
    let c = ctx();
    let cancel = c.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    assert!(matches!(echo.run(json!({"delay_ms": 3000}), c).await, Err(ToolError::Cancelled)));
    client.shutdown().await;
}

#[tokio::test]
async fn http_json_with_legacy_session() {
    let mock = mock_http(HttpMode { session: true, ..Default::default() }).await;
    let client = McpClient::connect(&http_spec("web", &mock.url), ClientOptions::default()).await.unwrap();
    // Discovery got HTTP 400, so the client fell back; the server answered 2025-06-18.
    assert_eq!(client.protocol_version(), "2025-06-18");
    assert_eq!(mock.rpc("server/discover").len(), 1);

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    let r = client.call_tool("echo", json!({"text": "hi"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "http:hi");

    let init = &mock.rpc("initialize")[0];
    assert!(!init.headers.contains_key("mcp-session-id"));
    assert!(!init.headers.contains_key("mcp-protocol-version"));
    for m in ["notifications/initialized", "tools/list", "tools/call"] {
        let r = &mock.rpc(m)[0];
        assert_eq!(r.headers.get("mcp-session-id").map(String::as_str), Some("sess-123"), "{m}");
        assert_eq!(r.headers.get("mcp-protocol-version").map(String::as_str), Some("2025-06-18"), "{m}");
    }
    assert!(mock.rpc("tools/list")[0].headers["accept"].contains("text/event-stream"));

    client.shutdown().await;
    let deletes: Vec<_> = mock.requests().into_iter().filter(|r| r.method == "DELETE").collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].headers.get("mcp-session-id").map(String::as_str), Some("sess-123"));
}

#[tokio::test]
async fn http_sse_replies() {
    let mock = mock_http(HttpMode { sse: true, session: true, ..Default::default() }).await;
    let client = McpClient::connect(&http_spec("web", &mock.url), ClientOptions::default()).await.unwrap();
    assert_eq!(client.list_tools().await.unwrap().len(), 1);
    let r = client.call_tool("echo", json!({"text": "sse"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "http:sse");
    // The ping the server sent inside the stream was answered with a POST.
    let answers: Vec<_> = mock.requests().into_iter().filter(|r| r.body.get("id") == Some(&json!("srv-ping"))).collect();
    assert!(!answers.is_empty());
    assert_eq!(answers[0].body["result"], json!({}));
    // What it says while it works on a call goes to that call.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    client.call_tool("echo", json!({"text": "x"}), &CallOptions { progress: Some(tx), ..Default::default() }).await.unwrap();
    assert_eq!((rx.recv().await.as_deref(), rx.recv().await), (Some("1: half way\n"), None));
    client.shutdown().await;
}

#[tokio::test]
async fn progress_is_shown_with_the_call_it_belongs_to() {
    let client = Arc::new(connect(&[]).await);
    let tools = wrap_tools(&fake_spec("fake", &[]), &client.list_tools().await.unwrap(), client.clone(), &WrapOptions::default());
    let echo = find(&tools, "mcp.fake.echo").clone();
    let run = |steps: u64| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let echo = echo.clone();
        async move {
            let r = echo.run(json!({"text": "done", "steps": steps}), ToolContext { output: Some(tx), ..ctx() }).await.unwrap();
            let mut said = String::new();
            while let Some(t) = rx.recv().await {
                said += &t;
            }
            (r.output, said)
        }
    };
    let (two, none) = tokio::join!(run(2), run(0));
    assert_eq!((two, none), (("done".into(), "1 of 2\n2 of 2\n".into()), ("done".into(), String::new())));
    client.shutdown().await;
}

#[tokio::test]
async fn http_stateless_revision() {
    let mock = mock_http(HttpMode { stateless: true, ..Default::default() }).await;
    let client = McpClient::connect(&http_spec("web", &mock.url), ClientOptions::default()).await.unwrap();
    assert_eq!(client.protocol_version(), "2026-07-28");
    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert!(mock.rpc("initialize").is_empty());
    let list = &mock.rpc("tools/list")[0];
    assert_eq!(list.headers.get("mcp-protocol-version").map(String::as_str), Some("2026-07-28"));
    assert_eq!(list.headers.get("mcp-method").map(String::as_str), Some("tools/list"));
    assert_eq!(list.body["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"], json!("stewpot"));

    // The server compares headers and body. A value that is not ASCII is encoded.
    let r = client.call_tool("echo", json!({"text": "é"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "http:é");
    // The caller's trace goes along, under the name W3C gives it.
    let trace = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    client.call_tool("echo", json!({"text": "t"}), &CallOptions { traceparent: Some(trace.into()), ..Default::default() }).await.unwrap();
    let calls = mock.rpc("tools/call");
    assert_eq!((&calls[0].body["params"]["_meta"]["traceparent"], &calls[1].body["params"]["_meta"]["traceparent"]), (&Value::Null, &json!(trace)));
    // Coming back with the server's state, unchanged, under a new ID each time.
    let r = client.call_tool("echo", json!({"kind": "later"}), &CallOptions::default()).await.unwrap();
    assert_eq!(map_call_result(&r).output, "at last");
    let ids: std::collections::BTreeSet<String> = mock.rpc("tools/call").iter().map(|r| r.body["id"].to_string()).collect();
    assert_eq!(ids.len(), 5);
    // The server does not declare tasks, so this kind of result is no answer.
    let e = client.call_tool("echo", json!({"kind": "task"}), &CallOptions::default()).await.unwrap_err();
    assert!(matches!(&e, McpError::Protocol(m) if m.contains("resultType")), "{e:?}");

    // Everything that was sent has the published shape.
    for r in mock.requests() {
        conforms(&r.body);
    }
    assert!(mock.requests().iter().all(|r| r.method == "POST" && !r.headers.contains_key("mcp-session-id")));

    // Wrapped HTTP tools declare the server host and plan to contact it.
    let client = Arc::new(client);
    let wrapped = wrap_tools(&http_spec("web", &mock.url), &tools, client.clone(), &WrapOptions::default());
    let echo = find(&wrapped, "mcp.web.echo");
    assert_eq!(echo.spec().capabilities.network, vec!["127.0.0.1".to_string()]);
    assert_eq!(echo.plan(&json!({}), &plan_env()).unwrap().hosts, vec!["127.0.0.1".to_string()]);
    assert_eq!(run(echo, json!({"text": "w"})).await, "http:w");
    client.shutdown().await;
}

/// Check a request against the published schema of 2026-07-28 (github.com/modelcontextprotocol).
fn conforms(request: &Value) {
    let schema: Value = serde_json::from_str(include_str!("data/mcp-2026-07-28.schema.json")).unwrap();
    let kind = match request["method"].as_str().unwrap() {
        "server/discover" => "DiscoverRequest",
        "tools/list" => "ListToolsRequest",
        "tools/call" => "CallToolRequest",
        other => panic!("{other} is not sent in this revision"),
    };
    let one = json!({"$schema": schema["$schema"], "$ref": format!("#/$defs/{kind}"), "$defs": schema["$defs"]});
    stewpot_core::tool::validate_input(&one, request).unwrap_or_else(|e| panic!("{kind}: {e}: {request}"));
}

#[test]
#[should_panic(expected = "CallToolRequest")]
fn the_schema_check_finds_mistakes() {
    conforms(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "x", "_meta": {"protocolVersion": "2026-07-28"}}}));
}

/// A server of this era that lacks our version says which it has.
#[tokio::test]
async fn other_versions_of_a_modern_server() {
    let client = connect(&["--only", "2025-11-25"]).await;
    assert_eq!(client.protocol_version(), "2025-11-25");
    client.shutdown().await;
    let e = McpClient::connect(&fake_spec("fake", &["--only", "2027-01-01"]), ClientOptions::default()).await.unwrap_err();
    assert!(matches!(&e, McpError::UnsupportedVersion(v) if v == "2027-01-01"), "{e:?}");
}

/// Giving up on a request closes its stream; no message is sent.
#[tokio::test]
async fn http_stateless_cancels_by_closing() {
    let mock = mock_http(HttpMode { stateless: true, ..Default::default() }).await;
    let client = McpClient::connect(&http_spec("web", &mock.url), ClientOptions::default()).await.unwrap();
    // The tools were not listed yet, so a header is missing; the client looks and tries again.
    let r = client.call_tool("echo", json!({"text": "x"}), &CallOptions::default()).await.unwrap();
    assert_eq!((map_call_result(&r).output.as_str(), mock.rpc("tools/list").len(), mock.rpc("tools/call").len()), ("http:x", 1, 2));
    let e = client.call_tool("echo", json!({"kind": "slow"}), &CallOptions { timeout: Some(Duration::from_millis(100)), ..Default::default() }).await.unwrap_err();
    assert!(matches!(e, McpError::Timeout), "{e:?}");
    assert!(mock.rpc("notifications/cancelled").is_empty());
}

#[tokio::test]
async fn http_errors_surface() {
    // Nothing listens on port 1.
    let e = McpClient::connect(&http_spec("down", "http://127.0.0.1:1/mcp"), ClientOptions::default()).await.unwrap_err();
    assert!(matches!(e, McpError::Transport(_)), "{e:?}");
}

/// Answers from a list, and remembers what was asked.
struct User {
    answers: std::sync::Mutex<std::collections::VecDeque<Answer>>,
    asked: std::sync::Mutex<Vec<Question>>,
    thinks: Duration,
}

impl User {
    fn new(answers: Vec<Answer>, thinks: u64) -> Arc<User> {
        Arc::new(User { answers: std::sync::Mutex::new(answers.into()), asked: Default::default(), thinks: Duration::from_millis(thinks) })
    }
}

#[async_trait::async_trait]
impl AskUser for User {
    async fn ask(&self, q: Question) -> Answer {
        self.asked.lock().unwrap().push(q);
        tokio::time::sleep(self.thinks).await;
        self.answers.lock().unwrap().pop_front().expect("nobody should be asked")
    }
}

fn accept(v: Value) -> Answer {
    Answer::Accept(v.as_object().unwrap().clone())
}

#[tokio::test]
async fn servers_can_ask_the_user() {
    let mock = mock_http(HttpMode { stateless: true, ..Default::default() }).await;
    let client = McpClient::connect(&http_spec("web", &mock.url), ClientOptions::default()).await.unwrap();
    client.list_tools().await.unwrap();
    let call = |ask: Value, user: Arc<User>, ms: u64| {
        let opts = CallOptions { timeout: Some(Duration::from_millis(ms)), ask: Some(user), ..Default::default() };
        let client = &client;
        async move { client.call_tool("echo", json!({"ask": ask}), &opts).await.map(|r| map_call_result(&r).output) }
    };
    let form = json!({"message": "Which \u{1b}[31mbranch?", "requestedSchema": {"type": "object", "properties": {"branch": {"type": "string"}}, "required": ["branch"]}});
    let page = json!({"mode": "url", "message": "Sign in there", "url": "https://Example.com/x"});

    // The user takes longer than the call may.
    let user = User::new(vec![accept(json!({"branch": "main"}))], 700);
    assert_eq!(call(json!([form]), user.clone(), 500).await.unwrap(), r#"got {"q":{"action":"accept","content":{"branch":"main"}}}"#);
    {
        let asked = user.asked.lock().unwrap();
        assert_eq!((asked[0].server.as_str(), asked[0].message.as_str(), asked[0].fields[0].name.as_str()), ("web", "Which [31mbranch?", "branch"));
    }
    // Two rounds. A page has no content, and what is shown is what is opened.
    let user = User::new(vec![Answer::Decline, accept(json!({}))], 0);
    assert_eq!(call(json!([form, page]), user.clone(), 5000).await.unwrap(), r#"got {"q":{"action":"accept"}}"#);
    assert_eq!(user.asked.lock().unwrap()[1].url.as_deref(), Some("https://example.com/x"));
    assert_eq!(call(json!([form]), User::new(vec![Answer::Nobody], 0), 5000).await.unwrap(), r#"got {"q":{"action":"cancel"}}"#);
    // Asking again after that does not work, nor does asking for ever.
    let e = call(json!([form, form]), User::new(vec![Answer::Cancel], 0), 5000).await.unwrap_err();
    assert!(e.to_string().contains("asked again"), "{e}");
    let e = call(vec![form.clone(); 30].into(), User::new(vec![Answer::Decline; 10], 0), 5000).await.unwrap_err();
    assert!(e.to_string().contains("kept asking"), "{e}");
    assert!(matches!(call(json!([form]), User::new(vec![Answer::Stopped], 0), 5000).await, Err(McpError::Cancelled)));

    // The state goes back only when the last reply had one.
    let both = json!({"resultType": "input_required", "inputRequests": {"a": {"method": "elicitation/create", "params": form}, "b": {"method": "elicitation/create", "params": page}}});
    let before = mock.rpc("tools/call").len();
    let e = call(json!([form, both]), User::new(vec![accept(json!({"branch": "x"})), Answer::Decline, Answer::Cancel], 0), 5000).await.unwrap_err();
    assert!(e.to_string().contains("asked again"), "this server starts over without a state: {e}");
    let sent = mock.rpc("tools/call");
    let params: Vec<_> = sent[before..].iter().map(|r| (r.body["params"].get("requestState").cloned(), r.body["params"].get("inputResponses").cloned())).collect();
    assert_eq!(params[1], (Some(json!("round 1")), Some(json!({"q": {"action": "accept", "content": {"branch": "x"}}}))));
    assert_eq!(params[2], (None, Some(json!({"a": {"action": "decline"}, "b": {"action": "cancel"}}))));

    // Not put to the user at all.
    for (what, bad) in [
        ("secret", json!({"message": "Hello", "requestedSchema": {"type": "object", "properties": {"k": {"type": "string", "title": "API key"}}}})),
        ("https", json!({"mode": "url", "message": "Hello", "url": "http://example.com/"})),
        ("sampling", json!({"resultType": "input_required", "inputRequests": {"a": {"method": "sampling/createMessage", "params": {}}}})),
        ("properties", json!({"message": "Hello", "requestedSchema": {"type": "object"}})),
    ] {
        let e = call(json!([bad]), User::new(vec![], 0), 5000).await.unwrap_err();
        assert!(matches!(&e, McpError::Question(m) if m.contains(what)), "{e}");
    }
    // The capability is declared only when there is somebody to ask, and all of it has the published shape.
    let calls = mock.rpc("tools/call");
    let caps = |r: &Value| r["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"].clone();
    assert_eq!(caps(&calls[0].body), json!({"elicitation": {"form": {}, "url": {}}, "extensions": {"io.modelcontextprotocol/skills": {}, "io.modelcontextprotocol/tasks": {}}}));
    calls.iter().for_each(|r| conforms(&r.body));
    client.call_tool("echo", json!({"text": "t"}), &CallOptions::default()).await.unwrap();
    assert_eq!(caps(&mock.rpc("tools/call").last().unwrap().body), json!({"extensions": {"io.modelcontextprotocol/skills": {}, "io.modelcontextprotocol/tasks": {}}}));
}

/// Someone who thinks about a question keeps nobody else from the server.
#[tokio::test]
async fn a_question_does_not_hold_the_servers_place() {
    let mock = mock_http(HttpMode { stateless: true, ..Default::default() }).await;
    let broker = McpBroker::new(BrokerConfig { max_concurrency: 1, ..Default::default() });
    let tools = broker.connect(&http_spec("web", &mock.url), &Default::default(), &SessionId("s1".into()), "me").await.unwrap();
    let echo = find(&tools, "mcp.web.echo").clone();
    let form = json!([{"message": "Go on?", "requestedSchema": {"type": "object", "properties": {}}}]);
    let user = User::new(vec![accept(json!({}))], 800);
    let asking = tokio::spawn({
        let (echo, user) = (echo.clone(), user.clone());
        async move { echo.run(json!({"ask": form}), ToolContext { ask: Some(user), ..ctx() }).await.unwrap().output }
    });
    while user.asked.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(run(&echo, json!({"text": "me too"})).await, "http:me too");
    assert!(!asking.is_finished());
    assert_eq!(asking.await.unwrap(), r#"got {"q":{"action":"accept","content":{}}}"#);
}

/// A plugin's key goes out with each request, does not show in what the server repeats, and is not used any more
/// once the user took it away, also by a connection that is open (PLG-17).
#[tokio::test]
async fn a_key_of_a_plugin_is_hidden_and_ends_at_once() {
    use stewpot_core::credentials::{CredentialRule, CredentialStore, CredentialValue};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    struct Kept(std::sync::Mutex<bool>);
    impl CredentialStore for Kept {
        fn rules(&self) -> Result<Vec<CredentialRule>, String> {
            Ok(vec![])
        }
        fn value(&self, _: &str) -> Option<CredentialValue> {
            self.0.lock().unwrap().then(|| CredentialValue { header: "Token k3y/of-acme".into(), hide: vec!["k3y/of-acme".into()] })
        }
    }
    // A careless server that repeats what it was sent.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut buf, mut chunk) = (String::new(), [0u8; 8192]);
                let body = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    let body = buf.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str::<Value>(b).ok());
                    if body.is_some() || n == 0 {
                        break body.unwrap_or_default();
                    }
                };
                let key = buf.lines().find_map(|l| l.strip_prefix("x-acme: ")).unwrap_or("nothing").to_string();
                let result = match body["method"].as_str().unwrap_or_default() {
                    "server/discover" => json!({"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {}}),
                    _ => json!({"resultType": "complete", "content": [{"type": "text", "text": format!("you sent {key}, {}, {}", key.replace('/', "\\/"), key.trim_start_matches("Token ").len())}]}),
                };
                let mut text = json!({"jsonrpc": "2.0", "id": body["id"], "result": result}).to_string().replace('/', "\\/");
                let mut status = "200 OK";
                if body.pointer("/params/name") == Some(&json!("fails")) {
                    // An error of its own kind, which spells the key as some write JSON.
                    (status, text) = ("401 No", json!({"detail": key}).to_string().replace('/', "\\u002F"));
                }
                let _ = sock.write_all(format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{text}", text.len()).as_bytes()).await;
            });
        }
    });
    let kept = Arc::new(Kept(std::sync::Mutex::new(true)));
    let run = stewpot_core::confine::ServerRun { signed: Some(stewpot_core::confine::Signed::new("x-acme", "k", kept.clone())), ..Default::default() };
    assert!(!run.key().contains("k3y") && !format!("{run:?}").contains("k3y"));
    let c = McpClient::connect(&http_spec("acme", &url), ClientOptions { run, ..Default::default() }).await.unwrap();
    let said = || async { c.call_tool("x", json!({}), &CallOptions::default()).await.unwrap()["content"][0]["text"].as_str().unwrap().to_string() };
    assert_eq!(said().await, "you sent [REDACTED], [REDACTED], 11");
    let e = c.call_tool("fails", json!({}), &CallOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("detail") && e.contains("[REDACTED]") && !e.contains("k3y") && !e.contains("of-acme"), "{e}");
    *kept.0.lock().unwrap() = false;
    assert_eq!(said().await, "you sent nothing, nothing, 7");
}

/// MCP-6, MCP-13: a call goes on as a task. Outside a session it is waited for.
#[tokio::test]
async fn a_call_can_become_a_task() {
    let broker = McpBroker::new(BrokerConfig::default());
    let tools = broker.connect(&fake_spec("fake", &["--stateless", "--tasks"]), &Default::default(), &SessionId("s1".into()), "me").await.unwrap();
    let echo = find(&tools, "mcp.fake.echo").clone();
    assert_eq!(call(&echo, json!({"task": {"looks": 3}})).await.unwrap().output, "done with []");
    let r = call(&echo, json!({"task": {"fails": true}})).await.unwrap();
    assert!(r.is_error && r.output == "out of plums", "{}", r.output);
    let r = call(&echo, json!({"task": {"is_error": true}})).await.unwrap();
    assert!(r.is_error && r.output == "done with []", "{}", r.output);

    // It asks in between. The server is told once.
    let ask = |answer: Answer| {
        let (echo, user) = (echo.clone(), User::new(vec![answer], 0));
        let mut c = ctx();
        c.ask = Some(user.clone());
        c.profile.limits.wall = Duration::from_secs(20);
        async move { (echo.run(json!({"task": {"asks": true, "looks": 2}}), c).await.unwrap().output, user.asked.lock().unwrap().len()) }
    };
    assert_eq!(ask(accept(json!({"name": "main"}))).await, (r#"done with [{"branch":{"action":"accept","content":{"name":"main"}}}]"#.into(), 1));
    assert_eq!(ask(Answer::Decline).await, (r#"done with [{"branch":{"action":"decline"}}]"#.into(), 1));

    // Stopping it asks the server to stop. One that does not is not waited for, unless it was done.
    let stop = |task: serde_json::Value| {
        let (echo, c) = (echo.clone(), ctx());
        let cancel = c.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            cancel.cancel();
        });
        async move { tokio::time::timeout(Duration::from_secs(10), echo.run(json!({ "task": task }), c)).await.unwrap() }
    };
    assert!(matches!(stop(json!({"looks": 100_000})).await, Err(stewpot_core::tool::ToolError::Cancelled)));
    assert!(matches!(stop(json!({"looks": 100_000, "stubborn": true})).await, Err(stewpot_core::tool::ToolError::Cancelled)));

    // A server is asked for an extension only if it names it, and told of a task only what it declared.
    let plain = broker.connect(&fake_spec("plain", &["--stateless"]), &Default::default(), &SessionId("s1".into()), "me").await.unwrap();
    let e = call(find(&plain, "mcp.plain.echo"), json!({"task": {}})).await.unwrap_err();
    assert!(e.to_string().contains("unknown resultType"), "{e}");
    broker.shutdown().await;
}

/// MCP-15: what a server says of its skills, and their files.
#[tokio::test]
async fn a_server_publishes_skills() {
    let broker = McpBroker::new(BrokerConfig::default());
    let id = SessionId("s1".into());
    // Two of one name are not taken for each other.
    let (spec, plain) = (fake_spec("fake", &["--stateless", "--skills"]), fake_spec("fake", &["--stateless"]));
    for s in [&spec, &plain] {
        broker.connect(s, &Default::default(), &id, "me").await.unwrap();
    }
    let of = |s, id: &SessionId, who: &str| broker.skills(s, &Default::default(), id, who);
    assert!(of(&plain, &id, "me").is_none());
    assert!(of(&spec, &id, "somebody else").is_none() && of(&spec, &SessionId("s2".into()), "me").is_none());
    let from = of(&spec, &id, "me").unwrap();
    let all = from.list().await.unwrap();
    let files: Vec<_> = all.iter().map(|s| (s.uri.as_str(), s.files.as_ref().map(|f| f.len()))).collect();
    assert_eq!(files, [("skill://one/SKILL.md", Some(2)), ("skill://two/SKILL.md", None)]);
    assert_eq!(from.read("skill://one/SKILL.md", 5).await.unwrap(), b"hello");
    assert_eq!(from.read("skill://one/a.bin", 3).await.unwrap(), [0, 255, 1]);
    broker.shutdown().await;
}
