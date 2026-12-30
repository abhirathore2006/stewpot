//! Browser sign-in for the owner (CLD-46): one-time codes and signed-in devices.
//!
//! A code is made on the computer that runs Stewpot, works once and only for a few
//! minutes, and only its hash is stored. A browser exchanges it for a device token: an
//! ordinary signed token, so expiry and revocation work the same way everywhere.

use std::io;
use std::path::Path;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stewpot_protocol::Scope;

use crate::files::{read_json_or_default, write_json_atomic};
use crate::{AuthError, TokenInfo, TokenIssuer};

/// How long a sign-in link works.
pub const LOGIN_CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// How long a browser stays signed in.
pub const DEVICE_TTL: Duration = Duration::from_secs(30 * 24 * 3600);

/// How long a browser may change settings after a code was typed in it.
pub const SETTINGS_TTL: Duration = Duration::from_secs(15 * 60);

/// Codes that sign a browser in.
const LOGIN_CODES: &str = "web-codes.json";
/// Codes that let a signed-in browser change settings. In a file of their own, so that neither passes
/// for the other.
const SETTINGS_CODES: &str = "settings-codes.json";
const MAX_CODES: usize = 16;
const MAX_LABEL_CHARS: usize = 60;
/// "Last used" is written at most this often.
const SEEN_EVERY_SECS: u64 = 60;

#[derive(Serialize, Deserialize)]
struct Code {
    sha256: String,
    owner: String,
    exp: u64,
}

/// A browser that is signed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// ID; also the ID of its token.
    pub id: String,
    /// The name its user gave it.
    pub label: String,
    /// Who it acts as.
    pub owner: String,
    /// When it signed in, in Unix seconds.
    pub signed_in: u64,
    /// When it was last used, in Unix seconds.
    pub last_used: u64,
    /// When it has to sign in again, in Unix seconds.
    pub expires: u64,
    /// Until when it may change settings, in Unix seconds. Not at all without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_until: Option<u64>,
    /// The public half of the key that its page holds: a point on P-256, in base64url. Its token opens nothing without
    /// a signature of the other half, as browsers send cookies to every port of a host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// It is no browser but a program, which sends its token only where it means to.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub program: bool,
}

fn hash(code: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(code.as_bytes()))
}

/// Names come from the browser and are printed in terminals: one line, no control or
/// direction characters.
fn clean_label(label: &str) -> String {
    let kept: String = label
        .chars()
        .filter(|c| !stewpot_protocol::limits::unseen(*c))
        .take(MAX_LABEL_CHARS)
        .collect();
    match kept.trim() {
        "" => "Browser".to_string(),
        s => s.to_string(),
    }
}

impl TokenIssuer {
    /// Make a one-time sign-in code for `owner`. It is returned once and stored hashed.
    pub fn create_login_code(&self, owner: &str) -> Result<String, AuthError> {
        self.create_code(LOGIN_CODES, owner)
    }

    /// Make a one-time code with which a browser of `owner` that is signed in may change settings for
    /// [`SETTINGS_TTL`]. Only somebody at this computer can make one.
    pub fn create_settings_code(&self, owner: &str) -> Result<String, AuthError> {
        self.create_code(SETTINGS_CODES, owner)
    }

    fn create_code(&self, file: &str, owner: &str) -> Result<String, AuthError> {
        let mut raw = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut raw)
            .map_err(|e| AuthError::Io(io::Error::other(e)))?;
        let code = URL_SAFE_NO_PAD.encode(raw);
        let now = self.now();
        self.with_state_lock(|| {
            let path = self.dir().join(file);
            let mut codes: Vec<Code> = read_json_or_default(&path)?;
            codes.retain(|c| c.exp > now);
            if codes.len() >= MAX_CODES {
                codes.remove(0);
            }
            codes.push(Code {
                sha256: hash(&code),
                owner: owner.to_string(),
                exp: now + LOGIN_CODE_TTL.as_secs(),
            });
            write_json_atomic(&path, &codes)
        })?;
        Ok(code)
    }

    /// Whose code this is. It works once: it is gone before anything comes of it.
    fn use_code(&self, file: &str, code: &str) -> Result<String, AuthError> {
        let now = self.now();
        let wanted = hash(code);
        self.with_state_lock(|| {
            let path = self.dir().join(file);
            let mut codes: Vec<Code> = read_json_or_default(&path)?;
            let Some(i) = codes.iter().position(|c| c.sha256 == wanted) else {
                return Err(AuthError::BadCode);
            };
            let code = codes.remove(i);
            write_json_atomic(&path, &codes)?;
            if code.exp <= now {
                return Err(AuthError::BadCode);
            }
            Ok(code.owner)
        })
    }

    /// Let a signed-in browser change settings for a while, with a code from
    /// [`Self::create_settings_code`]. Its token gets no more scopes from that. Returns until when.
    pub fn allow_settings(&self, device: &Device, code: &str) -> Result<u64, AuthError> {
        if self.use_code(SETTINGS_CODES, code)? != device.owner {
            return Err(AuthError::BadCode);
        }
        let until = self.now() + SETTINGS_TTL.as_secs();
        self.change_devices(|all| all.iter_mut().filter(|d| d.id == device.id).for_each(|d| d.settings_until = Some(until)))?;
        Ok(until)
    }

    /// Whether this browser, as [`Self::verify_device`] has just found it, may change settings now.
    pub fn may_change_settings(&self, device: &Device) -> bool {
        device.settings_until.is_some_and(|t| self.now() < t)
    }

    /// Exchange a sign-in code for a device token. A code works once: it is gone before
    /// the token is made. `key` is the public half of the page's key; only a program has none.
    pub fn sign_in(&self, code: &str, label: &str, key: Option<&str>) -> Result<(String, Device), AuthError> {
        let now = self.now();
        // Before the code is used up.
        if key.is_some_and(|k| URL_SAFE_NO_PAD.decode(k).map_or(true, |k| k.len() != 65 || k[0] != 4)) {
            return Err(AuthError::Malformed);
        }
        let owner = self.use_code(LOGIN_CODES, code)?;
        // What the app needs, and no more: a browser cannot administer the service.
        let mut scopes = crate::presets::interactive();
        scopes.extend([Scope::ManageConfig, Scope::ManageSchedules]);
        let (token, info) = self.issue(&owner, &scopes, Some(DEVICE_TTL), None, None)?;
        let device = Device {
            id: info.id,
            label: clean_label(label),
            owner,
            signed_in: now,
            last_used: now,
            expires: info.exp,
            settings_until: None,
            key: key.map(String::from),
            program: key.is_none(),
        };
        self.change_devices(|all| all.push(device.clone()))?;
        Ok((token, device))
    }

    fn change_devices(&self, change: impl FnOnce(&mut Vec<Device>)) -> Result<(), AuthError> {
        let now = self.now();
        self.with_state_lock(|| {
            let path = self.dir().join("web-devices.json");
            let mut all: Vec<Device> = read_json_or_default(&path)?;
            all.retain(|d| d.expires > now);
            change(&mut all);
            write_json_atomic(&path, &all)
        })
    }

    /// Browsers that are signed in, the most recently used first.
    pub fn devices(&self) -> Result<Vec<Device>, AuthError> {
        let now = self.now();
        let mut all: Vec<Device> = read_json_or_default(&self.dir().join("web-devices.json"))?;
        let mut live = vec![];
        for d in all.drain(..) {
            if d.expires > now && !self.is_revoked(&d.id)? {
                live.push(d);
            }
        }
        live.sort_by_key(|d| std::cmp::Reverse(d.last_used));
        Ok(live)
    }

    /// Whether this is the token of a browser, which counts only together with its page's key.
    pub(crate) fn is_browser(&self, id: &str) -> Result<bool, AuthError> {
        let all: Vec<Device> = read_json_or_default(&self.dir().join("web-devices.json"))?;
        Ok(all.iter().any(|d| d.id == id && !d.program))
    }

    /// Check a device token. Whoever asks looks at the signature of its key too. Other valid tokens are refused: they were not made for a browser.
    pub fn verify_device(&self, token: &str) -> Result<(TokenInfo, Device), AuthError> {
        let info = self.verify_any(token)?;
        let device = self
            .devices()?
            .into_iter()
            // One of an earlier version, whose cookie was enough, signs in again.
            .find(|d| d.id == info.id && (d.key.is_some() || d.program))
            .ok_or(AuthError::Revoked)?;
        let now = self.now();
        if now >= device.last_used + SEEN_EVERY_SECS {
            self.change_devices(|all| {
                if let Some(d) = all.iter_mut().find(|d| d.id == device.id) {
                    d.last_used = now;
                }
            })?;
        }
        Ok((info, device))
    }

    /// Shows that whoever answers at `origin` runs with this data folder: something only its owner's
    /// programs can compute. The desktop app asks for it before it sends a sign-in code, because any
    /// user of this computer can listen on a port that a service used before.
    pub fn proof_of(&self, origin: &str, nonce: &str) -> String {
        // Signed tokens never hold a zero byte, so this can never pass for one.
        URL_SAFE_NO_PAD.encode(self.mac(format!("web app\0{origin}\0{nonce}").as_bytes()))
    }

    /// Sign a device out. False when there is no such device.
    pub fn revoke_device(&self, id: &str) -> Result<bool, AuthError> {
        if !self.devices()?.iter().any(|d| d.id == id) {
            return Ok(false);
        }
        self.revoke(id)?;
        self.change_devices(|all| all.retain(|d| d.id != id))?;
        self.remove_push(id, None)?;
        Ok(true)
    }
}

/// The current OS user name, used as the owner of stdio clients.
pub fn current_user() -> String {
    ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty() && s.len() <= 256)
        .unwrap_or_else(|| "local".to_string())
}

/// Where the web app is, written by the service for `stewpot web login`.
const HOST: &str = "web-host.json";

/// Remember the web app's address for `stewpot web login`.
pub fn set_web_url(data_dir: &Path, url: &str) -> Result<(), AuthError> {
    write_json_atomic(&data_dir.join("auth").join(HOST), &Some(url))
}

/// The address the web app was last served on.
pub fn web_url(data_dir: &Path) -> Result<Option<String>, AuthError> {
    read_json_or_default(&data_dir.join("auth").join(HOST))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn issuer() -> (tempfile::TempDir, Arc<AtomicU64>, TokenIssuer) {
        let dir = tempfile::tempdir().unwrap();
        let time = Arc::new(AtomicU64::new(1_000_000));
        let t = time.clone();
        let i = TokenIssuer::open_with_clock(
            dir.path(),
            Arc::new(move || t.load(Ordering::SeqCst)),
        )
        .unwrap();
        (dir, time, i)
    }

    #[test]
    fn current_user_is_never_empty() {
        assert!(!current_user().is_empty());
    }

    #[test]
    fn a_browser_from_before_there_were_keys_signs_in_again() {
        let (dir, _, i) = issuer();
        let (token, _) = i.sign_in(&i.create_login_code("me").unwrap(), "x", None).unwrap();
        assert!(i.verify_device(&token).is_ok());
        let file = dir.path().join("auth/web-devices.json");
        let old = std::fs::read_to_string(&file).unwrap();
        assert!(old.contains("\"program\""));
        let mut all: serde_json::Value = serde_json::from_str(&old).unwrap();
        all[0].as_object_mut().unwrap().remove("program");
        std::fs::write(&file, all.to_string()).unwrap();
        assert!(i.verify_device(&token).is_err() && i.verify(&token).is_err());
    }

    #[test]
    fn a_code_works_once_and_is_not_stored() {
        let (dir, _, i) = issuer();
        let code = i.create_login_code("me").unwrap();
        let stored = std::fs::read_to_string(dir.path().join("auth/web-codes.json")).unwrap();
        assert!(!stored.contains(&code));
        let (token, d) = i.sign_in(&code, " My\x1b[31m\u{202e} phone\n", None).unwrap();
        assert_eq!(d.label, "My[31m phone");
        assert!(matches!(i.sign_in(&code, "again", None), Err(AuthError::BadCode)));
        assert!(matches!(i.sign_in("guess", "x", None), Err(AuthError::BadCode)));
        let (info, _) = i.verify_device(&token).unwrap();
        assert_eq!(info.owner, "me");
        assert!(!stewpot_protocol::grants(&info.scopes, Scope::Administer));
        let devices = std::fs::read_to_string(dir.path().join("auth/web-devices.json")).unwrap();
        assert!(!devices.contains(&token));
    }

    #[test]
    fn only_a_code_for_settings_lets_one_browser_change_them_for_a_while() {
        let (_dir, time, i) = issuer();
        let sign_in = |who: &str| i.sign_in(&i.create_login_code(who).unwrap(), "x", None).unwrap();
        let ((token, mine), (other_token, _), (_, theirs)) = (sign_in("me"), sign_in("me"), sign_in("you"));
        let may = |t: &str| i.may_change_settings(&i.verify_device(t).unwrap().1);
        assert!(!may(&token));
        // Neither kind of code passes for the other.
        assert!(matches!(i.allow_settings(&mine, &i.create_login_code("me").unwrap()), Err(AuthError::BadCode)));
        assert!(matches!(i.sign_in(&i.create_settings_code("me").unwrap(), "x", None), Err(AuthError::BadCode)));
        // Nor does one of somebody else, which is used up by the attempt.
        let code = i.create_settings_code("me").unwrap();
        assert!(matches!(i.allow_settings(&theirs, &code), Err(AuthError::BadCode)));
        assert!(matches!(i.allow_settings(&mine, &code), Err(AuthError::BadCode)));

        let code = i.create_settings_code("me").unwrap();
        i.allow_settings(&mine, &code).unwrap();
        assert!(may(&token) && !may(&other_token));
        assert!(matches!(i.allow_settings(&mine, &code), Err(AuthError::BadCode)), "works once");
        assert!(!stewpot_protocol::grants(&i.verify_device(&token).unwrap().0.scopes, Scope::Administer), "the token gets nothing");
        time.fetch_add(SETTINGS_TTL.as_secs(), Ordering::SeqCst);
        assert!(!may(&token));
        let code = i.create_settings_code("me").unwrap();
        time.fetch_add(LOGIN_CODE_TTL.as_secs(), Ordering::SeqCst);
        assert!(matches!(i.allow_settings(&mine, &code), Err(AuthError::BadCode)));
    }

    #[test]
    fn codes_and_devices_expire() {
        let (_dir, time, i) = issuer();
        let code = i.create_login_code("me").unwrap();
        time.fetch_add(LOGIN_CODE_TTL.as_secs(), Ordering::SeqCst);
        assert!(matches!(i.sign_in(&code, "x", None), Err(AuthError::BadCode)));
        let code = i.create_login_code("me").unwrap();
        let (token, _) = i.sign_in(&code, "x", None).unwrap();
        time.fetch_add(3600, Ordering::SeqCst);
        i.verify_device(&token).unwrap();
        assert_eq!(i.devices().unwrap()[0].last_used, time.load(Ordering::SeqCst));
        time.fetch_add(DEVICE_TTL.as_secs(), Ordering::SeqCst);
        assert!(i.verify_device(&token).is_err());
        assert!(i.devices().unwrap().is_empty());
    }

    #[test]
    fn revoked_devices_and_other_tokens_are_refused() {
        let (_dir, _, i) = issuer();
        let sign_in = |name| i.sign_in(&i.create_login_code("me").unwrap(), name, None).unwrap();
        let (a, da) = sign_in("a");
        let (b, db) = sign_in("b");
        assert!(i.revoke_device(&da.id).unwrap());
        assert!(!i.revoke_device(&da.id).unwrap());
        assert!(i.verify_device(&a).is_err());
        assert!(i.verify_device(&b).is_ok());
        // `stewpot token revoke` counts too.
        i.revoke(&db.id).unwrap();
        assert!(i.verify_device(&b).is_err());
        assert!(i.devices().unwrap().is_empty());
        let (plain, info) = i.issue("me", &[Scope::ReadEvents], None, None, None).unwrap();
        assert!(i.verify(&plain).is_ok());
        assert!(i.verify_device(&plain).is_err(), "not a browser's token");
        assert!(!i.revoke_device(&info.id).unwrap(), "revoking devices cannot touch other tokens");
    }
}
