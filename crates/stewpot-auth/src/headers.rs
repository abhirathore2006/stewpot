//! Host and Origin header checks (CSEC-5).
//!
//! A browser page on `https://evil.com` can open a WebSocket to `127.0.0.1`, and a
//! DNS-rebinding attack can make `evil.com` resolve to `127.0.0.1`. The Origin check
//! stops the first, the Host check the second.

use std::net::SocketAddr;

use crate::AuthError;

/// Check the Host header of a request to a server bound at `bound`.
///
/// For a loopback bind only `localhost`, `127.0.0.1` and `[::1]` are accepted, with
/// the bound port (the port may be omitted only when the bound port is 80 or 443).
/// For other binds only the bound IP literal is accepted; use [`check_host_with`]
/// to allow DNS names.
pub fn check_host(host_header: Option<&str>, bound: SocketAddr) -> Result<(), AuthError> {
    check_host_with(host_header, bound, &[])
}

/// [`check_host`] that also accepts the host names in `allowed_names` (without
/// port; matched case-insensitively).
pub fn check_host_with(
    host_header: Option<&str>,
    bound: SocketAddr,
    allowed_names: &[String],
) -> Result<(), AuthError> {
    let raw = host_header.ok_or(AuthError::HostRejected)?.trim();
    let (host, port) = split_host_port(raw).ok_or(AuthError::HostRejected)?;
    let port_ok = match port {
        Some(p) => p == bound.port(),
        None => matches!(bound.port(), 80 | 443),
    };
    if !port_ok {
        return Err(AuthError::HostRejected);
    }
    let host = host.to_ascii_lowercase();
    let loopback_names = ["localhost", "127.0.0.1", "[::1]"];
    let bound_literal = match bound {
        SocketAddr::V4(a) => a.ip().to_string(),
        SocketAddr::V6(a) => format!("[{}]", a.ip()),
    };
    let ok = (bound.ip().is_loopback() && loopback_names.contains(&host.as_str()))
        || (!bound.ip().is_unspecified() && host == bound_literal)
        || allowed_names.iter().any(|n| n.eq_ignore_ascii_case(&host));
    if ok {
        Ok(())
    } else {
        Err(AuthError::HostRejected)
    }
}

/// Split `host[:port]` / `[v6][:port]`. Returns `None` for malformed input.
fn split_host_port(s: &str) -> Option<(&str, Option<u16>)> {
    if s.is_empty()
        || s.len() > 255
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '@' || c == '/')
    {
        return None;
    }
    if s.starts_with('[') {
        let end = s.find(']')?;
        let (host, rest) = s.split_at(end + 1);
        return match rest {
            "" => Some((host, None)),
            r => Some((host, Some(r.strip_prefix(':')?.parse().ok()?))),
        };
    }
    match s.rsplit_once(':') {
        Some((h, p)) => {
            if h.is_empty() || h.contains(':') {
                return None;
            }
            Some((h, Some(p.parse().ok()?)))
        }
        None => Some((s, None)),
    }
}

/// Check the Origin header. No header is fine (non-browser clients do not send
/// one); `null` is refused; anything else must be in `allowed` (exact match of
/// `scheme://host[:port]`, case-insensitive, trailing `/` ignored).
pub fn check_origin(origin: Option<&str>, allowed: &[String]) -> Result<(), AuthError> {
    let Some(origin) = origin else { return Ok(()) };
    let origin = origin.trim().trim_end_matches('/');
    if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
        return Err(AuthError::OriginRejected);
    }
    if allowed
        .iter()
        .any(|a| a.trim().trim_end_matches('/').eq_ignore_ascii_case(origin))
    {
        Ok(())
    } else {
        Err(AuthError::OriginRejected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn loopback_hosts() {
        let b = addr("127.0.0.1:8123");
        for ok in [
            "localhost:8123",
            "LOCALHOST:8123",
            "127.0.0.1:8123",
            "[::1]:8123",
        ] {
            assert!(check_host(Some(ok), b).is_ok(), "{ok}");
        }
        for bad in [
            "evil.com",
            "evil.com:8123",
            "localhost:8124",
            "localhost",
            "127.0.0.1",
            "localhost.:8123",
            "127.0.0.2:8123",
            "user@localhost:8123",
            "",
            "[::1",
            "::1:8123",
            "localhost:99999",
            "localhost:8123 evil",
        ] {
            assert!(check_host(Some(bad), b).is_err(), "{bad}");
        }
        assert!(check_host(None, b).is_err());
        assert!(check_host(Some("localhost"), addr("127.0.0.1:80")).is_ok());
        assert!(check_host(Some("[::1]:9000"), addr("[::1]:9000")).is_ok());
    }

    #[test]
    fn non_loopback_hosts() {
        let b = addr("10.0.0.5:443");
        assert!(check_host(Some("10.0.0.5"), b).is_ok());
        assert!(check_host(Some("10.0.0.5:443"), b).is_ok());
        assert!(check_host(Some("localhost:443"), b).is_err());
        assert!(check_host(Some("stew.example:443"), b).is_err());
        let names = vec!["stew.example".to_string()];
        assert!(check_host_with(Some("Stew.Example:443"), b, &names).is_ok());
        assert!(check_host_with(Some("evil.com:443"), b, &names).is_err());
        // Wildcard binds never accept the IP literal 0.0.0.0.
        assert!(check_host(Some("0.0.0.0:443"), addr("0.0.0.0:443")).is_err());
    }

    #[test]
    fn origins() {
        let allowed = vec![
            "http://localhost:3000".to_string(),
            "https://app.example/".to_string(),
        ];
        assert!(check_origin(None, &allowed).is_ok());
        assert!(check_origin(Some("http://localhost:3000"), &allowed).is_ok());
        assert!(check_origin(Some("https://APP.example"), &allowed).is_ok());
        assert!(check_origin(Some("null"), &allowed).is_err());
        assert!(check_origin(Some("NULL"), &allowed).is_err());
        assert!(check_origin(Some(""), &allowed).is_err());
        assert!(check_origin(Some("https://evil.com"), &allowed).is_err());
        assert!(check_origin(Some("http://localhost:3001"), &allowed).is_err());
        assert!(check_origin(Some("https://app.example.evil.com"), &allowed).is_err());
        assert!(check_origin(Some("http://localhost:3000"), &[]).is_err());
    }
}
