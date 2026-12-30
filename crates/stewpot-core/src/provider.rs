//! The `ModelProvider` interface (MDL-1) and the retrying, falling-back wrapper (MDL-3).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use stewpot_protocol::{Message, StopReason, Usage};
use tokio::sync::mpsc;

/// A tool as offered to the model. `name` is already in wire form (see [`wire_name`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    /// Wire name, matching `^[a-zA-Z0-9_-]{1,64}$`.
    pub name: String,
    /// Description.
    pub description: String,
    /// Input JSON Schema.
    pub input_schema: serde_json::Value,
}

/// Turn a namespaced tool name (`core.read`) into the form model APIs accept (`core__read`).
pub fn wire_name(name: &str) -> String {
    let s: String = name
        .replace('.', "__")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    s.chars().take(64).collect()
}

/// One request to a model.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    /// Model name, without the provider prefix.
    pub model: String,
    /// System prompt. Kept stable so the prefix stays cacheable (MDL-5).
    pub system: String,
    /// Conversation.
    pub messages: Vec<Message>,
    /// Tools offered.
    pub tools: Vec<ToolDef>,
    /// Output token limit.
    pub max_tokens: u32,
    /// Sampling temperature.
    pub temperature: Option<f32>,
    /// Reasoning budget in tokens, for providers that support it.
    pub thinking_budget: Option<u32>,
}

/// A complete model reply.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelResponse {
    /// The assistant message.
    pub message: Message,
    /// Why it stopped.
    pub stop_reason: StopReason,
    /// Usage, with cost filled in when the price is known.
    pub usage: Usage,
    /// Model that answered.
    pub model: String,
}

/// A streamed fragment.
#[derive(Clone, Debug, PartialEq)]
pub enum StreamDelta {
    /// Answer text.
    Text(String),
    /// Reasoning text.
    Thinking(String),
}

/// Where providers send streamed fragments.
pub type DeltaSink = mpsc::UnboundedSender<StreamDelta>;

/// Kind of provider error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderErrorKind {
    /// Network or server error; retry.
    Transient,
    /// Rate limited; retry after a wait.
    RateLimited,
    /// Bad or missing credentials.
    Auth,
    /// The request was invalid.
    InvalidRequest,
    /// The context is too long for the model.
    ContextTooLong,
    /// Anything else.
    Other,
}

impl ProviderErrorKind {
    /// A short name, for telemetry.
    pub fn name(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::RateLimited => "rate_limited",
            Self::Auth => "auth",
            Self::InvalidRequest => "invalid_request",
            Self::ContextTooLong => "context_too_long",
            Self::Other => "other",
        }
    }
}

/// A provider error.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct ProviderError {
    /// Kind.
    pub kind: ProviderErrorKind,
    /// Message, never containing credentials.
    pub message: String,
    /// Suggested wait.
    pub retry_after: Option<Duration>,
}

impl ProviderError {
    /// Build an error.
    pub fn new(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        ProviderError { kind, message: message.into(), retry_after: None }
    }

    /// Whether retrying can help.
    pub fn retryable(&self) -> bool {
        matches!(self.kind, ProviderErrorKind::Transient | ProviderErrorKind::RateLimited)
    }
}

/// A model in a provider's own list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelEntry {
    /// ID, without the provider.
    pub id: String,
    /// Name for people.
    pub name: Option<String>,
    /// Tokens of context.
    pub context: Option<u64>,
}

/// Which files a model takes besides text (ATT-6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Takes {
    /// Pictures.
    pub pictures: bool,
    /// PDFs as they are. Any model gets the text of one.
    pub pdfs: bool,
}

/// A model API.
#[async_trait]
pub trait ModelProvider: Send + Sync {
    /// Provider ID, such as `anthropic`, `openai` or `fake`.
    fn id(&self) -> &str;

    /// The keys it holds, so that they can be hidden wherever they turn up.
    fn secrets(&self) -> Vec<String> {
        vec![]
    }

    /// The models it has, where it can say so: ID, name for people, and tokens of context.
    async fn models(&self) -> Result<Vec<ModelEntry>, ProviderError> {
        Err(ProviderError::new(ProviderErrorKind::Other, "this provider has no list"))
    }

    /// What texts mean, as numbers: one list for each text, in their order (CLD-26).
    async fn embed(&self, _model: &str, _texts: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        Err(ProviderError::new(ProviderErrorKind::Other, "this provider cannot compare texts by meaning"))
    }

    /// Which files a model of its takes. Nothing, when that is not known.
    fn takes(&self, _model: &str) -> Takes {
        Takes::default()
    }

    /// Run one request, streaming fragments to `deltas`, and return the full reply.
    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError>;
}

/// Providers by ID, and resolution of `provider/model` strings.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: HashMap<String, Arc<dyn ModelProvider>>,
    /// Those of plugins, which come and go.
    more: Option<Arc<dyn MoreProviders>>,
    default_provider: Option<String>,
    default_model: Option<String>,
}

/// Providers that are looked up each time.
pub trait MoreProviders: Send + Sync {
    /// The one with this ID for this model. The error is for the user.
    fn get(&self, id: &str, model: &str) -> Result<Arc<dyn ModelProvider>, String>;
    /// The models of all, by provider, or why one cannot be used.
    fn list(&self) -> Vec<(String, Result<Vec<ModelEntry>, String>)>;
}

/// What the ID of a plugin's provider begins with: `plugin.NAME`.
pub const PLUGIN_PREFIX: &str = "plugin.";
/// What the ID of one that a connected program serves begins with: `client.NAME`.
pub const CLIENT_PREFIX: &str = "client.";

impl ProviderRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a provider. The first one added becomes the default.
    pub fn add(&mut self, p: Arc<dyn ModelProvider>) {
        let id = p.id().to_string();
        if self.default_provider.is_none() {
            self.default_provider = Some(id.clone());
        }
        self.providers.insert(id, p);
    }

    /// Set the default provider and model.
    pub fn set_default(&mut self, provider: &str, model: &str) {
        self.default_provider = Some(provider.into());
        self.default_model = Some(model.into());
    }

    /// Default model string, as `provider/model`.
    pub fn default_model(&self) -> Option<String> {
        match (&self.default_provider, &self.default_model) {
            (Some(p), Some(m)) => Some(format!("{p}/{m}")),
            _ => None,
        }
    }

    /// Resolve `provider/model` or a bare model name to a provider and model.
    pub fn resolve(&self, spec: &str) -> Option<(Arc<dyn ModelProvider>, String)> {
        // Not a model, so no provider is asked for one of that name.
        if spec.starts_with(crate::external_agents::PREFIX) {
            return None;
        }
        // One of a plugin, which nothing else can be. When it is off or gone, the conversation goes to nobody else.
        if spec.starts_with(PLUGIN_PREFIX) {
            return self.of_plugin(spec).ok();
        }
        // Whether somebody serves it is known only when it is asked.
        if spec.starts_with(CLIENT_PREFIX) {
            return crate::client_parts::model_of(spec).map(|(name, m)| (Arc::new(crate::client_parts::OfClient::new(name)) as Arc<dyn ModelProvider>, m.to_string()));
        }
        if let Some((p, m)) = spec.split_once('/') {
            if let Some(prov) = self.providers.get(p) {
                return Some((prov.clone(), m.to_string()));
            }
        }
        let p = self.default_provider.as_ref()?;
        Some((self.providers.get(p)?.clone(), spec.to_string()))
    }

    fn of_plugin(&self, spec: &str) -> Result<(Arc<dyn ModelProvider>, String), String> {
        let (id, model) = spec.split_once('/').ok_or("write plugin.NAME/MODEL")?;
        let p = self.more.as_ref().ok_or("models of plugins cannot be used here")?.get(id, model)?;
        Ok((p, model.into()))
    }

    /// Why there is no provider for a model that [`resolve`](Self::resolve) does not know.
    pub fn missing(&self, spec: &str) -> String {
        match spec.starts_with(PLUGIN_PREFIX).then(|| self.of_plugin(spec).err()).flatten() {
            Some(why) => format!("no provider for model {spec}: {why}"),
            None if spec.starts_with(CLIENT_PREFIX) => format!("no provider for model {spec}: write client.NAME/MODEL"),
            None => format!("no provider for model {spec}"),
        }
    }

    /// Look up providers of plugins there.
    pub fn set_more(&mut self, more: Arc<dyn MoreProviders>) {
        self.more = Some(more);
    }

    /// The models of plugins, by provider.
    pub fn of_plugins(&self) -> Vec<(String, Result<Vec<ModelEntry>, String>)> {
        self.more.as_ref().map(|m| m.list()).unwrap_or_default()
    }

    /// The keys the providers hold. Those of plugins are among the stored credentials.
    pub fn secrets(&self) -> Vec<String> {
        self.providers.values().flat_map(|p| p.secrets()).collect()
    }

    /// All providers, without those of plugins.
    pub fn all(&self) -> Vec<Arc<dyn ModelProvider>> {
        self.ids().iter().filter_map(|i| self.providers.get(i).cloned()).collect()
    }

    /// Provider IDs.
    pub fn ids(&self) -> Vec<String> {
        let mut v: Vec<_> = self.providers.keys().cloned().collect();
        v.sort();
        v
    }
}

/// Retries transient errors with exponential backoff, then tries each fallback in
/// order (MDL-3).
pub struct RetryingProvider {
    chain: Vec<(Arc<dyn ModelProvider>, String)>,
    max_retries: u32,
    base_delay: Duration,
    /// Puts attached files into a request, as the model that is asked takes them.
    files: Option<Arc<crate::attachments::Files>>,
    /// Position in the chain of the one asked last.
    asked: std::sync::atomic::AtomicUsize,
}

/// Longest wait that a provider may ask for before the same one is tried again.
const MAX_WAIT: Duration = Duration::from_secs(300);

impl RetryingProvider {
    /// A chain: the primary first, then fallbacks.
    pub fn new(chain: Vec<(Arc<dyn ModelProvider>, String)>) -> Self {
        RetryingProvider { chain, max_retries: 3, base_delay: Duration::from_millis(500), files: None, asked: Default::default() }
    }

    /// Set retry count and base delay.
    pub fn with_retries(mut self, max_retries: u32, base_delay: Duration) -> Self {
        self.max_retries = max_retries;
        self.base_delay = base_delay;
        self
    }

    /// Requests can refer to files of a session.
    pub(crate) fn with_files(mut self, files: crate::attachments::Files) -> Self {
        self.files = Some(Arc::new(files));
        self
    }

    /// Whether the first model takes PDFs as they are, for an estimate.
    pub(crate) fn takes_pdfs(&self) -> bool {
        self.files.as_ref().zip(self.chain.first()).is_some_and(|(f, (p, m))| f.takes(&**p, m).pdfs)
    }

    /// Provider and model asked last.
    pub fn asked(&self) -> (&str, &str) {
        let at = self.asked.load(std::sync::atomic::Ordering::Relaxed);
        self.chain.get(at).map_or(("none", ""), |(p, m)| (p.id(), m))
    }

    /// Run the request through the chain.
    pub async fn complete(
        &self,
        req: &ModelRequest,
        deltas: &DeltaSink,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ModelResponse, ProviderError> {
        let mut last = ProviderError::new(ProviderErrorKind::Other, "no provider configured");
        for (i, (provider, model)) in self.chain.iter().enumerate() {
            self.asked.store(i, std::sync::atomic::Ordering::Relaxed);
            if let Err(why) = crate::reach::model(provider.id(), model) {
                last = ProviderError::new(ProviderErrorKind::Auth, why);
                continue;
            }
            let mut r = req.clone();
            r.model = model.clone();
            if let Some(files) = self.files.clone() {
                // Here, because another thread does not know the session.
                let (takes, m) = (files.takes(&**provider, model), format!("{}/{model}", provider.id()));
                let filled = tokio::task::spawn_blocking(move || files.fill(&mut r, takes, &m, i > 0).map(|()| r)).await;
                r = match filled.unwrap_or_else(|e| Err(e.to_string())) {
                    Ok(r) => r,
                    Err(why) => {
                        // Why the first one failed says more.
                        tracing::warn!(provider = provider.id(), "not asked: {why}");
                        if i == 0 {
                            last = ProviderError::new(ProviderErrorKind::InvalidRequest, why);
                        }
                        continue;
                    }
                };
            }
            for attempt in 0..=self.max_retries {
                let result = tokio::select! {
                    res = provider.complete(&r, deltas) => res,
                    _ = cancel.cancelled() => return Err(ProviderError::new(ProviderErrorKind::Other, "interrupted")),
                };
                match result {
                    Ok(resp) => return Ok(resp),
                    // Asked to wait for long, the next one is better, and after the last one the user hears it.
                    Err(e) if e.retryable() && attempt < self.max_retries && e.retry_after.is_none_or(|w| w <= MAX_WAIT) => {
                        let wait = e.retry_after.unwrap_or(self.base_delay * 2u32.pow(attempt));
                        tracing::warn!(provider = provider.id(), attempt, "retrying after {e}");
                        tokio::select! {
                            _ = tokio::time::sleep(wait) => {}
                            _ = cancel.cancelled() => return Err(ProviderError::new(ProviderErrorKind::Other, "interrupted")),
                        }
                    }
                    Err(e) => {
                        last = e;
                        break;
                    }
                }
            }
            // Any failure of one provider, after its retries, moves on to the next.
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Always fails in the same way, and counts how often it is asked.
    struct Broken(ProviderErrorKind, std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl ModelProvider for Broken {
        fn id(&self) -> &str {
            "broken"
        }
        async fn complete(&self, _: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(ProviderError::new(self.0, "no"))
        }
    }

    /// Answers with the model it was asked for.
    struct Works;

    #[async_trait]
    impl ModelProvider for Works {
        fn id(&self) -> &str {
            "works"
        }
        async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
            Ok(ModelResponse { message: Message::assistant_text("hi"), stop_reason: stewpot_protocol::StopReason::EndTurn, usage: Default::default(), model: req.model.clone() })
        }
    }

    #[test]
    fn what_a_plugins_provider_was_to_get_goes_to_no_other() {
        let mut r = ProviderRegistry::new();
        r.add(Arc::new(Works));
        assert_eq!(r.resolve("other/model").unwrap().1, "other/model", "the default takes any other name");
        assert!(r.resolve("plugin.acme/large").is_none());
    }

    #[tokio::test]
    async fn what_may_pass_is_tried_again_and_then_the_next_one_answers() {
        let req = ModelRequest { model: String::new(), system: String::new(), messages: vec![], tools: vec![], max_tokens: 1, temperature: None, thinking_budget: None };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for (kind, asked) in [(ProviderErrorKind::RateLimited, 3), (ProviderErrorKind::Transient, 3), (ProviderErrorKind::Auth, 1)] {
            let broken = Arc::new(Broken(kind, Default::default()));
            let chain = RetryingProvider::new(vec![(broken.clone(), "a".into()), (Arc::new(Works), "b".into())]).with_retries(2, Duration::from_millis(1));
            let r = chain.complete(&req, &tx, &Default::default()).await.unwrap();
            assert_eq!((broken.1.load(std::sync::atomic::Ordering::SeqCst), r.model.as_str(), chain.asked()), (asked, "b", ("works", "b")));
            let alone = RetryingProvider::new(vec![(broken, "a".into())]).with_retries(0, Duration::ZERO);
            assert_eq!(alone.complete(&req, &tx, &Default::default()).await.err().unwrap().kind, kind);
        }
    }

    /// A provider that says "in an hour" does not hold up the turn for one.
    #[tokio::test]
    async fn nobody_waits_for_long() {
        struct Later;
        #[async_trait]
        impl ModelProvider for Later {
            fn id(&self) -> &str {
                "later"
            }
            async fn complete(&self, _: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
                Err(ProviderError { retry_after: Some(Duration::from_secs(3600)), ..ProviderError::new(ProviderErrorKind::RateLimited, "in an hour") })
            }
        }
        let req = ModelRequest { model: String::new(), system: String::new(), messages: vec![], tools: vec![], max_tokens: 1, temperature: None, thinking_budget: None };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Default::default();
        let chain = RetryingProvider::new(vec![(Arc::new(Later), "a".into()), (Arc::new(Works), "b".into())]);
        let r = tokio::time::timeout(Duration::from_secs(5), chain.complete(&req, &tx, &cancel)).await;
        assert_eq!(r.expect("waits").unwrap().model, "b");
    }

    #[test]
    fn wire_names() {
        assert_eq!(wire_name("core.read"), "core__read");
        assert_eq!(wire_name("mcp.git hub.x"), "mcp__git_hub__x");
        assert!(wire_name(&"a".repeat(100)).len() <= 64);
    }
}
