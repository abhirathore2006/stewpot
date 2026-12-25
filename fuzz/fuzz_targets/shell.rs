#![no_main]
//! The shell parser and classifier: no panics, and quoting an argv round-trips.
use libfuzzer_sys::fuzz_target;
use stewpot_core::{shellparse::{parse, shell_join}, tools::classify_command};

fuzz_target!(|s: &str| {
    let p = parse(s);
    let _ = classify_command(&p);
    let mut argv = vec!["prog".to_string()];
    argv.extend(s.split('\u{1}').map(String::from));
    let q = parse(&shell_join(&argv));
    assert!(!q.opaque, "{argv:?}");
    assert_eq!(q.pipelines, vec![vec![argv]]);
});
