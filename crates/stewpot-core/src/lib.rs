//! Stewpot core library.
//!
//! The core is an embeddable crate (P-1). The CLI, the server and every SDK use
//! only [`Engine`]'s public API. Built-in tools, sandboxes and providers implement
//! the same interfaces third parties use (P-3).

#![warn(missing_docs)]

pub mod engine;
pub mod interfaces;
pub mod paths;
pub mod provider;
pub mod reviewer;
pub mod sandbox;
pub mod secrets;
pub mod tool;

mod dispatch;
mod runtime;

pub use engine::{ClientCtx, Engine, EngineConfig};
pub use stewpot_policy as policy;
pub use stewpot_protocol as protocol;
