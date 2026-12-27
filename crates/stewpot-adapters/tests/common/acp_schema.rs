//! The published schema of ACP.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{json, Value};

/// Check a value against a type of the published ACP v1 schema (schema-v1.39.1 of
/// github.com/agentclientprotocol/agent-client-protocol, Apache-2.0).
pub fn conforms(kind: &str, v: &Value) {
    static SCHEMA: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("../data/acp-v1.schema.json")).unwrap());
    static BUILT: LazyLock<Mutex<HashMap<String, Arc<jsonschema::JSONSchema>>>> = LazyLock::new(Default::default);
    let validator = BUILT
        .lock()
        .unwrap()
        .entry(kind.to_string())
        .or_insert_with(|| {
            assert!(SCHEMA["$defs"].get(kind).is_some(), "ACP has no type {kind}");
            let schema = json!({"$schema": SCHEMA["$schema"], "$ref": format!("#/$defs/{kind}"), "$defs": SCHEMA["$defs"]});
            Arc::new(jsonschema::JSONSchema::options().compile(&schema).unwrap())
        })
        .clone();
    if let Err(errors) = validator.validate(v) {
        let all: Vec<String> = errors.map(|e| format!("{e} at {}", e.instance_path)).collect();
        panic!("not a valid {kind}: {all:?}: {v}");
    };
}
