#![no_main]
//! Skill files: the body is always the tail of the file.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|s: &str| {
    if let Some((_, body)) = stewpot_core::skills::parse_frontmatter(s) {
        assert!(s.ends_with(&body));
    }
});
