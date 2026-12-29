//! JSON-RPC framing, request matching and event routing, against a scripted fake
//! core on an in-memory pipe.

use std::time::Duration;

use serde_json::{json, Value};
use stewpot::protocol::{ApprovalDecision, CapabilityDecl, ErrorCode, EventKind, SessionCreateParams, SessionId};
use stewpot::{Client, ClientTool, ToolOutput, Error};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};

const SID: &str = "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

/// The core's end of the pipe.
struct FakeCore {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    out: WriteHalf<DuplexStream>,
}

impl FakeCore {
    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("client sent nothing")
            .unwrap()
            .expect("client closed the pipe");
        serde_json::from_str(&line).expect("client sent valid JSON")
    }

    async fn expect(&mut self, method: &str) -> Value {
        let req = self.recv().await;
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["method"], method, "unexpected request {req}");
        req
    }

    async fn send(&mut self, v: Value) {
        self.out.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        self.out.flush().await.unwrap();
    }

    async fn reply(&mut self, req: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": req["id"], "result": result})).await;
    }

    async fn event(&mut self, subscription: &str, event: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": "event", "params": {"subscription": subscription, "event": event}}))
            .await;
    }

    async fn handshake(&mut self) {
        let req = self.expect("initialize").await;
        assert_eq!(req["params"]["protocol_version"], stewpot::PROTOCOL_VERSION);
        assert_eq!(req["params"]["client"]["name"], "stewpot-rust");
        self.reply(
            &req,
            json!({
                "protocol_version": stewpot::PROTOCOL_VERSION,
                "server": {"name": "stewpot", "version": "0.0.0", "channel": "nightly"},
                "scopes": ["administer"], "flags": [], "methods": ["session/create"], "client_id": "c1"
            }),
        )
        .await;
    }

    async fn create_session(&mut self) {
        let req = self.expect("session/create").await;
        self.reply(&req, session_info()).await;
    }
}

fn session_info() -> Value {
    json!({"session_id": SID, "workspace": "/ws", "mode": "manual", "model": "fake", "state": "idle",
           "created_at": "2026-12-24T00:00:00.000Z", "last_seq": 1})
}

fn ev(seq: u64, turn: Option<&str>, kind: Value) -> Value {
    let mut v = json!({"session_id": SID, "seq": seq, "ts": "2026-12-24T00:00:00.000Z", "provenance": "system"});
    if let Some(t) = turn {
        v["turn_id"] = json!(t);
    }
    v.as_object_mut().unwrap().extend(kind.as_object().unwrap().clone());
    v
}

/// Start a client and a fake core; the core has already answered `initialize`.
async fn pair() -> (Client, FakeCore) {
    let (a, b) = tokio::io::duplex(1 << 16);
    let (cr, cw) = tokio::io::split(a);
    let (sr, sw) = tokio::io::split(b);
    let mut core = FakeCore { lines: BufReader::new(sr).lines(), out: sw };
    let (client, ()) = tokio::join!(Client::connect_stream(cr, cw), core.handshake());
    (client.unwrap(), core)
}

#[tokio::test]
async fn initialize_result_is_kept() {
    let (client, _core) = pair().await;
    assert_eq!(client.initialize_result().client_id, "c1");
}

#[tokio::test]
async fn concurrent_requests_match_out_of_order_responses() {
    let (client, mut core) = pair().await;
    let server = async {
        let a = core.recv().await;
        let b = core.recv().await;
        assert_ne!(a["id"], b["id"]);
        // Answer in reverse order, echoing the method.
        core.reply(&b, json!({"echo": b["method"]})).await;
        core.reply(&a, json!({"echo": a["method"]})).await;
    };
    let (ra, rb, ()) = tokio::join!(client.request("x/first", json!({})), client.request("x/second", json!({})), server);
    assert_eq!(ra.unwrap()["echo"], "x/first");
    assert_eq!(rb.unwrap()["echo"], "x/second");
}

#[tokio::test]
async fn error_responses_decode_into_rpc_errors() {
    let (client, mut core) = pair().await;
    let server = async {
        let req = core.recv().await;
        core.send(json!({"jsonrpc": "2.0", "id": req["id"], "error": {
            "code": -32029, "message": "slow down",
            "data": {"code": "rate_limited", "retryable": true, "retry_after_ms": 50}}}))
        .await;
        let req = core.recv().await;
        core.send(json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32003, "message": "no"}})).await;
    };
    let calls = async {
        let e1 = client.request("a/b", json!({})).await.unwrap_err();
        let e2 = client.request("a/c", json!({})).await.unwrap_err();
        (e1, e2)
    };
    let ((e1, e2), ()) = tokio::join!(calls, server);
    match &e1 {
        Error::Rpc(r) => {
            assert_eq!(r.message, "slow down");
            assert_eq!(r.data.retry_after_ms, Some(50));
        }
        other => panic!("expected Rpc, got {other:?}"),
    }
    assert_eq!(e1.code(), Some(ErrorCode::RateLimited));
    assert!(e1.retryable());
    assert_eq!(e2.code(), Some(ErrorCode::Forbidden));
    assert!(!e2.retryable());
}

#[tokio::test]
async fn closed_connection_fails_pending_calls() {
    let (client, mut core) = pair().await;
    let server = async move {
        let _ = core.recv().await;
        drop(core); // hang up without answering
    };
    let (r, ()) = tokio::join!(client.request("a/b", json!({})), server);
    assert!(matches!(r, Err(Error::Closed)), "{r:?}");
    assert!(matches!(client.request("a/c", json!({})).await, Err(Error::Closed)));
}

#[tokio::test]
async fn events_are_routed_buffered_and_unknown_types_skipped() {
    let (client, mut core) = pair().await;
    let sid = SessionId(SID.into());
    let server = async {
        let req = core.expect("events/subscribe").await;
        assert_eq!(req["params"]["session_id"], SID);
        assert_eq!(req["params"]["from_seq"], 1);
        // Events sent before the subscribe answer must be buffered, not lost.
        core.event("sub-1", ev(1, None, json!({"type": "session.closed"}))).await;
        core.event("sub-2", ev(9, None, json!({"type": "input.added", "text": "other"}))).await;
        core.event("sub-1", ev(2, None, json!({"type": "from.the.future", "x": 1}))).await;
        core.reply(&req, json!({"subscription": "sub-1"})).await;
        core.event("sub-1", ev(3, Some("t1"), json!({"type": "input.added", "text": "hi"}))).await;
        let req = core.expect("events/subscribe").await;
        core.reply(&req, json!({"subscription": "sub-2"})).await;
    };
    let client_side = async {
        let mut s1 = client.subscribe(&sid, 1).await.unwrap();
        assert_eq!(s1.subscription(), "sub-1");
        let e = s1.recv().await.unwrap();
        assert_eq!((e.seq, matches!(e.kind, EventKind::SessionClosed {})), (1, true));
        let e = s1.recv().await.unwrap(); // seq 2 had an unknown type and is skipped
        assert_eq!(e.seq, 3);
        assert_eq!(e.turn_id.as_deref(), Some("t1"));
        let mut s2 = client.subscribe(&sid, 1).await.unwrap();
        let e = s2.recv().await.unwrap();
        assert!(matches!(e.kind, EventKind::InputAdded { ref text, .. } if text == "other"));
    };
    tokio::join!(server, client_side);
}

#[tokio::test]
async fn run_folds_deltas_and_waits_for_turn_finished() {
    let (client, mut core) = pair().await;
    let server = async {
        core.create_session().await;
        let req = core.expect("events/subscribe").await;
        assert_eq!(req["params"]["from_seq"], 2);
        core.reply(&req, json!({"subscription": "s"})).await;
        let req = core.expect("turn/send").await;
        assert_eq!(req["params"]["text"], "hello");
        assert_eq!(req["params"]["attachments"], json!([{"name": "a.png", "data": "AQL/"}]));
        assert_eq!(req["params"]["output_schema"]["type"], "object");
        core.reply(&req, json!({"turn_id": "t1"})).await;
        // An event of an older turn is ignored.
        core.event("s", ev(2, Some("t0"), json!({"type": "turn.finished", "reason": "end_turn"}))).await;
        core.event("s", ev(3, Some("t1"), json!({"type": "turn.started", "text": "hello"}))).await;
        core.event("s", ev(3, Some("t1"), json!({"type": "model.delta", "text": "Hi "}))).await;
        core.event("s", ev(3, Some("t1"), json!({"type": "model.delta", "text": "...", "thinking": true}))).await;
        core.event("s", ev(3, Some("t1"), json!({"type": "model.delta", "text": "there"}))).await;
        core.event(
            "s",
            ev(4, Some("t1"), json!({"type": "model.message", "message": {"role": "assistant", "content": []},
                                    "stop_reason": "end_turn", "model": "fake"})),
        )
        .await;
        core.event(
            "s",
            ev(5, Some("t1"), json!({"type": "turn.finished", "reason": "end_turn", "result": "Hi there",
                                    "structured": {"ok": true}})),
        )
        .await;
    };
    let client_side = async {
        let session = client
            .create_session(SessionCreateParams { workspace: "/ws".into(), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(session.id().0, SID);
        session.run_with("hello", vec![stewpot::attachment("a.png", &[1, 2, 255])], Some(json!({"type": "object"}))).await.unwrap()
    };
    let ((), out) = tokio::join!(server, client_side);
    assert_eq!(out.turn_id, "t1");
    assert_eq!(out.reason, "end_turn");
    assert_eq!(out.result.as_deref(), Some("Hi there"));
    assert_eq!(out.structured, Some(json!({"ok": true})));
    assert_eq!(out.messages, vec!["Hi there".to_string()]);
    assert_eq!(out.events.len(), 6);
}

#[tokio::test]
async fn approvals_are_answered_by_the_handler() {
    let (client, core) = pair().await;
    core_and_client(client, core, |session| async move {
        session.on_approval(|e| match &e.kind {
            EventKind::ApprovalRequested { tool, .. } if tool == "core.read" => ApprovalDecision::AllowOnce,
            _ => ApprovalDecision::Reject,
        })
        .await
        .unwrap();
        session
    }, |mut core| async move {
        let req = core.expect("events/subscribe").await;
        core.reply(&req, json!({"subscription": "a"})).await;
        for (seq, rid, tool) in [(2, "r1", "core.read"), (3, "r2", "core.shell"), (4, "r1", "core.read")] {
            core.event("a", ev(seq, Some("t1"), json!({"type": "approval.requested", "request_id": rid, "tool": tool,
                "summary": "s", "input": {}, "reason": "manual mode", "timeout_ms": 1000}))).await;
        }
        let r1 = core.expect("approval/respond").await;
        assert_eq!((r1["params"]["request_id"].as_str(), r1["params"]["decision"].as_str()), (Some("r1"), Some("allow_once")));
        core.reply(&r1, json!({})).await;
        let r2 = core.expect("approval/respond").await;
        assert_eq!((r2["params"]["request_id"].as_str(), r2["params"]["decision"].as_str()), (Some("r2"), Some("reject")));
        assert_eq!(r2["params"]["session_id"], SID);
        core.reply(&r2, Value::Null).await;
        // The repeated r1 request is not answered twice.
        assert!(tokio::time::timeout(Duration::from_millis(200), core.lines.next_line()).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn client_side_tools_are_registered_and_called_back() {
    let (client, core) = pair().await;
    core_and_client(client, core, |session| async move {
        let tool = ClientTool::new(
            "app.lookup",
            "Look a key up",
            json!({"type": "object", "properties": {"key": {"type": "string"}}}),
            CapabilityDecl::read_only(),
            |input: Value| async move {
                match input["key"].as_str() {
                    Some(k) => Ok(ToolOutput::from(format!("value of {k}")).blocks(vec![stewpot_protocol::PanelBlock::Heading { text: k.into() }])),
                    None => Err("missing key".to_string()),
                }
            },
        );
        session.register_tool(tool).await.unwrap();
        session
    }, |mut core| async move {
        let req = core.expect("events/subscribe").await;
        core.reply(&req, json!({"subscription": "t"})).await;
        let reg = core.expect("tool/register").await;
        assert_eq!(reg["params"]["spec"]["name"], "app.lookup");
        assert_eq!(reg["params"]["spec"]["kind"], "client");
        assert_eq!(reg["params"]["spec"]["capabilities"]["effect"], "read_only");
        core.reply(&reg, json!({})).await;
        // Not client-side, or another tool: ignored.
        let mut e = ev(2, Some("t1"), json!({"type": "tool.requested", "tool": "app.lookup", "input": {"key": "x"}}));
        e["call_id"] = json!("c0");
        core.event("t", e).await;
        let mut e = ev(2, Some("t1"), json!({"type": "tool.requested", "tool": "app.other", "input": {}, "client_side": true}));
        e["call_id"] = json!("c9");
        core.event("t", e).await;
        let mut e = ev(3, Some("t1"), json!({"type": "tool.requested", "tool": "app.lookup", "input": {"key": "k"}, "client_side": true}));
        e["call_id"] = json!("c1");
        core.event("t", e).await;
        let res = core.expect("tool/result").await;
        assert_eq!(res["params"]["call_id"], "c1");
        assert_eq!(res["params"]["output"], "value of k");
        assert_eq!(res["params"]["ui"], json!([{"format": "stewpot.blocks", "payload": {"blocks": [{"type": "heading", "text": "k"}]}}]));
        assert_eq!(res["params"]["is_error"], false);
        core.reply(&res, json!({})).await;
        let mut e = ev(4, Some("t1"), json!({"type": "tool.requested", "tool": "app.lookup", "input": {}, "client_side": true}));
        e["call_id"] = json!("c2");
        core.event("t", e).await;
        let res = core.expect("tool/result").await;
        assert_eq!(res["params"]["call_id"], "c2");
        assert_eq!(res["params"]["output"], "missing key");
        assert_eq!(res["params"]["is_error"], true);
        core.reply(&res, json!({})).await;
    })
    .await;
}

/// Create a session, run `setup` on the client side and `script` on the core
/// side concurrently, keeping the session alive until the script ends.
async fn core_and_client<S, SF, C, CF>(client: Client, mut core: FakeCore, setup: S, script: C)
where
    S: FnOnce(stewpot::Session) -> SF,
    SF: std::future::Future<Output = stewpot::Session>,
    C: FnOnce(FakeCore) -> CF,
    CF: std::future::Future<Output = ()>,
{
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let client_side = async {
        let session = client
            .create_session(SessionCreateParams { workspace: "/ws".into(), ..Default::default() })
            .await
            .unwrap();
        let session = setup(session).await;
        let _ = rx.await;
        drop(session);
    };
    let server = async move {
        core.create_session().await;
        script(core).await;
        let _ = tx.send(());
    };
    tokio::join!(client_side, server);
}
