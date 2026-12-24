//! Stewpot client authentication (CSEC-2, CSEC-5 to CSEC-9, CSEC-12).
//!
//! - [`TokenIssuer`] issues, verifies, lists and revokes scoped bearer tokens of the
//!   form `stp_<base64url(payload)>.<base64url(hmac-sha256)>`. The signing key and
//!   the token metadata live under `<data_dir>/auth/`, owner-only.
//! - [`check_host`] and [`check_origin`] block DNS-rebinding and cross-site
//!   requests from browsers at the WebSocket upgrade (CSEC-5).
//! - [`RateLimiter`] and [`TokenBucket`] enforce per-client rate limits (CSEC-10).
//!
//! Nothing in this crate logs or returns a token string or the signing key, except
//! the token string [`TokenIssuer::issue`] hands to its caller once.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod error;
mod files;
mod headers;
pub mod presets;
mod ratelimit;
mod token;

pub use error::AuthError;
pub use headers::{check_host, check_host_with, check_origin};
pub use ratelimit::{RateLimiter, TokenBucket};
pub use token::{
    Clock, IssuedToken, TokenInfo, TokenIssuer, DEFAULT_TTL, MAX_TOKEN_LEN, MAX_TTL, TOKEN_PREFIX,
    TOKEN_VERSION,
};

pub use stewpot_protocol::Scope;
