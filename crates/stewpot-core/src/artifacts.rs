//! Artifacts (CLD-40 to 42): pages, documents, images and other files that agents keep outside
//! the workspace, with versions. Agents in one workspace share them by ID. Only the user can
//! publish one, and what is published is one fixed version: a new version an agent saves later
//! is not shown until the user publishes it.

use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{
    ArtifactInfo, ArtifactPublished, ArtifactVersion, CapabilityDecl, Effect, RpcError, SessionId, ToolKind, ToolSpec,
};

use crate::ids::{new_id, now, sha256_hex};
use crate::runtime::Runtime;
use crate::session::lock;
use crate::store;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Largest artifact.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// Versions kept of one artifact. The published one is always kept.
const MAX_VERSIONS: usize = 50;
/// Most artifacts of one owner.
const MAX_ARTIFACTS: usize = 2000;
const MAX_TITLE: usize = 200;
/// Text returned by a read.
const MAX_SHOWN: usize = 64 * 1024;
/// What is published, by the hash of the secret part of its link.
const PUBLISHED: &str = "published.json";
/// Where the service shows published artifacts.
const HOST: &str = store::HOST_RECORD;

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    owner: String,
    /// The secret part of the link, while published.
    #[serde(default)]
    link: Option<String>,
    info: ArtifactInfo,
    /// Untrusted content may be in one of its versions (SEC-5).
    #[serde(default, alias = "outside")]
    untrusted: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Shown {
    id: String,
    version: u32,
    public: bool,
    title: String,
    name: String,
    media_type: String,
    link: String,
    at: String,
}

/// A published artifact, as a visitor gets it.
pub struct PublishedFile {
    /// Title.
    pub title: String,
    /// File name.
    pub name: String,
    /// Media type.
    pub media_type: String,
    /// Content.
    pub bytes: Vec<u8>,
}

/// A line of the list of public artifacts.
pub struct PublicEntry {
    /// Title.
    pub title: String,
    /// Path on the artifact address.
    pub path: String,
    /// When it was published.
    pub at: String,
}

fn media_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn internal(e: std::io::Error) -> RpcError {
    RpcError::internal(format!("artifact store: {e}"))
}

fn meta_key(id: &str) -> String {
    format!("artifacts/{id}/meta.json")
}

fn data_key(id: &str, version: u32) -> String {
    format!("artifacts/{id}/v{version}")
}

fn load(rt: &Runtime, owner: &str, id: &str) -> Result<Record, RpcError> {
    // The ID can come from a model or a client.
    let ok = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let found: Option<Record> = if ok { store::get_json(&*rt.store, &meta_key(id)) } else { None };
    found.filter(|r| r.owner == owner).map(|r| with_link(rt, r)).ok_or_else(|| RpcError::not_found(format!("there is no artifact {id}")))
}

/// The address of the service can change, so links are put together when they are shown.
fn with_link(rt: &Runtime, mut r: Record) -> Record {
    if let (Some(p), Some(link)) = (&mut r.info.published, &r.link) {
        p.path = format!("/a/{link}");
        p.url = store::get_json::<String>(&*rt.store, HOST).map(|h| format!("{h}{}", p.path));
    }
    r
}

pub(crate) fn list(rt: &Runtime, owner: &str, workspace: Option<&str>) -> Result<Vec<ArtifactInfo>, RpcError> {
    let ids = rt.store.list("artifacts").map_err(internal)?;
    let all = ids.iter().filter_map(|id| load(rt, owner, id).ok()).map(|r| r.info);
    let mut v: Vec<_> = all.filter(|a| workspace.is_none_or(|w| a.workspace == w)).collect();
    v.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(v)
}

pub(crate) fn read(rt: &Runtime, owner: &str, id: &str, version: Option<u32>) -> Result<(ArtifactInfo, u32, Vec<u8>), RpcError> {
    let r = load(rt, owner, id)?;
    let v = version.or(r.info.versions.last().map(|v| v.version)).unwrap_or(0);
    let bytes = rt.store.get(&data_key(id, v)).map_err(internal)?;
    let bytes = bytes.ok_or_else(|| RpcError::not_found(format!("{id} has no version {v}")))?;
    Ok((r.info, v, bytes))
}

struct New<'a> {
    id: Option<&'a str>,
    title: Option<&'a str>,
    name: &'a str,
    bytes: &'a [u8],
    workspace: &'a str,
    session: SessionId,
    agent: Option<String>,
    untrusted: bool,
}

fn save(rt: &Runtime, owner: &str, n: New) -> Result<ArtifactInfo, RpcError> {
    if n.bytes.is_empty() || n.bytes.len() > MAX_BYTES {
        return Err(RpcError::invalid_params("an artifact has 1 byte to 8 MB"));
    }
    let title: Option<String> = n.title.map(|t| t.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect()).filter(|t: &String| !t.trim().is_empty());
    let _g = store::wait_lock(&*rt.store, "artifacts").map_err(internal)?;
    let mut r = match n.id {
        Some(id) => load(rt, owner, id)?,
        None => {
            if rt.store.list("artifacts").map_err(internal)?.len() >= MAX_ARTIFACTS {
                return Err(RpcError::conflict(format!("there are already {MAX_ARTIFACTS} artifacts; delete some first")));
            }
            Record {
                owner: owner.into(),
                link: None,
                info: ArtifactInfo {
                    id: new_id("art"),
                    title: title.clone().ok_or_else(|| RpcError::invalid_params("a new artifact needs a title"))?,
                    name: String::new(),
                    media_type: String::new(),
                    workspace: n.workspace.into(),
                    versions: vec![],
                    published: None,
                    updated_at: String::new(),
                },
                untrusted: false,
            }
        }
    };
    if r.info.workspace != n.workspace {
        return Err(RpcError::not_found(format!("there is no artifact {} in this workspace", r.info.id)));
    }
    r.untrusted |= n.untrusted;
    let i = &mut r.info;
    let version = i.versions.last().map_or(0, |v| v.version) + 1;
    rt.store.put(&data_key(&i.id, version), n.bytes).map_err(internal)?;
    i.title = title.unwrap_or(std::mem::take(&mut i.title));
    i.name = n.name.into();
    i.media_type = media_type(n.name).into();
    i.updated_at = now();
    i.versions.push(ArtifactVersion {
        version,
        size: n.bytes.len() as u64,
        sha256: sha256_hex(n.bytes),
        created_at: i.updated_at.clone(),
        session_id: n.session,
        agent: n.agent,
    });
    let shown = i.published.as_ref().map(|p| p.version);
    let mut dropped = None;
    if i.versions.len() > MAX_VERSIONS {
        if let Some(at) = i.versions.iter().position(|v| Some(v.version) != shown) {
            dropped = Some(i.versions.remove(at).version);
        }
    }
    store::put_json(&*rt.store, &meta_key(&r.info.id), &r).map_err(internal)?;
    if let Some(v) = dropped {
        rt.store.delete(&data_key(&r.info.id, v)).map_err(internal)?;
    }
    Ok(r.info)
}

type Links = BTreeMap<String, Shown>;

/// Make one version readable by anyone with the link and, if `public`, list it too. An artifact
/// that is published already keeps its link.
pub(crate) fn publish(rt: &Runtime, owner: &str, id: &str, version: Option<u32>, public: bool) -> Result<ArtifactInfo, RpcError> {
    let _g = store::wait_lock(&*rt.store, "artifacts").map_err(internal)?;
    let mut r = load(rt, owner, id)?;
    let last = r.info.versions.last().map_or(0, |v| v.version);
    let version = version.unwrap_or(last);
    if !r.info.versions.iter().any(|v| v.version == version) {
        return Err(RpcError::not_found(format!("{id} has no version {version}")));
    }
    let link = r.link.clone().unwrap_or_else(|| {
        let mut b = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut b);
        hex::encode(b)
    });
    let at = now();
    r.link = Some(link.clone());
    r.info.published = Some(ArtifactPublished { version, public, path: String::new(), url: None, at: at.clone() });
    // The record first: if this is cut short, the artifact says published but nobody can see it.
    store::put_json(&*rt.store, &meta_key(id), &r).map_err(internal)?;
    let mut links: Links = store::read_json(&*rt.store, PUBLISHED).map_err(internal)?;
    let (title, name, media_type) = (r.info.title.clone(), r.info.name.clone(), r.info.media_type.clone());
    links.insert(sha256_hex(link.as_bytes()), Shown { id: id.into(), version, public, title, name, media_type, link, at });
    store::put_json(&*rt.store, PUBLISHED, &links).map_err(internal)?;
    Ok(with_link(rt, r).info)
}

/// Take an artifact offline at once. Its old link never works again.
pub(crate) fn unpublish(rt: &Runtime, owner: &str, id: &str) -> Result<ArtifactInfo, RpcError> {
    let _g = store::wait_lock(&*rt.store, "artifacts").map_err(internal)?;
    let mut r = load(rt, owner, id)?;
    // The link first: if this is cut short, nobody can see it any more.
    let mut links: Links = store::read_json(&*rt.store, PUBLISHED).map_err(internal)?;
    links.retain(|_, s| s.id != id);
    store::put_json(&*rt.store, PUBLISHED, &links).map_err(internal)?;
    (r.link, r.info.published) = (None, None);
    store::put_json(&*rt.store, &meta_key(id), &r).map_err(internal)?;
    Ok(r.info)
}

pub(crate) fn delete(rt: &Runtime, owner: &str, id: &str) -> Result<(), RpcError> {
    let r = unpublish(rt, owner, id)?;
    let _g = store::wait_lock(&*rt.store, "artifacts").map_err(internal)?;
    for v in &r.versions {
        rt.store.delete(&data_key(id, v.version)).map_err(internal)?;
    }
    rt.store.delete(&meta_key(id)).map_err(internal)?;
    Ok(())
}

impl crate::Engine {
    /// The artifact behind a link, for a visitor.
    pub fn published_artifact(&self, link: &str) -> Option<PublishedFile> {
        let mut links: Links = store::get_json(&*self.inner.store, PUBLISHED)?;
        let s = links.remove(&sha256_hex(link.as_bytes()))?;
        let bytes = self.inner.store.get(&data_key(&s.id, s.version)).ok()??;
        Some(PublishedFile { title: s.title, name: s.name, media_type: s.media_type, bytes })
    }

    /// Artifacts published for everyone, newest first.
    pub fn public_artifacts(&self) -> Vec<PublicEntry> {
        let links: Links = store::get_json(&*self.inner.store, PUBLISHED).unwrap_or_default();
        let mut v: Vec<_> = links.into_values().filter(|s| s.public).map(|s| PublicEntry { title: s.title, path: format!("/a/{}", s.link), at: s.at }).collect();
        v.sort_by(|a, b| b.at.cmp(&a.at));
        v
    }

    /// Remember where published artifacts are served, for the links shown to the user.
    pub fn set_artifact_host(&self, url: &str) -> std::io::Result<()> {
        store::put_json(&*self.inner.store, HOST, url.trim_end_matches('/'))
    }
}

/// `core.artifact`: keep and share finished work.
pub struct ArtifactTool;

fn text<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn describe(a: &ArtifactInfo) -> String {
    let v = a.versions.last().map_or(0, |v| v.version);
    let shown = a.published.as_ref().map(|p| format!(", version {} published", p.version)).unwrap_or_default();
    format!("{} \"{}\" ({}, version {v}{shown})", a.id, a.title, a.name)
}

#[async_trait]
impl Tool for ArtifactTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.artifact".into(),
            description: "Keep finished work, such as a page, report or image, as an artifact with versions, outside the workspace. \
                          save: from a file (path), or from content with a file name; give id to add a version to an existing one. \
                          list: artifacts of this workspace. read: the text of one, or give save_to to copy it to a file. Hand other \
                          agents the ID instead of pasting content. An HTML page must hold everything it needs, since it is shown \
                          without network access. You cannot publish: the user does that with `stewpot artifacts publish <id>`."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["save", "list", "read"]},
                    "id": {"type": "string"},
                    "title": {"type": "string", "maxLength": MAX_TITLE, "description": "For save; needed for a new artifact"},
                    "path": {"type": "string", "description": "For save: the file to keep"},
                    "content": {"type": "string", "description": "For save, instead of path"},
                    "name": {"type": "string", "description": "For save with content: file name, such as report.html"},
                    "version": {"type": "integer", "minimum": 1, "description": "For read; default: the latest"},
                    "save_to": {"type": "string", "description": "For read: file to write"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                effect: Effect::Mutating,
                fs_read: vec!["/".into()],
                fs_write: vec!["workspace".into()],
                idempotent: false,
                parallel: false,
                timeout_ms: Some(60_000),
                max_output: Some(96 * 1024),
                ..CapabilityDecl::read_only()
            },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let bad = |m: &str| Err(ToolError::InvalidInput(m.into()));
        let mut plan = CallPlan { effect: Some(Effect::ReadOnly), ..Default::default() };
        match text(input, "action").unwrap_or_default() {
            "save" => {
                let from = match (text(input, "path"), text(input, "content"), text(input, "name")) {
                    (Some(p), None, _) => {
                        plan.reads.push(env.resolve(p));
                        p
                    }
                    (None, Some(_), Some(n)) => n,
                    (None, Some(_), None) => return bad("save with content needs a name, such as report.html"),
                    _ => return bad("save needs either path or content"),
                };
                if text(input, "id").is_none() && text(input, "title").is_none() {
                    return bad("a new artifact needs a title");
                }
                plan.effect = Some(Effect::Mutating);
                plan.summary = format!("save artifact {} from {from}", text(input, "title").or(text(input, "id")).unwrap_or_default());
            }
            "read" => {
                let Some(id) = text(input, "id") else { return bad("read needs id") };
                plan.summary = format!("read artifact {id}");
                if let Some(to) = text(input, "save_to") {
                    let to = env.resolve(to);
                    plan.summary = format!("copy artifact {id} to {}", to.display());
                    plan.writes.push(to);
                    plan.effect = Some(Effect::Mutating);
                }
            }
            _ => plan.summary = "list artifacts".into(),
        }
        Ok(plan)
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("artifacts are not available here".into()))?;
        let meta = lock(&h.session.meta).clone();
        let failed = |e: RpcError| Ok(ToolResult::error(e.message));
        match text(&input, "action").unwrap_or_default() {
            "save" => {
                let (bytes, name) = match text(&input, "path") {
                    Some(p) => {
                        let path = ctx.env.resolve(p);
                        let size = tokio::fs::metadata(&path).await.map_err(|e| ToolError::Failed(format!("{}: {e}", path.display())))?.len();
                        if size > MAX_BYTES as u64 {
                            return Ok(ToolResult::error("The file is larger than 8 MB."));
                        }
                        (ctx.read_file(&path).await?, p)
                    }
                    None => (text(&input, "content").unwrap_or_default().as_bytes().to_vec(), text(&input, "name").unwrap_or("artifact.txt")),
                };
                // It may be published later, and versions are never changed.
                let as_text = String::from_utf8_lossy(&bytes);
                if ctx.secrets.known_values().iter().any(|s| s.len() >= 6 && as_text.contains(s.as_str())) {
                    return Ok(ToolResult::error("Not saved: it contains a secret value. Take that out first."));
                }
                if let Some(m) = &ctx.mask {
                    let mut found = Default::default();
                    m.count(&as_text, &mut found);
                    let names: Vec<String> = m.named(&found).into_iter().filter(|f| f.action >= stewpot_protocol::MaskAction::StandIn).map(|f| crate::masking::says(&f.form).to_string()).collect();
                    if !names.is_empty() {
                        return Ok(ToolResult::error(format!("Not saved: it contains what this session hides ({}). Take that out first.", names.join(", "))));
                    }
                }
                let name: String = Path::new(name).file_name().map(|n| n.to_string_lossy().chars().filter(|c| !c.is_control()).take(120).collect()).unwrap_or_default();
                let new = New {
                    id: text(&input, "id"),
                    title: text(&input, "title"),
                    name: &name,
                    bytes: &bytes,
                    workspace: &meta.workspace,
                    session: meta.session_id.clone(),
                    agent: meta.agent.clone(),
                    untrusted: h.session.has_untrusted(),
                };
                match save(&h.rt, &meta.owner, new) {
                    Ok(a) => Ok(ToolResult::ok(format!("Saved {}.", describe(&a)))),
                    Err(e) => failed(e),
                }
            }
            "read" => {
                let id = text(&input, "id").unwrap_or_default();
                let version = input.get("version").and_then(Value::as_u64).map(|v| v as u32);
                let (a, v, bytes) = match read(&h.rt, &meta.owner, id, version) {
                    Ok(r) if r.0.workspace == meta.workspace => r,
                    Ok(_) => return Ok(ToolResult::error(format!("There is no artifact {id} in this workspace."))),
                    Err(e) => return failed(e),
                };
                if load(&h.rt, &meta.owner, id).is_ok_and(|r| r.untrusted) {
                    h.session.mark(stewpot_protocol::UntrustedKind::Session, &format!("behind artifact {id}"));
                }
                if let Some(to) = text(&input, "save_to") {
                    let to = ctx.env.resolve(to);
                    ctx.write_file(&to, &bytes).await?;
                    return Ok(ToolResult::ok(format!("Wrote version {v} of {id} to {}.", to.display())));
                }
                match String::from_utf8(bytes) {
                    Ok(t) if t.len() <= MAX_SHOWN => Ok(ToolResult::ok(t)),
                    Ok(_) => Ok(ToolResult::error(format!("{} is too long to show. Use save_to and read the file in parts.", a.name))),
                    Err(_) => Ok(ToolResult::error(format!("{} is not text. Use save_to to copy it to a file.", a.name))),
                }
            }
            _ => match list(&h.rt, &meta.owner, Some(&meta.workspace)) {
                Ok(v) if v.is_empty() => Ok(ToolResult::ok("There are no artifacts in this workspace.")),
                Ok(v) => Ok(ToolResult::ok(v.iter().take(100).map(describe).collect::<Vec<_>>().join("\n"))),
                Err(e) => failed(e),
            },
        }
    }
}
