//! Identifiers and timestamps.

use stewpot_protocol::SessionId;

/// A new universal session ID: UUIDv7 (SID-1).
pub fn new_session_id() -> SessionId {
    SessionId(uuid::Uuid::now_v7().to_string())
}

/// A new prefixed ID, such as `turn_…` or `req_…`.
pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::now_v7().simple())
}

/// Current time, RFC 3339 with milliseconds, UTC.
pub fn now() -> String {
    let t = time::OffsetDateTime::now_utc();
    let fmt = time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
    t.format(&fmt).unwrap_or_else(|_| t.unix_timestamp().to_string())
}

/// A time in seconds since 1970, RFC 3339. `None` for one that no calendar has.
pub fn at_second(s: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp(s).ok()?.format(&time::format_description::well_known::Rfc3339).ok()
}

/// Parse an RFC 3339 time.
pub fn parse_time(s: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
}

/// SHA-256 of bytes, lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(data))
}
