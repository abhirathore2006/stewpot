//! The stdio transport (PROTO-2, CSEC-2).
//!
//! Newline-delimited JSON-RPC on stdin/stdout. Only the spawning process can write
//! to our stdin, so trust extends to it alone: it gets the scopes the caller passes
//! and the current OS user as owner. Nothing but protocol frames goes to stdout;
//! the embedding binary must send logs to stderr.

use stewpot_core::Engine;
use stewpot_protocol::Scope;

use crate::conn::{run_lines, AuthMode, ConnConfig, Identity};

pub use stewpot_auth::current_user;

/// Serve one client on stdin/stdout until stdin closes.
pub async fn serve_stdio(engine: Engine, scopes: Vec<Scope>) {
    serve_stdio_with(engine, scopes, ConnConfig::default()).await
}

/// [`serve_stdio`] with custom limits.
pub async fn serve_stdio_with(engine: Engine, scopes: Vec<Scope>, cfg: ConnConfig) {
    let identity = Identity {
        owner: current_user(),
        scopes,
        sessions: None, agent: None,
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
