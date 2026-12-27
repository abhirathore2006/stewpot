//! Stewpot transports (PROTO-2, PROTO-12, CSEC-2 to CSEC-5, CSEC-10, CSEC-13).
//!
//! - [`serve_stdio`]: newline-delimited JSON-RPC on stdin/stdout for the spawning
//!   process.
//! - [`serve_ws`] / [`WsServer`]: WebSocket on loopback (or TLS elsewhere), with
//!   bearer tokens from `stewpot-auth` and Host/Origin checks.
//! - [`WebServer`]: the web app, its sign-in and a WebSocket for it, on one address.
//! - [`IncomingServer`]: signed webhooks from other services, on an address of their own.
//! - [`run_connection`]: the transport-independent loop both use; tests and the
//!   CLI can drive it over any [`FrameReader`]/[`FrameWriter`] pair, or over a byte
//!   stream with [`run_lines`].
//!
//! Every inbound frame is size- and depth-checked before parsing, rate-limited,
//! and refused unless the client has authenticated with `initialize`; the engine
//! then checks the method's scope. Client-supplied data is passed to the engine
//! only as parsed JSON values, never interpreted here (CSEC-13).

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod artifacts;
mod conn;
mod health;
mod incoming;
mod push;
mod stdio;
mod tls;
mod web;
mod otlp;
mod protobuf;
mod webhook;
mod ws;

pub use artifacts::ArtifactServer;
pub use conn::{
    new_client_id, run_connection, run_connection_with, run_lines, AuthMode, ConnConfig,
    FrameReader, FrameWriter, Identity, Inbound, LineReader, LineWriter,
};
pub use health::HealthServer;
pub use incoming::{IncomingServer, DEFAULT_WEBHOOK_PORT};
pub use push::{PushRequest, WebPush};
pub use stdio::{current_user, serve_stdio, serve_stdio_with};
pub use tls::{load_tls_config, tls_config};
pub use web::{web_origin, WebConfig, WebServer};
pub use otlp::{names as signal_names, trace, Otlp, OtlpSettings, USUAL as USUAL_SIGNALS};
pub use webhook::HttpWebhooks;
pub use ws::{
    serve_ws, ServeError, WsConfig, WsReader, WsServer, WsWriter, BEARER_SUBPROTOCOL_PREFIX,
    DEFAULT_WS_PORT, SUBPROTOCOL,
};

pub use tokio_rustls::rustls;
