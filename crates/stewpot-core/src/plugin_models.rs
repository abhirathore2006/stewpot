//! Model providers that plugins bring without code (PLG-14): an address, the API it speaks, its models and a key.
//!
//! They are looked up each time one is asked for, and not kept from the start: a plugin that was turned off or
//! changed answers nothing more. The provider of `acme` is `plugin.acme`, which no other can be.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::credentials::CredentialStore;
use crate::plugin_manifest::ManifestV2;
pub use crate::plugin_manifest::Api;
use crate::plugins::{PluginRecord, Seal};
use crate::provider::{DeltaSink, MoreProviders, ModelEntry, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, Takes, PLUGIN_PREFIX};
use crate::session::lock;

/// An API that Stewpot speaks, at an address of a plugin.
#[derive(Clone)]
pub struct ModelAddress {
    /// The provider, `plugin.NAME`.
    pub id: String,
    /// The API it speaks.
    pub api: Api,
    /// Where it is.
    pub base_url: String,
    /// It may be on this computer or inside the user's network.
    pub internal: bool,
    /// The header that carries the key, and all of its value.
    pub key: Option<(String, String)>,
    /// Every form of the key, to take out of what the server says.
    pub hide: Vec<String>,
}

/// Speaks the APIs. The engine itself knows none.
pub trait ModelApis: Send + Sync {
    /// The provider at this address. Nothing is asked yet.
    fn open(&self, at: ModelAddress) -> Arc<dyn ModelProvider>;
}

/// A manifest that is what was approved.
type Read = (PluginRecord, Arc<Seal>, Arc<ManifestV2>);

/// The providers of the plugins that are on.
pub struct PluginModels {
    data_dir: PathBuf,
    admin: crate::admin::Place,
    credentials: Option<Arc<dyn CredentialStore>>,
    apis: Arc<dyn ModelApis>,
    read: Mutex<HashMap<String, Read>>,
}

impl PluginModels {
    /// Those of the plugins in the data folder of `cfg`.
    pub fn new(cfg: &crate::EngineConfig, apis: Arc<dyn ModelApis>) -> Self {
        PluginModels { data_dir: cfg.data_dir.clone(), admin: cfg.admin.clone(), credentials: cfg.credentials.clone(), apis, read: Default::default() }
    }

    /// The plugin, if it is on, may be used, and is what was approved.
    fn plugin(&self, name: &str) -> Result<(PluginRecord, Arc<ManifestV2>), String> {
        let rec = crate::plugins::list(&self.data_dir).into_iter().find(|r| r.name == name).ok_or_else(|| format!("the plugin {name} is not installed"))?;
        let admin = self.admin.read()?;
        admin.check_plugin(&rec)?;
        if !crate::plugins::in_use(&self.data_dir, &admin)?.contains(&rec) {
            return Err(format!("the plugin {name} is turned off"));
        }
        let had = lock(&self.read).get(name).filter(|(r, ..)| *r == rec).cloned();
        let (seal, m) = match had {
            Some((_, seal, m)) => (seal, m),
            None => {
                let (root, m) = crate::plugins::approved_v2(&self.data_dir, &rec)?.ok_or_else(|| format!("the plugin {name} has no models"))?;
                let (seal, m) = (Arc::new(Seal::new(&root, &rec.hash)), Arc::new(m));
                lock(&self.read).insert(name.into(), (rec.clone(), seal.clone(), m.clone()));
                (seal, m)
            }
        };
        seal.check()?;
        Ok((rec, m))
    }

    fn open(&self, name: &str, model: &str) -> Result<Arc<dyn ModelProvider>, String> {
        let (rec, m) = self.plugin(name)?;
        let p = m.providers.values().find(|p| p.models.iter().any(|x| x == model)).ok_or_else(|| format!("the plugin {name} has no model {model}"))?;
        let id = format!("{PLUGIN_PREFIX}{name}");
        let Some((api, url)) = p.at() else {
            if m.program.is_none() {
                return Err(format!("the plugin {name} has no program"));
            }
            let (part, _) = m.providers.iter().find(|(_, x)| *x == p).ok_or("it is gone")?;
            return Ok(Arc::new(OfProgram { id, plugin: name.into(), part: part.clone(), takes: Takes { pictures: p.pictures, pdfs: p.pdfs } }));
        };
        let filled = m.filled(&rec.settings);
        let (base_url, internal) = filled.address(url)?;
        let (mut key, mut hide) = (None, vec![]);
        if let Some(setting) = p.setting() {
            let rule = filled.key(setting, &format!("{base_url}{}", api.path()))?;
            let v = self.credentials.as_ref().and_then(|c| c.value(&rule.id)).ok_or_else(|| format!("the key {setting} is not stored any more; run: stewpot plugin set {name} {setting}"))?;
            (key, hide) = (Some((rule.header, v.header)), v.hide);
        }
        let inner = self.apis.open(ModelAddress { id, api, base_url, internal, key, hide: hide.clone() });
        Ok(Arc::new(OfPlugin { inner, hide }))
    }
}

impl MoreProviders for PluginModels {
    fn get(&self, id: &str, model: &str) -> Result<Arc<dyn ModelProvider>, String> {
        self.open(id.strip_prefix(PLUGIN_PREFIX).unwrap_or(id), model)
    }

    fn list(&self) -> Vec<(String, Result<Vec<ModelEntry>, String>)> {
        let mut out = vec![];
        for rec in crate::plugins::list(&self.data_dir).into_iter().filter(|r| r.enabled && mentions(&crate::plugins::plugins_dir(&self.data_dir).join(&r.name))) {
            let Ok((rec, m)) = self.plugin(&rec.name) else { continue };
            for p in m.providers.values() {
                // One that lacks a setting is named with what is missing, so that the user can do something about it.
                let ready = p.models.first().map_or(Ok(()), |x| self.open(&rec.name, x).map(|_| ()));
                let all = || p.models.iter().map(|id| ModelEntry { id: id.clone(), name: None, context: p.context }).collect();
                out.push((format!("{PLUGIN_PREFIX}{}", rec.name), ready.map(|()| all())));
            }
        }
        out
    }
}

/// Hides the key in what a server says went wrong: it can be in any form that a header had.
struct OfPlugin {
    inner: Arc<dyn ModelProvider>,
    hide: Vec<String>,
}

#[async_trait]
impl ModelProvider for OfPlugin {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn secrets(&self) -> Vec<String> {
        self.hide.clone()
    }

    fn takes(&self, model: &str) -> Takes {
        self.inner.takes(model)
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        self.inner.complete(req, deltas).await.map_err(|e| ProviderError { message: crate::secrets::redact(&e.message, &self.hide), ..e })
    }
}

/// Models that the program of a plugin answers for (PLG-16). It is started for whoever owns the session that asks.
struct OfProgram {
    id: String,
    plugin: String,
    part: String,
    takes: Takes,
}

/// Longest that a program has for one answer.
pub(crate) const ANSWER: std::time::Duration = std::time::Duration::from_secs(900);

#[async_trait]
impl ModelProvider for OfProgram {
    fn id(&self) -> &str {
        &self.id
    }

    fn takes(&self, _: &str) -> Takes {
        self.takes
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let other = |why: String| ProviderError::new(ProviderErrorKind::Other, why);
        let at = crate::extras::current().ok_or_else(|| other(format!("the models of the plugin {} work only in a session", self.plugin)))?;
        let owner = lock(&at.session.meta).owner.clone();
        let part = (stewpot_protocol::ProgramPart::Provider, self.part.as_str(), asked_of(req));
        let whose = crate::programs::For::flags(&owner, Some(crate::plugins::flags_of(&self.plugin, &at.session.flags)));
        let said = crate::programs::ask_in_pieces(&at.rt, whose, &self.plugin, part, ANSWER, Some(deltas.clone())).await;
        answer_of(said, &format!("the plugin {}", self.plugin), req)
    }
}

/// A request as programs get it.
pub(crate) fn asked_of(req: &ModelRequest) -> serde_json::Value {
    let tools: Vec<_> = req.tools.iter().map(|t| serde_json::json!({"name": t.name, "description": t.description, "input_schema": t.input_schema})).collect();
    serde_json::json!({"model": req.model, "system": req.system, "messages": req.messages, "tools": tools, "max_tokens": req.max_tokens, "temperature": req.temperature, "thinking_budget": req.thinking_budget})
}

/// What `who` said to it.
pub(crate) fn answer_of(said: Result<serde_json::Value, crate::programs::Failed>, who: &str, req: &ModelRequest) -> Result<ModelResponse, ProviderError> {
    let other = |why: String| ProviderError::new(ProviderErrorKind::Other, why);
    let said = said.map_err(|f| ProviderError::new(if f.retry { ProviderErrorKind::Transient } else { ProviderErrorKind::Other }, f.why))?;
    let r: Reply = serde_json::from_value(said).map_err(|e| other(format!("{who} did not give the answer of a model: {e}")))?;
    if r.message.role != stewpot_protocol::Role::Assistant {
        return Err(other(format!("{who} gave a message that is not the assistant's")));
    }
    Ok(ModelResponse { message: r.message, stop_reason: r.stop_reason, usage: r.usage, model: req.model.clone() })
}

/// What a program answers for a model.
#[derive(serde::Deserialize)]
struct Reply {
    message: stewpot_protocol::Message,
    stop_reason: stewpot_protocol::StopReason,
    #[serde(default)]
    usage: stewpot_protocol::Usage,
}

/// Stands for a model whose plugin does not answer for it, so that the turn ends with the reason (PLG-11).
pub(crate) struct Gone {
    pub id: String,
    pub why: String,
}

#[async_trait]
impl ModelProvider for Gone {
    fn id(&self) -> &str {
        &self.id
    }

    async fn complete(&self, _: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        Err(ProviderError::new(ProviderErrorKind::Other, self.why.clone()))
    }
}

/// Whether the key goes with every request to this address.
pub(crate) fn covers(rule: &crate::credentials::CredentialRule, url: &url::Url) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let here = rule.hosts.iter().any(|(h, port)| *h == host && Some(*port) == url.port_or_known_default());
    let below = |p: &str| url.path().strip_prefix(p).is_some_and(|rest| p.ends_with('/') || rest.is_empty() || rest.starts_with('/'));
    here && (rule.methods.is_empty() || rule.methods.iter().any(|m| m == "POST")) && rule.path.as_deref().is_none_or(below)
}

/// Whether a plugin has a file at all that could bring a model.
pub(crate) fn mentions(root: &Path) -> bool {
    std::fs::read_to_string(root.join(crate::plugins::MANIFEST)).is_ok_and(|t| t.contains("providers"))
}
