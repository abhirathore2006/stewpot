//! Sends webhooks as Standard Webhooks describes them, and only where they may go.
//!
//! `stewpot-net` decides which addresses that are.
//!
//! Spec: <https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md>

use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::Mac;
use stewpot_core::interfaces::{HookPost, Webhook, WebhookError, WebhookFormat, WebhookSender};
use stewpot_net::{cause, guarded};
use time::OffsetDateTime;

/// How long a receiver has to answer.
const TIMEOUT: Duration = Duration::from_secs(20);

/// HMAC-SHA256 of ID, time and body, with the key a `whsec_` secret holds.
pub(crate) fn mac(secret: &str, id: &str, at: i64, body: &[u8]) -> Option<hmac::Hmac<sha2::Sha256>> {
    let key = STANDARD.decode(secret.strip_prefix("whsec_").unwrap_or(secret)).ok()?;
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&key).ok()?;
    mac.update(format!("{id}.{at}.").as_bytes());
    mac.update(body);
    Some(mac)
}

/// `webhook-signature` for a body: `v1,` and the code above.
fn sign(secret: &str, id: &str, at: i64, body: &str) -> Option<String> {
    Some(format!("v1,{}", STANDARD.encode(mac(secret, id, at, body.as_bytes())?.finalize().into_bytes())))
}

/// `retry-after`: seconds, or a date.
pub(crate) fn retry_after(v: &str, now: OffsetDateTime) -> Option<Duration> {
    let v = v.trim();
    if let Ok(s) = v.parse() {
        return Some(Duration::from_secs(s));
    }
    let t = OffsetDateTime::parse(v, &time::format_description::well_known::Rfc2822).ok()?;
    (t - now).try_into().ok()
}

/// Sends webhooks over HTTP.
#[derive(Default)]
pub struct HttpWebhooks {
    _private: (),
}

#[async_trait]
impl WebhookSender for HttpWebhooks {
    async fn check(&self, url: &str, allow_internal: bool) -> Result<(), String> {
        stewpot_net::check(url, allow_internal).await
    }

    async fn send(&self, hook: &Webhook) -> Result<(), WebhookError> {
        let failed = |reason: String| WebhookError::Failed { reason, retry_after: None };
        let (url, client) = guarded(&hook.url, hook.allow_internal, TIMEOUT).map_err(failed)?;
        let at = OffsetDateTime::now_utc();
        let mut post = client.post(url);
        match &hook.format {
            WebhookFormat::Standard { id, secret } => {
                let signature =
                    sign(secret, id, at.unix_timestamp(), &hook.body).ok_or_else(|| failed("the signing secret is damaged; set the address again".into()))?;
                post = post
                    .header("content-type", "application/json")
                    .header("webhook-id", id)
                    .header("webhook-timestamp", at.unix_timestamp().to_string())
                    .header("webhook-signature", signature);
            }
            WebhookFormat::Plain { content_type, headers } => {
                post = post.header("content-type", *content_type);
                for (name, value) in headers {
                    post = post.header(*name, value);
                }
            }
        }
        let answer = post
            .body(hook.body.clone())
            .send()
            .await
            // The address can hold a password, so it stays out of messages and logs.
            .map_err(|e| failed(if e.is_timeout() { "the receiver did not answer in time".into() } else { cause(&e.without_url()) }))?;
        match answer.status() {
            s if s.is_success() => Ok(()),
            reqwest::StatusCode::GONE => Err(WebhookError::Gone),
            s if s.is_redirection() => Err(failed(format!("the receiver answered {} and wants to send the notification elsewhere, which is not followed", s.as_u16()))),
            s => Err(WebhookError::Failed {
                reason: format!("the receiver answered {}", s.as_u16()),
                retry_after: answer.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| retry_after(v, at)),
            }),
        }
    }

    async fn ask(&self, h: &HookPost<'_>) -> Result<String, String> {
        let (url, client) = guarded(h.url, h.allow_internal, h.timeout).map_err(|e| e.replace("--allow-internal", "allow_internal = true"))?;
        let mut post = client.post(url).header("content-type", "application/json").body(h.body.to_string());
        if let Some(token) = h.bearer {
            post = post.bearer_auth(token);
        }
        let said = |e: reqwest::Error| if e.is_timeout() { "it did not answer in time".into() } else { cause(&e.without_url()) };
        let mut answer = post.send().await.map_err(said)?;
        if !answer.status().is_success() {
            return Err(format!("it answered {}", answer.status().as_u16()));
        }
        let mut text = vec![];
        while let Some(piece) = answer.chunk().await.map_err(said)? {
            text.extend_from_slice(&piece);
            if text.len() > h.most {
                return Err("its answer is too long".into());
            }
        }
        String::from_utf8(text).map_err(|_| "its answer is not text".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From the tests of the reference library.
    #[test]
    fn signature_matches_the_published_one() {
        let body = r#"{"email":"test@example.com","username":"test_user"}"#;
        let got = sign("whsec_C2FVsBQIhrscChlQIMV+b5sSYspob7oD", "msg_27UH4WbU6Z5A5EzD8u03UvzRbpk", 1649367553, body).unwrap();
        assert_eq!(got, "v1,tZ1I4/hDygAJgO5TYxiSd6Sd0kDW6hPenDe+bTa3Kkw=");
    }

    #[tokio::test]
    async fn a_name_is_judged_by_what_it_stands_for() {
        let s = HttpWebhooks::default();
        assert!(s.check("https://localhost/x", false).await.unwrap_err().contains("--allow-internal"));
        s.check("http://localhost/x", true).await.unwrap();
        // The connection uses the same rule, whatever an earlier check said.
        let hook = Webhook { url: "https://localhost:9/x?key=hush".into(), allow_internal: false, body: "{}".into(), format: WebhookFormat::Standard { id: "msg_1".into(), secret: "whsec_AAAA".into() } };
        let e = s.send(&hook).await.unwrap_err().to_string();
        assert!(e.contains("inside your network") && !e.contains("hush"), "{e}");
    }

    #[test]
    fn retry_after_is_seconds_or_a_date() {
        let now = OffsetDateTime::from_unix_timestamp(784_111_717).unwrap();
        assert_eq!(retry_after("120", now), Some(Duration::from_secs(120)));
        assert_eq!(retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now), Some(Duration::from_secs(60)));
        assert_eq!(retry_after("Sun, 06 Nov 1994 08:47:37 GMT", now), None);
        assert_eq!(retry_after("soon", now), None);
    }
}
