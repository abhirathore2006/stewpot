#![no_main]
//! Model streams parse the same however the network splits them.
use libfuzzer_sys::fuzz_target;
use stewpot_providers::sse::SseParser;

fuzz_target!(|d: &[u8]| {
    let Some((&step, body)) = d.split_first() else { return };
    let mut whole = SseParser::new();
    let mut a = whole.push(body);
    a.extend(whole.finish());
    let mut split = SseParser::new();
    let mut b = vec![];
    for c in body.chunks(step as usize % 7 + 1) {
        b.extend(split.push(c));
    }
    b.extend(split.finish());
    assert_eq!(a, b);
});
