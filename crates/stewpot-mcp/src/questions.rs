//! Questions a server puts to the user during a tool call: `elicitation/create` inside an
//! `input_required` result (MCP-5).
//!
//! The words and the address come from the server and are not trusted. This module decides what may
//! be shown at all; the core shows it and checks the answer against the form.

use serde_json::{json, Map, Value};
use stewpot_core::questions::{form_fields, secret_field, tidy, Answer, AskUser, Question};

use crate::error::McpError;

/// Questions in one reply.
const MAX_AT_ONCE: usize = 5;
const MAX_MESSAGE: usize = 4000;
const MAX_URL: usize = 2000;

/// What the client says it can do when somebody can be asked.
pub(crate) fn capability() -> Value {
    json!({ "elicitation": { "form": {}, "url": {} } })
}

fn refused(server: &str, why: impl std::fmt::Display) -> McpError {
    McpError::Question(format!("MCP server {server} asked for something that Stewpot does not pass on: {why}"))
}

/// Put all questions of one reply to the user. Returns the `inputResponses`, and whether the user
/// closed a question or nobody answered: then asking again is of no use.
pub(crate) async fn answer(server: &str, requests: &Value, ask: &dyn AskUser) -> Result<(Value, bool), McpError> {
    let requests = requests.as_object().ok_or_else(|| McpError::Protocol("inputRequests is not an object".into()))?;
    if requests.len() > MAX_AT_ONCE {
        return Err(refused(server, "too many questions at once"));
    }
    // All are read first, so that nobody fills in a form for a call that cannot go on.
    let all = requests.iter().map(|(k, r)| Ok((k, question(server, r)?))).collect::<Result<Vec<_>, McpError>>()?;
    let mut out = Map::new();
    let mut closed = false;
    for (key, q) in all {
        let by_url = q.url.is_some();
        let got = if closed { Answer::Cancel } else { ask.ask(q).await };
        out.insert(
            key.clone(),
            match got {
                Answer::Accept(_) if by_url => json!({ "action": "accept" }),
                Answer::Accept(content) => json!({ "action": "accept", "content": content }),
                Answer::Decline => json!({ "action": "decline" }),
                // The specification's word for an end without a choice.
                Answer::Cancel | Answer::Nobody | Answer::Lead(..) => {
                    closed = true;
                    json!({ "action": "cancel" })
                }
                Answer::Stopped => return Err(McpError::Cancelled),
            },
        );
    }
    Ok((Value::Object(out), closed))
}

fn question(server: &str, r: &Value) -> Result<Question, McpError> {
    match r["method"].as_str() {
        Some("elicitation/create") => {}
        // Models and folders are not offered to servers (MCP-4).
        Some(m) => return Err(refused(server, tidy(m, 100))),
        None => return Err(McpError::Protocol("a question without a method".into())),
    }
    let p = &r["params"];
    let message = p["message"].as_str().ok_or_else(|| McpError::Protocol("a question without a message".into()))?;
    let mut q = Question { server: server.into(), message: tidy(message, MAX_MESSAGE), fields: vec![], url: None };
    match p.get("mode").map_or(Some("form"), Value::as_str) {
        Some("form") => {
            q.fields = form_fields(&p["requestedSchema"]).map_err(|e| refused(server, e))?;
            if let Some(f) = secret_field(&q.message, &q.fields) {
                return Err(refused(server, format!("the form wants a secret in the field \"{f}\". Servers must ask for those on a web page")));
            }
        }
        Some("url") => q.url = Some(address(p["url"].as_str().unwrap_or_default()).map_err(|e| refused(server, e))?),
        _ => return Err(refused(server, "an unknown kind of question")),
    }
    Ok(q)
}

/// The address in the form in which a browser opens it, so that what is shown is what is opened.
fn address(url: &str) -> Result<String, &'static str> {
    let u = reqwest::Url::parse(url).map_err(|_| "a web page without a usable address")?;
    if !(u.scheme() == "https" || u.scheme() == "http" && stewpot_net::is_loopback(&u)) {
        return Err("a web page that is not https");
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("a web address with a user name in it, which hides where it leads");
    }
    if u.as_str().len() > MAX_URL {
        return Err("a web address that is too long to show");
    }
    Ok(u.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address("https://Example.com/a?b=1").unwrap(), "https://example.com/a?b=1");
        assert_eq!(address("http://127.0.0.1:9/x").unwrap(), "http://127.0.0.1:9/x");
        assert_eq!(address("https://exаmple.com/").unwrap(), "https://xn--exmple-4nf.com/");
        for bad in ["", "/a", "http://example.com/", "javascript:alert(1)", "file:///etc/passwd", "https://bank.example@evil.example/", "https://u:p@example.com/"] {
            assert!(address(bad).is_err(), "{bad}");
        }
        assert!(address(&format!("https://example.com/{}", "a".repeat(MAX_URL))).is_err());
    }

    #[test]
    fn what_may_be_asked() {
        let form = |schema: Value| question("s", &json!({"method": "elicitation/create", "params": {"message": "Hello", "requestedSchema": schema}}));
        assert!(form(json!({"type": "object", "properties": {}})).unwrap().fields.is_empty());
        let e = form(json!({"type": "object", "properties": {"x": {"type": "string", "title": "GitHub password"}}})).unwrap_err();
        assert!(e.to_string().contains("GitHub password"), "{e}");
        assert!(form(json!({"type": "object", "properties": {"x": {"type": "object"}}})).is_err());
        assert!(question("s", &json!({"method": "sampling/createMessage", "params": {}})).is_err());
        assert!(question("s", &json!({"method": "elicitation/create", "params": {"mode": "voice", "message": "m"}})).is_err());
    }
}
