//! The user's sign-ins to MCP servers, one owner-only file for each server address in
//! `<data_dir>/auth/mcp/`, which no tool can read.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::files::{ensure_private_dir, read_json_or_default, write_json_atomic};
use crate::AuthError;

/// How Stewpot is known to a sign-in service.
#[derive(Clone, Serialize, Deserialize)]
pub struct McpClientId {
    /// Its ID, which can be the address of a metadata document.
    pub id: String,
    /// Its secret, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// How the secret is sent: `none`, `client_secret_basic` or `client_secret_post`.
    pub method: String,
    /// Where it comes from: `given` by the user, `document` or `registered`.
    pub from: String,
}

/// What a sign-in gave.
#[derive(Clone, Serialize, Deserialize)]
pub struct McpTokens {
    /// Sent with every request to the server, and nowhere else.
    pub access: String,
    /// Gets the next access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<String>,
    /// When the access token ends, in Unix seconds, if the service said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// What they allow.
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// One sign-in. It holds for one server address and the service that issued it.
#[derive(Clone, Serialize, Deserialize)]
pub struct McpSignIn {
    /// Address of the server.
    pub server: String,
    /// The `resource` the tokens were asked for.
    pub resource: String,
    /// The sign-in service.
    pub issuer: String,
    /// How Stewpot is known there.
    pub client: McpClientId,
    /// Where tokens are renewed.
    pub token_endpoint: String,
    /// Where they are taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    /// The user allowed addresses inside their network.
    #[serde(default)]
    pub allow_internal: bool,
    /// Permissions asked for so far.
    #[serde(default)]
    pub requested: Vec<String>,
    /// Permissions the server missed since, for the next sign-in.
    #[serde(default)]
    pub missing: Vec<String>,
    /// Absent once they no longer work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<McpTokens>,
}

impl std::fmt::Debug for McpSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpSignIn").field("server", &self.server).field("issuer", &self.issuer).finish_non_exhaustive()
    }
}

fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("auth").join("mcp")
}

fn file(data_dir: &Path, server: &str) -> PathBuf {
    let name: String = Sha256::digest(server.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    folder(data_dir).join(format!("{name}.json"))
}

/// The sign-in to the server at this address.
pub fn mcp_sign_in(data_dir: &Path, server: &str) -> Result<Option<McpSignIn>, AuthError> {
    let found: Option<McpSignIn> = read_json_or_default(&file(data_dir, server))?;
    // The address is in the file too, so a file that was moved is of no use for another server.
    Ok(found.filter(|s| s.server == server))
}

/// Keep a sign-in.
pub fn save_mcp_sign_in(data_dir: &Path, s: &McpSignIn) -> Result<(), AuthError> {
    ensure_private_dir(&data_dir.join("auth"))?;
    ensure_private_dir(&folder(data_dir))?;
    write_json_atomic(&file(data_dir, &s.server), s)
}

/// Forget the sign-in to the server at this address. True when there was one.
pub fn forget_mcp_sign_in(data_dir: &Path, server: &str) -> Result<bool, AuthError> {
    match fs::remove_file(file(data_dir, server)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Every sign-in. Files that cannot be read are left out.
pub fn mcp_sign_ins(data_dir: &Path) -> Vec<McpSignIn> {
    let files = fs::read_dir(folder(data_dir)).into_iter().flatten().flatten().map(|e| e.path());
    let mut all: Vec<McpSignIn> =
        files.filter(|p| p.extension().is_some_and(|x| x == "json")).filter_map(|p| serde_json::from_slice(&fs::read(p).ok()?).ok()).collect();
    all.sort_by(|a, b| a.server.cmp(&b.server));
    all
}

/// Try to become the only process that changes the sign-in to this server. It lasts until the file
/// is dropped; `None` when another process has it.
pub fn lock_mcp_sign_in(data_dir: &Path, server: &str) -> Result<Option<File>, AuthError> {
    ensure_private_dir(&data_dir.join("auth"))?;
    ensure_private_dir(&folder(data_dir))?;
    let f = File::options().create(true).truncate(false).write(true).open(file(data_dir, server).with_extension("lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_ins_are_private_and_for_one_address() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let s = McpSignIn {
            server: "https://a.example/mcp".into(),
            resource: "https://a.example/mcp".into(),
            issuer: "https://auth.example".into(),
            client: McpClientId { id: "c".into(), secret: Some("hush-client".into()), method: "none".into(), from: "given".into() },
            token_endpoint: "https://auth.example/token".into(),
            revocation_endpoint: None,
            allow_internal: false,
            requested: vec![],
            missing: vec![],
            tokens: Some(McpTokens { access: "hush-access".into(), refresh: None, expires_at: None, scopes: vec![] }),
        };
        save_mcp_sign_in(d, &s).unwrap();
        assert!(!format!("{s:?}").contains("hush"));
        assert!(mcp_sign_in(d, "https://a.example/mcp").unwrap().is_some());
        assert!(mcp_sign_in(d, "https://a.example/mcp/").unwrap().is_none());
        // A file that somebody copied to another server's place gives nothing away.
        fs::copy(file(d, &s.server), file(d, "https://b.example/mcp")).unwrap();
        assert!(mcp_sign_in(d, "https://b.example/mcp").unwrap().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&file(d, &s.server)), mode(&folder(d))), (0o600, 0o700));
        }
        let held = lock_mcp_sign_in(d, &s.server).unwrap();
        assert!(held.is_some() && lock_mcp_sign_in(d, &s.server).unwrap().is_none());
        assert!(lock_mcp_sign_in(d, "https://c.example/").unwrap().is_some());
        drop(held);
        assert!(lock_mcp_sign_in(d, &s.server).unwrap().is_some());
        assert!(forget_mcp_sign_in(d, &s.server).unwrap() && !forget_mcp_sign_in(d, &s.server).unwrap());
    }
}
