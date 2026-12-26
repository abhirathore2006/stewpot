//! Building an engine from the environment: providers, sandbox, reviewer, MCP.

use std::sync::Arc;

use anyhow::{Context, Result};
use stewpot_core::provider::{ModelProvider, ProviderRegistry};
use stewpot_core::reviewer::ModelReviewer;
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::{ClientCapabilities, Notification, Scope};
use tokio::sync::mpsc;

use crate::Common;

/// Engine configuration from the common options.
pub fn engine_config(common: &Common) -> Result<EngineConfig> {
    let mut cfg = EngineConfig::from_home();
    if let Some(d) = &common.data_dir {
        cfg.data_dir = std::path::absolute(d)?;
    }
    let system = cfg!(unix).then(|| std::path::Path::new("/etc/stewpot/config.toml"));
    let storage = stewpot_core::config::StorageToml::load(&cfg.data_dir, system).map_err(anyhow::Error::msg)?;
    storage.apply(&mut cfg).map_err(anyhow::Error::msg)?;
    if let Some(d) = &common.scratch_dir {
        cfg.scratch_dir = std::path::absolute(d)?;
    }
    Ok(cfg)
}

/// Model providers from the environment, or the fake when scripted.
pub fn providers(common: &Common) -> Result<ProviderRegistry> {
    let mut reg = ProviderRegistry::new();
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

/// A fully wired engine. Each session chooses its own reviewer model for auto mode.
pub fn engine(common: &Common) -> Result<Engine> {
    engine_ext(common, false, None)
}

/// [`engine`], optionally as the long-lived service that runs schedules and timers.
pub fn engine_ext(common: &Common, service: bool, approval_wait: Option<std::time::Duration>) -> Result<Engine> {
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
    cfg.sandbox = stewpot_sandbox::detect();
    if sandbox_required() && !cfg.sandbox.is_enforcing() {
        cfg.refuse_without_sandbox = stewpot_sandbox::problem();
    }
    cfg.reviewer = Some(Arc::new(ModelReviewer::for_session(cfg.providers.clone())));
    cfg.mcp = Some(Arc::new(stewpot_mcp::McpBroker::new(Default::default())));
    Engine::new(cfg)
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
        sessions: None,
        capabilities: ClientCapabilities { approvals: true, client_tools: false, ui_formats: vec![] },
        outbound: tx,
    };
    (client, rx)
}
