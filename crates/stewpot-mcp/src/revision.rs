//! Protocol revision negotiation (MCP-1, MCP-3, MCP-4). All revision-specific
//! logic lives here so it can be corrected in one place.
//!
//! Order of attempts:
//!
//! 1. **2026-07-28 (stateless), best effort.** Send `server/discover` whose
//!    `params._meta` carries `protocolVersion` and `clientCapabilities`, with the
//!    `MCP-Protocol-Version: 2026-07-28` header on HTTP. If the reply is a result
//!    naming 2026-07-28 (as `protocolVersion`, or inside `supportedVersions`), the
//!    connection is stateless: no `initialize`, and every later request carries
//!    the same `_meta`. The exact field names of that revision are our best
//!    reading and are kept in the constants and functions below.
//! 2. **2025-11-25 handshake.** On any error, timeout, method-not-found or a reply
//!    that does not name 2026-07-28, fall back to `initialize` →
//!    `notifications/initialized`. Replies naming 2025-06-18, 2025-03-26 or
//!    2024-11-05 are accepted too. If a stdio server exited on the unknown
//!    `server/discover`, it is started again before the handshake.
//!
//! The client advertises no capabilities: no Roots, Sampling, Logging or
//! Elicitation (MCP-4), so a server never has a reason to call back.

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
/// `_meta` key carrying the protocol version on stateless requests (best effort).
pub const META_PROTOCOL_VERSION: &str = "protocolVersion";
/// `_meta` key carrying the client capabilities on stateless requests (best effort).
pub const META_CLIENT_CAPABILITIES: &str = "clientCapabilities";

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

/// Capabilities this client advertises: none (MCP-4).
pub fn client_capabilities() -> Value {
    json!({})
}

/// The `_meta` carried by every stateless request.
pub fn request_meta() -> Value {
    json!({ META_PROTOCOL_VERSION: STATELESS_REVISION, META_CLIENT_CAPABILITIES: client_capabilities() })
}

/// Add the per-request `_meta` for stateless connections; leave others untouched.
pub(crate) fn decorate(neg: Option<&Negotiated>, params: Option<Value>) -> Option<Value> {
    if !neg.is_some_and(|n| n.stateless) {
        return params;
    }
    let mut obj = match params {
        None => Map::new(),
        Some(Value::Object(m)) => m,
        Some(other) => return Some(other),
    };
    let meta = obj.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
    if let (Value::Object(m), Value::Object(add)) = (meta, request_meta()) {
        m.extend(add);
    }
    Some(Value::Object(obj))
}

fn common_fields(result: &Value, protocol_version: String, stateless: bool) -> Negotiated {
    let capabilities = match result.get("capabilities") {
        Some(c @ Value::Object(_)) => c.clone(),
        _ => json!({}),
    };
    let server_info = match result.get("serverInfo") {
        Some(s @ Value::Object(_)) => s.clone(),
        _ => Value::Null,
    };
    let instructions = result.get("instructions").and_then(Value::as_str).map(|s| truncate(s, 8 * 1024));
    Negotiated { protocol_version, stateless, server_info, capabilities, instructions }
}

/// Accept a `server/discover` result only if it names the stateless revision.
pub(crate) fn parse_discover(result: &Value) -> Result<Negotiated, McpError> {
    let named = result.get("protocolVersion").and_then(Value::as_str) == Some(STATELESS_REVISION)
        || result
            .get("supportedVersions")
            .and_then(Value::as_array)
            .is_some_and(|v| v.iter().any(|x| x.as_str() == Some(STATELESS_REVISION)));
    if !named {
        return Err(McpError::UnsupportedVersion("discover reply does not name 2026-07-28".into()));
    }
    Ok(common_fields(result, STATELESS_REVISION.into(), true))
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
    let params = json!({ "_meta": request_meta() });
    // Never cancel discovery: a legacy server has not been initialised yet.
    let opts = CallOptions { timeout: Some(timeout), cancel: None };
    let result = client.raw_request(DISCOVER_METHOD, Some(params), &opts, false).await?;
    parse_discover(&result)
}

async fn handshake(client: &McpClient, opts: &ClientOptions) -> Result<Negotiated, McpError> {
    client.transport().set_protocol_version(None);
    let params = json!({
        "protocolVersion": HANDSHAKE_REVISION,
        "capabilities": client_capabilities(),
        "clientInfo": { "name": opts.client_name, "version": opts.client_version },
    });
    // `initialize` must not be cancelled.
    let call = CallOptions { timeout: Some(opts.request_timeout), cancel: None };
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
        assert_eq!(decorate(Some(&legacy), None), None);
        let stateless = Negotiated { stateless: true, protocol_version: STATELESS_REVISION.into(), ..legacy };
        let p = decorate(Some(&stateless), Some(json!({"name":"x","_meta":{"progressToken":1}}))).unwrap();
        assert_eq!(p["_meta"]["protocolVersion"], json!(STATELESS_REVISION));
        assert_eq!(p["_meta"]["progressToken"], json!(1));
        assert_eq!(p["_meta"]["clientCapabilities"], json!({}));
        assert_eq!(p["name"], json!("x"));
        assert_eq!(decorate(Some(&stateless), None).unwrap()["_meta"]["protocolVersion"], json!(STATELESS_REVISION));
    }

    #[test]
    fn discover_must_name_the_revision() {
        assert!(parse_discover(&json!({"protocolVersion": "2026-07-28"})).unwrap().stateless);
        assert!(parse_discover(&json!({"supportedVersions": ["2025-11-25", "2026-07-28"]})).is_ok());
        assert!(parse_discover(&json!({"protocolVersion": "2025-11-25"})).is_err());
        assert!(parse_discover(&json!({})).is_err());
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
