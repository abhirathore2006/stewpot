//! Stewpot client authentication (CSEC-2, CSEC-5 to CSEC-9, CSEC-12).
//!
//! - [`TokenIssuer`] issues, verifies, lists and revokes scoped bearer tokens of the
//!   form `stp_<base64url(payload)>.<base64url(hmac-sha256)>`. The signing key and
//!   the token metadata live under `<data_dir>/auth/`, owner-only.
//! - [`check_host`] and [`check_origin`] block DNS-rebinding and cross-site
//!   requests from browsers at the WebSocket upgrade (CSEC-5).
//! - [`TokenIssuer::create_login_code`] and [`TokenIssuer::sign_in`] sign a browser in
//!   with a one-time link; each [`Device`] can be revoked.
//! - [`TokenIssuer::allow_settings`] lets one of them change settings for some minutes.
//! - [`set_model_key`] keeps a key for a model provider.
//! - [`Credential`] is one that agents' commands may use without having it.
//! - [`McpSignIn`] is the user's sign-in to one MCP server.
//! - [`PushSubscription`] is a browser that gets notifications while the web app is closed.
//! - [`set_remote`] keeps this computer's sign-ins to Stewpot on other computers.
//! - [`RateLimiter`] and [`TokenBucket`] enforce per-client rate limits (CSEC-10).
//!
//! Nothing in this crate logs or returns a token string or the signing key, except
//! the token string [`TokenIssuer::issue`] hands to its caller once.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod credentials;
mod error;
mod files;
mod headers;
mod keys;
mod mcp;
pub mod presets;
mod push;
mod ratelimit;
mod remotes;
mod token;
mod web;

pub use credentials::{add_credential, credentials, remove_credential, Credential, CredentialForm};
pub use error::AuthError;
pub use headers::{check_host, check_host_with, check_origin};
pub use keys::{model_key, set_model_key, ModelKey};
pub use mcp::{forget_mcp_sign_in, lock_mcp_sign_in, mcp_sign_in, mcp_sign_ins, save_mcp_sign_in, McpClientId, McpSignIn, McpTokens};
pub use push::PushSubscription;
pub use ratelimit::{RateLimiter, TokenBucket};
pub use remotes::{remotes, set_remote, RemoteLogin};
pub use token::{
    Clock, IssuedToken, TokenInfo, TokenIssuer, DEFAULT_TTL, MAX_TOKEN_LEN, MAX_TTL, TOKEN_PREFIX,
    TOKEN_VERSION,
};
pub use web::{current_user, set_web_url, web_url, Device, DEVICE_TTL, LOGIN_CODE_TTL, SETTINGS_TTL};

pub use stewpot_protocol::Scope;
