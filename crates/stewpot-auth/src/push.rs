//! Browsers that asked for Web Push (CLD-12), and the key this Stewpot signs its messages with.
//!
//! A subscription belongs to one signed-in [`Device`]: it counts for as long as that sign-in does,
//! and goes with it. Its address and secrets are kept owner-only in `<data_dir>/auth/`, which no
//! tool can read.

use serde::{Deserialize, Serialize};
use stewpot_protocol::NotificationType;

use crate::files::{read_json_or_default, write_json_atomic};
use crate::{AuthError, Device, TokenIssuer};

const FILE: &str = "push.json";

/// Where one browser takes messages, and what it wants to hear of.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    /// ID of the signed-in device.
    pub device: String,
    /// Address at the push service of the browser's maker. Whoever has it can write to it.
    pub endpoint: String,
    /// The browser's public key, base64url.
    pub p256dh: String,
    /// The secret shared with the browser, base64url.
    pub auth: String,
    /// Kinds of notifications it gets.
    pub kinds: Vec<NotificationType>,
    /// Its messages may name agents and schedules.
    pub names: bool,
    /// Since when, in Unix seconds.
    pub since: u64,
}

impl std::fmt::Debug for PushSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushSubscription").field("device", &self.device).field("kinds", &self.kinds).finish_non_exhaustive()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct PushFile {
    /// Private key, PKCS#8 in base64url.
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    subscriptions: Vec<PushSubscription>,
}

impl TokenIssuer {
    fn change_push<T>(&self, change: impl FnOnce(&mut PushFile) -> Result<T, AuthError>) -> Result<T, AuthError> {
        self.with_state_lock(|| {
            let path = self.dir().join(FILE);
            let mut file: PushFile = read_json_or_default(&path)?;
            let live = self.devices()?;
            file.subscriptions.retain(|s| live.iter().any(|d| d.id == s.device));
            let out = change(&mut file)?;
            write_json_atomic(&path, &file)?;
            Ok(out)
        })
    }

    /// The key messages are signed with, made on first use. Browsers bind a subscription to it.
    pub fn push_key(&self, make: impl FnOnce() -> Result<String, AuthError>) -> Result<String, AuthError> {
        let file: PushFile = read_json_or_default(&self.dir().join(FILE))?;
        if let Some(k) = file.key {
            return Ok(k);
        }
        self.change_push(|f| match &f.key {
            Some(k) => Ok(k.clone()),
            None => Ok(f.key.insert(make()?).clone()),
        })
    }

    /// Subscriptions of an owner's devices that are still signed in.
    pub fn push_subscriptions(&self, owner: &str) -> Result<Vec<(Device, PushSubscription)>, AuthError> {
        let file: PushFile = read_json_or_default(&self.dir().join(FILE))?;
        if file.subscriptions.is_empty() {
            return Ok(vec![]);
        }
        let live = self.devices()?;
        let of = |s: PushSubscription| live.iter().find(|d| d.id == s.device && d.owner == owner).map(|d| (d.clone(), s));
        Ok(file.subscriptions.into_iter().filter_map(of).collect())
    }

    /// Store a device's subscription instead of the one it had. A browser that signed in again
    /// takes its address along, so that it is not told twice.
    pub fn set_push(&self, s: PushSubscription) -> Result<(), AuthError> {
        self.change_push(|f| {
            if !self.devices()?.iter().any(|d| d.id == s.device) {
                return Err(AuthError::Revoked);
            }
            f.subscriptions.retain(|o| o.device != s.device && o.endpoint != s.endpoint);
            f.subscriptions.push(s);
            Ok(())
        })
    }

    /// Forget a device's subscription, or only the one with this address. False when there is none.
    pub fn remove_push(&self, device: &str, endpoint: Option<&str>) -> Result<bool, AuthError> {
        if !self.dir().join(FILE).exists() {
            return Ok(false);
        }
        self.change_push(|f| {
            let before = f.subscriptions.len();
            f.subscriptions.retain(|s| s.device != device || endpoint.is_some_and(|e| e != s.endpoint));
            Ok(f.subscriptions.len() < before)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(device: &str, endpoint: &str) -> PushSubscription {
        PushSubscription { device: device.into(), endpoint: endpoint.into(), p256dh: "k".into(), auth: "hush".into(), kinds: vec![], names: false, since: 0 }
    }

    #[test]
    fn a_subscription_goes_with_its_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let i = TokenIssuer::open(dir.path()).unwrap();
        let sign_in = |who: &str| i.sign_in(&i.create_login_code(who).unwrap(), "x", None).unwrap().1.id;
        let (a, b, c) = (sign_in("me"), sign_in("me"), sign_in("you"));
        assert!(i.set_push(sub("tok_nobody", "https://p.example/0")).is_err());
        for (d, e) in [(&a, "https://p.example/1"), (&b, "https://p.example/2"), (&c, "https://p.example/3")] {
            i.set_push(sub(d, e)).unwrap();
        }
        let of = |who: &str| i.push_subscriptions(who).unwrap().into_iter().map(|(d, _)| d.id).collect::<Vec<_>>();
        assert_eq!((of("me"), of("you")), (vec![a.clone(), b.clone()], vec![c.clone()]));
        // Signed out in either way: at once, and not left in the file.
        i.revoke(&a).unwrap();
        assert_eq!(of("me"), vec![b.clone()]);
        i.revoke_device(&b).unwrap();
        assert!(of("me").is_empty());
        let text = std::fs::read_to_string(dir.path().join("auth/push.json")).unwrap();
        assert!(!text.contains("p.example/1") && !text.contains("p.example/2") && text.contains("p.example/3"));
        // The same browser, signed in again.
        let again = sign_in("you");
        i.set_push(sub(&again, "https://p.example/3")).unwrap();
        assert_eq!(of("you"), vec![again.clone()]);
        // An answer for an old address does not take the new one away.
        assert!(!i.remove_push(&again, Some("https://p.example/old")).unwrap());
        assert!(i.remove_push(&again, None).unwrap());
        assert!(!format!("{:?}", sub("d", "https://p.example/x")).contains("p.example"));
    }

    #[test]
    fn the_key_is_made_once_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let i = TokenIssuer::open(dir.path()).unwrap();
        assert_eq!(i.push_key(|| Ok("one".into())).unwrap(), "one");
        assert_eq!(i.push_key(|| Ok("two".into())).unwrap(), "one");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.path().join("auth/push.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
