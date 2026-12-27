//! Web Push (RFC 8030): reaches a browser while the web app is closed (CLD-12).
//!
//! The service of the browser's maker passes a message on. It learns that there is one, when, to
//! which subscription and from which address, but not what it says: the text is encrypted for the
//! browser (RFC 8291, RFC 8188), and padded so that its length says little. This Stewpot proves with
//! a key of its own (RFC 8292) that it is the one the browser subscribed to.
//!
//! The address a message goes to comes from a browser, so it is treated like one a stranger wrote:
//! `https` and the usual port only, never into this computer's network, no redirects, no proxy, and
//! the answer's body is not read. Addresses and secrets are in no log and no message.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use reqwest::{StatusCode, Url};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use ring::{aead, agreement, hmac};
use serde_json::json;
use stewpot_auth::{AuthError, PushSubscription, TokenIssuer};
use stewpot_core::interfaces::{PushMessage, PushSender, WebhookError};
use stewpot_net::{cause, guarded};
use stewpot_protocol::{NotificationType, PushDevice};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::webhook::retry_after;

const TIMEOUT: Duration = Duration::from_secs(15);
/// How long the push service keeps a message for a device that is off.
const TTL_SECS: u32 = 12 * 3600;
/// How long a signature counts. RFC 8292 allows a day.
const PROOF_SECS: i64 = 12 * 3600;
/// Longest endpoint taken. Those of the big services have under 500 characters.
const MAX_ENDPOINT: usize = 1024;
/// Text is filled up to a multiple of this.
const PAD: usize = 256;
/// Whom a push service can ask about the messages (RFC 8292, section 2.1); some take none without it.
/// The project, not the user: they need not tell their name or address to that company.
const CONTACT: &str = "https://github.com/abhirathore2006/stewpot";

const POINT: usize = 65;
const SECRET: usize = 16;

/// What a browser says when it subscribes.
#[derive(Clone)]
pub struct PushRequest {
    /// Its address at the push service.
    pub endpoint: String,
    /// Its public key, base64url.
    pub p256dh: String,
    /// The shared secret, base64url.
    pub auth: String,
    /// Kinds of notifications it wants.
    pub kinds: Vec<NotificationType>,
    /// Name agents and schedules in the text.
    pub names: bool,
}

/// Sends Web Push messages to the devices that asked for them.
pub struct WebPush {
    data_dir: PathBuf,
    /// Opened when it is first needed, because opening it makes a key.
    issuer: OnceLock<TokenIssuer>,
    /// Endpoints may be on this computer. For tests with a push service of their own.
    local: bool,
}

impl WebPush {
    /// For the subscriptions in this data folder.
    pub fn new(data_dir: &Path) -> Self {
        WebPush { data_dir: data_dir.into(), issuer: OnceLock::new(), local: false }
    }

    /// Like [`new`](Self::new), and takes endpoints on this computer. Nothing but tests uses it.
    #[doc(hidden)]
    pub fn with_local_service(data_dir: &Path) -> Self {
        WebPush { local: true, ..Self::new(data_dir) }
    }

    fn issuer(&self) -> Result<&TokenIssuer, AuthError> {
        if let Some(i) = self.issuer.get() {
            return Ok(i);
        }
        let new = TokenIssuer::open(&self.data_dir)?;
        Ok(self.issuer.get_or_init(|| new))
    }

    fn key(&self) -> Result<EcdsaKeyPair, AuthError> {
        let broken = || AuthError::Io(std::io::Error::other("the Web Push key cannot be used"));
        let make = || {
            let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new()).map_err(|_| broken())?;
            Ok(URL_SAFE_NO_PAD.encode(key))
        };
        let stored = URL_SAFE_NO_PAD.decode(self.issuer()?.push_key(make)?).map_err(|_| broken())?;
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &stored, &SystemRandom::new()).map_err(|_| broken())
    }

    /// The public key a browser subscribes with, base64url.
    pub fn public_key(&self) -> Result<String, AuthError> {
        Ok(URL_SAFE_NO_PAD.encode(self.key()?.public_key().as_ref()))
    }

    /// What a device chose, if it gets messages.
    pub fn choice(&self, owner: &str, device: &str) -> Option<(Vec<NotificationType>, bool)> {
        self.subscription(owner, device).map(|s| (s.kinds, s.names))
    }

    fn subscription(&self, owner: &str, device: &str) -> Option<PushSubscription> {
        self.subscriptions(owner).into_iter().map(|(_, s)| s).find(|s| s.device == device)
    }

    fn subscriptions(&self, owner: &str) -> Vec<(stewpot_auth::Device, PushSubscription)> {
        if !self.data_dir.join("auth").exists() {
            return vec![];
        }
        self.issuer().and_then(|i| i.push_subscriptions(owner)).unwrap_or_else(|e| {
            tracing::error!("could not read who gets notifications by Web Push: {e}");
            vec![]
        })
    }

    /// Subscribe a signed-in device. A new address is tried with a first message, and kept only when
    /// the push service takes it. The error is for the user.
    pub async fn subscribe(&self, owner: &str, device: &str, r: PushRequest) -> Result<(), String> {
        self.endpoint(&r.endpoint)?;
        let bad = || "the browser sent a subscription that cannot be used".to_string();
        point(&r.p256dh).ok_or_else(bad)?;
        secret(&r.auth).ok_or_else(bad)?;
        if r.kinds.is_empty() || r.kinds.contains(&NotificationType::Test) {
            return Err("choose at least one kind of notification".into());
        }
        let kinds = NotificationType::CHOICES.into_iter().filter(|k| r.kinds.contains(k)).collect();
        let since = u64::try_from(OffsetDateTime::now_utc().unix_timestamp()).unwrap_or_default();
        let old = self.subscription(owner, device);
        let same = old.as_ref().is_some_and(|o| (&o.endpoint, &o.p256dh, &o.auth) == (&r.endpoint, &r.p256dh, &r.auth));
        let s = PushSubscription {
            device: device.into(),
            endpoint: r.endpoint,
            p256dh: r.p256dh,
            auth: r.auth,
            kinds,
            names: r.names,
            since: old.filter(|_| same).map_or(since, |o| o.since),
        };
        if !same {
            let hello = PushMessage { id: format!("hello-{since}"), text: "Notifications reach this device".into(), page: "#/notifications".into(), urgent: false };
            self.post(&s, &hello).await.map_err(|e| format!("the first notification did not get through: {e}"))?;
        }
        self.issuer().and_then(|i| i.set_push(s)).map_err(|e| e.to_string())
    }

    /// The address, when it is one a message may go to.
    fn endpoint(&self, url: &str) -> Result<Url, String> {
        let refused = "the push service of this browser has an address that nothing is sent to";
        let u = Url::parse(url).ok().filter(|_| url.len() <= MAX_ENDPOINT).ok_or(refused)?;
        let plain = u.username().is_empty() && u.password().is_none() && u.fragment().is_none();
        let usual = u.scheme() == "https" && u.port().is_none();
        if !plain || !(usual || self.local) {
            return Err(refused.into());
        }
        Ok(u)
    }

    async fn post(&self, s: &PushSubscription, m: &PushMessage) -> Result<(), WebhookError> {
        let failed = |reason: String| WebhookError::Failed { reason, retry_after: None };
        self.endpoint(&s.endpoint).map_err(failed)?;
        // Its reasons are written for webhooks and name an option that does not exist here.
        let (url, client) = guarded(&s.endpoint, self.local, TIMEOUT).map_err(|_| failed("its push service has an address that nothing is sent to".into()))?;
        let text = json!({"id": m.id, "text": m.text, "page": m.page}).to_string();
        let body = seal(&s.p256dh, &s.auth, text.as_bytes()).ok_or_else(|| failed("the subscription is damaged; turn notifications off and on again in that browser".into()))?;
        let at = OffsetDateTime::now_utc();
        let proof = self.key().ok().and_then(|k| proof(&k, &url.origin().ascii_serialization(), at.unix_timestamp() + PROOF_SECS));
        let answer = client
            .post(url)
            .header("ttl", TTL_SECS.to_string())
            .header("urgency", if m.urgent { "high" } else { "normal" })
            .header("content-type", "application/octet-stream")
            .header("content-encoding", "aes128gcm")
            .header("authorization", proof.ok_or_else(|| failed("the Web Push key cannot be used".into()))?)
            .body(body)
            .send()
            .await
            // The address is a secret: whoever has it can write to the browser.
            .map_err(|e| failed(if e.is_timeout() { "its push service did not answer in time".into() } else { why(&cause(&e.without_url())) }))?;
        match answer.status() {
            s if s.is_success() => Ok(()),
            StatusCode::NOT_FOUND | StatusCode::GONE => Err(WebhookError::Gone),
            s => Err(WebhookError::Failed {
                reason: format!("its push service answered {}", s.as_u16()),
                retry_after: answer.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| retry_after(v, at)),
            }),
        }
    }
}

/// The guard's words about addresses inside the network name an option of webhooks.
fn why(cause: &str) -> String {
    if cause.contains("--allow-internal") || cause.contains("nothing can be sent") {
        return "its push service has an address that nothing is sent to".into();
    }
    cause.to_string()
}

#[async_trait]
impl PushSender for WebPush {
    fn devices(&self, owner: &str) -> Vec<PushDevice> {
        let date = |at: u64| i64::try_from(at).ok().and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok()).and_then(|t| t.format(&Rfc3339).ok());
        let service = |url: &str| Url::parse(url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
        self.subscriptions(owner)
            .into_iter()
            .map(|(d, s)| PushDevice { id: d.id, label: d.label, service: service(&s.endpoint), kinds: s.kinds, names: s.names, since: date(s.since).unwrap_or_default(), problem: None })
            .collect()
    }

    async fn send(&self, owner: &str, device: &str, message: &PushMessage) -> Result<(), WebhookError> {
        // Read again for each message: it may have been signed out a moment ago.
        let Some(s) = self.subscription(owner, device) else { return Err(WebhookError::Gone) };
        let sent = self.post(&s, message).await;
        if matches!(sent, Err(WebhookError::Gone)) {
            tracing::info!(device, "a browser ended its Web Push subscription");
            if let Err(e) = self.issuer().and_then(|i| i.remove_push(device, Some(&s.endpoint))) {
                tracing::error!("could not forget a Web Push subscription: {e}");
            }
        }
        sent
    }

    fn remove(&self, owner: &str, device: &str) -> Result<bool, String> {
        if self.subscription(owner, device).is_none() {
            return Ok(false);
        }
        self.issuer().and_then(|i| i.remove_push(device, None)).map_err(|e| e.to_string())
    }
}

/// `Authorization` of RFC 8292: a token for this push service, signed, and the key to check it with.
fn proof(key: &EcdsaKeyPair, origin: &str, expires: i64) -> Option<String> {
    let part = |v: serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let claims = format!("{}.{}", part(json!({"typ": "JWT", "alg": "ES256"})), part(json!({"aud": origin, "exp": expires, "sub": CONTACT})));
    let signature = key.sign(&SystemRandom::new(), claims.as_bytes()).ok()?;
    Some(format!("vapid t={claims}.{}, k={}", URL_SAFE_NO_PAD.encode(signature), URL_SAFE_NO_PAD.encode(key.public_key())))
}

fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    // Some browsers fill the end up with `=`.
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()?.try_into().ok()
}

/// A public key: an uncompressed point. Whether it is on the curve is checked when it is used.
fn point(text: &str) -> Option<[u8; POINT]> {
    decode(text).filter(|p: &[u8; POINT]| p[0] == 4)
}

fn secret(text: &str) -> Option<[u8; SECRET]> {
    decode(text)
}

/// Encrypt for a browser, with a key and a salt used once.
fn seal(p256dh: &str, auth: &str, text: &[u8]) -> Option<Vec<u8>> {
    let (theirs, auth, rng) = (point(p256dh)?, secret(auth)?, SystemRandom::new());
    let mine = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).ok()?;
    let public: [u8; POINT] = mine.compute_public_key().ok()?.as_ref().try_into().ok()?;
    let mut salt = [0; 16];
    ring::rand::SecureRandom::fill(&rng, &mut salt).ok()?;
    let padding = PAD - (text.len() + 1) % PAD;
    agreement::agree_ephemeral(mine, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, theirs), |shared| {
        encrypt(shared, &theirs, &public, &auth, &salt, text, padding)
    })
    .ok()?
}

/// The content of RFC 8291: one record of RFC 8188, whose key comes from the shared secret of both
/// keys and the browser's own secret.
fn encrypt(shared: &[u8], theirs: &[u8; POINT], mine: &[u8; POINT], auth: &[u8; SECRET], salt: &[u8; 16], text: &[u8], padding: usize) -> Option<Vec<u8>> {
    let info = [b"WebPush: info\0", &theirs[..], &mine[..]].concat();
    let ikm = derive(auth, shared, &info);
    let key = derive(salt, ikm.as_ref(), b"Content-Encoding: aes128gcm\0");
    let nonce = derive(salt, ikm.as_ref(), b"Content-Encoding: nonce\0");
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key.as_ref()[..16]).ok()?);
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce.as_ref()[..12]).ok()?;
    // 2 ends the text of the last record; what follows is nothing.
    let mut record = [text, &[2], &vec![0; padding]].concat();
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut record).ok()?;
    // Push services take 4096 bytes and no more.
    let whole = [&salt[..], &4096u32.to_be_bytes(), &[POINT as u8], mine, &record].concat();
    (whole.len() <= 4096).then_some(whole)
}

/// HKDF with SHA-256, for at most 32 bytes.
fn derive(salt: &[u8], secret: &[u8], info: &[u8]) -> hmac::Tag {
    let prk = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, salt), secret);
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, prk.as_ref()), &[info, &[1]].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes<const N: usize>(text: &str) -> [u8; N] {
        decode(&text.replace(char::is_whitespace, "")).unwrap()
    }

    /// RFC 8291, section 5 and appendix A. It leaves out padding.
    #[test]
    fn the_published_example_comes_out_byte_for_byte() {
        let shared: [u8; 32] = bytes("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs");
        let theirs = bytes("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let mine = bytes("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8");
        let (auth, salt) = (bytes("BTBZMqHH6r4Tts7J_aSIgg"), bytes("DGv6ra1nlYgDCS1FRnbzlw"));
        let got = encrypt(&shared, &theirs, &mine, &auth, &salt, b"When I grow up, I want to be a watermelon", 0).unwrap();
        let published = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";
        assert_eq!(URL_SAFE_NO_PAD.encode(&got), published);
        assert_eq!(got.len(), 144, "as long as the RFC's body, though its header says 145");
    }

    /// RFC 8188, section 3.1.
    #[test]
    fn keys_are_derived_as_published() {
        let (salt, ikm): ([u8; 16], [u8; 16]) = (bytes("I1BsxtFttlv3u_Oo94xnmw"), bytes("yqdlZ-tYemfogSmv7Ws5PQ"));
        assert_eq!(URL_SAFE_NO_PAD.encode(&derive(&salt, &ikm, b"Content-Encoding: aes128gcm\0").as_ref()[..16]), "_wniytB-ofscZDh4tbSjHw");
        assert_eq!(URL_SAFE_NO_PAD.encode(&derive(&salt, &ikm, b"Content-Encoding: nonce\0").as_ref()[..12]), "Bcs8gkIRKLI8GeI8");
    }

    /// RFC 8292, section 2.4: the check of the published token passes, and ours has the same shape.
    #[test]
    fn a_proof_is_what_the_standard_describes() {
        let check = |header: &str| {
            let (t, k) = header.strip_prefix("vapid t=").unwrap().split_once(", k=").unwrap();
            let (claims, signature) = t.rsplit_once('.').unwrap();
            let key: [u8; POINT] = bytes(k);
            ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, key)
                .verify(claims.as_bytes(), &URL_SAFE_NO_PAD.decode(signature).unwrap())
                .unwrap();
            let part = |i| serde_json::from_slice::<serde_json::Value>(&URL_SAFE_NO_PAD.decode(claims.split('.').nth(i).unwrap()).unwrap()).unwrap();
            (part(0), part(1))
        };
        let published = "vapid t=eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJhdWQiOiJodHRwczovL3B1c2guZXhhbXBsZS5uZXQiLCJleHAiOjE0NTM1MjM3NjgsInN1YiI6Im1haWx0bzpwdXNoQGV4YW1wbGUuY29tIn0.i3CYb7t4xfxCDquptFOepC9GAu_HLGkMlMuCGSK2rpiUfnK9ojFwDXb1JrErtmysazNjjvW2L9OkSSHzvoD1oA, k=BA1Hxzyi1RUM1b5wjxsn7nGxAszw2u61m164i3MrAIxHF6YK5h4SDYic-dRuU_RCPCfA5aq9ojSwk5Y2EmClBPs";
        let (head, claims) = check(published);
        assert_eq!(claims, json!({"aud": "https://push.example.net", "exp": 1453523768, "sub": "mailto:push@example.com"}));
        let dir = tempfile::tempdir().unwrap();
        let ours = proof(&WebPush::new(dir.path()).key().unwrap(), "https://push.example.net", 1453523768).unwrap();
        assert_eq!(check(&ours), (head, json!({"aud": "https://push.example.net", "exp": 1453523768, "sub": CONTACT})));
    }

    #[test]
    fn length_says_little_and_a_message_fits() {
        let key = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
        let len = |n: usize| seal(key, "BTBZMqHH6r4Tts7J_aSIgg", &vec![b'x'; n]).map(|b| b.len());
        assert_eq!(len(1), len(200));
        assert!(len(300) > len(200) && len(3000).is_some() && len(5000).is_none());
        // A point that is not on the curve gives no message.
        let off = URL_SAFE_NO_PAD.encode([&[4u8][..], &[7; 64]].concat());
        assert!(seal(&off, "BTBZMqHH6r4Tts7J_aSIgg", b"x").is_none());
    }

    #[tokio::test]
    async fn addresses_from_a_browser_are_judged() {
        let dir = tempfile::tempdir().unwrap();
        let push = WebPush::new(dir.path());
        for url in [
            "http://push.example.net/x",
            "https://push.example.net:8443/x",
            "https://me:pw@push.example.net/x",
            "https://push.example.net/x#y",
            "file:///etc/passwd",
            "nonsense",
            &format!("https://push.example.net/{}", "x".repeat(MAX_ENDPOINT)),
        ] {
            assert!(push.endpoint(url).is_err(), "{url}");
        }
        push.endpoint("https://push.example.net/x?y=z").unwrap();
        // Addresses in numbers and names that lead inside. Nothing is connected to.
        for url in ["https://127.0.0.1/hush", "https://[::1]/hush", "https://192.168.1.1/hush", "https://169.254.169.254/hush", "https://2130706433/hush", "https://localhost/hush"] {
            let r = PushRequest {
                endpoint: url.into(),
                p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
                kinds: NotificationType::usual(),
                names: false,
            };
            let e = push.subscribe("me", "tok_x", r).await.unwrap_err();
            assert!(e.contains("nothing is sent to") && !e.contains("hush") && !e.contains("--allow"), "{url}: {e}");
        }
        assert!(push.devices("me").is_empty());
    }
}
