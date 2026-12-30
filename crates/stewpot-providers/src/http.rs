//! HTTP helpers shared by the real providers: client construction, error
//! classification and SSE stream reading.

use std::time::Duration;

use stewpot_core::provider::{ModelEntry, ProviderError, ProviderErrorKind};

use crate::sse::{SseEvent, SseParser};

/// Longest API error message kept in a [`ProviderError`].
const MAX_ERROR_MESSAGE: usize = 500;

/// Most that is read of an answer that says what went wrong.
const MAX_ERROR_BODY: usize = 256 * 1024;

/// Most bytes buffered without a newline before the stream is rejected.
const MAX_PENDING_LINE: usize = 16 * 1024 * 1024;

/// Default wait for the next chunk of a streamed response.
pub(crate) const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) fn build_client() -> reqwest::Client {
    // Making one fails only when the system has no safe source of randomness or the like. A client
    // that asks nobody whether it may connect is no way out of that.
    // An API answers itself. After a redirect, another host would get the conversation, and the key in a
    // header that only one maker uses.
    stewpot_net::follow(reqwest::Client::builder().connect_timeout(Duration::from_secs(30))).redirect(reqwest::redirect::Policy::none()).build().expect("an HTTP client")
}

/// Replace every occurrence of a `secret` in `s`. The longer ones come first: one can hold another.
pub(crate) fn redact(s: &str, secret: &[&str]) -> String {
    let mut all: Vec<_> = secret.iter().filter(|k| k.len() >= 4).collect();
    all.sort_by_key(|k| std::cmp::Reverse(k.len()));
    all.into_iter().fold(s.to_string(), |s, k| s.replace(k, "[redacted]"))
}

fn truncate(s: &str) -> String {
    if s.len() <= MAX_ERROR_MESSAGE {
        return s.to_string();
    }
    let mut end = MAX_ERROR_MESSAGE;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// Turn a transport error into a provider error. The URL is stripped, since a
/// base URL could carry credentials.
pub(crate) fn network_error(e: reqwest::Error) -> ProviderError {
    let kind = if e.is_builder() { ProviderErrorKind::InvalidRequest } else { ProviderErrorKind::Transient };
    ProviderError::new(kind, format!("network error: {}", e.without_url()))
}

/// Send it, if the host may be reached.
pub(crate) async fn reach(req: reqwest::RequestBuilder) -> Result<reqwest::Response, ProviderError> {
    stewpot_net::send(req).await.map_err(failed)
}

pub(crate) fn failed(e: stewpot_net::Failed) -> ProviderError {
    match e {
        stewpot_net::Failed::Refused(r) => ProviderError::new(ProviderErrorKind::Other, r.why),
        stewpot_net::Failed::Http(e) => network_error(e),
    }
}

/// Parse a `retry-after` header given in seconds (integer or decimal).
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    if let Some(ms) = headers.get("retry-after-ms").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok()) {
        // Anything may stand there, also more than there are seconds.
        if let Ok(d) = Duration::try_from_secs_f64(ms / 1000.0) {
            return Some(d);
        }
    }
    let v = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim().parse::<f64>().ok()?;
    Duration::try_from_secs_f64(v).ok()
}

/// Pull `(type, message)` out of an API error body such as
/// `{"error": {"type": "...", "message": "..."}}`, falling back to the raw body.
pub(crate) fn api_error_parts(body: &str) -> (Option<String>, String) {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        let err = v.get("error").unwrap_or(&v);
        if let Some(obj) = err.as_object() {
            let ty = obj
                .get("type")
                .and_then(|t| t.as_str())
                .or_else(|| obj.get("code").and_then(|t| t.as_str()))
                .map(str::to_string);
            let msg = obj.get("message").and_then(|m| m.as_str()).map(str::to_string);
            if ty.is_some() || msg.is_some() {
                return (ty, msg.unwrap_or_default());
            }
        } else if let Some(s) = err.as_str() {
            return (None, s.to_string());
        }
    }
    (None, body.trim().to_string())
}

/// Whether an API error message says the prompt does not fit.
pub(crate) fn is_context_too_long(ty: Option<&str>, msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    ty == Some("context_length_exceeded")
        || m.contains("prompt is too long")
        || m.contains("context_length_exceeded")
        || m.contains("maximum context length")
        || m.contains("context window")
}

/// Classify a non-success HTTP response.
pub(crate) fn status_error(status: u16, retry: Option<Duration>, body: &str, secret: &[&str]) -> ProviderError {
    let (ty, msg) = api_error_parts(body);
    let kind = match status {
        429 => ProviderErrorKind::RateLimited,
        401 | 403 => ProviderErrorKind::Auth,
        408 | 409 | 425 => ProviderErrorKind::Transient,
        400 | 413 if is_context_too_long(ty.as_deref(), &msg) => ProviderErrorKind::ContextTooLong,
        400..=499 => ProviderErrorKind::InvalidRequest,
        500..=599 => ProviderErrorKind::Transient,
        _ => ProviderErrorKind::Other,
    };
    let detail = match ty {
        Some(t) if !msg.is_empty() => format!("{t}: {msg}"),
        Some(t) => t,
        None => msg,
    };
    let mut e = ProviderError::new(kind, format!("HTTP {status}: {}", truncate(&redact(&detail, secret))));
    e.retry_after = retry;
    e
}

/// Classify an error carried inside a stream, by its API error type.
pub(crate) fn stream_error(ty: Option<&str>, msg: &str, secret: &[&str]) -> ProviderError {
    let kind = match ty {
        Some("overloaded_error" | "api_error" | "server_error" | "timeout_error") => ProviderErrorKind::Transient,
        Some("rate_limit_error" | "rate_limit_exceeded") => ProviderErrorKind::RateLimited,
        Some("authentication_error" | "permission_error") => ProviderErrorKind::Auth,
        _ if is_context_too_long(ty, msg) => ProviderErrorKind::ContextTooLong,
        Some("invalid_request_error" | "request_too_large" | "not_found_error") => ProviderErrorKind::InvalidRequest,
        _ => ProviderErrorKind::Other,
    };
    let detail = match ty {
        Some(t) => format!("{t}: {msg}"),
        None => msg.to_string(),
    };
    ProviderError::new(kind, format!("stream error: {}", truncate(&redact(&detail, secret))))
}

/// Send a JSON request and return the response if it succeeded, or a classified
/// error.
pub(crate) async fn send(
    req: reqwest::RequestBuilder,
    secret: &[&str],
) -> Result<reqwest::Response, ProviderError> {
    checked(reach(req).await?, secret).await
}

/// The response if it says that the request succeeded, or a classified error.
pub(crate) async fn checked(resp: reqwest::Response, secret: &[&str]) -> Result<reqwest::Response, ProviderError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let retry = retry_after(resp.headers());
    if status.is_redirection() {
        let e = "it sends requests on to another address, which Stewpot does not follow. Set the base URL to the address that answers";
        return Err(ProviderError::new(ProviderErrorKind::InvalidRequest, format!("HTTP {}: {e}", status.as_u16())));
    }
    let mut resp = resp;
    let mut body = vec![];
    while let Ok(Some(c)) = resp.chunk().await {
        body.extend_from_slice(&c[..c.len().min(MAX_ERROR_BODY - body.len())]);
        if body.len() == MAX_ERROR_BODY {
            break;
        }
    }
    Err(status_error(status.as_u16(), retry, &String::from_utf8_lossy(&body), secret))
}

/// The largest such answer that is read, as a list of models.
const MAX_LIST: usize = 16 << 20;

/// A short answer in JSON. `what` it is, for people. Without JSON it is null.
pub(crate) async fn json(req: reqwest::RequestBuilder, secret: &[&str], what: &str) -> Result<serde_json::Value, ProviderError> {
    let mut resp = send(req.timeout(Duration::from_secs(10)), secret).await?;
    let mut body = vec![];
    while let Some(c) = resp.chunk().await.map_err(network_error)? {
        body.extend_from_slice(&c);
        if body.len() > MAX_LIST {
            return Err(ProviderError::new(ProviderErrorKind::Other, format!("{what} is too long")));
        }
    }
    Ok(serde_json::from_slice(&body).unwrap_or_default())
}

/// The models in the answer of `GET /models`, which most APIs write alike.
pub(crate) async fn models(req: reqwest::RequestBuilder, secret: &[&str]) -> Result<Vec<ModelEntry>, ProviderError> {
    let v = json(req, secret, "its list of models").await?;
    let list = v["data"].as_array().ok_or_else(|| ProviderError::new(ProviderErrorKind::Other, "its list of models is not understood"))?;
    let text = |m: &serde_json::Value, keys: &[&str]| keys.iter().find_map(|k| m[*k].as_str()).map(|s| redact(s, secret));
    let count = |m: &serde_json::Value, keys: &[&str]| keys.iter().find_map(|k| m[*k].as_u64());
    Ok(list.iter().filter_map(|m| Some(ModelEntry { id: text(m, &["id"])?, name: text(m, &["display_name", "name"]), context: count(m, &["max_input_tokens", "context_length"]) })).collect())
}

/// Read an SSE response to the end, calling `on_event` for each event. The
/// handler returns `Ok(true)` to stop reading early.
pub(crate) async fn read_sse<F>(
    mut resp: reqwest::Response,
    idle: Duration,
    mut on_event: F,
) -> Result<(), ProviderError>
where
    F: FnMut(SseEvent) -> Result<bool, ProviderError>,
{
    let mut parser = SseParser::new();
    loop {
        let chunk = match tokio::time::timeout(idle, resp.chunk()).await {
            Err(_) => return Err(ProviderError::new(ProviderErrorKind::Transient, "stream stalled: no data before the idle timeout")),
            Ok(Err(e)) => return Err(network_error(e)),
            Ok(Ok(c)) => c,
        };
        let Some(chunk) = chunk else { break };
        for ev in parser.push(&chunk) {
            if on_event(ev)? {
                return Ok(());
            }
        }
        if parser.pending_len() > MAX_PENDING_LINE {
            return Err(ProviderError::new(ProviderErrorKind::Other, "stream line too long"));
        }
    }
    if let Some(ev) = parser.finish() {
        on_event(ev)?;
    }
    Ok(())
}

/// Parse accumulated tool-call argument JSON. Empty means `{}`. Invalid JSON
/// (for example, cut off by the token limit) is kept as a string so the core can
/// report a schema error to the model instead of failing the whole turn.
pub(crate) fn parse_tool_input(raw: &str) -> serde_json::Value {
    if raw.trim().is_empty() {
        return serde_json::json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_statuses() {
        let k = |s, b: &str| status_error(s, None, b, &[]).kind;
        assert_eq!(k(429, ""), ProviderErrorKind::RateLimited);
        assert_eq!(k(401, ""), ProviderErrorKind::Auth);
        assert_eq!(k(403, ""), ProviderErrorKind::Auth);
        assert_eq!(k(500, ""), ProviderErrorKind::Transient);
        assert_eq!(k(529, ""), ProviderErrorKind::Transient);
        assert_eq!(k(404, ""), ProviderErrorKind::InvalidRequest);
        assert_eq!(
            k(400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#),
            ProviderErrorKind::ContextTooLong
        );
        assert_eq!(k(400, r#"{"error":{"code":"context_length_exceeded","message":"x"}}"#), ProviderErrorKind::ContextTooLong);
        assert_eq!(k(400, r#"{"error":{"type":"invalid_request_error","message":"bad"}}"#), ProviderErrorKind::InvalidRequest);
    }

    #[test]
    fn error_messages_are_redacted_and_truncated() {
        let e = status_error(401, None, r#"{"error":{"message":"bad key sk-secret-123"}}"#, &["sk-secret-123"]);
        assert!(!e.message.contains("sk-secret-123"));
        // Also where the message is cut in the middle of it, and where a header had more around it.
        for n in 440..500 {
            let body = serde_json::json!({"error": {"message": format!("{}sk-secret-123", "x".repeat(n))}}).to_string();
            let e = status_error(400, None, &body, &["Bearer sk-secret-123", "sk-secret-123"]);
            assert!(!e.message.contains("sk-s"), "{n}: {}", e.message);
        }
        assert!(e.message.contains("[redacted]"));
        let long = "é".repeat(1000);
        let e = status_error(400, None, &long, &[]);
        assert!(e.message.len() < 600);
    }

    #[test]
    fn retry_after_header() {
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after(&h), None);
        h.insert("retry-after", "7".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_secs(7)));
        h.insert("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap());
        assert_eq!(retry_after(&h), None);
        h.insert("retry-after-ms", "1500".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_millis(1500)));
        for odd in ["1e300", "-1", "inf", "NaN"] {
            h.insert("retry-after-ms", odd.parse().unwrap());
            h.insert("retry-after", odd.parse().unwrap());
            assert_eq!(retry_after(&h), None, "{odd}");
        }
    }

    #[test]
    fn tool_input_parsing() {
        assert_eq!(parse_tool_input(""), serde_json::json!({}));
        assert_eq!(parse_tool_input(r#"{"a":1}"#), serde_json::json!({"a":1}));
        assert_eq!(parse_tool_input(r#"{"a":"#), serde_json::json!(r#"{"a":"#));
    }
}
