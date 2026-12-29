//! Wrapping MCP server tools as Stewpot tools (TOOL-7, MCP-7, MCP-10).
//!
//! Annotations come from an untrusted server. They may only tighten what the
//! harness assumes: the default effect is `Mutating`, `destructiveHint: true`
//! raises it to `Destructive`, and `readOnlyHint: true` lowers it to `ReadOnly`
//! only for servers the user marked `trusted`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};
use stewpot_core::tool::{compile_schema, CallPlan, OfServer, PlanEnv, Tool, ToolContext, ToolError, ToolResult};
use stewpot_protocol::{CapabilityDecl, Effect, ExecDecl, McpServerSpec, ToolKind, ToolSpec};

use crate::client::CallOptions;
use crate::error::McpError;
use crate::jsonrpc::truncate;

/// Longest tool description kept from a server.
const MAX_DESCRIPTION: usize = 4096;
/// What a page of MCP Apps says it is.
pub const PAGE_TYPE: &str = "text/html;profile=mcp-app";
/// Largest page taken from a server.
const MAX_PAGE: usize = 4 * 1024 * 1024;

/// Tool annotations as the server sent them. Hints, never grants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolAnnotations {
    /// `readOnlyHint`.
    pub read_only_hint: Option<bool>,
    /// `destructiveHint`.
    pub destructive_hint: Option<bool>,
    /// `idempotentHint`.
    pub idempotent_hint: Option<bool>,
    /// `openWorldHint`.
    pub open_world_hint: Option<bool>,
}

/// A tool as listed by a server.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteTool {
    /// Name as the server knows it.
    pub name: String,
    /// Display title, if any.
    pub title: Option<String>,
    /// Description, capped.
    pub description: String,
    /// Input schema; `{"type":"object"}` when the server gives none.
    pub input_schema: Value,
    /// Output schema, if a valid one was given.
    pub output_schema: Option<Value>,
    /// Annotations.
    pub annotations: ToolAnnotations,
    /// The page for its results (MCP Apps): `ui://…`.
    pub page: Option<String>,
    /// The model may call it.
    pub for_model: bool,
    /// Pages of the server may call it.
    pub for_pages: bool,
}

/// The input schema. `None`: it is there but cannot be used, and then neither can the tool. Taking
/// anything instead would hide what the server asks for.
fn input_schema(v: Option<&Value>) -> Option<Value> {
    match v {
        None | Some(Value::Null) => Some(json!({ "type": "object" })),
        Some(s @ Value::Object(_)) if compile_schema(s).is_ok() => Some(s.clone()),
        Some(_) => None,
    }
}

impl RemoteTool {
    /// Parse one entry of a `tools/list` result; `None` when it is unusable.
    pub fn parse(v: &Value) -> Option<Self> {
        let name = v.get("name")?.as_str()?;
        if name.is_empty() || name.len() > 256 {
            return None;
        }
        let ann = v.get("annotations");
        let hint = |k: &str| ann.and_then(|a| a.get(k)).and_then(Value::as_bool);
        let title = v
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| ann.and_then(|a| a.get("title")).and_then(Value::as_str))
            .map(|t| truncate(t, 200));
        let output_schema = match v.get("outputSchema") {
            Some(s @ Value::Object(_)) if compile_schema(s).is_ok() => Some(s.clone()),
            _ => None,
        };
        let ui = v.pointer("/_meta/ui");
        let page = ui.and_then(|u| u.get("resourceUri")).or_else(|| v.pointer("/_meta/ui~1resourceUri")).and_then(Value::as_str);
        // What it says about who may call it cannot be read: then nobody does.
        let may = |who: &str| ui.and_then(|u| u.get("visibility")).is_none_or(|l| l.as_array().is_some_and(|l| l.iter().any(|x| x == who)));
        Some(RemoteTool {
            page: page.filter(|p| p.starts_with("ui://") && p.len() <= 2048).map(Into::into),
            for_model: may("model"),
            for_pages: may("app"),
            name: name.to_string(),
            title,
            description: truncate(v.get("description").and_then(Value::as_str).unwrap_or(""), MAX_DESCRIPTION),
            input_schema: input_schema(v.get("inputSchema"))?,
            output_schema,
            annotations: ToolAnnotations {
                read_only_hint: hint("readOnlyHint"),
                destructive_hint: hint("destructiveHint"),
                idempotent_hint: hint("idempotentHint"),
                open_world_hint: hint("openWorldHint"),
            },
        })
    }
}

/// Make a name segment safe: ASCII letters, digits, `_` and `-` only, at most 64 bytes.
pub fn sanitize(s: &str) -> String {
    stewpot_core::tool::name_segment(s)
}

/// The namespaced tool name, `mcp.<server>.<tool>`.
pub fn tool_name(server: &str, tool: &str) -> String {
    format!("mcp.{}.{}", sanitize(server), sanitize(tool))
}

/// The effect a tool is assumed to have (TOOL-7).
pub fn effect_for(ann: &ToolAnnotations, trusted: bool) -> Effect {
    if ann.destructive_hint == Some(true) {
        Effect::Destructive
    } else if trusted && ann.read_only_hint == Some(true) {
        Effect::ReadOnly
    } else {
        Effect::Mutating
    }
}

/// The capability declaration of a wrapped tool. No file system or process
/// access (the server runs outside the tool context); network is the server's
/// host for HTTP servers.
pub fn capabilities_for(ann: &ToolAnnotations, trusted: bool, host: Option<&str>, timeout: Duration) -> CapabilityDecl {
    let effect = effect_for(ann, trusted);
    CapabilityDecl {
        fs_read: vec![],
        fs_write: vec![],
        network: host.map(|h| vec![h.to_string()]).unwrap_or_default(),
        exec: ExecDecl::default(),
        effect,
        idempotent: effect == Effect::ReadOnly || (trusted && ann.idempotent_hint == Some(true)),
        parallel: effect == Effect::ReadOnly,
        long_running: false,
        secrets: vec![],
        timeout_ms: Some(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)),
        max_output: None,
    }
}

/// Host of an HTTP server's URL.
pub fn url_host(url: &str) -> Option<String> {
    reqwest::Url::parse(url).ok()?.host_str().map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())
}

/// Turn a `tools/call` result into a [`ToolResult`]. Text content is joined;
/// other content is described briefly. `input_required` (MCP-5) becomes an error
/// for now, because routing questions back to the client is not built yet.
pub fn map_call_result(v: &Value) -> ToolResult {
    if v.get("resultType").and_then(Value::as_str) == Some("input_required") {
        let mut msg = String::from(
            "The MCP server needs more input to continue (input_required). Answering server input requests is not supported yet, so the call was not completed.",
        );
        let asked = v.get("inputRequests").and_then(Value::as_object).into_iter().flat_map(|m| m.values());
        let asked: Vec<&str> = asked.filter_map(|r| r.pointer("/params/message").and_then(Value::as_str)).collect();
        let detail = truncate(&asked.join("\n"), 2000);
        if !detail.is_empty() {
            msg.push_str("\nServer said: ");
            msg.push_str(&detail);
        }
        return ToolResult::error(msg);
    }
    let mut text = content_text(v);
    if text.is_empty() {
        if let Some(sc) = v.get("structuredContent") {
            text = truncate(&sc.to_string(), 1024 * 1024);
        }
    }
    ToolResult { data: v.get("structuredContent").filter(|d| d.is_object()).cloned(), output: text, is_error: v.get("isError").and_then(Value::as_bool) == Some(true), ..Default::default() }
}

fn content_text(v: &Value) -> String {
    let Some(items) = v.get("content").and_then(Value::as_array) else { return String::new() };
    let s = |item: &Value, k: &str| item.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        let part = match kind {
            "text" => s(item, "text"),
            "image" | "audio" => {
                let len = item.get("data").and_then(Value::as_str).map(str::len).unwrap_or(0);
                format!("[{kind} content: {}, {len} bytes base64]", truncate(&s(item, "mimeType"), 100))
            }
            "resource_link" => {
                let uri = truncate(&s(item, "uri"), 500);
                let name = truncate(&s(item, "name"), 200);
                if name.is_empty() {
                    format!("[resource link: {uri}]")
                } else {
                    format!("[resource link: {uri} {name}]")
                }
            }
            "resource" => {
                let r = item.get("resource").cloned().unwrap_or(Value::Null);
                let uri = truncate(&s(&r, "uri"), 500);
                match r.get("text").and_then(Value::as_str) {
                    Some(t) => format!("[resource {uri}]\n{t}"),
                    None => format!("[binary resource {uri}: {}]", truncate(&s(&r, "mimeType"), 100)),
                }
            }
            other => format!("[{} content omitted]", truncate(other, 50)),
        };
        parts.push(part);
    }
    parts.join("\n")
}

/// Something that can call a server tool: a client, or a broker session handle.
#[async_trait]
pub trait CallTarget: Send + Sync {
    /// Call `tool` with `arguments`; returns the raw result object.
    async fn call_tool(&self, tool: &str, arguments: Value, opts: CallOptions) -> Result<Value, McpError>;
    /// Read a resource; returns the raw result object.
    async fn read_resource(&self, uri: &str, opts: CallOptions) -> Result<Value, McpError>;
    /// Make another request, for an extension; returns the raw result object.
    async fn request(&self, method: &str, params: Value, opts: CallOptions) -> Result<Value, McpError>;
}

/// The page in a result of `resources/read`.
fn page_in(v: &Value) -> Result<String, String> {
    let c = v.pointer("/contents/0").ok_or("the server has no page there")?;
    let kind = c.get("mimeType").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase().replace([' ', '"'], "");
    if kind != PAGE_TYPE {
        return Err(format!("what the server has there is no page but {}", truncate(&kind, 100)));
    }
    let html = match (c.get("text").and_then(Value::as_str), c.get("blob").and_then(Value::as_str)) {
        (Some(t), _) => t.to_string(),
        (None, Some(b)) => {
            let raw = base64::engine::general_purpose::STANDARD.decode(b).map_err(|_| "the page is not base64")?;
            String::from_utf8(raw).map_err(|_| "the page is not text")?
        }
        _ => return Err("the page is empty".into()),
    };
    match html.len() {
        0 => Err("the page is empty".into()),
        n if n > MAX_PAGE => Err(format!("the page has {n} bytes, and {MAX_PAGE} are taken")),
        _ => Ok(html),
    }
}

/// Settings for wrapping.
#[derive(Clone, Debug)]
pub struct WrapOptions {
    /// Per-call timeout (also declared as `timeout_ms`).
    pub timeout: Duration,
}

impl Default for WrapOptions {
    fn default() -> Self {
        WrapOptions { timeout: Duration::from_secs(60) }
    }
}

/// A server tool exposed as a Stewpot tool.
pub struct McpTool {
    spec: ToolSpec,
    of: OfServer,
    policy_tool: String,
    host: Option<String>,
    timeout: Duration,
    target: Arc<dyn CallTarget>,
}

impl McpTool {
    /// The server's own name for this tool.
    pub fn remote_name(&self) -> &str {
        &self.of.name
    }
}

fn enabled(spec: &McpServerSpec, remote: &str, full: &str) -> bool {
    spec.enabled_tools.is_empty()
        || spec.enabled_tools.iter().any(|e| e == remote || *e == sanitize(remote) || e == full)
}

/// Wrap a server's tools, applying the spec's `enabled_tools` filter and trust level.
pub fn wrap_tools(spec: &McpServerSpec, remote: &[RemoteTool], target: Arc<dyn CallTarget>, opts: &WrapOptions) -> Vec<Arc<dyn Tool>> {
    let trusted = spec.trust == "trusted";
    let host = spec.url.as_deref().and_then(url_host);
    let mut used = HashSet::new();
    let mut out: Vec<Arc<dyn Tool>> = Vec::new();
    for rt in remote {
        let base = tool_name(&spec.name, &rt.name);
        if !enabled(spec, &rt.name, &base) {
            continue;
        }
        // Two server names may sanitize to the same thing; keep both, distinctly.
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{base}_{n}");
            n += 1;
        }
        let policy_tool = name.rsplit('.').next().unwrap_or(&name).to_string();
        let description = if rt.description.is_empty() {
            rt.title.clone().unwrap_or_else(|| format!("Tool {} from MCP server {}", rt.name, spec.name))
        } else {
            rt.description.clone()
        };
        out.push(Arc::new(McpTool {
            spec: ToolSpec {
                name,
                description,
                input_schema: rt.input_schema.clone(),
                output_schema: rt.output_schema.clone(),
                capabilities: capabilities_for(&rt.annotations, trusted, host.as_deref(), opts.timeout),
                role: None,
                kind: ToolKind::Mcp,
            },
            of: OfServer {
                server: spec.name.clone(),
                name: rt.name.clone(),
                title: rt.title.clone().unwrap_or_else(|| truncate(&rt.name, 200)),
                page: rt.page.clone(),
                for_model: rt.for_model,
                for_pages: rt.for_pages,
            },
            policy_tool,
            host: host.clone(),
            timeout: opts.timeout,
            target: target.clone(),
        }));
    }
    out
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        if !(input.is_object() || input.is_null()) {
            return Err(ToolError::InvalidInput("MCP tool arguments must be an object".into()));
        }
        let args = if input.is_null() { "{}".to_string() } else { truncate(&input.to_string(), 160) };
        Ok(CallPlan {
            hosts: self.host.iter().cloned().collect(),
            effect: Some(self.spec.capabilities.effect),
            summary: format!("MCP {}: {} {}", self.of.server, self.of.name, args),
            mcp: Some((self.of.server.clone(), self.policy_tool.clone())),
            ..Default::default()
        })
    }

    fn of_server(&self) -> Option<&OfServer> {
        Some(&self.of)
    }

    fn server_task(&self, id: &str) -> Option<Arc<dyn stewpot_core::tasks::ServerTask>> {
        Some(Arc::new(crate::tasks::AtServer { server: self.of.server.clone(), id: id.into(), target: self.target.clone(), answered: Default::default() }))
    }

    async fn page(&self) -> Result<String, String> {
        let uri = self.of.page.as_deref().ok_or("this tool has no page")?;
        let opts = CallOptions { timeout: Some(self.timeout.min(Duration::from_secs(30))), ..Default::default() };
        page_in(&self.target.read_resource(uri, opts).await.map_err(|e| e.to_string())?)
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let args = if input.is_null() { json!({}) } else { input };
        let ctx_timeout = ctx.timeout();
        // What the server is given, unless the call asked for another time.
        let timeout = if ctx_timeout.is_zero() { self.timeout } else { ctx_timeout };
        let opts = CallOptions { timeout: Some(timeout), cancel: Some(ctx.cancel.clone()), traceparent: ctx.traceparent.clone(), ask: ctx.ask.clone(), progress: ctx.output.clone() };
        match self.target.call_tool(&self.of.name, args, opts).await {
            Ok(v) => match crate::tasks::started(&v) {
                None => Ok(map_call_result(&v)),
                Some(id) => {
                    let id = id.map_err(|e| ToolError::Failed(e.to_string()))?;
                    let task = self.server_task(&id).ok_or_else(|| ToolError::Failed("no task".into()))?;
                    stewpot_core::tasks::follow_server(ctx, task, &self.spec.name, format!("{}: {}", self.of.server, self.of.title)).await
                }
            },
            Err(McpError::Timeout) => Err(ToolError::Timeout),
            Err(McpError::Cancelled) => Err(ToolError::Cancelled),
            Err(e @ McpError::Rpc { .. }) => Ok(ToolResult::error(format!("MCP server {} rejected the call: {e}", self.of.server))),
            Err(e) => Err(ToolError::Failed(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ann(ro: Option<bool>, de: Option<bool>) -> ToolAnnotations {
        ToolAnnotations { read_only_hint: ro, destructive_hint: de, ..Default::default() }
    }

    #[test]
    fn annotations_only_tighten() {
        assert_eq!(effect_for(&ann(None, None), false), Effect::Mutating);
        assert_eq!(effect_for(&ann(None, None), true), Effect::Mutating);
        assert_eq!(effect_for(&ann(Some(true), None), false), Effect::Mutating);
        assert_eq!(effect_for(&ann(Some(true), None), true), Effect::ReadOnly);
        assert_eq!(effect_for(&ann(None, Some(true)), false), Effect::Destructive);
        // Contradictory hints: the tighter one wins, even for trusted servers.
        assert_eq!(effect_for(&ann(Some(true), Some(true)), true), Effect::Destructive);
        assert_eq!(effect_for(&ann(None, Some(false)), true), Effect::Mutating);
    }

    #[test]
    fn capabilities_never_grant_fs_or_exec() {
        let a = ToolAnnotations { idempotent_hint: Some(true), ..ann(Some(true), None) };
        let c = capabilities_for(&a, false, Some("example.com"), Duration::from_secs(60));
        assert!(c.fs_read.is_empty() && c.fs_write.is_empty() && !c.exec.allowed);
        assert_eq!(c.network, vec!["example.com".to_string()]);
        assert!(!c.idempotent && !c.parallel);
        assert_eq!(c.timeout_ms, Some(60_000));
        let c = capabilities_for(&a, true, None, Duration::from_secs(1));
        assert!(c.network.is_empty() && c.idempotent && c.parallel);
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(tool_name("git hub", "create.issue/v2"), "mcp.git_hub.create_issue_v2");
        assert_eq!(sanitize(""), "_");
        assert_eq!(sanitize(&"x".repeat(100)).len(), 64);
        assert_eq!(sanitize("ünï"), "_n_");
    }

    #[test]
    fn parses_untrusted_tool_entries() {
        assert!(RemoteTool::parse(&json!({"description": "no name"})).is_none());
        assert!(RemoteTool::parse(&json!({"name": 5})).is_none());
        let t = RemoteTool::parse(&json!({
            "name": "t",
            "annotations": {"readOnlyHint": "yes", "destructiveHint": true, "title": "T"}
        }))
        .unwrap();
        assert_eq!(t.input_schema, json!({"type": "object"}));
        assert_eq!(t.annotations.read_only_hint, None);
        assert_eq!(t.annotations.destructive_hint, Some(true));
        assert_eq!(t.title.as_deref(), Some("T"));
        for bad in [json!("not a schema"), json!({"type": 12}), json!({"$schema": "https://example.com/mine", "type": "object"}), json!({"$ref": "https://example.com/s.json"})] {
            assert!(RemoteTool::parse(&json!({"name": "t", "inputSchema": bad})).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_tool_says_who_may_call_it_and_which_page_it_has() {
        let of = |meta: Value| RemoteTool::parse(&json!({"name": "t", "_meta": meta})).map(|t| (t.page, t.for_model, t.for_pages)).unwrap();
        assert_eq!(of(json!({})), (None, true, true));
        assert_eq!(of(json!({"ui": {"resourceUri": "ui://a/b", "visibility": ["app"]}})), (Some("ui://a/b".into()), false, true));
        assert_eq!(of(json!({"ui": {"visibility": ["model"]}})), (None, true, false));
        assert_eq!(of(json!({"ui/resourceUri": "ui://old"})), (Some("ui://old".into()), true, true));
        // What cannot be read allows nobody, and an address of the web is no page.
        for v in [json!("app"), json!([]), json!([1]), Value::Null] {
            assert_eq!(of(json!({"ui": {"resourceUri": "https://example.com", "visibility": v}})), (None, false, false), "{v}");
        }
    }

    #[test]
    fn only_a_page_of_mcp_apps_is_taken() {
        let of = |c: Value| page_in(&json!({"contents": [c]}));
        assert_eq!(of(json!({"mimeType": "text/html; profile=\"mcp-app\"", "text": "<p>"})).unwrap(), "<p>");
        assert_eq!(of(json!({"mimeType": PAGE_TYPE, "blob": "PHA+"})).unwrap(), "<p>");
        for bad in [json!({"text": "<p>"}), json!({"mimeType": "text/html", "text": "<p>"}), json!({"mimeType": PAGE_TYPE}), json!({"mimeType": PAGE_TYPE, "text": ""}), json!({"mimeType": PAGE_TYPE, "blob": "/w=="}), json!({"mimeType": PAGE_TYPE, "text": "x".repeat(MAX_PAGE + 1)})] {
            assert!(of(bad.clone()).is_err(), "{}", truncate(&bad.to_string(), 80));
        }
        assert!(page_in(&json!({"contents": []})).is_err());
    }

    #[test]
    fn maps_results() {
        let r = map_call_result(&json!({"content": [
            {"type": "text", "text": "hello"},
            {"type": "image", "mimeType": "image/png", "data": "AAAA"},
            {"type": "resource", "resource": {"uri": "file:///a", "text": "body"}},
            {"type": "resource", "resource": {"uri": "file:///b", "mimeType": "application/zip", "blob": "AA"}},
            {"type": "resource_link", "uri": "https://x", "name": "x"},
            {"type": "hologram"}
        ]}));
        assert!(!r.is_error);
        assert_eq!(
            r.output,
            "hello\n[image content: image/png, 4 bytes base64]\n[resource file:///a]\nbody\n[binary resource file:///b: application/zip]\n[resource link: https://x x]\n[hologram content omitted]"
        );
        let r = map_call_result(&json!({"content": [{"type": "text", "text": "bad"}], "isError": true}));
        assert!(r.is_error);
        let r = map_call_result(&json!({"content": [], "structuredContent": {"a": 1}}));
        assert_eq!(r.output, "{\"a\":1}");
        let r = map_call_result(&json!({"resultType": "input_required", "inputRequests": {"q": {"method": "elicitation/create", "params": {"message": "which repo?"}}}}));
        assert!(r.is_error && r.output.contains("input_required") && r.output.contains("which repo?"));
        let r = map_call_result(&json!("garbage"));
        assert!(!r.is_error && r.output.is_empty());
    }

    #[test]
    fn url_hosts() {
        assert_eq!(url_host("https://api.example.com:8443/mcp").as_deref(), Some("api.example.com"));
        assert_eq!(url_host("http://[::1]:80/").as_deref(), Some("::1"));
        assert_eq!(url_host("nope"), None);
    }
}
