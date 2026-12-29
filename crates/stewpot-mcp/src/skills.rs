//! Skills that servers publish: the extension `io.modelcontextprotocol/skills` (MCP-15). Here is only what is asked
//! of the server. The core checks what it says, and asks the user.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};
use stewpot_core::interfaces::{PublishedFile, PublishedSkill, SkillServer};

use crate::client::CallOptions;
use crate::extensions::Extension;
use crate::tools::CallTarget;

pub(crate) const SKILLS: Extension = Extension { id: "io.modelcontextprotocol/skills", offer: |_| Some(json!({})) };

const MAX_PAGES: usize = 20;
/// More than a session offers, so that it can say that there are more.
const MAX_SKILLS: usize = 1000;
/// Files of one. That is more than are taken, so one with as many is refused.
const MAX_FILES: usize = 1000;
/// Time for all pages of the list together, as a session waits for it when it opens.
const LIST: Duration = Duration::from_secs(20);
const READ: Duration = Duration::from_secs(60);

pub(crate) struct OfServer {
    pub target: Arc<dyn CallTarget>,
}

fn skill(v: &Value) -> PublishedSkill {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let file = |f: &Value| PublishedFile { uri: text(f, "uri"), digest: text(f, "digest"), size: f["size"].as_u64().unwrap_or(u64::MAX) };
    PublishedSkill { uri: text(v, "uri"), frontmatter: v["frontmatter"].clone(), files: v["resources"].as_array().map(|a| a.iter().take(MAX_FILES).map(file).collect()) }
}

#[async_trait]
impl SkillServer for OfServer {
    async fn list(&self) -> Result<Vec<PublishedSkill>, String> {
        let (mut out, mut cursor) = (vec![], None::<String>);
        let until = tokio::time::Instant::now() + LIST;
        for _ in 0..MAX_PAGES {
            let opts = CallOptions { timeout: Some(until.saturating_duration_since(tokio::time::Instant::now())), ..Default::default() };
            let params = cursor.map_or_else(|| json!({}), |c| json!({ "cursor": c }));
            let page = self.target.request("skills/list", params, opts).await.map_err(|e| e.to_string())?;
            out.extend(page["skills"].as_array().ok_or("the server answered without a list")?.iter().take(MAX_SKILLS + 1 - out.len()).map(skill));
            cursor = page["nextCursor"].as_str().map(String::from);
            if cursor.is_none() || out.len() > MAX_SKILLS {
                break;
            }
        }
        Ok(out)
    }

    async fn read(&self, uri: &str, size: usize) -> Result<Vec<u8>, String> {
        let v = self.target.read_resource(uri, CallOptions { timeout: Some(READ), ..Default::default() }).await.map_err(|e| e.to_string())?;
        let c = v["contents"].as_array().and_then(|c| c.iter().find(|c| c["uri"] == uri)).ok_or("the server has nothing there")?;
        match (c["text"].as_str(), c["blob"].as_str()) {
            (Some(t), _) => Ok(t.as_bytes().to_vec()),
            // Four characters are three bytes. More than was announced is not even decoded.
            (None, Some(b)) if b.len() / 4 * 3 <= size + 3 => base64::engine::general_purpose::STANDARD.decode(b).map_err(|_| "what the server sent is not base64".into()),
            (None, Some(_)) => Err("the server sent more than it announced".into()),
            _ => Err("the server has nothing there".into()),
        }
    }
}
