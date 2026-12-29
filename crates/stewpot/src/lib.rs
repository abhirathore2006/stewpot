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
//! Every method of the protocol has a function, by group: `client.schedules().create(...)`, and for what needs
//! a session `session.review().comment(...)`. [`Session`] wraps the common flow: send, stream events, run a turn
//! to completion, answer approvals and serve client-side tools. [`ActivityFolder`] works out from events what the
//! web app shows of a session. [`Client::call`] takes any method by its type.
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

mod activity;
/// The generated functions: one type for each group, and what is in none.
pub mod api;
mod client;
mod error;
mod extension;
mod parts;
mod fold;
mod link;
mod session;
/// For tests of programs that use this SDK.
pub mod testing;

pub use activity::{fold_activity, Activity, ActivityFolder, CallState, Decided, FoldedCall, FoldedModelCall, FoldedTurn, Lines, Waiting, WaitingKind};
pub use api::args;
pub use client::{Client, EventStream, SpawnOptions};
pub use error::Error;
pub use parts::{LongConversation, ModelsAbout, Parts, ProposedAction, ReviewCall, Verdict};
pub use extension::{ChannelNotification, CommandCall, Extension, GuardrailLook, KeptEntry, MemoryKeeper, ProgramError, ModelReply, ModelStream, PanelCall, ProgramModelRequest, ProgramToolCall, SpeechCall};
pub use fold::DeltaFolder;
pub use link::{LinkHandler, LinkState, WsOptions};
pub use session::{attachment, ApprovalAnswer, ClientHook, ClientTool, HookAnswer, HookCall, Session, ToolHandler, ToolOutput, TurnOutcome};

/// The protocol types this SDK speaks, re-exported so callers need no second dependency.
pub use stewpot_protocol as protocol;

/// What a sandbox program of yours is asked to run, and what that may touch (SDK-8). The program runs the command with
/// `env` as all of its environment, so that it can do no more, and ends as the command does.
pub fn sandbox_request() -> Result<protocol::SandboxRequest, String> {
    let text = std::env::var(protocol::SANDBOX_ENV).map_err(|_| format!("{} is not set: Stewpot starts this program", protocol::SANDBOX_ENV))?;
    read_sandbox_request(&text)
}

fn read_sandbox_request(text: &str) -> Result<protocol::SandboxRequest, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    // What a newer one leaves out or adds could matter.
    if v["version"] != 1 {
        return Err(format!("this SDK knows version 1 of a sandbox request, not {}", v["version"]));
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Protocol version this SDK speaks (SDK-10).
pub const PROTOCOL_VERSION: &str = stewpot_protocol::PROTOCOL_VERSION;

/// Name this SDK reports in `initialize`.
pub const CLIENT_NAME: &str = "stewpot-rust";

#[cfg(test)]
mod tests {
    #[test]
    fn a_sandbox_request_has_a_version() {
        let ask = |v: u32| format!(r#"{{"version":{v},"command":["ls"],"cwd":"/w","env":{{}},"read_all":true,"read":[],"write":["/w"],"closed":[],"stay":["/w"],"network":{{"kind":"proxy","port":9}}}}"#);
        assert_eq!(super::read_sandbox_request(&ask(1)).unwrap().network, super::protocol::SandboxNetwork::Proxy { port: 9 });
        assert!(super::read_sandbox_request(&ask(2)).unwrap_err().contains("not 2") && super::read_sandbox_request("{}").is_err());
    }
}
