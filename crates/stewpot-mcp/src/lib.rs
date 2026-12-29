//! Stewpot's MCP client.
//!
//! - [`McpClient`]: one connection over stdio or Streamable HTTP (MCP-2), with
//!   request timeouts and cancellation (`notifications/cancelled`).
//! - [`revision`]: protocol revision negotiation. Tries the stateless 2026-07-28
//!   revision (best effort) and falls back to the 2025-11-25 handshake (MCP-1,
//!   MCP-3). Never advertises Roots, Sampling or Logging (MCP-4).
//! - `questions`: what a server may ask the user during a call (MCP-5).
//! - [`sign_in`]: the user signs in to a server over HTTP, and its tokens are used and
//!   renewed (MCP-8).
//! - [`tools`]: server tools wrapped as [`stewpot_core::tool::Tool`]s named
//!   `mcp.<server>.<tool>`, with annotations treated as untrusted hints (TOOL-7).
//! - [`McpBroker`]: shared instances with reference counts, idle shutdown, crash
//!   restarts and per-session multiplexing; implements
//!   [`stewpot_core::interfaces::McpConnector`] (MCP-21 to MCP-33).

#![warn(missing_docs)]

pub mod broker;
pub mod client;
pub mod error;
mod extensions;
mod fair;
mod headers;
mod jsonrpc;
mod questions;
pub mod revision;
pub mod sign_in;
mod skills;
mod tasks;
pub mod tools;
mod transport;

pub use broker::{BrokerConfig, BrokerEvent, ConnectOptions, McpBroker, ServerState};
pub use client::{CallOptions, ClientOptions, McpClient};
pub use error::McpError;
#[cfg(fuzzing)]
pub use jsonrpc::fuzz_message;
pub use revision::Negotiated;
pub use sign_in::SignIns;
pub use tools::{CallTarget, McpTool, RemoteTool, ToolAnnotations, WrapOptions};
pub use transport::CloseReason;
