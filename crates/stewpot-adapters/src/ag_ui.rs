//! AG-UI adapter (ADP-6, ADP-7, ADP-8).
//!
//! [`AgUiMapper`] turns Stewpot events into AG-UI events; [`run_events`] drives one
//! run against an open session and yields AG-UI events; the HTTP endpoint
//! (`POST /ag-ui` by default) accepts a `RunAgentInput`-like body and answers with
//! the events as server-sent events.
//!
//! | Stewpot                     | AG-UI                                             |
//! |-----------------------------|---------------------------------------------------|
//! | run start                   | `RUN_STARTED`, `STATE_SNAPSHOT`                   |
//! | `model.delta`               | `TEXT_MESSAGE_START` (first) + `TEXT_MESSAGE_CONTENT` |
//! | `model.message`             | `TEXT_MESSAGE_END` (start/content first if nothing streamed) |
//! | `tool.requested`            | `TOOL_CALL_START`, `TOOL_CALL_ARGS`, `TOOL_CALL_END` |
//! | `tool.finished`             | `TOOL_CALL_RESULT`                                |
//! | `approval.requested`        | `CUSTOM` `stewpot.approval_requested` + `STATE_SNAPSHOT` with the pending approval |
//! | `approval.resolved`         | `CUSTOM` `stewpot.approval_resolved` + `STATE_SNAPSHOT` |
//! | `question.requested`        | `CUSTOM` `stewpot.question_requested`             |
//! | `file.changed`, `ui.block`, thinking, errors | `CUSTOM` events                  |
//! | `turn.finished`             | `RUN_FINISHED`, or `RUN_ERROR` when the turn failed |
//!
//! Approvals are interactive (ADP-8): the client answers a
//! `stewpot.approval_requested` event by posting
//! `{"sessionId", "requestId", "decision"}` to `<path>/approval` with a token that
//! holds `answer_approvals`. A client that cannot answer leaves the request to
//! time out, which the engine records as a rejection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use stewpot_auth::TokenInfo;
use stewpot_core::{ClientCtx, Engine};
use stewpot_protocol::{ErrorCode, Event, EventKind, Mode, RpcError, SessionId, SessionInfo, ToolOutcome, TurnSendResult};
use tokio::sync::mpsc;

use crate::common::{self, create_session, decision_str, fork_ctx, http_status, parse_decision, resume_named, resume_session, OpenSpec, FLAG_AG_UI};
use crate::http::{error_response, json_response, sse_frame, sse_response, HttpState, Resp};

/// The `@ag-ui/core` event schema version this mapping was written against (ADP-10).
pub const AG_UI_PROTOCOL_VERSION: &str = "0.0.37";

/// AG-UI event type names.
pub mod event_type {
    /// A run began.
    pub const RUN_STARTED: &str = "RUN_STARTED";
    /// A run ended normally.
    pub const RUN_FINISHED: &str = "RUN_FINISHED";
    /// A run failed.
    pub const RUN_ERROR: &str = "RUN_ERROR";
    /// An assistant message begins.
    pub const TEXT_MESSAGE_START: &str = "TEXT_MESSAGE_START";
    /// Assistant text.
    pub const TEXT_MESSAGE_CONTENT: &str = "TEXT_MESSAGE_CONTENT";
    /// An assistant message ends.
    pub const TEXT_MESSAGE_END: &str = "TEXT_MESSAGE_END";
    /// A tool call begins.
    pub const TOOL_CALL_START: &str = "TOOL_CALL_START";
    /// Tool call arguments (JSON text).
    pub const TOOL_CALL_ARGS: &str = "TOOL_CALL_ARGS";
    /// A tool call's arguments are complete.
    pub const TOOL_CALL_END: &str = "TOOL_CALL_END";
    /// A tool call's result.
    pub const TOOL_CALL_RESULT: &str = "TOOL_CALL_RESULT";
    /// The full shared state.
    pub const STATE_SNAPSHOT: &str = "STATE_SNAPSHOT";
    /// An application-defined event.
    pub const CUSTOM: &str = "CUSTOM";
}

/// Names of the `CUSTOM` events Stewpot sends.
pub mod custom {
    /// An approval is needed; value carries `sessionId`, `requestId`, `options`.
    pub const APPROVAL_REQUESTED: &str = "stewpot.approval_requested";
    /// An approval was answered or timed out.
    pub const APPROVAL_RESOLVED: &str = "stewpot.approval_resolved";
    /// The agent asks a question.
    pub const QUESTION_REQUESTED: &str = "stewpot.question_requested";
    /// A file changed; value carries `path` and a unified `diff`.
    pub const FILE_CHANGED: &str = "stewpot.file_changed";
    /// A language server reports errors in files that changed; value has the fields of `lsp.diagnostics` and a `text`.
    pub const LSP_DIAGNOSTICS: &str = "stewpot.lsp_diagnostics";
    /// The project's checks ended; value has the fields of `checks.finished` and a `text`.
    pub const CHECKS_FINISHED: &str = "stewpot.checks_finished";
    /// The commands that prepare a copy ended; value has the fields of `setup.finished` and a `text`.
    pub const SETUP_FINISHED: &str = "stewpot.setup_finished";
    /// Model reasoning text.
    pub const THINKING: &str = "stewpot.thinking";
    /// A non-fatal error.
    pub const ERROR: &str = "stewpot.error";
    /// A typed UI payload with its text fallback (ADP-7).
    pub const UI_BLOCK: &str = "stewpot.ui_block";
}

/// AG-UI adapter options.
#[derive(Clone, Debug)]
pub struct AgUiOptions {
    /// The operator enabled the adapter explicitly; otherwise the `adapters.ag_ui`
    /// flag must be on in each session's resolved flags.
    pub operator_enabled: bool,
    /// Path of the run endpoint. Approvals go to `<path>/approval`.
    pub path: String,
    /// Interrupt the turn when the client drops the event stream.
    pub interrupt_on_disconnect: bool,
}

impl Default for AgUiOptions {
    fn default() -> Self {
        AgUiOptions { operator_enabled: false, path: "/ag-ui".into(), interrupt_on_disconnect: true }
    }
}

/// Translates Stewpot events of one run into AG-UI events.
#[derive(Debug)]
pub struct AgUiMapper {
    thread_id: String,
    run_id: String,
    session_id: String,
    mode: Option<Mode>,
    open_message: Option<String>,
    streamed: bool,
    counter: u64,
    pending: Vec<Value>,
    last_error: Option<String>,
    finished: bool,
}

impl AgUiMapper {
    /// A mapper for run `run_id` of thread `thread_id`, backed by `session_id`.
    pub fn new(thread_id: &str, run_id: &str, session_id: &str) -> Self {
        AgUiMapper {
            thread_id: thread_id.into(),
            run_id: run_id.into(),
            session_id: session_id.into(),
            mode: None,
            open_message: None,
            streamed: false,
            counter: 0,
            pending: vec![],
            last_error: None,
            finished: false,
        }
    }

    /// Set the session mode shown in the state.
    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = Some(mode);
        self
    }

    /// True once `RUN_FINISHED` or `RUN_ERROR` was produced.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// `RUN_STARTED` and the initial `STATE_SNAPSHOT`.
    pub fn start(&self) -> Vec<Value> {
        vec![
            json!({"type": event_type::RUN_STARTED, "threadId": self.thread_id, "runId": self.run_id}),
            self.state_snapshot(),
        ]
    }

    /// The shared state: the session, its mode and pending approvals.
    pub fn state_snapshot(&self) -> Value {
        json!({
            "type": event_type::STATE_SNAPSHOT,
            "snapshot": {"stewpot": {"sessionId": self.session_id, "mode": self.mode, "pendingApprovals": self.pending}},
        })
    }

    fn next_id(&mut self, kind: &str) -> String {
        self.counter += 1;
        format!("{}-{kind}{}", self.run_id, self.counter)
    }

    fn close_message(&mut self, out: &mut Vec<Value>) {
        if let Some(id) = self.open_message.take() {
            out.push(json!({"type": event_type::TEXT_MESSAGE_END, "messageId": id}));
        }
    }

    fn text(&mut self, text: &str, out: &mut Vec<Value>) {
        if text.is_empty() {
            return;
        }
        let id = match &self.open_message {
            Some(id) => id.clone(),
            None => {
                let id = self.next_id("msg");
                out.push(json!({"type": event_type::TEXT_MESSAGE_START, "messageId": id, "role": "assistant"}));
                self.open_message = Some(id.clone());
                id
            }
        };
        out.push(json!({"type": event_type::TEXT_MESSAGE_CONTENT, "messageId": id, "delta": text}));
    }

    fn custom(name: &str, value: Value) -> Value {
        json!({"type": event_type::CUSTOM, "name": name, "value": value})
    }

    /// End the run with an error.
    pub fn run_error(&mut self, message: &str, code: Option<&str>) -> Vec<Value> {
        let mut out = vec![];
        self.close_message(&mut out);
        let mut e = json!({"type": event_type::RUN_ERROR, "message": message});
        if let Some(c) = code {
            e["code"] = json!(c);
        }
        out.push(e);
        self.finished = true;
        out
    }

    /// AG-UI events for one Stewpot event.
    pub fn map(&mut self, ev: &Event) -> Vec<Value> {
        let mut out = vec![];
        let call_id = ev.call_id.clone().unwrap_or_default();
        match &ev.kind {
            EventKind::ModelDelta { text, thinking: false } => {
                self.streamed |= !text.is_empty();
                self.text(text, &mut out);
            }
            EventKind::ModelDelta { text, thinking: true } if !text.is_empty() => {
                out.push(Self::custom(custom::THINKING, json!({"delta": text})));
            }
            EventKind::ModelMessage { message, .. } => {
                if !std::mem::take(&mut self.streamed) {
                    let text = message.text();
                    self.text(&text, &mut out);
                }
                self.close_message(&mut out);
            }
            EventKind::ToolRequested { tool, input, .. } => {
                self.close_message(&mut out);
                out.push(json!({"type": event_type::TOOL_CALL_START, "toolCallId": call_id, "toolCallName": tool}));
                out.push(json!({"type": event_type::TOOL_CALL_ARGS, "toolCallId": call_id, "delta": input.to_string()}));
                out.push(json!({"type": event_type::TOOL_CALL_END, "toolCallId": call_id}));
            }
            EventKind::ToolFinished { outcome, output, .. } => {
                let content = if *outcome == ToolOutcome::Ok || output.is_empty() {
                    output.clone()
                } else {
                    format!("[{}] {output}", serde_json::to_value(outcome).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default())
                };
                let id = self.next_id("tool");
                out.push(json!({
                    "type": event_type::TOOL_CALL_RESULT,
                    "messageId": id,
                    "toolCallId": call_id,
                    "content": content,
                    "role": "tool",
                }));
            }
            EventKind::ApprovalRequested { request_id, tool, summary, input, reason, timeout_ms, .. } => {
                let value = json!({
                    "sessionId": self.session_id,
                    "requestId": request_id,
                    "toolCallId": call_id,
                    "tool": tool,
                    "summary": summary,
                    "input": input,
                    "reason": reason,
                    "timeoutMs": timeout_ms,
                    "options": ["allow_once", "allow_session", "reject"],
                });
                self.pending.push(value.clone());
                out.push(Self::custom(custom::APPROVAL_REQUESTED, value));
                out.push(self.state_snapshot());
            }
            EventKind::ApprovalResolved { request_id, decision, timed_out, .. } => {
                self.pending.retain(|p| p.get("requestId").and_then(|r| r.as_str()) != Some(request_id.as_str()));
                out.push(Self::custom(
                    custom::APPROVAL_RESOLVED,
                    json!({"sessionId": self.session_id, "requestId": request_id, "decision": decision, "timedOut": timed_out}),
                ));
                out.push(self.state_snapshot());
            }
            EventKind::QuestionRequested { request_id, question, timeout_ms, server, fields, url, lead } => {
                out.push(Self::custom(
                    custom::QUESTION_REQUESTED,
                    json!({"sessionId": self.session_id, "requestId": request_id, "question": question, "server": server, "fields": fields, "url": url, "lead": lead, "timeoutMs": timeout_ms}),
                ));
            }
            EventKind::FileChanged { change } => {
                out.push(Self::custom(custom::FILE_CHANGED, json!({"toolCallId": call_id, "path": change.path, "diff": change.diff})));
            }
            EventKind::UiBlock { tool, format, payload, fallback_text } => {
                out.push(Self::custom(custom::UI_BLOCK, json!({"toolCallId": call_id, "tool": tool, "format": format, "payload": payload, "fallbackText": fallback_text})));
            }
            EventKind::ModeChanged { to, .. } => {
                self.mode = Some(*to);
                out.push(self.state_snapshot());
            }
            EventKind::LspDiagnostics { .. } => {
                let mut value = serde_json::to_value(&ev.kind).unwrap_or_default();
                value["text"] = json!(stewpot_protocol::lsp_shown(&ev.kind).map(|s| s.0));
                out.push(Self::custom(custom::LSP_DIAGNOSTICS, value));
            }
            EventKind::ChecksFinished { .. } => {
                let mut value = serde_json::to_value(&ev.kind).unwrap_or_default();
                value["text"] = json!(stewpot_protocol::checks_shown(&ev.kind).map(|s| s.0));
                out.push(Self::custom(custom::CHECKS_FINISHED, value));
            }
            EventKind::SetupFinished { .. } => {
                let mut value = serde_json::to_value(&ev.kind).unwrap_or_default();
                value["text"] = json!(stewpot_protocol::setup_shown(&ev.kind).map(|s| s.0));
                out.push(Self::custom(custom::SETUP_FINISHED, value));
            }
            EventKind::Error { code, message, retryable } => {
                self.last_error = Some(message.clone());
                out.push(Self::custom(custom::ERROR, json!({"code": code, "message": message, "retryable": retryable})));
            }
            EventKind::TurnFinished { reason, result, structured } => {
                self.close_message(&mut out);
                match reason.as_str() {
                    "end_turn" | "interrupted" => {
                        out.push(json!({
                            "type": event_type::RUN_FINISHED,
                            "threadId": self.thread_id,
                            "runId": self.run_id,
                            "result": {"reason": reason, "text": result, "structured": structured},
                        }));
                        self.finished = true;
                    }
                    other => {
                        let msg = self.last_error.clone().unwrap_or_else(|| format!("the turn ended: {other}"));
                        out.extend(self.run_error(&msg, Some(other)));
                    }
                }
            }
            _ => {}
        }
        out
    }
}

/// Run one turn on an open session and return its AG-UI events, ending with
/// `RUN_FINISHED` or `RUN_ERROR`. Dropping the receiver interrupts the turn when
/// `interrupt_on_disconnect` is set.
pub async fn run_events(
    engine: &Engine,
    ctx: &ClientCtx,
    session: &SessionInfo,
    text: &str,
    thread_id: &str,
    run_id: &str,
    interrupt_on_disconnect: bool,
) -> Result<mpsc::Receiver<Value>, RpcError> {
    let (wctx, mut wrx) = fork_ctx(ctx);
    if let Err(e) = common::subscribe(engine, &wctx, &session.session_id, session.last_seq + 1).await {
        engine.disconnect(&wctx.client_id);
        return Err(e);
    }
    let sent: Result<TurnSendResult, RpcError> =
        common::call(engine, &wctx, "turn/send", json!({"session_id": session.session_id, "text": text})).await;
    let turn = match sent {
        Ok(t) => t,
        Err(e) => {
            engine.disconnect(&wctx.client_id);
            return Err(e);
        }
    };
    let (tx, rx) = mpsc::channel(256);
    let mut mapper = AgUiMapper::new(thread_id, run_id, &session.session_id.0).with_mode(session.mode);
    let engine = engine.clone();
    let sid = session.session_id.clone();
    tokio::spawn(async move {
        let mut alive = true;
        for e in mapper.start() {
            alive &= tx.send(e).await.is_ok();
        }
        while alive {
            let Some(n) = wrx.recv().await else { break };
            let Some(ev) = common::decode_notification(&n) else { continue };
            if matches!(ev.kind, EventKind::SessionClosed {}) {
                for e in mapper.run_error("the session was closed", Some("session_closed")) {
                    let _ = tx.send(e).await;
                }
                break;
            }
            if ev.turn_id.as_deref() != Some(turn.turn_id.as_str()) {
                continue;
            }
            for e in mapper.map(&ev) {
                if tx.send(e).await.is_err() {
                    alive = false;
                    break;
                }
            }
            if mapper.is_finished() {
                break;
            }
        }
        if !alive && !mapper.is_finished() && interrupt_on_disconnect {
            let _ = engine.handle(&wctx, "turn/interrupt", json!({"session_id": sid})).await;
        }
        engine.disconnect(&wctx.client_id);
    });
    Ok(rx)
}

/// Thread IDs chosen by AG-UI clients, mapped to sessions per owner.
#[derive(Default)]
pub(crate) struct AgUiState {
    threads: Mutex<HashMap<(String, String), SessionId>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The text of the last user message of a `RunAgentInput`.
fn last_user_text(input: &Value) -> Option<String> {
    let msgs = input.get("messages")?.as_array()?;
    let m = msgs.iter().rev().find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))?;
    match m.get("content")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let t: Vec<&str> = parts
                .iter()
                .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect();
            Some(t.join("\n"))
        }
        _ => None,
    }
    .filter(|s| !s.trim().is_empty())
}

fn rpc_error_response(e: &RpcError) -> Resp {
    json_response(http_status(e), &json!({"error": e.message, "code": e.data.code}))
}

/// Open the session behind a thread: an existing session ID, a known thread, or a
/// new session.
async fn open_thread(st: &Arc<HttpState>, opts: &AgUiOptions, ctx: &ClientCtx, thread_id: &str) -> Result<SessionInfo, RpcError> {
    let engine = &st.engine;
    let key = (ctx.owner.clone(), thread_id.to_string());
    let known = lock(&st.ag_ui.threads).get(&key).cloned();
    if let Some(id) = known {
        return resume_session(engine, ctx, &id, FLAG_AG_UI, opts.operator_enabled).await;
    }
    // Clients make up thread IDs, usually UUIDs, which look like session IDs. So one that is
    // not a session is a new thread, unless an earlier process named a session after it.
    let as_session = SessionId(thread_id.to_string());
    if as_session.is_well_formed() {
        match resume_session(engine, ctx, &as_session, FLAG_AG_UI, opts.operator_enabled).await {
            Err(e) if e.kind() == ErrorCode::NotFound => {}
            other => return other,
        }
    }
    let name = format!("ag-ui:{thread_id}");
    match resume_named(engine, ctx, &name, FLAG_AG_UI, opts.operator_enabled).await {
        Err(e) if e.kind() == ErrorCode::NotFound => {}
        Err(e) => return Err(e),
        Ok(info) => {
            lock(&st.ag_ui.threads).insert(key, info.session_id.clone());
            return Ok(info);
        }
    }
    let ws = st
        .cfg
        .session
        .workspace
        .clone()
        .ok_or_else(|| RpcError::internal("the operator configured no workspace for AG-UI sessions"))?;
    let spec = OpenSpec {
        workspace: ws.display().to_string(),
        defaults: &st.cfg.session,
        flag: FLAG_AG_UI,
        operator_enabled: opts.operator_enabled,
        mcp_servers: vec![],
        name: Some(name),
        depth: 0,
    };
    let info = create_session(engine, ctx, spec).await?;
    lock(&st.ag_ui.threads).insert(key, info.session_id.clone());
    Ok(info)
}

/// `POST <path>`: run the agent and stream AG-UI events.
pub(crate) async fn handle_run(st: &Arc<HttpState>, token: &TokenInfo, body: &[u8]) -> Resp {
    let input: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error_response(400, "body is not JSON"),
    };
    let Some(text) = last_user_text(&input) else {
        return error_response(400, "RunAgentInput needs a user message with text");
    };
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty() && v.len() <= 256).map(String::from);
    let thread_id = s("threadId").unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let run_id = s("runId").unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let opts = st.cfg.ag_ui.clone().unwrap_or_default();
    let (ctx, _rx) = st.ctx(token);
    let info = match open_thread(st, &opts, &ctx, &thread_id).await {
        Ok(i) => i,
        Err(e) => return rpc_error_response(&e),
    };
    let mut events = match run_events(&st.engine, &ctx, &info, &text, &thread_id, &run_id, opts.interrupt_on_disconnect).await {
        Ok(rx) => rx,
        Err(e) => return rpc_error_response(&e),
    };
    let (tx, body_rx) = mpsc::channel(64);
    tokio::spawn(async move {
        while let Some(e) = events.recv().await {
            if tx.send(sse_frame(&e)).await.is_err() {
                break;
            }
        }
    });
    sse_response(body_rx, st.access(token))
}

/// `POST <path>/approval`: answer a pending approval.
pub(crate) async fn handle_approval(st: &Arc<HttpState>, token: &TokenInfo, body: &[u8]) -> Resp {
    let input: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return error_response(400, "body is not JSON"),
    };
    let (ctx, _rx) = st.ctx(token);
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).map(String::from);
    let session = match (s("sessionId"), s("threadId")) {
        (Some(id), _) => Some(SessionId(id)),
        (None, Some(t)) => lock(&st.ag_ui.threads).get(&(ctx.owner.clone(), t)).cloned(),
        _ => None,
    };
    let (Some(session), Some(request_id)) = (session, s("requestId")) else {
        return error_response(400, "give sessionId (or threadId) and requestId");
    };
    let Some(decision) = s("decision").as_deref().and_then(parse_decision) else {
        return error_response(400, "decision must be allow_once, allow_session or reject");
    };
    match st
        .engine
        .handle(&ctx, "approval/respond", json!({"session_id": session, "request_id": request_id, "decision": decision_str(decision)}))
        .await
    {
        Ok(_) => json_response(200, &json!({})),
        Err(e) => rpc_error_response(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_protocol::{Message, Provenance, StopReason};

    fn ev(kind: EventKind) -> Event {
        Event {
            epoch: 1,
            cause: None,
            session_id: SessionId("s".into()),
            seq: 1,
            ts: "t".into(),
            turn_id: Some("t1".into()),
            call_id: Some("c1".into()),
            provenance: Provenance::System,
            client_id: None,
            trace_id: None,
            span_id: None,
            ephemeral: false,
            hash: None,
            kind,
        }
    }

    fn types(v: &[Value]) -> Vec<&str> {
        v.iter().map(|e| e["type"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_setup_is_an_event() {
        use stewpot_protocol::{SetupOutcome, SetupResult};
        let out = AgUiMapper::new("th", "r1", "s").map(&ev(EventKind::SetupFinished { results: vec![SetupResult { name: "npm".into(), command: "npm ci".into(), outcome: SetupOutcome::Failed, duration_ms: 1000, exit_code: Some(1), output: "no such package".into(), note: None }], changed: vec![], changed_more: 0 }));
        let got = out.iter().find(|e| e["name"] == "stewpot.setup_finished").unwrap();
        assert!(got["value"]["text"].as_str().unwrap().contains("npm failed (1 s)") && got["value"]["results"][0]["output"] == "no such package", "{got}");
    }

    #[test]
    fn text_tool_and_finish_sequence() {
        let mut m = AgUiMapper::new("th", "r1", "s");
        let mut all = m.start();
        all.extend(m.map(&ev(EventKind::ModelDelta { text: "Hel".into(), thinking: false })));
        all.extend(m.map(&ev(EventKind::ModelDelta { text: "lo".into(), thinking: false })));
        all.extend(m.map(&ev(EventKind::ModelMessage { message: Message::assistant_text("Hello"), stop_reason: StopReason::ToolUse, model: "m".into() })));
        all.extend(m.map(&ev(EventKind::ToolRequested { tool: "core.read".into(), input: json!({"path": "a"}), client_side: false })));
        all.extend(m.map(&ev(EventKind::ToolFinished { tool: "core.read".into(), outcome: ToolOutcome::Ok, output: "x".into(), output_ref: None, task_id: None, duration_ms: 1, page: false })));
        all.extend(m.map(&ev(EventKind::ModelMessage { message: Message::assistant_text("done"), stop_reason: StopReason::EndTurn, model: "m".into() })));
        all.extend(m.map(&ev(EventKind::TurnFinished { reason: "end_turn".into(), result: Some("done".into()), structured: None })));
        assert_eq!(
            types(&all),
            vec![
                "RUN_STARTED", "STATE_SNAPSHOT", "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END", "TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END", "TOOL_CALL_RESULT",
                "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END", "RUN_FINISHED"
            ]
        );
        assert!(m.is_finished());
    }

    #[test]
    fn failed_turn_is_run_error() {
        let mut m = AgUiMapper::new("th", "r1", "s");
        m.map(&ev(EventKind::Error { code: stewpot_protocol::ErrorCode::Unavailable, message: "model down".into(), retryable: true }));
        let out = m.map(&ev(EventKind::TurnFinished { reason: "error".into(), result: None, structured: None }));
        assert_eq!(out.last().unwrap()["type"], "RUN_ERROR");
        assert_eq!(out.last().unwrap()["message"], "model down");
    }

    #[test]
    fn user_text_forms() {
        assert_eq!(last_user_text(&json!({"messages": [{"role": "user", "content": "hi"}]})), Some("hi".into()));
        assert_eq!(
            last_user_text(&json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "a"}]}, {"role": "assistant", "content": "b"}]})),
            Some("a".into())
        );
        assert_eq!(last_user_text(&json!({"messages": []})), None);
    }
}
