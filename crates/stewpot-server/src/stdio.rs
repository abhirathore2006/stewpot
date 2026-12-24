//! The stdio transport (PROTO-2, CSEC-2).
//!
//! Newline-delimited JSON-RPC on stdin/stdout. Only the spawning process can write
//! to our stdin, so trust extends to it alone: it gets the scopes the caller passes
//! and the current OS user as owner. Nothing but protocol frames goes to stdout;
//! the embedding binary must send logs to stderr.

use stewpot_core::Engine;
use stewpot_protocol::Scope;

use crate::conn::{run_lines, AuthMode, ConnConfig, Identity};

/// The current OS user name, used as the owner of stdio clients.
pub fn current_user() -> String {
    ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty() && s.len() <= 256)
        .unwrap_or_else(|| "local".to_string())
}

/// Serve one client on stdin/stdout until stdin closes.
pub async fn serve_stdio(engine: Engine, scopes: Vec<Scope>) {
    serve_stdio_with(engine, scopes, ConnConfig::default()).await
}

/// [`serve_stdio`] with custom limits.
pub async fn serve_stdio_with(engine: Engine, scopes: Vec<Scope>, cfg: ConnConfig) {
    let identity = Identity {
        owner: current_user(),
        scopes,
        sessions: None,
    };
    run_lines(
        engine,
        tokio::io::stdin(),
        tokio::io::stdout(),
        AuthMode::Trusted(identity),
        cfg,
    )
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn current_user_is_never_empty() {
        assert!(!super::current_user().is_empty());
    }
}
