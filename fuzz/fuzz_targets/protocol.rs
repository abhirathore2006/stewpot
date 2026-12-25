#![no_main]
//! Client requests and logged events.
use libfuzzer_sys::fuzz_target;
use stewpot_protocol::{decode_event, limits::{json_depth, parse_request, Limits}};

fuzz_target!(|s: &str| {
    let limits = Limits::default();
    if let Ok(r) = parse_request(s, &limits) {
        assert!(json_depth(s) <= limits.max_depth);
        let _ = serde_json::to_string(&r).unwrap();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
        if let Ok(Some(e)) = decode_event(v) {
            // The hash chain needs an event to serialize the same after a round trip.
            let a = serde_json::to_string(&e).unwrap();
            let back = decode_event(serde_json::from_str(&a).unwrap()).unwrap().unwrap();
            assert_eq!(a, serde_json::to_string(&back).unwrap());
        }
    }
});
