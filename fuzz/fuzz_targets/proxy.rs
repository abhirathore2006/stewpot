#![no_main]
//! The egress proxy's request head parser.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|s: &str| stewpot_sandbox::fuzz_request(s));
