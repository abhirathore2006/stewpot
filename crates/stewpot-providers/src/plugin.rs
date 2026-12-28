//! The APIs that Stewpot speaks, at an address that a plugin names (PLG-14).

use std::sync::Arc;

use async_trait::async_trait;
use stewpot_core::plugin_models::{Api, ModelAddress, ModelApis};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind};

use crate::{anthropic, http, openai};

/// Opens them.
pub struct Apis;

impl ModelApis for Apis {
    fn open(&self, at: ModelAddress) -> Arc<dyn ModelProvider> {
        Arc::new(Elsewhere(at))
    }
}

struct Elsewhere(ModelAddress);

#[async_trait]
impl ModelProvider for Elsewhere {
    fn id(&self) -> &str {
        &self.0.id
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let at = &self.0;
        let (path, body) = match at.api {
            Api::Openai => ("/chat/completions", openai::body(req, false)),
            Api::Anthropic => ("/v1/messages", anthropic::build_body(req)),
        };
        let wrong = |why: String| ProviderError::new(ProviderErrorKind::Other, why);
        // The address is not the user's own choice, so where the name leads is looked at for each request.
        let (url, client) = stewpot_net::guarded_long(&format!("{}{path}", at.base_url), at.internal, http::DEFAULT_IDLE_TIMEOUT).map_err(wrong)?;
        let mut b = client.post(url).header("accept", "text/event-stream").json(&body);
        if at.api == Api::Anthropic {
            b = b.header("anthropic-version", anthropic::ANTHROPIC_VERSION);
        }
        let secret: Vec<&str> = at.key.iter().map(|(_, v)| v.as_str()).chain(at.hide.iter().map(String::as_str)).collect();
        let secret = secret.as_slice();
        if let Some((name, value)) = &at.key {
            let mut value = reqwest::header::HeaderValue::from_str(value).map_err(|_| wrong("its key cannot be sent in a header".into()))?;
            value.set_sensitive(true);
            b = b.header(name, value);
        }
        let resp = http::checked(stewpot_net::send_directly(b).await.map_err(http::failed)?, secret).await?;
        match at.api {
            Api::Openai => openai::read(resp, &req.model, http::DEFAULT_IDLE_TIMEOUT, false, deltas, secret).await,
            Api::Anthropic => anthropic::read(resp, &req.model, http::DEFAULT_IDLE_TIMEOUT, deltas, secret).await,
        }
    }
}
