//! Stewpot protocol adapters (ADP-1 to ADP-10).
//!
//! Each adapter translates an external agent protocol to the Stewpot client
//! protocol and talks to the engine only through its public API
//! ([`Engine::handle`](stewpot_core::Engine::handle) with a
//! [`ClientCtx`](stewpot_core::ClientCtx)), never through core internals (ADP-1).
//! The core builds and runs without this crate (ADP-2).
//!
//! - [`acp`]: Agent Client Protocol, agent side, JSON-RPC over stdio, for editors.
//!   Entry points: [`serve_acp_stdio`], [`serve_acp`].
//! - [`acp_client`]: the client side: Stewpot starts another agent and gives it work.
//! - [`a2a`]: Agent2Agent, HTTP JSON-RPC with an agent card and SSE streaming.
//! - [`a2a_client`]: the client side: Stewpot gives work to an agent on another computer.
//! - [`ag_ui`]: AG-UI events over server-sent events, as a library mapping
//!   ([`AgUiMapper`]) and an HTTP endpoint.
//!
//! The HTTP adapters share one server ([`AdapterHttpServer`]; entry points
//! [`serve_a2a`], [`serve_ag_ui`]) that binds loopback unless TLS is configured and
//! requires a bearer token from [`stewpot_auth::TokenIssuer`] on every request
//! (ADP-9).
//!
//! Adapters never widen permissions: a remote or editor client acts with the scopes
//! of its token (or the scopes the operator gave the stdio connection), approvals
//! travel to the external protocol's own permission mechanism (ADP-8), and an
//! approval the external client cannot answer is left to time out, which the
//! engine records as a rejection.
//!
//! Every adapter is behind its feature flag (`adapters.acp`, `adapters.a2a`,
//! `adapters.ag_ui`, `adapters.mcp`). The flag is read from the resolved flags of the session the
//! adapter opens (its `session.started` event): when it is off the adapter refuses,
//! unless the operator enabled the adapter explicitly, which the adapter passes to
//! the session as a CLI-level flag setting. A flag an administrator locked off is
//! never overridden.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod a2a;
mod a2a_card;
pub mod a2a_client;
mod a2a_push;
pub mod acp;
pub mod acp_client;
pub mod ag_ui;
mod common;
mod http;
pub mod mcp_server;
#[cfg(unix)]
mod tool_bridge;

pub use a2a::A2aOptions;
pub use a2a_client::{A2aDriver, ExternalAgents};
pub use a2a_push::PushOptions;
pub use acp::{serve_acp, serve_acp_stdio, AcpConfig, AcpMapper};
pub use acp_client::AcpDriver;
pub use ag_ui::{AgUiMapper, AgUiOptions};
pub use common::{adapter_allowed, SessionDefaults, FLAG_A2A, FLAG_ACP, FLAG_AG_UI, FLAG_MCP};
pub use http::{serve_a2a, serve_ag_ui, AdapterHttpServer, HttpAdapterConfig, DEFAULT_ADAPTER_PORT};
pub use mcp_server::{serve_mcp, McpServeOptions, McpServer};
pub use stewpot_server::ServeError;

/// What every adapter declares (ADP-1, ADP-10).
pub trait ProtocolAdapter: Send + Sync {
    /// Short name: `acp`, `a2a`, `ag_ui`.
    fn name(&self) -> &'static str;
    /// The external protocol version this adapter implements, pinned (ADP-10).
    fn protocol_version(&self) -> &'static str;
    /// The feature flag that gates it.
    fn flag(&self) -> &'static str;
}

/// The ACP adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct AcpAdapter;

impl ProtocolAdapter for AcpAdapter {
    fn name(&self) -> &'static str {
        "acp"
    }
    fn protocol_version(&self) -> &'static str {
        acp::ACP_PROTOCOL_VERSION_STR
    }
    fn flag(&self) -> &'static str {
        FLAG_ACP
    }
}

/// The A2A adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct A2aAdapter;

impl ProtocolAdapter for A2aAdapter {
    fn name(&self) -> &'static str {
        "a2a"
    }
    fn protocol_version(&self) -> &'static str {
        a2a::A2A_PROTOCOL_VERSION
    }
    fn flag(&self) -> &'static str {
        FLAG_A2A
    }
}

/// The AG-UI adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgUiAdapter;

impl ProtocolAdapter for AgUiAdapter {
    fn name(&self) -> &'static str {
        "ag_ui"
    }
    fn protocol_version(&self) -> &'static str {
        ag_ui::AG_UI_PROTOCOL_VERSION
    }
    fn flag(&self) -> &'static str {
        FLAG_AG_UI
    }
}

/// Stewpot as an MCP server.
#[derive(Clone, Copy, Debug, Default)]
pub struct McpServerAdapter;

impl ProtocolAdapter for McpServerAdapter {
    fn name(&self) -> &'static str {
        "mcp"
    }
    fn protocol_version(&self) -> &'static str {
        mcp_server::MCP_REVISION
    }
    fn flag(&self) -> &'static str {
        FLAG_MCP
    }
}

/// Every adapter this build ships.
pub fn adapters() -> Vec<Box<dyn ProtocolAdapter>> {
    vec![Box::new(AcpAdapter), Box::new(A2aAdapter), Box::new(AgUiAdapter), Box::new(McpServerAdapter)]
}
