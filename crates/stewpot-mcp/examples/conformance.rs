//! Stewpot's MCP client for the official conformance kit, which starts this with the address of a server it plays (ADP-10).
//! `scripts/conformance.py` runs the kit; docs/standards.md says what comes of it.
//!
//! It does what a session and `stewpot mcp login` do: connect, list the tools, call each, and sign in when the server wants it.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};
use stewpot_core::questions::{Answer, AskUser, Question};
use stewpot_mcp::sign_in::{prepare, PrepareError, SignInOptions, SignIns};
use stewpot_mcp::{CallOptions, ClientOptions, McpClient, McpError};
use stewpot_protocol::McpServerSpec;

/// A user who says yes and fills in what fits.
struct Says;

#[async_trait::async_trait]
impl AskUser for Says {
    async fn ask(&self, q: Question) -> Answer {
        let kind = |f: &stewpot_protocol::FormField| match serde_json::to_value(f).unwrap()["type"].as_str() {
            Some("boolean") => json!(true),
            Some("integer" | "number") => json!(1),
            _ => json!("yes"),
        };
        Answer::Accept(q.fields.iter().map(|f| (f.name.clone(), kind(f))).collect())
    }
}

/// Arguments that fit a schema.
fn arguments(schema: &Value) -> Value {
    let one = |s: &Value| match s["type"].as_str() {
        Some("number" | "integer") => json!(1),
        Some("boolean") => json!(true),
        Some("array") => json!([]),
        Some("object") => json!({}),
        _ => json!("text"),
    };
    let of = schema["properties"].as_object().cloned().unwrap_or_default();
    Value::Object(of.iter().map(|(k, s)| (k.clone(), one(s))).collect::<Map<_, _>>())
}

/// The sign-in of a user who agrees to everything.
async fn sign_in(dir: &std::path::Path, server: &str, context: &Value) -> anyhow::Result<()> {
    let text = |k: &str| context[k].as_str().map(String::from);
    let opts = SignInOptions { client_id: text("client_id"), client_secret: text("client_secret"), client_document: Some("https://conformance-test.local/client-metadata.json".into()), ..Default::default() };
    let p = prepare(dir, server, opts).await.map_err(|e| match e {
        PrepareError::Failed(why) => anyhow::anyhow!(why),
        PrepareError::NeedsClientId { .. } => anyhow::anyhow!("the service wants a client that was registered by hand"),
    })?;
    let page = p.url().to_string();
    // The page of the kit agrees at once, and leads back to where Stewpot waits.
    let browser = tokio::spawn(async move { reqwest::Client::builder().no_proxy().build()?.get(page).send().await });
    let done = p.finish(Duration::from_secs(10)).await.map_err(anyhow::Error::msg);
    browser.abort();
    done.map(drop)
}

async fn work(spec: &McpServerSpec, dir: &std::path::Path, context: &Value) -> Result<(), McpError> {
    let c = McpClient::connect(spec, ClientOptions { sign_ins: Some(SignIns::new(dir)), ..Default::default() }).await?;
    let tools = c.list_tools().await?;
    let mut calls: Vec<(String, Value)> = tools.iter().map(|t| (t.name.clone(), if t.name == "add_numbers" { json!({"a": 5, "b": 3}) } else { arguments(&t.input_schema) })).collect();
    // Some scenarios say which calls they want.
    if let Some(wanted) = context["toolCalls"].as_array() {
        calls = wanted.iter().map(|w| (w["name"].as_str().unwrap_or_default().into(), w["arguments"].clone())).collect();
    }
    let mut failed = None;
    for (name, args) in calls {
        match c.call_tool(&name, args, &CallOptions { ask: Some(Arc::new(Says)), ..Default::default() }).await {
            Err(e @ McpError::SignIn { .. }) => return Err(e),
            Err(e) => failed = Some(e),
            Ok(_) => {}
        }
    }
    c.shutdown().await;
    failed.map_or(Ok(()), Err)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let server = std::env::args().next_back().unwrap_or_default();
    let context: Value = std::env::var("MCP_CONFORMANCE_CONTEXT").ok().and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
    let dir = tempfile::tempdir()?;
    let spec: McpServerSpec = serde_json::from_value(json!({"name": "kit", "url": server}))?;
    // A user does not sign in for ever.
    for _ in 0..3 {
        match work(&spec, dir.path(), &context).await {
            Err(McpError::SignIn { why, .. }) => {
                eprintln!("{why}");
                sign_in(dir.path(), &server, &context).await?;
            }
            r => return Ok(r?),
        }
    }
    anyhow::bail!("it asks for one sign-in after the other")
}
