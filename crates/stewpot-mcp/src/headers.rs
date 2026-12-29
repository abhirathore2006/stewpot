//! The headers that 2026-07-28 asks for on Streamable HTTP: `Mcp-Method`, `Mcp-Name`, and
//! `Mcp-Param-*` for the parameters a tool marks with `x-mcp-header`.

use std::collections::HashSet;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

/// Marks a parameter in a tool's input schema.
const MARK: &str = "x-mcp-header";
/// Largest integer JavaScript represents exactly.
const MAX_SAFE: i64 = (1 << 53) - 1;
/// How deep a schema is searched.
const MAX_DEPTH: usize = 64;

/// A parameter that is repeated in a header.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParamHeader {
    name: HeaderName,
    /// Property names from the root to the parameter.
    path: Vec<String>,
}

/// The parameters a tool wants in headers. An error means that the tool must not be used over HTTP.
pub(crate) fn of_schema(schema: &Value) -> Result<Vec<ParamHeader>, String> {
    let mut found = vec![];
    walk(schema, Some(&mut vec![]), 0, &mut found)?;
    let mut names = HashSet::new();
    match found.iter().find(|p| !names.insert(p.name.clone())) {
        Some(twice) => Err(format!("two parameters use the header {}", twice.name)),
        None => Ok(found),
    }
}

/// `path` is `None` where a mark is not allowed: anywhere but below `properties` alone.
fn walk(schema: &Value, mut path: Option<&mut Vec<String>>, depth: usize, found: &mut Vec<ParamHeader>) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("the input schema is nested too deeply".into());
    }
    let Some(o) = schema.as_object() else { return Ok(()) };
    if let Some(mark) = o.get(MARK) {
        let at = path.as_ref().filter(|p| !p.is_empty()).ok_or_else(|| format!("{MARK} is in a place where it is not allowed"))?;
        let name = mark.as_str().filter(|n| !n.is_empty()).ok_or_else(|| format!("{MARK} has no name"))?;
        let name = HeaderName::from_bytes(format!("mcp-param-{name}").as_bytes()).map_err(|_| format!("{MARK} is not a header name"))?;
        let types: Vec<&str> = match o.get("type") {
            Some(Value::String(t)) => vec![t],
            Some(Value::Array(a)) => a.iter().map(|t| t.as_str().unwrap_or_default()).filter(|t| *t != "null").collect(),
            _ => vec![],
        };
        if types.is_empty() || !types.iter().all(|t| ["string", "integer", "boolean"].contains(t)) {
            return Err(format!("{MARK} is on a parameter that is not a string, an integer or a boolean"));
        }
        found.push(ParamHeader { name, path: at.to_vec() });
    }
    for (key, v) in o {
        match key.as_str() {
            "properties" => {
                for (prop, child) in v.as_object().into_iter().flatten() {
                    match path.as_deref_mut() {
                        Some(p) => {
                            p.push(prop.clone());
                            walk(child, Some(p), depth + 1, found)?;
                            p.pop();
                        }
                        None => walk(child, None, depth + 1, found)?,
                    }
                }
            }
            // Keywords that hold values, not schemas.
            "enum" | "const" | "default" | "examples" => {}
            // Keywords that hold schemas by name.
            "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                for child in v.as_object().into_iter().flat_map(|m| m.values()) {
                    walk(child, None, depth + 1, found)?;
                }
            }
            _ => match v {
                Value::Array(items) => items.iter().try_for_each(|i| walk(i, None, depth + 1, found))?,
                other => walk(other, None, depth + 1, found)?,
            },
        }
    }
    Ok(())
}

/// A value as it goes into a header: as it is, or in Base64 if a header could not carry it.
fn encode(v: &str) -> Option<HeaderValue> {
    let plain = v.bytes().all(|b| (0x20..=0x7e).contains(&b) || b == b'\t')
        && v.trim_matches([' ', '\t']) == v
        && !(v.starts_with("=?base64?") && v.ends_with("?="));
    if plain { HeaderValue::from_str(v).ok() } else { HeaderValue::from_str(&format!("=?base64?{}?=", STANDARD.encode(v))).ok() }
}

/// Add the headers for a message.
pub(crate) fn add(to: &mut HeaderMap, msg: &Value, params: &[ParamHeader]) {
    let mut put = |name: HeaderName, v: Option<HeaderValue>| {
        if let Some(v) = v {
            to.insert(name, v);
        }
    };
    let text = |p: &str| msg.pointer(p).and_then(Value::as_str);
    put(HeaderName::from_static("mcp-method"), text("/method").and_then(encode));
    put(HeaderName::from_static("mcp-name"), text("/params/name").or_else(|| text("/params/uri")).or_else(|| text("/params/taskId")).and_then(encode));
    for p in params {
        let at = p.path.iter().try_fold(msg.pointer("/params/arguments"), |v, k| v.map(|v| v.get(k)));
        let value = match at.flatten() {
            Some(Value::String(s)) => encode(s),
            Some(Value::Bool(b)) => encode(if *b { "true" } else { "false" }),
            Some(Value::Number(n)) => {
                let whole = n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() <= MAX_SAFE as f64).map(|f| f as i64));
                whole.filter(|i| (-MAX_SAFE..=MAX_SAFE).contains(i)).and_then(|i| encode(&i.to_string()))
            }
            _ => None,
        };
        put(p.name.clone(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The examples of the specification.
    #[test]
    fn values_are_encoded_as_specified() {
        for (v, want) in [
            ("us-west1", "us-west1"),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
            ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
        ] {
            assert_eq!(encode(v).unwrap().to_str().unwrap(), want);
        }
    }

    #[test]
    fn marked_parameters_become_headers() {
        let schema = json!({"type": "object", "properties": {
            "region": {"type": "string", "x-mcp-header": "Region"},
            "where": {"type": "object", "properties": {"shard": {"type": "integer", "x-mcp-header": "Shard"}, "dry": {"type": ["boolean", "null"], "x-mcp-header": "Dry"}}},
            "x-mcp-header": {"type": "number", "default": {"x-mcp-header": "just data"}},
            "query": {"type": "string"},
        }});
        let params = of_schema(&schema).unwrap();
        assert_eq!(params.len(), 3);
        let mut h = HeaderMap::new();
        let msg = json!({"method": "tools/call", "params": {"name": "sql", "arguments": {"region": "a\r\nx: y", "where": {"shard": 42.0, "dry": null}, "query": "q"}}});
        add(&mut h, &msg, &params);
        let get = |k: &str| h.get(k).map(|v| v.to_str().unwrap());
        assert_eq!((get("mcp-method"), get("mcp-name")), (Some("tools/call"), Some("sql")));
        let mut of_task = HeaderMap::new();
        add(&mut of_task, &json!({"method": "tasks/get", "params": {"taskId": "t1"}}), &[]);
        assert_eq!(of_task["mcp-name"], "t1");
        assert_eq!((get("mcp-param-region"), get("mcp-param-shard"), get("mcp-param-dry")), (Some("=?base64?YQ0KeDogeQ==?="), Some("42"), None));
        assert_eq!(h.len(), 4);
    }

    #[test]
    fn misplaced_marks_are_errors() {
        let mark = json!({"type": "string", "x-mcp-header": "A"});
        for schema in [
            json!({"properties": {"a": {"type": "string", "x-mcp-header": ""}}}),
            json!({"properties": {"a": {"type": "string", "x-mcp-header": "a b"}}}),
            json!({"properties": {"a": {"type": "string", "x-mcp-header": "a\r\nb"}}}),
            json!({"properties": {"a": {"type": "number", "x-mcp-header": "A"}}}),
            json!({"properties": {"a": {"x-mcp-header": "A"}}}),
            json!({"properties": {"a": mark, "b": {"type": "string", "x-mcp-header": "a"}}}),
            json!({"properties": {"a": {"type": "array", "items": mark}}}),
            json!({"oneOf": [{"properties": {"a": mark}}]}),
            json!({"$defs": {"a": mark}}),
            json!({"x-mcp-header": "A", "type": "string"}),
        ] {
            assert!(of_schema(&schema).is_err(), "{schema}");
        }
    }
}
