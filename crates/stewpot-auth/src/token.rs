//! Scoped bearer tokens (CSEC-6, CSEC-7).
//!
//! Wire form: `stp_<base64url(payload JSON)>.<base64url(HMAC-SHA256)>`. The MAC
//! covers a domain-separation tag and the encoded payload. The key is 32 random
//! bytes in `<data_dir>/auth/signing.key` (mode 0600). Issued token metadata, never
//! the token string, is kept in `auth/tokens.json`; revoked IDs in
//! `auth/revoked.json`.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use stewpot_protocol::{Scope, SessionId};

use crate::error::AuthError;
use crate::files::{
    create_new_private, ensure_private_dir, is_private_regular_file, read_json_or_default,
    write_json_atomic,
};

type HmacSha256 = Hmac<Sha256>;

/// Prefix of every token string.
pub const TOKEN_PREFIX: &str = "stp_";
/// Current token format version.
pub const TOKEN_VERSION: u32 = 1;
/// Lifetime used when `issue` is given no TTL.
pub const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Longest lifetime a token may have.
pub const MAX_TTL: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Longest token string `verify` will look at.
pub const MAX_TOKEN_LEN: usize = 8 * 1024;

const MAC_TAG: &[u8] = b"stewpot-token-v1\0";
const KEY_LEN: usize = 32;
const CLOCK_SKEW_SECS: u64 = 300;
const MAX_FIELD_LEN: usize = 256;
const MAX_SESSIONS: usize = 1024;

/// A source of the current Unix time in seconds. Replaceable for tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    })
}

/// The signed claims of a token. Contains no secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    /// Format version.
    pub v: u32,
    /// Token ID, used for revocation (`tok_<uuid v7>`).
    pub id: String,
    /// Owner. Clients see only this owner's sessions (CSEC-12).
    pub owner: String,
    /// Granted scopes.
    pub scopes: Vec<Scope>,
    /// Sessions the token is bound to; `None` means every session of the owner.
    #[serde(default)]
    pub sessions: Option<Vec<SessionId>>,
    /// Named agent the token is bound to, if any: its session and those of its subagents. The server
    /// looks them up for each request.
    #[serde(default)]
    pub agent: Option<String>,
    /// Issued at, Unix seconds.
    pub iat: u64,
    /// Expires at, Unix seconds.
    pub exp: u64,
}

/// Metadata of an issued token, as listed by [`TokenIssuer::list`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedToken {
    /// The token's claims.
    pub info: TokenInfo,
    /// True when the token has been revoked.
    pub revoked: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct TokensFile {
    tokens: Vec<TokenInfo>,
}

#[derive(Clone, Serialize, Deserialize)]
struct RevokedEntry {
    id: String,
    revoked_at: u64,
    /// Expiry of the revoked token when known; the entry can be pruned after it.
    #[serde(default)]
    exp: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct RevokedFile {
    revoked: Vec<RevokedEntry>,
}

/// Identifies a version of `revoked.json` so it is re-read only when it changes,
/// including when another process (the CLI) revokes a token.
#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn of(meta: &fs::Metadata) -> Self {
        FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            ino: std::os::unix::fs::MetadataExt::ino(meta),
        }
    }
}

#[derive(Default)]
struct RevokedCache {
    stamp: Option<FileStamp>,
    ids: HashSet<String>,
}

/// Issues and verifies scoped bearer tokens.
pub struct TokenIssuer {
    dir: PathBuf,
    key: [u8; KEY_LEN],
    clock: Clock,
    revoked: Mutex<RevokedCache>,
    write_lock: Mutex<()>,
}

impl std::fmt::Debug for TokenIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenIssuer")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl TokenIssuer {
    /// Open the issuer for `data_dir`, creating `auth/` and the signing key if needed.
    /// Refuses a key file that is group- or world-accessible or not a regular file.
    pub fn open(data_dir: &Path) -> Result<Self, AuthError> {
        Self::open_with_clock(data_dir, system_clock())
    }

    /// [`open`](Self::open) with a custom clock.
    pub fn open_with_clock(data_dir: &Path, clock: Clock) -> Result<Self, AuthError> {
        let dir = data_dir.join("auth");
        ensure_private_dir(&dir)?;
        let key = load_or_create_key(&dir.join("signing.key"))?;
        Ok(TokenIssuer {
            dir,
            key,
            clock,
            revoked: Mutex::new(RevokedCache::default()),
            write_lock: Mutex::new(()),
        })
    }

    pub(crate) fn now(&self) -> u64 {
        (self.clock)()
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    fn tokens_path(&self) -> PathBuf {
        self.dir.join("tokens.json")
    }

    fn revoked_path(&self) -> PathBuf {
        self.dir.join("revoked.json")
    }

    /// Issue a token. `scopes` must be explicit and non-empty; `ttl` defaults to
    /// [`DEFAULT_TTL`] and may not exceed [`MAX_TTL`]. Returns the token string,
    /// which is not stored anywhere, and its claims.
    pub fn issue(
        &self,
        owner: &str,
        scopes: &[Scope],
        ttl: Option<Duration>,
        sessions: Option<Vec<SessionId>>,
        agent: Option<String>,
    ) -> Result<(String, TokenInfo), AuthError> {
        validate_name(owner, "owner")?;
        if scopes.is_empty() {
            return Err(AuthError::NoScopes);
        }
        let ttl = ttl.unwrap_or(DEFAULT_TTL);
        if ttl.as_secs() == 0 || ttl > MAX_TTL {
            return Err(AuthError::InvalidTtl {
                max_days: MAX_TTL.as_secs() / 86_400,
            });
        }
        if let Some(a) = &agent {
            validate_name(a, "agent")?;
        }
        if let Some(s) = &sessions {
            if s.is_empty() || s.len() > MAX_SESSIONS {
                return Err(AuthError::InvalidField("session list"));
            }
            for id in s {
                validate_name(&id.0, "session id")?;
            }
        }
        let mut scopes = scopes.to_vec();
        scopes.sort();
        scopes.dedup();
        let iat = self.now();
        let info = TokenInfo {
            v: TOKEN_VERSION,
            id: format!("tok_{}", uuid::Uuid::now_v7().simple()),
            owner: owner.to_string(),
            scopes,
            sessions,
            agent,
            iat,
            exp: iat.saturating_add(ttl.as_secs()),
        };
        let payload = serde_json::to_vec(&info).map_err(|e| AuthError::Io(io::Error::other(e)))?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload);
        let sig_b64 = URL_SAFE_NO_PAD.encode(self.mac(payload_b64.as_bytes()));
        let token = format!("{TOKEN_PREFIX}{payload_b64}.{sig_b64}");

        self.with_state_lock(|| {
            let path = self.tokens_path();
            let mut file: TokensFile = read_json_or_default(&path)?;
            file.tokens.retain(|t| t.exp > iat);
            file.tokens.push(info.clone());
            write_json_atomic(&path, &file)
        })?;
        Ok((token, info))
    }

    pub(crate) fn mac(&self, data: &[u8]) -> Vec<u8> {
        let mut m = self.new_mac();
        m.update(data);
        m.finalize().into_bytes().to_vec()
    }

    fn new_mac(&self) -> HmacSha256 {
        // HMAC accepts keys of any length, so this cannot fail.
        let mut m =
            <HmacSha256 as Mac>::new_from_slice(&self.key).unwrap_or_else(|_| unreachable!());
        m.update(MAC_TAG);
        m
    }

    /// Verify a token: format, signature (constant-time), version, expiry and
    /// revocation. Returns its claims.
    pub fn verify(&self, token: &str) -> Result<TokenInfo, AuthError> {
        let info = self.verify_any(token)?;
        if self.is_browser(&info.id)? {
            return Err(AuthError::Malformed);
        }
        Ok(info)
    }

    /// The same for a token of a browser, which is not enough by itself.
    pub(crate) fn verify_any(&self, token: &str) -> Result<TokenInfo, AuthError> {
        if token.len() > MAX_TOKEN_LEN {
            return Err(AuthError::Malformed);
        }
        let body = token
            .strip_prefix(TOKEN_PREFIX)
            .ok_or(AuthError::Malformed)?;
        let (payload_b64, sig_b64) = body.split_once('.').ok_or(AuthError::Malformed)?;
        let sig = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| AuthError::Malformed)?;
        let mut m = self.new_mac();
        m.update(payload_b64.as_bytes());
        m.verify_slice(&sig).map_err(|_| AuthError::BadSignature)?;

        let payload = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| AuthError::Malformed)?;
        let version: VersionOnly =
            serde_json::from_slice(&payload).map_err(|_| AuthError::Malformed)?;
        if version.v != TOKEN_VERSION {
            return Err(AuthError::UnsupportedVersion(version.v));
        }
        let info: TokenInfo = serde_json::from_slice(&payload).map_err(|_| AuthError::Malformed)?;
        if info.scopes.is_empty() {
            return Err(AuthError::Malformed);
        }
        if info.iat > self.now().saturating_add(CLOCK_SKEW_SECS) {
            return Err(AuthError::NotYetValid);
        }
        self.check_live(&info)?;
        Ok(info)
    }

    /// Re-check a verified token's expiry and revocation. Transports call this on
    /// every request of a long-lived connection.
    pub fn check_live(&self, info: &TokenInfo) -> Result<(), AuthError> {
        if self.now() >= info.exp {
            return Err(AuthError::Expired);
        }
        if self.is_revoked(&info.id)? {
            return Err(AuthError::Revoked);
        }
        Ok(())
    }

    /// True when the token ID is on the revocation list. Re-reads the list when
    /// the file changed; a corrupt list is an error, so callers fail closed.
    pub fn is_revoked(&self, id: &str) -> Result<bool, AuthError> {
        let path = self.revoked_path();
        let stamp = match fs::metadata(&path) {
            Ok(m) => Some(FileStamp::of(&m)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let mut cache = self
            .revoked
            .lock()
            .map_err(|_| AuthError::Io(io::Error::other("lock poisoned")))?;
        if cache.stamp != stamp || stamp.is_none() {
            let file: RevokedFile = read_json_or_default(&path)?;
            cache.ids = file.revoked.into_iter().map(|e| e.id).collect();
            cache.stamp = stamp;
        }
        Ok(cache.ids.contains(id))
    }

    /// Revoke a token by ID. Returns `true` when it was not already revoked.
    pub fn revoke(&self, id: &str) -> Result<bool, AuthError> {
        validate_name(id, "token id")?;
        let now = self.now();
        let added = self.with_state_lock(|| {
            let tokens: TokensFile = read_json_or_default(&self.tokens_path())?;
            let exp = tokens.tokens.iter().find(|t| t.id == id).map(|t| t.exp);
            let path = self.revoked_path();
            let mut file: RevokedFile = read_json_or_default(&path)?;
            if file.revoked.iter().any(|e| e.id == id) {
                return Ok(false);
            }
            file.revoked
                .retain(|e| !matches!(e.exp, Some(x) if x <= now));
            file.revoked.push(RevokedEntry {
                id: id.to_string(),
                revoked_at: now,
                exp,
            });
            write_json_atomic(&path, &file)?;
            Ok(true)
        })?;
        if let Ok(mut cache) = self.revoked.lock() {
            cache.ids.insert(id.to_string());
            cache.stamp = None;
        }
        Ok(added)
    }

    /// List issued tokens that have not expired, with their revocation state.
    pub fn list(&self) -> Result<Vec<IssuedToken>, AuthError> {
        let now = self.now();
        let tokens: TokensFile = read_json_or_default(&self.tokens_path())?;
        let revoked: RevokedFile = read_json_or_default(&self.revoked_path())?;
        let revoked: HashSet<_> = revoked.revoked.into_iter().map(|e| e.id).collect();
        Ok(tokens
            .tokens
            .into_iter()
            .filter(|t| t.exp > now)
            .map(|t| {
                let r = revoked.contains(&t.id);
                IssuedToken {
                    info: t,
                    revoked: r,
                }
            })
            .collect())
    }

    /// Run `f` holding both the in-process lock and an advisory file lock on
    /// `auth/.lock`, so concurrent processes do not lose each other's updates.
    pub(crate) fn with_state_lock<T>(&self, f: impl FnOnce() -> Result<T, AuthError>) -> Result<T, AuthError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| AuthError::Io(io::Error::other("lock poisoned")))?;
        let lock_path = self.dir.join(".lock");
        let file = match create_new_private(&lock_path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                fs::OpenOptions::new().write(true).open(&lock_path)?
            }
            Err(e) => return Err(e.into()),
        };
        let mut lock = fd_lock::RwLock::new(file);
        let _file_guard = lock.write()?;
        f()
    }
}

#[derive(Deserialize)]
struct VersionOnly {
    v: u32,
}

fn validate_name(s: &str, what: &'static str) -> Result<(), AuthError> {
    let ok = !s.is_empty()
        && s.len() <= MAX_FIELD_LEN
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | ':'));
    if ok {
        Ok(())
    } else {
        Err(AuthError::InvalidField(what))
    }
}

fn load_or_create_key(path: &Path) -> Result<[u8; KEY_LEN], AuthError> {
    for _ in 0..2 {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if !is_private_regular_file(&meta) {
                    return Err(AuthError::InsecureKeyFile(path.to_path_buf()));
                }
                let mut buf = Vec::with_capacity(KEY_LEN);
                fs::File::open(path)?
                    .take(KEY_LEN as u64 + 1)
                    .read_to_end(&mut buf)?;
                return buf
                    .try_into()
                    .map_err(|_| AuthError::CorruptKeyFile(path.to_path_buf()));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut key = [0u8; KEY_LEN];
                rand::rngs::OsRng.fill_bytes(&mut key);
                match create_new_private(path) {
                    Ok(mut f) => {
                        f.write_all(&key)?;
                        f.sync_all()?;
                        return Ok(key);
                    }
                    // Another process created it first: read theirs.
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(AuthError::CorruptKeyFile(path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn fixed_clock(t: Arc<AtomicU64>) -> Clock {
        Arc::new(move || t.load(Ordering::SeqCst))
    }

    #[test]
    fn issue_and_verify_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        let sess = vec![SessionId("0190a1b2-0000-7000-8000-000000000001".into())];
        let (tok, info) = iss
            .issue(
                "alice",
                &presets::automation(),
                None,
                Some(sess.clone()),
                Some("bot-1".into()),
            )
            .unwrap();
        assert!(tok.starts_with("stp_"));
        assert_eq!(info.exp - info.iat, DEFAULT_TTL.as_secs());
        let v = iss.verify(&tok).unwrap();
        assert_eq!(v, info);
        assert_eq!(v.sessions, Some(sess));
        assert_eq!(v.agent.as_deref(), Some("bot-1"));
        assert!(!v.scopes.contains(&Scope::ChangeMode));
    }

    #[test]
    fn key_survives_reopen_and_other_keys_fail() {
        let dir = tempfile::tempdir().unwrap();
        let (tok, _) = TokenIssuer::open(dir.path())
            .unwrap()
            .issue("a", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        assert!(TokenIssuer::open(dir.path()).unwrap().verify(&tok).is_ok());
        let other = tempfile::tempdir().unwrap();
        assert!(matches!(
            TokenIssuer::open(other.path()).unwrap().verify(&tok),
            Err(AuthError::BadSignature)
        ));
    }

    #[test]
    fn issue_requires_scopes_and_bounded_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        assert!(matches!(
            iss.issue("a", &[], None, None, None),
            Err(AuthError::NoScopes)
        ));
        let s = [Scope::ReadEvents];
        assert!(matches!(
            iss.issue("a", &s, Some(MAX_TTL + Duration::from_secs(1)), None, None),
            Err(AuthError::InvalidTtl { .. })
        ));
        assert!(matches!(
            iss.issue("a", &s, Some(Duration::ZERO), None, None),
            Err(AuthError::InvalidTtl { .. })
        ));
        assert!(iss.issue("a", &s, Some(MAX_TTL), None, None).is_ok());
        assert!(matches!(
            iss.issue("", &s, None, None, None),
            Err(AuthError::InvalidField(_))
        ));
        assert!(matches!(
            iss.issue("a\nb", &s, None, None, None),
            Err(AuthError::InvalidField(_))
        ));
        assert!(matches!(
            iss.issue("a", &s, None, Some(vec![]), None),
            Err(AuthError::InvalidField(_))
        ));
    }

    #[test]
    fn tampering_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        let (tok, info) = iss
            .issue("alice", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        // Forge a payload with more scopes, keep the old MAC.
        let mut forged = info.clone();
        forged.scopes = vec![Scope::Administer];
        let sig = tok.rsplit_once('.').unwrap().1;
        let forged_tok = format!(
            "stp_{}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap()),
            sig
        );
        assert!(matches!(
            iss.verify(&forged_tok),
            Err(AuthError::BadSignature)
        ));
        // Flip a MAC byte.
        let mut bytes = tok.clone().into_bytes();
        let last = bytes.len() - 2;
        bytes[last] = if bytes[last] == b'A' { b'B' } else { b'A' };
        assert!(iss.verify(&String::from_utf8(bytes).unwrap()).is_err());
        for bad in ["", "stp_", "stp_abc", "xyz_a.b", "stp_a.b.c", "stp_!!.??"] {
            assert!(iss.verify(bad).is_err(), "{bad}");
        }
        assert!(matches!(
            iss.verify(&"a".repeat(MAX_TOKEN_LEN + 1)),
            Err(AuthError::Malformed)
        ));
    }

    #[test]
    fn expiry_and_future_iat() {
        let dir = tempfile::tempdir().unwrap();
        let t = Arc::new(AtomicU64::new(1_000_000));
        let iss = TokenIssuer::open_with_clock(dir.path(), fixed_clock(t.clone())).unwrap();
        let (tok, _) = iss
            .issue(
                "a",
                &[Scope::ReadEvents],
                Some(Duration::from_secs(60)),
                None,
                None,
            )
            .unwrap();
        assert!(iss.verify(&tok).is_ok());
        t.store(1_000_060, Ordering::SeqCst);
        assert!(matches!(iss.verify(&tok), Err(AuthError::Expired)));
        // Token from the far future.
        t.store(2_000_000, Ordering::SeqCst);
        let (future, _) = iss
            .issue("a", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        t.store(1_000_000, Ordering::SeqCst);
        assert!(matches!(iss.verify(&future), Err(AuthError::NotYetValid)));
    }

    #[test]
    fn version_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        let (_, mut info) = iss
            .issue("a", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        info.v = 2;
        let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&info).unwrap());
        let s = URL_SAFE_NO_PAD.encode(iss.mac(p.as_bytes()));
        assert!(matches!(
            iss.verify(&format!("stp_{p}.{s}")),
            Err(AuthError::UnsupportedVersion(2))
        ));
    }

    #[test]
    fn revocation_and_listing_across_instances() {
        let dir = tempfile::tempdir().unwrap();
        let server = TokenIssuer::open(dir.path()).unwrap();
        let cli = TokenIssuer::open(dir.path()).unwrap();
        let (tok, info) = cli
            .issue("alice", &[Scope::SendTurns], None, None, None)
            .unwrap();
        let (_tok2, info2) = cli
            .issue("bob", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        assert!(server.verify(&tok).is_ok());
        assert!(cli.revoke(&info.id).unwrap());
        assert!(!cli.revoke(&info.id).unwrap());
        // The other instance sees the revocation made by "another process".
        assert!(matches!(server.verify(&tok), Err(AuthError::Revoked)));
        assert!(matches!(server.check_live(&info), Err(AuthError::Revoked)));
        let list = server.list().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|t| t.info.id == info.id && t.revoked));
        assert!(list.iter().any(|t| t.info.id == info2.id && !t.revoked));
        // Token strings are never stored.
        for f in ["tokens.json", "revoked.json"] {
            let text = fs::read_to_string(dir.path().join("auth").join(f)).unwrap();
            assert!(
                !text.contains(tok.rsplit_once('.').unwrap().1),
                "{f} contains token material"
            );
            assert!(!text.contains(&tok[4..24]), "{f} contains token material");
        }
        assert!(matches!(
            server.revoke("bad id"),
            Err(AuthError::InvalidField(_))
        ));
    }

    #[test]
    fn corrupt_revocation_list_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        let (tok, _) = iss
            .issue("a", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        fs::write(dir.path().join("auth/revoked.json"), b"{not json").unwrap();
        assert!(matches!(iss.verify(&tok), Err(AuthError::CorruptState(_))));
    }

    #[cfg(unix)]
    #[test]
    fn key_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        TokenIssuer::open(dir.path()).unwrap();
        let key = dir.path().join("auth/signing.key");
        let meta = fs::metadata(&key).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(meta.len(), 32);
        let auth_mode = fs::metadata(dir.path().join("auth"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(auth_mode, 0o700);
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            TokenIssuer::open(dir.path()),
            Err(AuthError::InsecureKeyFile(_))
        ));
        fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(
            TokenIssuer::open(dir.path()),
            Err(AuthError::InsecureKeyFile(_))
        ));
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&key, b"short").unwrap();
        assert!(matches!(
            TokenIssuer::open(dir.path()),
            Err(AuthError::CorruptKeyFile(_))
        ));
        // A symlink is refused even if it points to a private file.
        fs::remove_file(&key).unwrap();
        let real = dir.path().join("real.key");
        fs::write(&real, [7u8; 32]).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &key).unwrap();
        assert!(matches!(
            TokenIssuer::open(dir.path()),
            Err(AuthError::InsecureKeyFile(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn state_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        let (_, info) = iss
            .issue("a", &[Scope::ReadEvents], None, None, None)
            .unwrap();
        iss.revoke(&info.id).unwrap();
        for f in ["tokens.json", "revoked.json"] {
            let m = fs::metadata(dir.path().join("auth").join(f)).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600, "{f}");
        }
    }

    #[test]
    fn debug_does_not_leak_key() {
        let dir = tempfile::tempdir().unwrap();
        let iss = TokenIssuer::open(dir.path()).unwrap();
        let dbg = format!("{iss:?}");
        assert!(!dbg.contains("key"));
    }

    proptest::proptest! {
        #[test]
        fn verify_never_panics(s in ".{0,300}") {
            let dir = tempfile::tempdir().unwrap();
            let iss = TokenIssuer::open(dir.path()).unwrap();
            let _ = iss.verify(&s);
            let _ = iss.verify(&format!("stp_{s}"));
        }
    }
}
