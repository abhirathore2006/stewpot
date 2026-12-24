//! Engine internals: live sessions and client subscriptions.

use std::sync::Arc;

use crate::engine::EngineConfig;

/// Shared engine state.
pub struct Runtime {
    /// Configuration.
    pub cfg: EngineConfig,
}

impl Runtime {
    /// Start.
    pub fn start(cfg: EngineConfig) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&cfg.data_dir)?;
        std::fs::create_dir_all(&cfg.scratch_dir)?;
        Ok(Arc::new(Runtime { cfg }))
    }

    /// Drop a client's subscriptions.
    pub fn drop_client(&self, _client_id: &str) {}

    /// Stop sessions.
    pub async fn shutdown(&self) {}
}
