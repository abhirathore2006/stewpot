//! Inbound message validation: size and depth limits (CSEC-10).
//!
//! Every transport runs [`parse_request`] on every inbound frame before anything
//! else sees it. It never panics, whatever the input.

use crate::error::{ErrorCode, RpcError};
use crate::jsonrpc::Request;

/// Limits applied to each inbound message.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Largest message in bytes.
    pub max_bytes: usize,
    /// Deepest nesting of arrays and objects.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // Room for the files of one message (10 MB) in base64.
        Limits { max_bytes: 16 * 1024 * 1024, max_depth: 64 }
    }
}

/// Nesting depth of a JSON text, computed without parsing it, so deeply nested
/// input is refused before it can exhaust the stack. Brackets inside strings are
/// ignored.
pub fn json_depth(text: &str) -> usize {
    let (mut depth, mut max, mut in_str, mut esc) = (0usize, 0usize, false, false);
    for b in text.bytes() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// Check limits and parse a JSON-RPC request.
pub fn parse_request(text: &str, limits: &Limits) -> Result<Request, RpcError> {
    if text.len() > limits.max_bytes {
        return Err(RpcError::new(ErrorCode::InvalidRequest, "message too large"));
    }
    if json_depth(text) > limits.max_depth {
        return Err(RpcError::new(ErrorCode::InvalidRequest, "message nested too deeply"));
    }
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|_| RpcError::new(ErrorCode::ParseError, "invalid JSON"))?;
    let req: Request = serde_json::from_value(value)
        .map_err(|_| RpcError::new(ErrorCode::InvalidRequest, "not a JSON-RPC request"))?;
    if req.jsonrpc != "2.0" {
        return Err(RpcError::new(ErrorCode::InvalidRequest, "jsonrpc must be \"2.0\""));
    }
    if req.method.is_empty() || req.method.len() > 128 {
        return Err(RpcError::new(ErrorCode::InvalidRequest, "bad method name"));
    }
    Ok(req)
}

/// Control characters, and those that nobody sees or that turn the text around them: in words of somebody else they can
/// hide something from a person that a model reads. One list, for all who show or check such words.
pub fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn depth() {
        assert_eq!(json_depth("{}"), 1);
        assert_eq!(json_depth(r#"{"a":[1,{"b":2}]}"#), 3);
        assert_eq!(json_depth(r#"{"a":"[[[["}"#), 1);
        assert_eq!(json_depth(r#"{"a":"\"[["}"#), 1);
    }

    #[test]
    fn rejects_bad_input() {
        let l = Limits::default();
        assert_eq!(parse_request("nope", &l).unwrap_err().kind(), ErrorCode::ParseError);
        assert_eq!(parse_request("{}", &l).unwrap_err().kind(), ErrorCode::InvalidRequest);
        assert_eq!(
            parse_request(r#"{"jsonrpc":"1.0","method":"x"}"#, &l).unwrap_err().kind(),
            ErrorCode::InvalidRequest
        );
        let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
        assert_eq!(parse_request(&deep, &l).unwrap_err().kind(), ErrorCode::InvalidRequest);
        let small = Limits { max_bytes: 10, max_depth: 64 };
        assert!(parse_request(r#"{"jsonrpc":"2.0","method":"session/list"}"#, &small).is_err());
    }

    #[test]
    fn accepts_good_input() {
        let r = parse_request(r#"{"jsonrpc":"2.0","id":1,"method":"session/list","params":{}}"#, &Limits::default())
            .unwrap();
        assert_eq!(r.method, "session/list");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        /// The parser never panics on arbitrary input (CSEC-17 fuzzing, in-tree form).
        #[test]
        fn never_panics(s in ".{0,512}") {
            let _ = parse_request(&s, &Limits::default());
        }

        #[test]
        fn never_panics_on_jsonish(s in r#"[\[\]{}",:a-z0-9\\ ]{0,256}"#) {
            let _ = parse_request(&s, &Limits::default());
        }
    }
}
