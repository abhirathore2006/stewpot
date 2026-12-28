//! Minimal JSON-RPC 2.0 framing helpers. Everything the server sends is untrusted,
//! so classification never panics and ignores what it does not understand.

use serde_json::{json, Map, Value};

use crate::error::McpError;

/// Largest single message accepted from a server, in bytes.
pub(crate) const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// A message received from a server.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// A response to one of our requests.
    Response { id: u64, body: Value },
    /// A request from the server to us.
    Request { id: Value, method: String },
    /// A notification from the server.
    Notification { method: String, params: Value },
    /// Anything else, including responses with IDs we never issued.
    Unknown,
}

/// Build a request.
pub(crate) fn request(id: u64, method: &str, params: Option<Value>) -> Value {
    let mut m = Map::new();
    m.insert("jsonrpc".into(), json!("2.0"));
    m.insert("id".into(), json!(id));
    m.insert("method".into(), json!(method));
    if let Some(p) = params {
        m.insert("params".into(), p);
    }
    Value::Object(m)
}

/// Build a notification.
pub(crate) fn notification(method: &str, params: Option<Value>) -> Value {
    let mut m = Map::new();
    m.insert("jsonrpc".into(), json!("2.0"));
    m.insert("method".into(), json!(method));
    if let Some(p) = params {
        m.insert("params".into(), p);
    }
    Value::Object(m)
}

/// Our reply to a server-initiated request. We answer `ping` and refuse the rest:
/// this client advertises no Roots, Sampling, Logging or Elicitation (MCP-4).
pub(crate) fn reply_to_server_request(id: &Value, method: &str) -> Value {
    if method == "ping" {
        json!({"jsonrpc": "2.0", "id": id, "result": {}})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": McpError::METHOD_NOT_FOUND, "message": format!("method {method} is not supported by this client")}})
    }
}

/// Classify one message.
pub(crate) fn classify(v: Value) -> Incoming {
    let Value::Object(ref m) = v else { return Incoming::Unknown };
    if let Some(method) = m.get("method").and_then(Value::as_str) {
        let method = method.to_string();
        return match m.get("id") {
            Some(id) if !id.is_null() => Incoming::Request { id: id.clone(), method },
            _ => Incoming::Notification { method, params: m.get("params").cloned().unwrap_or_default() },
        };
    }
    let id = match m.get("id") {
        Some(Value::Number(n)) => n.as_u64(),
        // Some servers echo numeric IDs as strings.
        Some(Value::String(s)) => s.parse::<u64>().ok(),
        _ => None,
    };
    match id {
        Some(id) if m.contains_key("result") || m.contains_key("error") => Incoming::Response { id, body: v },
        _ => Incoming::Unknown,
    }
}

/// Split a message that may be a batch into its parts.
pub(crate) fn unbatch(v: Value) -> Vec<Value> {
    match v {
        Value::Array(items) => items,
        other => vec![other],
    }
}

/// Turn a response body into its result or an error.
pub(crate) fn into_result(body: Value) -> Result<Value, McpError> {
    let Value::Object(mut m) = body else {
        return Err(McpError::Protocol("response is not an object".into()));
    };
    if let Some(err) = m.remove("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32603);
        let message = err.get("message").and_then(Value::as_str).unwrap_or("unknown error");
        return Err(McpError::Rpc { code, message: truncate(message, 2000), data: err.get("data").cloned().unwrap_or(Value::Null) });
    }
    m.remove("result").ok_or_else(|| McpError::Protocol("response has neither result nor error".into()))
}

/// Cut a string to at most `max` bytes on a character boundary.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Handle a server message as the client does, for `fuzz/`.
#[cfg(fuzzing)]
pub fn fuzz_message(v: Value) {
    for m in unbatch(v) {
        match classify(m) {
            Incoming::Request { id, method } => drop(reply_to_server_request(&id, &method)),
            Incoming::Response { body, .. } => drop(into_result(body)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_messages() {
        assert!(matches!(classify(json!({"jsonrpc":"2.0","id":3,"result":{}})), Incoming::Response { id: 3, .. }));
        assert!(matches!(classify(json!({"jsonrpc":"2.0","id":"4","error":{}})), Incoming::Response { id: 4, .. }));
        assert!(matches!(classify(json!({"jsonrpc":"2.0","id":1,"method":"ping"})), Incoming::Request { .. }));
        assert!(matches!(classify(json!({"jsonrpc":"2.0","method":"notifications/progress"})), Incoming::Notification { .. }));
        assert!(matches!(classify(json!({"id":-1,"result":{}})), Incoming::Unknown));
        assert!(matches!(classify(json!("garbage")), Incoming::Unknown));
        assert!(matches!(classify(json!({"id":5})), Incoming::Unknown));
    }

    #[test]
    fn results_and_errors() {
        assert_eq!(into_result(json!({"id":1,"result":{"a":1}})).unwrap(), json!({"a":1}));
        let e = into_result(json!({"id":1,"error":{"code":-32601,"message":"nope"}})).unwrap_err();
        assert!(e.is_method_not_found());
        assert!(matches!(into_result(json!({"id":1})), Err(McpError::Protocol(_))));
        assert!(matches!(into_result(json!([1])), Err(McpError::Protocol(_))));
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate("héllo", 2), "h…");
        assert_eq!(truncate("abc", 10), "abc");
    }

    #[test]
    fn replies_to_server_requests() {
        assert_eq!(reply_to_server_request(&json!(7), "ping")["result"], json!({}));
        assert_eq!(reply_to_server_request(&json!(7), "sampling/createMessage")["error"]["code"], json!(-32601));
    }
}
