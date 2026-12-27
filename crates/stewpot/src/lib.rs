//! The Stewpot Rust SDK (SDK-13).
//!
//! A stable client API, distinct from the internal core crates. One [`Client`]
//! type covers the three embeddings (SDK-3):
//!
//! - [`Client::spawn`] starts the core as `stewpot serve --stdio` with a clean
//!   environment and talks to it over a private pipe (CSEC-15);
//! - [`Client::connect_ws`] connects to a running server over WebSocket;
//! - [`Client::in_process`] links a [`stewpot_core::Engine`] directly and calls it
//!   with the same protocol types (PROTO-2).
//!
//! Every method of the protocol is reachable through [`Client::call`], typed by
//! the [`Method`](stewpot_protocol::Method) trait. [`Session`] wraps the common
//! session flow: send, stream events, run a turn to completion, answer approvals
//! and serve client-side tools.
//!
//! ```no_run
//! # async fn demo() -> Result<(), stewpot::Error> {
//! use stewpot::{Client, SpawnOptions};
//! use stewpot::protocol::SessionCreateParams;
//!
//! let client = Client::spawn(SpawnOptions::default()).await?;
//! let session = client
//!     .create_session(SessionCreateParams { workspace: "/tmp/ws".into(), ..Default::default() })
//!     .await?;
//! let outcome = session.run("Summarise README.md", None).await?;
//! println!("{:?}", outcome.result);
//! # Ok(()) }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod fold;
mod session;

pub use client::{Client, EventStream, SpawnOptions};
pub use error::Error;
pub use fold::DeltaFolder;
pub use session::{attachment, ClientTool, Session, ToolHandler, TurnOutcome};

/// The protocol types this SDK speaks, re-exported so callers need no second dependency.
pub use stewpot_protocol as protocol;

/// Protocol version this SDK speaks (SDK-10).
pub const PROTOCOL_VERSION: &str = stewpot_protocol::PROTOCOL_VERSION;

/// Name this SDK reports in `initialize`.
pub const CLIENT_NAME: &str = "stewpot-rust";
