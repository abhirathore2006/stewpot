//! Sends webhooks as Standard Webhooks describes them, and only where they may go.
//!
//! An address comes from the user, but a name can point anywhere, and a receiver can answer with a
//! redirect. So redirects are not followed, and the addresses a name stands for are filtered in the
//! resolver the connection itself uses. There is no second lookup that could answer differently.
//!
//! Spec: <https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md>

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::Mac;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Url;
use stewpot_core::interfaces::{Webhook, WebhookError, WebhookFormat, WebhookSender};
use time::OffsetDateTime;

/// How long a receiver has to answer.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The kinds of address there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// On the internet.
    Public,
    /// This computer or a private network.
    Internal,
    /// Never a receiver: link-local (where cloud machines hand out credentials), multicast, reserved.
    Never,
}

fn place(ip: IpAddr) -> Place {
    match ip {
        IpAddr::V4(a) => place4(a),
        IpAddr::V6(a) => place6(a),
    }
}

fn place4(a: Ipv4Addr) -> Place {
    match a.octets() {
        [10 | 127, ..] | [172, 16..=31, ..] | [192, 168, ..] | [100, 64..=127, ..] | [198, 18 | 19, ..] => Place::Internal,
        [0 | 224..=255, ..] | [169, 254, ..] | [192, 0, 0 | 2, _] | [192, 88, 99, _] | [198, 51, 100, _] | [203, 0, 113, _] => Place::Never,
        _ => Place::Public,
    }
}

fn place6(a: Ipv6Addr) -> Place {
    if a == Ipv6Addr::LOCALHOST {
        return Place::Internal;
    }
    let s = a.segments();
    let low = Ipv4Addr::from(((u32::from(s[6])) << 16) | u32::from(s[7]));
    match s {
        // An IPv4 address in another form, and NAT64.
        [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => place4(low),
        [0xfc00..=0xfdff, ..] => Place::Internal,
        // Teredo and other special uses, documentation, 6to4.
        [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..] => Place::Never,
        [0x2000..=0x3fff, ..] => Place::Public,
        _ => Place::Never,
    }
}

/// Which addresses one webhook may go to.
#[derive(Clone, Copy, Debug)]
struct Rule {
    public: bool,
    internal: bool,
}

impl Rule {
    /// The address and its rule. The error is for the user, and does not repeat the address.
    fn of(url: &str, allow_internal: bool) -> Result<(Url, Rule), String> {
        let url = Url::parse(url.trim()).map_err(|_| "that is not a web address".to_string())?;
        let rule = match url.scheme() {
            "https" => Rule { public: true, internal: allow_internal },
            // Without encryption only where the user allowed it, and never across the internet.
            "http" if allow_internal => Rule { public: false, internal: true },
            "http" => return Err("the address must start with https://".into()),
            _ => return Err("the address must be a web address that starts with https://".into()),
        };
        // An address in numbers is not looked up, so the resolver below never sees it.
        let host = url.host_str().unwrap_or_default();
        if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
            rule.check(ip)?;
        }
        Ok((url, rule))
    }

    fn check(self, ip: IpAddr) -> Result<(), String> {
        match place(ip) {
            Place::Public if self.public => Ok(()),
            Place::Internal if self.internal => Ok(()),
            Place::Public => Err("http:// is only for an address inside your network; use https://".into()),
            Place::Internal => Err("that address is on this computer or inside your network; allow it with --allow-internal if you mean it".into()),
            Place::Never => Err("nothing can be sent to that address".into()),
        }
    }
}

/// Looks names up, and leaves out what the rule does not allow.
struct Guard(Rule);

async fn look_up(rule: Rule, name: &str) -> Result<Vec<SocketAddr>, String> {
    let found: Vec<SocketAddr> = tokio::net::lookup_host((name, 0)).await.map_err(|_| "the host was not found".to_string())?.collect();
    let mut why = "the host has no address".to_string();
    let mut ok = vec![];
    for a in found {
        match rule.check(a.ip()) {
            Ok(()) => ok.push(a),
            Err(e) => why = e,
        }
    }
    if ok.is_empty() { Err(why) } else { Ok(ok) }
}

impl Resolve for Guard {
    fn resolve(&self, name: Name) -> Resolving {
        let rule = self.0;
        Box::pin(async move {
            let found = look_up(rule, name.as_str()).await?;
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// `webhook-signature` for a body: `v1,` and the HMAC-SHA256 of ID, time and body.
fn sign(secret: &str, id: &str, at: i64, body: &str) -> Option<String> {
    let key = STANDARD.decode(secret.strip_prefix("whsec_").unwrap_or(secret)).ok()?;
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&key).ok()?;
    mac.update(format!("{id}.{at}.{body}").as_bytes());
    Some(format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes())))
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

/// The innermost cause. The outer ones only say that sending failed.
pub(crate) fn cause(e: &dyn std::error::Error) -> String {
    let mut at = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at.to_string()
}

/// The address, and a client that connects only where the rule allows. It is for one request: a
/// kept connection would skip the check. No proxy, which would look the name up itself.
pub(crate) fn guarded(url: &str, allow_internal: bool, timeout: Duration) -> Result<(Url, reqwest::Client), String> {
    let (url, rule) = Rule::of(url, allow_internal)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(Guard(rule)))
        .timeout(timeout)
        .user_agent("Stewpot")
        .build()
        .map_err(|e| cause(&e))?;
    Ok((url, client))
}

/// Sends webhooks over HTTP.
#[derive(Default)]
pub struct HttpWebhooks {
    _private: (),
}

#[async_trait]
impl WebhookSender for HttpWebhooks {
    async fn check(&self, url: &str, allow_internal: bool) -> Result<(), String> {
        let (url, rule) = Rule::of(url, allow_internal)?;
        let host = url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
        look_up(rule, host).await.map(|_| ())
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
            s if s.is_redirection() => Err(failed(format!("the receiver answered {} and wants to send the notice elsewhere, which is not followed", s.as_u16()))),
            s => Err(WebhookError::Failed {
                reason: format!("the receiver answered {}", s.as_u16()),
                retry_after: answer.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| retry_after(v, at)),
            }),
        }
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

    #[test]
    fn addresses_are_told_apart() {
        for a in ["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111", "::ffff:1.1.1.1", "64:ff9b::101:101"] {
            assert_eq!(place(a.parse().unwrap()), Place::Public, "{a}");
        }
        for a in ["127.0.0.1", "127.9.9.9", "10.1.2.3", "172.16.0.1", "192.168.1.1", "100.64.0.1", "::1", "fd00::1", "::ffff:127.0.0.1", "64:ff9b::7f00:1"] {
            assert_eq!(place(a.parse().unwrap()), Place::Internal, "{a}");
        }
        for a in ["0.0.0.0", "169.254.169.254", "224.0.0.1", "255.255.255.255", "::", "fe80::1", "ff02::1", "::127.0.0.1", "2002:7f00:1::", "2001:0:1::1", "::ffff:169.254.169.254", "64:ff9b:1::1", "2001:db8::1"] {
            assert_eq!(place(a.parse().unwrap()), Place::Never, "{a}");
        }
    }

    #[test]
    fn numbers_in_any_spelling_are_checked() {
        for u in ["https://127.0.0.1/x", "https://127.1/x", "https://2130706433/", "https://0x7f.1/", "https://[::1]/", "https://[::ffff:10.0.0.1]/", "https://192.168.0.1:8443/"] {
            assert!(Rule::of(u, false).unwrap_err().contains("--allow-internal"), "{u}");
            assert!(Rule::of(u, true).is_ok(), "{u}");
        }
        for u in ["https://169.254.169.254/latest", "http://169.254.169.254/latest", "https://0.0.0.0/", "http://1.1.1.1/", "ftp://1.1.1.1/", "file:///etc/passwd", "hello"] {
            assert!(Rule::of(u, true).is_err(), "{u}");
        }
        assert!(Rule::of("http://example.com/", false).is_err());
        assert!(Rule::of("https://1.1.1.1/", false).is_ok());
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
        // `http` is for the network inside, so a public address is left out.
        assert!(Rule { public: false, internal: true }.check("1.1.1.1".parse().unwrap()).is_err());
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
