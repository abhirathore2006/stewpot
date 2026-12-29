//! The Stewpot client protocol.
//!
//! Every method, event, request and type a client can see is defined here, and
//! [`schema::document`] turns these definitions into the machine-readable schema
//! that the SDKs are generated from (PROTO-1, SDK-1). Clients speak JSON-RPC 2.0
//! over stdio, WebSocket or HTTP; the in-process Rust API uses the same types
//! (PROTO-2).
//!
//! Compatibility rules (PROTO-3, PROTO-4): within a major version every change is
//! additive, receivers ignore unknown fields, and unknown event types are skipped.

#![forbid(unsafe_code)]

pub mod about;
pub mod attachments;
pub mod attempts;
pub mod changes;
pub mod plugins;
pub mod checks;
pub mod commands;
pub mod panels;
pub mod programs;
pub mod content;
pub mod dictation;
pub mod error;
pub mod evaluations;
pub mod events;
pub mod flags;
pub mod folders;
pub mod hooks;
pub mod jsonrpc;
pub mod limits;
pub mod lsp;
pub mod guardrails;
pub mod masking;
pub mod methods;
pub mod review;
pub mod sandbox;
pub mod schema;
pub mod scope;
pub mod servers;
pub mod setup;
pub mod themes;
pub mod tools;
pub mod types;

pub use attachments::{Attachment, AttachmentInput, AttachmentReadParams, AttachmentReadResult};
pub use attempts::*;
pub use changes::*;
pub use plugins::*;
pub use checks::*;
pub use commands::*;
pub use panels::*;
pub use programs::*;
pub use content::*;
pub use dictation::{DictationBy, DictationGetResult, DictationTranscribeParams, DictationTranscribeResult};
pub use error::*;
pub use evaluations::*;
pub use events::*;
pub use flags::*;
pub use hooks::*;
pub use jsonrpc::*;
pub use lsp::*;
pub use guardrails::*;
pub use masking::*;
pub use methods::*;
pub use review::*;
pub use sandbox::*;
pub use scope::*;
pub use servers::*;
pub use setup::*;
pub use themes::*;
pub use tools::*;
pub use types::*;

/// Protocol version spoken by this build, as `major.minor`.
pub const PROTOCOL_VERSION: &str = "0.1";

/// Major part of [`PROTOCOL_VERSION`]. Client and core must agree on it.
pub const PROTOCOL_MAJOR: u32 = 0;

/// Parse a `major.minor` version string.
pub fn parse_version(v: &str) -> Option<(u32, u32)> {
    let (a, b) = v.split_once('.')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Pick the version to speak with a client that offered `client`, or `None` when
/// the majors differ. Minor versions are additive, so the lower one is used.
pub fn negotiate_version(client: &str) -> Option<String> {
    let (cmaj, cmin) = parse_version(client)?;
    let (smaj, smin) = parse_version(PROTOCOL_VERSION)?;
    (cmaj == smaj).then(|| format!("{smaj}.{}", cmin.min(smin)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_negotiation() {
        assert_eq!(negotiate_version("0.1").as_deref(), Some("0.1"));
        assert_eq!(negotiate_version("0.9").as_deref(), Some("0.1"));
        assert_eq!(negotiate_version("1.0"), None);
        assert_eq!(negotiate_version("garbage"), None);
    }
}
