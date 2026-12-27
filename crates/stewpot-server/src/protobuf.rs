//! OTLP's protobuf form, made from its JSON form: the messages are built once, and both say the
//! same. Field numbers are those of opentelemetry-proto 1.12, which never change. A name that is not
//! listed here is a mistake in this program, so it stops the tests and is left out otherwise.

use serde_json::Value;

/// What a field holds. A list in JSON is a repeated field.
enum Is {
    Text,
    /// Bytes, which JSON has in hex.
    Hex,
    Bool,
    /// Whole numbers and names of a list.
    Whole,
    Fixed32,
    Fixed64,
    Double,
    Message(&'static [Field]),
}

type Field = (&'static str, u32, Is);

use Is::*;

static ANY: [Field; 6] = [
    ("stringValue", 1, Text),
    ("boolValue", 2, Bool),
    ("intValue", 3, Whole),
    ("doubleValue", 4, Double),
    ("arrayValue", 5, Message(&[("values", 1, Message(&ANY))])),
    ("kvlistValue", 6, Message(&[("values", 1, Message(&PAIR))])),
];
static PAIR: [Field; 2] = [("key", 1, Text), ("value", 2, Message(&ANY))];
static RESOURCE: [Field; 1] = [("attributes", 1, Message(&PAIR))];
static SCOPE: [Field; 2] = [("name", 1, Text), ("version", 2, Text)];

static SPAN: [Field; 10] = [
    ("traceId", 1, Hex),
    ("spanId", 2, Hex),
    ("parentSpanId", 4, Hex),
    ("name", 5, Text),
    ("kind", 6, Whole),
    ("startTimeUnixNano", 7, Fixed64),
    ("endTimeUnixNano", 8, Fixed64),
    ("attributes", 9, Message(&PAIR)),
    ("status", 15, Message(&[("code", 3, Whole)])),
    ("flags", 16, Fixed32),
];
static NUMBER: [Field; 5] = [
    ("startTimeUnixNano", 2, Fixed64),
    ("timeUnixNano", 3, Fixed64),
    ("asDouble", 4, Double),
    ("asInt", 6, Fixed64),
    ("attributes", 7, Message(&PAIR)),
];
static SPREAD: [Field; 7] = [
    ("startTimeUnixNano", 2, Fixed64),
    ("timeUnixNano", 3, Fixed64),
    ("count", 4, Fixed64),
    ("sum", 5, Double),
    ("bucketCounts", 6, Fixed64),
    ("explicitBounds", 7, Double),
    ("attributes", 9, Message(&PAIR)),
];
static METRIC: [Field; 4] = [
    ("name", 1, Text),
    ("unit", 3, Text),
    ("sum", 7, Message(&[("dataPoints", 1, Message(&NUMBER)), ("aggregationTemporality", 2, Whole), ("isMonotonic", 3, Bool)])),
    ("histogram", 9, Message(&[("dataPoints", 1, Message(&SPREAD)), ("aggregationTemporality", 2, Whole)])),
];
static LOG: [Field; 9] = [
    ("timeUnixNano", 1, Fixed64),
    ("severityNumber", 2, Whole),
    ("severityText", 3, Text),
    ("attributes", 6, Message(&PAIR)),
    ("flags", 8, Fixed32),
    ("traceId", 9, Hex),
    ("spanId", 10, Hex),
    ("observedTimeUnixNano", 11, Fixed64),
    ("eventName", 12, Text),
];

/// Every request there is. They have the same number, as only one of them is ever sent.
static REQUEST: [Field; 3] = [
    ("resourceSpans", 1, Message(&[("resource", 1, Message(&RESOURCE)), ("scopeSpans", 2, Message(&[("scope", 1, Message(&SCOPE)), ("spans", 2, Message(&SPAN))]))])),
    ("resourceMetrics", 1, Message(&[("resource", 1, Message(&RESOURCE)), ("scopeMetrics", 2, Message(&[("scope", 1, Message(&SCOPE)), ("metrics", 2, Message(&METRIC))]))])),
    ("resourceLogs", 1, Message(&[("resource", 1, Message(&RESOURCE)), ("scopeLogs", 2, Message(&[("scope", 1, Message(&SCOPE)), ("logRecords", 2, Message(&LOG))]))])),
];

/// A request in its JSON form as protobuf.
pub fn request(v: &Value) -> Vec<u8> {
    let mut out = vec![];
    message(v, &REQUEST, &mut out);
    out
}

fn message(v: &Value, fields: &[Field], out: &mut Vec<u8>) {
    let Some(o) = v.as_object() else { return };
    debug_assert!(o.keys().all(|k| fields.iter().any(|f| f.0 == k)), "one of these has no number: {:?}", o.keys());
    // In the order of the numbers, as other programs write it.
    for (name, number, is) in fields {
        match &o.get(*name) {
            None => {}
            // Numbers in a list stand together.
            Some(Value::Array(a)) if matches!(is, Fixed64 | Double) => {
                let mut all = vec![];
                a.iter().for_each(|v| fixed(v, is, &mut all));
                bytes(*number, &all, out);
            }
            Some(Value::Array(a)) => a.iter().for_each(|v| field(*number, is, v, out)),
            Some(v) => field(*number, is, v, out),
        }
    }
}

fn field(number: u32, is: &Is, v: &Value, out: &mut Vec<u8>) {
    let tag = |wire: u32, out: &mut Vec<u8>| varint(u64::from(number << 3 | wire), out);
    match is {
        Text => bytes(number, v.as_str().unwrap_or_default().as_bytes(), out),
        Hex => bytes(number, &unhex(v.as_str().unwrap_or_default()), out),
        Bool => {
            tag(0, out);
            out.push(u8::from(v.as_bool().unwrap_or_default()));
        }
        Whole => {
            tag(0, out);
            varint(whole(v), out);
        }
        Fixed64 | Double => {
            tag(1, out);
            fixed(v, is, out);
        }
        Fixed32 => {
            tag(5, out);
            out.extend((whole(v) as u32).to_le_bytes());
        }
        Message(fields) => {
            let mut inner = vec![];
            message(v, fields, &mut inner);
            bytes(number, &inner, out);
        }
    }
}

fn fixed(v: &Value, is: &Is, out: &mut Vec<u8>) {
    match is {
        Double => out.extend(v.as_f64().unwrap_or_default().to_le_bytes()),
        _ => out.extend(whole(v).to_le_bytes()),
    }
}

/// JSON has numbers of 64 bits as text. A negative one keeps its bits.
fn whole(v: &Value) -> u64 {
    let text = |s: &str| s.parse::<u64>().ok().or_else(|| s.parse::<i64>().ok().map(|i| i as u64));
    v.as_u64().or_else(|| v.as_i64().map(|i| i as u64)).or_else(|| text(v.as_str()?)).unwrap_or_default()
}

fn bytes(number: u32, b: &[u8], out: &mut Vec<u8>) {
    varint(u64::from(number << 3 | 2), out);
    varint(b.len() as u64, out);
    out.extend(b);
}

fn varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn unhex(s: &str) -> Vec<u8> {
    s.as_bytes().chunks(2).filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Made by `protoc --encode` 3.20 from the definitions of opentelemetry-proto 1.12, not by this program.
    const TRACES: &str = "0a9c010a1b0a190a0c736572766963652e6e616d6512090a0773746577706f74127d0a0c0a0773746577706f74120131126d0a0201ff1201022201032a076368617420c3a93003390040f99a67c5f418412c41f99a67c5f4184a100a0161120b18feffffffffffffffff014a160a016212112a0f0a0210010a0921000000000000d03f4a100a0163120b32090a070a016412020a007a021802850101000000";
    const METRICS: &str = "0abd010a1b0a190a0c736572766963652e6e616d6512090a0773746577706f74129d010a0c0a0773746577706f74120131123c0a0563616c6c731a067b63616c6c7d3a2b0a25110100000000000000192c010000000000003107000000000000003a080a016112030a017810021801124f0a0474696d651a01734a440a40110100000000000000192c0100000000000021030000000000000029000000000000f83f3210010000000000000002000000000000003a08000000000000e03f1002";
    const LOGS: &str = "0a740a1b0a190a0c736572766963652e6e616d6512090a0773746577706f7412550a0c0a0773746577706f741201311245092c01000000000000100d1a045741524e32070a016e1202180045010000004a0201ff520102592d01000000000000621473746577706f742e6d6f64652e6368616e676564";

    #[test]
    fn requests_are_what_the_official_definitions_say() {
        let hex = |v: Value| request(&v).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let of = |outer: &str, inner: &str, items: &str, list: Value| {
            json!({outer: [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "stewpot"}}]}, inner: [{"scope": {"name": "stewpot", "version": "1"}, items: list}]}]})
        };
        let span = json!({
            "traceId": "01ff", "spanId": "02", "parentSpanId": "03", "name": "chat é", "kind": 3, "flags": 1, "status": {"code": 2},
            "startTimeUnixNano": "1798279200000000000", "endTimeUnixNano": "1798279200000000300",
            "attributes": [
                {"key": "a", "value": {"intValue": "-2"}},
                {"key": "b", "value": {"arrayValue": {"values": [{"boolValue": true}, {"doubleValue": 0.25}]}}},
                {"key": "c", "value": {"kvlistValue": {"values": [{"key": "d", "value": {"stringValue": ""}}]}}},
            ],
        });
        assert_eq!(hex(of("resourceSpans", "scopeSpans", "spans", json!([span]))), TRACES);
        let metrics = json!([
            {"name": "calls", "unit": "{call}", "sum": {"aggregationTemporality": 2, "isMonotonic": true, "dataPoints": [
                {"startTimeUnixNano": "1", "timeUnixNano": "300", "asInt": "7", "attributes": [{"key": "a", "value": {"stringValue": "x"}}]}]}},
            {"name": "time", "unit": "s", "histogram": {"aggregationTemporality": 2, "dataPoints": [
                {"startTimeUnixNano": "1", "timeUnixNano": "300", "attributes": [], "count": "3", "sum": 1.5, "bucketCounts": ["1", "2"], "explicitBounds": [0.5]}]}},
        ]);
        assert_eq!(hex(of("resourceMetrics", "scopeMetrics", "metrics", metrics)), METRICS);
        let log = json!({
            "timeUnixNano": "300", "observedTimeUnixNano": "301", "severityNumber": 13, "severityText": "WARN", "eventName": "stewpot.mode.changed",
            "attributes": [{"key": "n", "value": {"intValue": "0"}}], "traceId": "01ff", "spanId": "02", "flags": 1,
        });
        assert_eq!(hex(of("resourceLogs", "scopeLogs", "logRecords", json!([log]))), LOGS);
        assert!(request(&json!({"resourceSpans": []})).is_empty());
    }
}
