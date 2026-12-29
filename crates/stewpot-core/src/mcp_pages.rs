//! Pages that MCP servers bring for the results of their tools (MCP Apps). A client shows one in a frame that has no
//! origin of ours and no network. What it wants done are calls to tools of its own server, and those go the way of
//! every call: the rules, the hooks, the user's answer, the log.

use std::sync::Arc;

use serde_json::{json, Value};
use stewpot_protocol::{Event, EventKind, McpPageCallParams, McpPageCallResult, McpPageParams, McpPageResult, RpcError, ToolOutcome};

use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::session::{lock, Session};
use crate::tool::{OfServer, Tool};

/// The cause of calls that a page made.
pub(crate) const CAUSE: &str = "mcp_page";
/// Calls of pages of one session at the same time.
pub(crate) const MAX_CALLS: usize = 4;
/// Largest arguments of one.
const MAX_ARGUMENTS: usize = 256 * 1024;
/// Largest result kept as data.
const MAX_DATA: usize = 1024 * 1024;
const FOLDER: &str = ".pages";

const FLAG: &str = "mcp.pages";

fn on(s: &Session) -> bool {
    stewpot_protocol::flags::is_on(&s.flags, FLAG)
}

/// Whether the results of this tool come with a page.
pub(crate) fn has_page(s: &Session, tool: &str) -> bool {
    on(s) && lock(&s.live).tools.get(tool).is_some_and(|t| t.of_server().is_some_and(|o| o.page.is_some()))
}

/// Call IDs are from the model.
fn file(call_id: &str) -> String {
    format!("{}.json", crate::ids::sha256_hex(call_id.as_bytes()))
}

/// Keep for the page of a call what it was made with, after hooks and guardrails, and what it gave as data. Without room
/// that is not kept, and the page gets the text alone.
pub(crate) fn keep(s: &Session, call_id: &str, input: &Value, data: Option<Value>) {
    let mut kept = json!({"arguments": input, "data": data});
    s.mask.at(stewpot_protocol::MaskPlace::Stored).json(&mut kept);
    let bytes = kept.to_string();
    if bytes.len() <= MAX_DATA {
        s.pad.store(FOLDER, &file(call_id), bytes.as_bytes());
    }
}

fn kept(s: &Session, call_id: &str) -> Value {
    let bytes = crate::scratch::read(&s.pad.root, &format!("{FOLDER}/{}", file(call_id))).and_then(Result::ok);
    bytes.filter(|b| b.len() <= MAX_DATA).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The result of a call as MCP has it.
fn result_of(kept: &mut Value, output: &str, ok: bool) -> Value {
    let mut r = json!({"content": [{"type": "text", "text": output}], "isError": !ok});
    if let Some(d) = kept.get_mut("data").filter(|d| d.is_object()) {
        r["structuredContent"] = d.take();
    }
    r
}

struct Call {
    tool: Arc<dyn Tool>,
    of: OfServer,
    turn: Option<String>,
    output: String,
}

/// The call that a page is for, as the log has it.
fn call_with_page(s: &Session, method: &str, call_id: &str) -> Result<Call, RpcError> {
    if !on(s) {
        return Err(RpcError::feature_off(method, FLAG));
    }
    let events: Vec<Event> = s.log.read_from(1).map_err(|e| RpcError::internal(e.to_string()))?;
    let done = events.iter().rev().filter(|e| e.call_id.as_deref() == Some(call_id)).find_map(|e| match &e.kind {
        EventKind::ToolFinished { tool, outcome: ToolOutcome::Ok, output, page: true, .. } => Some((tool.clone(), output.clone(), e.turn_id.clone())),
        _ => None,
    });
    let (name, output, turn) = done.ok_or_else(|| RpcError::not_found("no such call with a page"))?;
    let tool = lock(&s.live).tools.get(&name).cloned();
    let (tool, of) = tool.and_then(|t| t.of_server().cloned().map(|o| (t, o))).ok_or_else(|| RpcError::conflict(format!("the MCP server that has {name} is not connected")))?;
    Ok(Call { tool, of, turn, output })
}

/// `mcp/page`.
pub(crate) async fn page(rt: &Arc<Runtime>, client: &ClientCtx, p: McpPageParams) -> Result<McpPageResult, RpcError> {
    let s = crate::dispatch::live_session(rt, client, &p.session_id).await?;
    let c = call_with_page(&s, "mcp/page", &p.call_id)?;
    let html = c.tool.page().await.map_err(|e| RpcError::conflict(format!("the page of the MCP server {} cannot be shown: {e}", c.of.server)))?;
    let mut kept = kept(&s, &p.call_id);
    let arguments = kept.get_mut("arguments").filter(|a| a.is_object()).map_or_else(|| json!({}), Value::take);
    Ok(McpPageResult { html, title: c.of.title, server: c.of.server, tool: c.of.name, arguments, result: result_of(&mut kept, &c.output, true) })
}

/// `mcp/page_call`.
pub(crate) async fn call(rt: &Arc<Runtime>, client: &ClientCtx, p: McpPageCallParams) -> Result<McpPageCallResult, RpcError> {
    let input = match p.arguments {
        Value::Null => json!({}),
        a if a.is_object() && a.to_string().len() <= MAX_ARGUMENTS => a,
        _ => return Err(RpcError::invalid_params(format!("arguments must be an object of at most {MAX_ARGUMENTS} bytes"))),
    };
    let s = crate::dispatch::live_session(rt, client, &p.session_id).await?;
    let c = call_with_page(&s, "mcp/page_call", &p.call_id)?;
    let theirs = |t: &&Arc<dyn Tool>| t.of_server().is_some_and(|o| o.server == c.of.server && o.name == p.name && o.for_pages);
    let tool = {
        let live = lock(&s.live);
        live.tools.values().chain(&live.page_tools).find(theirs).cloned()
    };
    let tool = tool.ok_or_else(|| RpcError::not_found(format!("the MCP server {} offers its pages no tool of that name", c.of.server)))?;
    if lock(&s.turn).is_some() {
        return Err(RpcError::conflict("the agent is at work. A page can call tools when it is done"));
    }
    let _place = s.page_calls.try_acquire().map_err(|_| RpcError::conflict(format!("{MAX_CALLS} calls of pages are under way already")))?;
    let turn = EventMeta { turn_id: c.turn, call_id: Some(p.call_id.clone()), cause: Some(CAUSE.into()), ..Default::default() };
    let id = format!("{}.{}", p.call_id, crate::ids::new_id("page"));
    let cancel = lock(&s.page_stop).child_token();
    // Looked at after the token was taken: who closes the session does it the other way round.
    if lock(&s.meta).closed {
        return Err(RpcError::conflict("the session is closed"));
    }
    let (rt2, s2, id2) = (rt.clone(), s.clone(), id.clone());
    // A task of its own, so that the log has its end also when the client is gone.
    let done = tokio::spawn(async move { crate::agent::call_of(&rt2, &s2, &turn, &id2, tool, input, &cancel).await }).await.map_err(|e| RpcError::internal(e.to_string()))?;
    Ok(McpPageCallResult { result: result_of(&mut kept(&s, &id), &done.output, done.ok) })
}

/// End the calls that pages have asked for: the session closes, or the user stops what goes on.
pub(crate) fn stop(rt: &Runtime, s: &Session) {
    std::mem::replace(&mut *lock(&s.page_stop), rt.stopping.child_token()).cancel();
}
