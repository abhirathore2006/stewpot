//! Protocol revision negotiation (MCP-1, MCP-3, MCP-4). All revision-specific
//! logic lives here so it can be corrected in one place.
//!
//! Order of attempts:
//!
//! 1. **2026-07-28 (stateless).** Send `server/discover`. If the result names
//!    2026-07-28 in `supportedVersions`, the connection is stateless: no
//!    `initialize`, and every request carries the version, the client and its
//!    capabilities in `_meta`.
//! 2. **2025-11-25 handshake.** On a timeout or an error that is not one of the
//!    2026-07-28 ones, the server is an older one: `initialize`, then
//!    `notifications/initialized`. Replies naming 2025-06-18, 2025-03-26 or
//!    2024-11-05 are accepted too. If a stdio server exited on the unknown
//!    `server/discover`, it is started again before the handshake.
//!
//! A server that knows `server/discover` but not our version says which versions it
//! has. One we know is used through its handshake; otherwise connecting fails.
//!
//! The client advertises no Roots, Sampling or Logging (MCP-4), so a server never has a
//! reason to call back. A tool call says that the user can be asked (elicitation, MCP-5)
//! when there is a user to ask, and only on 2026-07-28, where questions come as a result.

use std::time::Duration;

use serde_json::{json, Map, Value};
use stewpot_protocol::McpServerSpec;

use crate::client::{CallOptions, ClientOptions, McpClient};
use crate::error::McpError;
use crate::jsonrpc::truncate;

/// The stateless revision tried first.
pub const STATELESS_REVISION: &str = "2026-07-28";
/// The handshake revision used as the fallback.
pub const HANDSHAKE_REVISION: &str = "2025-11-25";
/// Handshake revisions accepted in an `initialize` reply.
pub const SUPPORTED_HANDSHAKE_REVISIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Discovery method of the stateless revision.
pub const DISCOVER_METHOD: &str = "server/discover";
/// `_meta` key of the protocol version.
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
/// `_meta` key of the client's capabilities.
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// `_meta` key of the client's name and version.
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
/// `_meta` key of the server's name and version.
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// Error: headers and body differ.
pub const HEADER_MISMATCH: i64 = -32020;
/// Error: the request needs a capability the client did not declare.
const MISSING_CAPABILITY: i64 = -32021;
/// Error: the server does not have the requested version; `data.supported` lists those it has.
const UNSUPPORTED_VERSION: i64 = -32022;

/// What negotiation settled on.
#[derive(Clone, Debug, PartialEq)]
pub struct Negotiated {
    /// The revision in use.
    pub protocol_version: String,
    /// True for the stateless 2026-07-28 revision.
    pub stateless: bool,
    /// `serverInfo` as sent by the server (untrusted; may be null).
    pub server_info: Value,
    /// Server capabilities (untrusted; an object).
    pub capabilities: Value,
    /// Server instructions, capped (untrusted).
    pub instructions: Option<String>,
}

/// Capabilities this client advertises, except in a tool call that can ask the user: its extensions (MCP-4).
pub fn client_capabilities(opts: &ClientOptions) -> Value {
    json!({ "extensions": crate::extensions::offered(opts) })
}

/// The `_meta` carried by every stateless request.
pub fn request_meta(opts: &ClientOptions) -> Value {
    json!({
        META_PROTOCOL_VERSION: STATELESS_REVISION,
        META_CLIENT_INFO: { "name": opts.client_name, "version": opts.client_version },
        META_CLIENT_CAPABILITIES: client_capabilities(opts),
    })
}

/// Add the per-request `_meta` for stateless connections; leave others untouched.
pub(crate) fn decorate(neg: Option<&Negotiated>, opts: &ClientOptions, params: Option<Value>) -> Option<Value> {
    if !neg.is_some_and(|n| n.stateless) {
        return params;
    }
    let mut obj = match params {
        None => Map::new(),
        Some(Value::Object(m)) => m,
        Some(other) => return Some(other),
    };
    let meta = obj.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
    if let (Value::Object(m), Value::Object(mut add)) = (meta, request_meta(opts)) {
        if let Some(own) = m.remove(META_CLIENT_CAPABILITIES) {
            // On top of what every request says.
            if let (Some(all), Value::Object(own)) = (add.get_mut(META_CLIENT_CAPABILITIES).and_then(Value::as_object_mut), own) {
                all.extend(own);
            }
        }
        m.extend(add);
    }
    Some(Value::Object(obj))
}

fn common_fields(result: &Value, protocol_version: String, stateless: bool) -> Negotiated {
    let capabilities = match result.get("capabilities") {
        Some(c @ Value::Object(_)) => c.clone(),
        _ => json!({}),
    };
    let own = |r: &Value| if stateless { r.get("_meta")?.get(META_SERVER_INFO).cloned() } else { r.get("serverInfo").cloned() };
    let server_info = match own(result) {
        Some(s @ Value::Object(_)) => s,
        _ => Value::Null,
    };
    let instructions = result.get("instructions").and_then(Value::as_str).map(|s| truncate(s, 8 * 1024));
    Negotiated { protocol_version, stateless, server_info, capabilities, instructions }
}

/// Accept a `server/discover` result only if it names the stateless revision.
pub(crate) fn parse_discover(result: &Value) -> Result<Negotiated, McpError> {
    let versions = result
        .get("supportedVersions")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::Protocol("discover result has no supportedVersions".into()))?;
    if !versions.iter().any(|x| x.as_str() == Some(STATELESS_REVISION)) {
        return Err(other_versions(versions));
    }
    check_result(&common_fields(result, String::new(), true), DISCOVER_METHOD, result)?;
    Ok(common_fields(result, STATELESS_REVISION.into(), true))
}

/// The server has other versions than ours. Shaped like the error it would send for a request.
fn other_versions(versions: &[Value]) -> McpError {
    McpError::Rpc { code: UNSUPPORTED_VERSION, message: "unsupported protocol version".into(), data: json!({ "supported": versions }) }
}

/// Whether a failed discovery means an older server, to be opened with a handshake.
fn is_older(e: &McpError) -> Result<(), McpError> {
    match e {
        McpError::Rpc { code: UNSUPPORTED_VERSION, data, .. } => {
            let all: Vec<&str> = data.get("supported").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            if all.iter().any(|v| SUPPORTED_HANDSHAKE_REVISIONS.contains(v)) {
                return Ok(());
            }
            Err(McpError::UnsupportedVersion(truncate(&all.join(", "), 200)))
        }
        McpError::Rpc { code: HEADER_MISMATCH | MISSING_CAPABILITY, .. } | McpError::SignIn { .. } => Err(e.clone()),
        _ => Ok(()),
    }
}

/// Results say what they are. An unknown kind must not be taken for an answer.
pub(crate) fn check_result(neg: &Negotiated, method: &str, result: &Value) -> Result<(), McpError> {
    match result.get("resultType") {
        None => Ok(()),
        Some(Value::String(t)) if t == "complete" || t == "input_required" && method == "tools/call" => Ok(()),
        Some(Value::String(t)) if t == "task" && method == "tools/call" && neg.has(&crate::tasks::TASKS).is_some() => Ok(()),
        Some(other) => Err(McpError::Protocol(format!("the server answered {method} with an unknown resultType {}", truncate(&other.to_string(), 100)))),
    }
}

/// Check an `initialize` result.
pub(crate) fn parse_initialize(result: &Value) -> Result<Negotiated, McpError> {
    let version = result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::Protocol("initialize result has no protocolVersion".into()))?;
    if !SUPPORTED_HANDSHAKE_REVISIONS.contains(&version) {
        return Err(McpError::UnsupportedVersion(truncate(version, 64)));
    }
    Ok(common_fields(result, version.to_string(), false))
}

async fn try_discover(client: &McpClient, timeout: Duration) -> Result<Negotiated, McpError> {
    client.transport().set_protocol_version(Some(STATELESS_REVISION));
    let params = json!({ "_meta": request_meta(client.options()) });
    // Never cancel discovery: a legacy server has not been initialised yet.
    let opts = CallOptions { timeout: Some(timeout), ..Default::default() };
    let result = client.raw_request(DISCOVER_METHOD, Some(params), &opts, false).await?;
    parse_discover(&result)
}

async fn handshake(client: &McpClient, opts: &ClientOptions) -> Result<Negotiated, McpError> {
    client.transport().set_protocol_version(None);
    let params = json!({
        "protocolVersion": HANDSHAKE_REVISION,
        "capabilities": client_capabilities(opts),
        "clientInfo": { "name": opts.client_name, "version": opts.client_version },
    });
    // `initialize` must not be cancelled.
    let call = CallOptions { timeout: Some(opts.request_timeout), ..Default::default() };
    let result = client.raw_request("initialize", Some(params), &call, false).await?;
    let neg = parse_initialize(&result)?;
    client.transport().set_protocol_version(Some(&neg.protocol_version));
    client.notify("notifications/initialized", None).await?;
    Ok(neg)
}

/// Open a connection and negotiate a revision.
pub(crate) async fn connect(spec: &McpServerSpec, opts: ClientOptions) -> Result<McpClient, McpError> {
    let mut client = McpClient::from_transport(&spec.name, McpClient::make_transport(spec, &opts)?, opts.clone());
    if opts.try_stateless {
        match try_discover(&client, opts.discover_timeout).await {
            Ok(neg) => {
                client.set_negotiated(neg);
                return Ok(client);
            }
            Err(e) => {
                if let Err(e) = is_older(&e) {
                    client.shutdown().await;
                    return Err(e);
                }
                tracing::debug!(server = %spec.name, "2026-07-28 discovery failed ({e}); falling back to the {HANDSHAKE_REVISION} handshake");
                if client.is_closed() {
                    client.shutdown().await;
                    client = McpClient::from_transport(&spec.name, McpClient::make_transport(spec, &opts)?, opts.clone());
                }
            }
        }
    }
    match handshake(&client, &opts).await {
        Ok(neg) => {
            client.set_negotiated(neg);
            Ok(client)
        }
        Err(e) => {
            client.shutdown().await;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decorate_only_when_stateless() {
        let legacy = Negotiated {
            protocol_version: HANDSHAKE_REVISION.into(),
            stateless: false,
            server_info: Value::Null,
            capabilities: json!({}),
            instructions: None,
        };
        let opts = ClientOptions::default();
        assert_eq!(decorate(Some(&legacy), &opts, None), None);
        let stateless = Negotiated { stateless: true, protocol_version: STATELESS_REVISION.into(), ..legacy };
        let p = decorate(Some(&stateless), &opts, Some(json!({"name":"x","_meta":{"progressToken":1}}))).unwrap();
        assert_eq!(p["_meta"][META_PROTOCOL_VERSION], json!(STATELESS_REVISION));
        assert_eq!(p["_meta"]["progressToken"], json!(1));
        assert_eq!(p["_meta"][META_CLIENT_CAPABILITIES], json!({"extensions": {"io.modelcontextprotocol/skills": {}, "io.modelcontextprotocol/tasks": {}}}));
        assert_eq!(p["_meta"][META_CLIENT_INFO]["name"], json!("stewpot"));
        assert_eq!(p["name"], json!("x"));
        assert_eq!(decorate(Some(&stateless), &opts, None).unwrap()["_meta"][META_PROTOCOL_VERSION], json!(STATELESS_REVISION));
    }

    #[test]
    fn discover_must_name_the_revision() {
        let n = parse_discover(&json!({"supportedVersions": ["2025-11-25", "2026-07-28"], "_meta": {META_SERVER_INFO: {"name": "s"}}})).unwrap();
        assert!(n.stateless && n.server_info["name"] == "s");
        assert!(parse_discover(&json!({"supportedVersions": ["2026-07-28"], "resultType": "task"})).is_err());
        // Nothing we could read: taken for an older server.
        assert!(is_older(&parse_discover(&json!({})).unwrap_err()).is_ok());
        assert!(is_older(&parse_discover(&json!({"supportedVersions": ["2025-06-18"]})).unwrap_err()).is_ok());
        let e = is_older(&parse_discover(&json!({"supportedVersions": ["2027-01-01"]})).unwrap_err()).unwrap_err();
        assert!(matches!(&e, McpError::UnsupportedVersion(v) if v == "2027-01-01"), "{e:?}");
        assert!(is_older(&McpError::Rpc { code: HEADER_MISMATCH, message: String::new(), data: Value::Null }).is_err());
        assert!(is_older(&McpError::Rpc { code: -32602, message: String::new(), data: Value::Null }).is_ok());
        assert!(is_older(&McpError::Timeout).is_ok());
    }

    #[test]
    fn initialize_versions() {
        for v in SUPPORTED_HANDSHAKE_REVISIONS {
            assert_eq!(parse_initialize(&json!({"protocolVersion": v})).unwrap().protocol_version, *v);
        }
        assert!(matches!(parse_initialize(&json!({"protocolVersion": "1999-01-01"})), Err(McpError::UnsupportedVersion(_))));
        assert!(matches!(parse_initialize(&json!({})), Err(McpError::Protocol(_))));
        let n = parse_initialize(&json!({"protocolVersion": "2025-11-25", "capabilities": "bogus", "serverInfo": {"name": "s"}})).unwrap();
        assert_eq!(n.capabilities, json!({}));
        assert_eq!(n.server_info["name"], json!("s"));
    }
}
