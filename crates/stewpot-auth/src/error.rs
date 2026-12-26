//! Authentication errors.

use std::path::PathBuf;

use stewpot_protocol::{ErrorCode, RpcError};

/// Why authentication or a token operation failed.
///
/// Messages never contain a token string or key material.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// The token is not in the `stp_<payload>.<mac>` form, or its payload does not parse.
    #[error("malformed token")]
    Malformed,
    /// The MAC does not match.
    #[error("invalid token signature")]
    BadSignature,
    /// The token has expired.
    #[error("token expired")]
    Expired,
    /// The token was issued in the future (clock skew beyond tolerance).
    #[error("token not yet valid")]
    NotYetValid,
    /// The token was revoked.
    #[error("token revoked")]
    Revoked,
    /// The token's format version is not supported.
    #[error("unsupported token version {0}")]
    UnsupportedVersion(u32),
    /// `issue` was called without scopes (CSEC-7: no implicit privileges).
    #[error("a token needs an explicit, non-empty scope list")]
    NoScopes,
    /// The requested lifetime is zero or longer than the maximum.
    #[error("token lifetime must be between 1 second and {max_days} days")]
    InvalidTtl {
        /// Maximum lifetime in days.
        max_days: u64,
    },
    /// Owner, agent, session or token ID is empty, too long or has bad characters.
    #[error("invalid {0}")]
    InvalidField(&'static str),
    /// The signing key file is readable by group or other, or is not a regular file.
    #[error("refusing to use insecure key file {0} (must be a regular file with mode 0600)")]
    InsecureKeyFile(PathBuf),
    /// The signing key file has the wrong length.
    #[error("corrupt key file {0}")]
    CorruptKeyFile(PathBuf),
    /// A state file under `auth/` does not parse.
    #[error("corrupt auth state file {0}")]
    CorruptState(PathBuf),
    /// The Host header is missing or not allowed (CSEC-5).
    #[error("host not allowed")]
    HostRejected,
    /// The Origin header is `null` or not in the allowlist (CSEC-5).
    #[error("origin not allowed")]
    OriginRejected,
    /// A sign-in code is unknown, used or expired.
    #[error("this sign-in link has expired or was already used")]
    BadCode,
    /// An I/O error on the auth state directory.
    #[error("auth state I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl AuthError {
    /// True for errors caused by the presented credential (as opposed to local state).
    pub fn is_credential_error(&self) -> bool {
        matches!(
            self,
            AuthError::Malformed
                | AuthError::BadSignature
                | AuthError::Expired
                | AuthError::NotYetValid
                | AuthError::Revoked
                | AuthError::BadCode
                | AuthError::UnsupportedVersion(_)
        )
    }

    /// The protocol error to send to a client. Local-state errors are reported as a
    /// generic internal error so no host paths leak (SDK-18).
    pub fn to_rpc(&self) -> RpcError {
        match self {
            AuthError::HostRejected | AuthError::OriginRejected => {
                RpcError::forbidden(self.to_string())
            }
            e if e.is_credential_error() => {
                RpcError::new(ErrorCode::Unauthenticated, e.to_string())
            }
            AuthError::NoScopes | AuthError::InvalidTtl { .. } | AuthError::InvalidField(_) => {
                RpcError::invalid_params(self.to_string())
            }
            _ => RpcError::internal("authentication state unavailable"),
        }
    }
}
