//! Building an engine from the environment: providers, sandbox, reviewer, MCP.

use std::sync::Arc;

use anyhow::{bail, Context, Result};
use stewpot_core::provider::{ModelProvider, ProviderRegistry};
use stewpot_core::reviewer::ModelReviewer;
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::{ClientCapabilities, Notification, RpcError, Scope};
use tokio::sync::mpsc;

use crate::remote::Remote;
use crate::Common;

/// The configuration without its storage, and the storage settings.
pub fn storage_config(common: &Common) -> Result<(EngineConfig, stewpot_core::config::StorageToml)> {
    let mut cfg = EngineConfig::from_home();
    if let Some(d) = &common.data_dir {
        cfg.data_dir = std::path::absolute(d)?;
    }
    cfg.backends = Some(Arc::new(stewpot_storage::Remote));
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    let storage = stewpot_core::config::StorageToml::load(&cfg.data_dir, &admin).map_err(anyhow::Error::msg)?;
    Ok((cfg, storage))
}

/// Engine configuration from the common options.
pub fn engine_config(common: &Common) -> Result<EngineConfig> {
    let (mut cfg, storage) = storage_config(common)?;
    storage.apply(&mut cfg).map_err(anyhow::Error::msg)?;
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    for (given, key, option) in [(&common.scratch_dir, "storage.scratch", "--scratch-dir"), (&common.copies_dir, "storage.copies", "--copies-dir")] {
        if given.is_some() && admin.locked(key) {
            bail!("the administrator of this computer locked {key}, so {option} cannot be used");
        }
    }
    if let Some(d) = &common.scratch_dir {
        cfg.scratch_dir = std::path::absolute(d)?;
    }
    if let Some(d) = &common.copies_dir {
        cfg.copies_dir = std::path::absolute(d)?;
    }
    cfg.credentials = Some(Arc::new(crate::credentials::Stored(cfg.data_dir.clone())));
    Ok(cfg)
}

/// What confines the commands of agents: the program or container that the options, the user or the administrator name, or
/// else the sandbox of the system. One that does not hold is an error: nothing else takes its place unasked.
pub fn sandbox(cfg: &EngineConfig, common: Option<&Common>) -> Result<Arc<dyn stewpot_core::sandbox::Sandbox>> {
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    let theirs = (admin.cfg.sandbox.program.clone(), admin.cfg.sandbox.container.clone());
    // It is one choice, so who may not make the one cannot get around it with the other.
    let locked = ["sandbox.program", "sandbox.container"].into_iter().find(|k| admin.locked(k));
    let users = stewpot_core::config::user_file(&cfg.data_dir, &admin).map_err(anyhow::Error::msg)?.sandbox;
    let options = common.map(|c| (c.sandbox_program.clone(), c.sandbox_container.clone())).unwrap_or_default();
    if let (Some(key), true) = (locked, options.0.is_some() || options.1.is_some()) {
        bail!("the administrator of this computer locked {key}, so --sandbox-{} cannot be used", if options.0.is_some() { "program" } else { "container" });
    }
    let (program, container, administrators) = match (options, (users.program, users.container)) {
        ((None, None), users) if locked.is_none() && (users.0.is_some() || users.1.is_some()) => (users.0.map(std::path::PathBuf::from), users.1, false),
        ((None, None), _) => (theirs.0.map(std::path::PathBuf::from), theirs.1, true),
        ((program, image), users) => {
            // How containers are run here stays as it was set.
            let set = users.1.or(theirs.1);
            let container = image.map(|image| stewpot_core::config::ContainerToml { image, program: set.as_ref().and_then(|c| c.program.clone()), runtime: set.and_then(|c| c.runtime) });
            (program.map(std::path::absolute).transpose()?, container, false)
        }
    };
    Ok(match (program, container) {
        (Some(_), Some(_)) => bail!("commands can run in a sandbox program or in a container, so name only one of the two"),
        (Some(program), None) => {
            let program = program.strip_prefix("~").map(|p| cfg.home.join(p)).unwrap_or(program);
            Arc::new(stewpot_sandbox::ProgramSandbox::open(&program, administrators).map_err(anyhow::Error::msg)?)
        }
        (None, Some(c)) => Arc::new(stewpot_sandbox::ContainerSandbox::open(stewpot_sandbox::Container { image: c.image, program: c.program, runtime: c.runtime }).map_err(anyhow::Error::msg)?),
        (None, None) => stewpot_sandbox::detect(),
    })
}

/// Model providers from the environment, or the fake when scripted.
pub fn providers(common: &Common) -> Result<ProviderRegistry> {
    let mut reg = ProviderRegistry::new();
    reg.set_more(Arc::new(stewpot_core::plugin_models::PluginModels::new(&engine_config(common)?, Arc::new(stewpot_providers::Apis))));
    if let Some(script) = &common.fake_model {
        let fake = stewpot_providers::FakeProvider::from_file(script)
            .with_context(|| format!("reading fake model script {}", script.display()))?;
        reg.add(Arc::new(fake));
        reg.set_default("fake", "fake-model");
        return Ok(reg);
    }
    let mut default: Option<(String, String)> = None;
    // Keys in the environment win over those from `stewpot login`.
    let data_dir = engine_config(common)?.data_dir;
    if let Ok(p) = stewpot_providers::AnthropicProvider::from_env_or(stewpot_auth::model_key(&data_dir, "anthropic")?.map(|k| k.key)) {
        reg.add(Arc::new(p));
        default = Some(("anthropic".into(), stewpot_providers::DEFAULT_ANTHROPIC_MODEL.into()));
    }
    let in_env = |k: &str| std::env::var(k).is_ok_and(|v| !v.trim().is_empty());
    let stored = stewpot_auth::model_key(&data_dir, "openai")?.filter(|_| !in_env("OPENAI_API_KEY"));
    if stored.is_some() || in_env("OPENAI_API_KEY") || in_env("OPENAI_BASE_URL") {
        let p = match stored {
            // It goes to the address it was given for, and nowhere else.
            Some(k) => stewpot_providers::OpenAiProvider::new("openai", k.base_url.unwrap_or_else(|| stewpot_providers::DEFAULT_OPENAI_BASE_URL.into()), Some(k.key)),
            None => stewpot_providers::OpenAiProvider::from_env(),
        };
        let id = p.id().to_string();
        reg.add(Arc::new(p));
        if default.is_none() {
            let model = std::env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-5".into());
            default = Some((id, model));
        }
    }
    let chatgpt = stewpot_providers::ChatGptProvider::new(&data_dir);
    if let Some(models) = chatgpt.models() {
        reg.add(Arc::new(chatgpt));
        // Keys set in the environment come first: they were there before the sign-in.
        if let (None, Some(m)) = (&default, models.first()) {
            default = Some(("chatgpt".into(), m.slug.clone()));
        }
    }
    if let Ok(m) = std::env::var("STEWPOT_MODEL") {
        if let Some((p, model)) = m.split_once('/') {
            default = Some((p.into(), model.into()));
        }
    }
    if let Some((p, m)) = default {
        reg.set_default(&p, &m);
    }
    Ok(reg)
}

/// Secrets that tools may ask for, and all those that must not show up in what sessions keep: the
/// tokens of MCP servers and the credentials of commands too, which no tool can ask for.
struct Secrets {
    env: stewpot_core::secrets::EnvSecrets,
    sign_ins: stewpot_mcp::SignIns,
    credentials: crate::credentials::Stored,
}

impl stewpot_core::secrets::SecretsBroker for Secrets {
    fn get(&self, name: &str) -> Option<String> {
        self.env.get(name)
    }

    fn known_values(&self) -> Vec<String> {
        // The key for dictation too: no model provider names that one.
        let dictation = stewpot_auth::model_key(&self.credentials.0, "dictation").ok().flatten().map(|k| k.key);
        [dictation.into_iter().collect(), self.env.known_values(), self.sign_ins.secrets(), self.credentials.secrets()].concat()
    }
}

/// Keys that must not leave with telemetry: stored model keys, and variables that look like they
/// hold one.
fn keys(data_dir: &std::path::Path) -> Vec<String> {
    let stored = ["anthropic", "openai", "dictation"].into_iter().filter_map(|p| stewpot_auth::model_key(data_dir, p).ok().flatten()).map(|k| k.key);
    let named = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    let secret = named.filter(|(k, v)| v.len() >= 8 && holds_a_key(k)).map(|(_, v)| v);
    stored.chain(secret).collect()
}

/// Whether a variable of this name looks like it holds a secret.
pub fn holds_a_key(name: &str) -> bool {
    let name = name.to_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL"].iter().any(|w| name.contains(w))
}

/// An engine that changes plugins and hooks and runs nothing. Collectors that get the audit log hear of it.
pub fn engine_for_changes(mut cfg: EngineConfig) -> Result<Engine> {
    cfg.providers = Default::default();
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    for to in stewpot_server::OtlpSettings::all(&cfg.data_dir, &admin, &cfg.admin).context("telemetry")? {
        if to.signals.contains(&stewpot_core::config::Signal::Logs) {
            if to.plugin.is_some() {
                cfg.sandbox = sandbox(&cfg, None)?;
            }
            cfg.telemetry.push(stewpot_server::Otlp::start(to, cfg.secrets.clone(), keys(&cfg.data_dir)));
        }
    }
    Engine::new(cfg)
}

/// Send what the collectors have not got, before the process ends.
pub async fn send_changes(engine: &Engine) {
    engine.shutdown().await;
}

/// A fully wired engine. Each session chooses its own reviewer model for auto mode.
pub fn engine(common: &Common) -> Result<Engine> {
    engine_ext(common, false, None)
}

/// The configuration with models, sandbox and reviewer, for work that reaches nothing else.
pub fn config_for_evaluation(common: &Common) -> Result<EngineConfig> {
    let mut cfg = engine_config(common)?;
    cfg.providers = providers(common)?;
    cfg.sandbox = sandbox(&cfg, Some(common))?;
    let sign_ins = stewpot_mcp::SignIns::new(&cfg.data_dir);
    cfg.secrets = Arc::new(Secrets { env: Default::default(), sign_ins, credentials: crate::credentials::Stored(cfg.data_dir.clone()) });
    cfg.reviewer = Some(Arc::new(ModelReviewer::for_session(cfg.providers.clone())));
    Ok(cfg)
}

/// [`engine`], optionally as the long-lived service that runs schedules and timers.
pub fn engine_ext(common: &Common, service: bool, approval_wait: Option<std::time::Duration>) -> Result<Engine> {
    engine_with(common, service, approval_wait, false)
}

fn engine_with(common: &Common, service: bool, approval_wait: Option<std::time::Duration>, for_programs: bool) -> Result<Engine> {
    let mut cfg = engine_config(common)?;
    cfg.service = service;
    if let Some(t) = approval_wait {
        cfg.approval_timeout = t;
    }
    if service {
        // Under the 30 s most process managers wait before killing a process.
        cfg.shutdown_grace = std::time::Duration::from_secs(20);
    }
    cfg.providers = providers(common)?;
    cfg.sandbox = sandbox(&cfg, Some(common))?;
    if sandbox_required() && !cfg.sandbox.is_enforcing() {
        cfg.refuse_without_sandbox = stewpot_sandbox::problem();
    }
    let sign_ins = stewpot_mcp::SignIns::new(&cfg.data_dir);
    cfg.secrets = Arc::new(Secrets { env: Default::default(), sign_ins: sign_ins.clone(), credentials: crate::credentials::Stored(cfg.data_dir.clone()) });
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    for to in stewpot_server::OtlpSettings::all(&cfg.data_dir, &admin, &cfg.admin).context("telemetry")? {
        cfg.telemetry.push(stewpot_server::Otlp::start(to, cfg.secrets.clone(), [keys(&cfg.data_dir), cfg.open_store().secrets()].concat()));
    }
    cfg.trace = Some(stewpot_server::trace);
    cfg.webhooks = Some(Arc::new(stewpot_server::HttpWebhooks::default()));
    cfg.speech = Some(Arc::new(crate::dictation::Server(cfg.data_dir.clone())));
    cfg.push = Some(Arc::new(stewpot_server::WebPush::new(&cfg.data_dir)));
    cfg.reviewer = Some(Arc::new(ModelReviewer::for_session(cfg.providers.clone())));
    cfg.mcp = Some(Arc::new(stewpot_mcp::McpBroker::new(stewpot_mcp::BrokerConfig {
        sign_ins_of: Some(stewpot_server::current_user()),
        client: stewpot_mcp::ClientOptions { sign_ins: Some(sign_ins), pages: true, ..Default::default() },
        ..Default::default()
    })));
    cfg.external = Some(Arc::new(stewpot_adapters::ExternalAgents::default()));
    // An external agent that starts Stewpot again passes this on, so that they cannot start each other
    // without an end. What is not a number counts as deep.
    cfg.depth = depth();
    cfg.answers_elsewhere = for_programs;
    Engine::new(cfg)
}

/// How many agents called each other before this process.
pub fn depth() -> usize {
    std::env::var(stewpot_core::external_agents::DEPTH_VAR).map_or(0, |d| d.trim().parse().unwrap_or(usize::MAX / 2))
}

/// An engine for a program that gives work: only the user answers its requests, from elsewhere.
pub fn engine_for_programs(common: &Common, approval_wait: std::time::Duration) -> Result<Engine> {
    engine_with(common, false, Some(approval_wait), true)
}

/// Where commands go: an engine in this process, or a Stewpot on another computer.
#[derive(Clone)]
pub enum Backend {
    Local(Engine, ClientCtx),
    Remote(Remote),
}

/// How patient a remote connection is.
#[derive(Clone, Copy)]
pub enum Patience {
    /// The full interface: it shows that the link is down, and looks for it as long as it is open.
    Watching,
    /// Commands and scripts: wait, but not forever.
    Waiting,
}

/// What the other Stewpot is called, also when `--remote` gave no name and there is only one.
pub fn name_of(common: &Common, given: &str) -> String {
    let all = engine_config(common).ok().and_then(|c| stewpot_auth::remotes(&c.data_dir).ok()).unwrap_or_default();
    match all.keys().next() {
        Some(one) if given == "default" && all.len() == 1 => one.clone(),
        _ => given.to_string(),
    }
}

impl Backend {
    /// The backend the options name.
    pub async fn open(common: &Common, patience: Patience) -> Result<(Backend, mpsc::UnboundedReceiver<Notification>)> {
        let Some(name) = common.remote() else {
            let engine = engine(common)?;
            let (ctx, rx) = local_client(&engine, Scope::ALL.to_vec());
            return Ok((Backend::Local(engine, ctx), rx));
        };
        let mut all = stewpot_auth::remotes(&engine_config(common)?.data_dir)?;
        let names = all.keys().cloned().collect::<Vec<_>>().join(", ");
        let name = match name {
            "default" if !all.contains_key("default") => match all.len() {
                1 => names.clone(),
                0 => bail!("this computer is not signed in to another Stewpot; run: stewpot connect"),
                _ => bail!("say which one, such as --remote={}: {names}", all.keys().next().map_or("", |k| k)),
            },
            n => n.to_string(),
        };
        let Some(login) = all.remove(&name) else { bail!("this computer is not signed in to {name:?}{}", if names.is_empty() { String::new() } else { format!("; it is to: {names}") }) };
        let (tx, rx) = mpsc::unbounded_channel();
        let (calls, link) = match patience {
            Patience::Watching => (Some(std::time::Duration::from_secs(15)), None),
            Patience::Waiting => (None, Some(std::time::Duration::from_secs(600))),
        };
        Ok((Backend::Remote(Remote::open(&name, login, calls, link, tx).await?), rx))
    }

    pub async fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, RpcError> {
        match self {
            Backend::Local(engine, ctx) => engine.handle(ctx, method, params).await,
            Backend::Remote(r) => r.call(method, params).await,
        }
    }

    pub fn remote(&self) -> Option<&Remote> {
        match self {
            Backend::Local(..) => None,
            Backend::Remote(r) => Some(r),
        }
    }

    /// The folder to work in, as the computer that does the work names it.
    pub fn folder(&self, given: Option<&std::path::Path>) -> Result<String> {
        let Some(r) = self.remote() else {
            let p = match given {
                Some(p) => std::path::absolute(p)?,
                None => std::env::current_dir()?,
            };
            return Ok(p.display().to_string());
        };
        match (given, r.folder()) {
            (Some(p), _) => Ok(p.display().to_string()),
            (None, Some(f)) => Ok(f.to_string()),
            (None, None) => bail!("name a folder on {0}, or set the usual one: stewpot connect --name {0} --folder /work", r.name()),
        }
    }

    /// How long the first events of a new session may take.
    pub fn first_events(&self) -> std::time::Duration {
        std::time::Duration::from_millis(if self.remote().is_some() { 3000 } else { 50 })
    }

    /// Stop the engine in this process. A Stewpot elsewhere goes on.
    pub async fn shutdown(&self) {
        if let Backend::Local(engine, _) = self {
            engine.shutdown().await;
        }
    }
}

/// Why commands are not confined, if they are not.
pub fn sandbox_problem(common: &Common) -> Result<Option<String>> {
    let sandbox = sandbox(&engine_config(common)?, Some(common))?;
    Ok(if sandbox.is_enforcing() { None } else { stewpot_sandbox::problem() })
}

/// Set in the container image: no session may run without a sandbox.
pub fn sandbox_required() -> bool {
    std::env::var("STEWPOT_REQUIRE_SANDBOX").is_ok_and(|v| !matches!(v.trim(), "" | "0" | "false" | "no"))
}

/// An in-process client with every given scope.
pub fn local_client(_engine: &Engine, scopes: Vec<Scope>) -> (ClientCtx, mpsc::UnboundedReceiver<Notification>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: format!("cli_{}", std::process::id()),
        owner: stewpot_server::current_user(),
        scopes,
        sessions: None, agent: None,
        capabilities: ClientCapabilities { approvals: true, client_tools: false, ui_formats: vec![] },
        outbound: tx,
    };
    (client, rx)
}
