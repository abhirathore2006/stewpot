//! The machine-readable schema document (PROTO-1).
//!
//! `cargo xtask schema` writes it to `schema/stewpot.schema.json`; the SDK
//! generators read that file, never the Rust source.

use crate::events::Event;
use crate::flags::registry;
use crate::hooks::{HookInput, HookOutput, OwnHookInput, OwnHookOutput};
use crate::jsonrpc::{EventNotification, Request, Response};
use crate::methods::method_schemas;
use crate::{ErrorCode, KNOWN_EVENT_TYPES, PROTOCOL_VERSION};

/// Build the full schema document.
pub fn document() -> serde_json::Value {
    let mut gen = schemars::generate::SchemaSettings::draft2020_12().into_generator();
    let methods = method_schemas(&mut gen);
    let event = gen.subschema_for::<Event>();
    let notification = gen.subschema_for::<EventNotification>();
    let asked = gen.subschema_for::<crate::ProgramAsked>();
    let dropped = gen.subschema_for::<crate::ProgramDropped>();
    let sandbox = gen.subschema_for::<crate::SandboxRequest>();
    let request = gen.subschema_for::<Request>();
    let response = gen.subschema_for::<Response>();
    let error_code = gen.subschema_for::<ErrorCode>();
    let hooks = serde_json::json!({
        "shared": { "input": gen.subschema_for::<HookInput>(), "output": gen.subschema_for::<HookOutput>() },
        "own": { "input": gen.subschema_for::<OwnHookInput>(), "output": gen.subschema_for::<OwnHookOutput>() },
    });
    let defs = gen.take_definitions(true);
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://stewpot.dev/schema/stewpot.schema.json",
        "title": "Stewpot client protocol",
        "protocolVersion": PROTOCOL_VERSION,
        "methods": methods,
        "notifications": { "event": { "params": notification }, "program.asked": { "params": asked }, "program.dropped": { "params": dropped } },
        "event": event,
        "eventTypes": KNOWN_EVENT_TYPES,
        "eventFlags": KNOWN_EVENT_TYPES.iter().filter_map(|e| Some((e.to_string(), crate::flags::of_event(e)?.into()))).collect::<serde_json::Map<_, _>>(),
        "jsonrpc": { "request": request, "response": response },
        "errorCode": error_code,
        "hooks": hooks,
        "sandboxRequest": sandbox,
        "flags": registry(),
        "$defs": defs,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn document_has_every_method_and_event() {
        let d = super::document();
        for m in crate::METHODS {
            assert!(d["methods"].get(m.name).is_some(), "missing {}", m.name);
        }
        assert!(d["$defs"].get("EventKind").is_some() || d["$defs"].get("Event").is_some());
        // What belongs to a flag says so (FLG-8).
        assert_eq!((&d["methods"]["schedule/create"]["flag"], &d["methods"]["schedule/list"]["flag"]), (&"schedules".into(), &serde_json::Value::Null));
        assert_eq!((&d["eventFlags"]["timer.fired"], d["eventFlags"].get("turn.started")), (&"timers".into(), None));
    }
}
