#![no_main]
//! Attached files: whatever the bytes are, reading them ends, and what is left of a picture is one
//! from which nothing more can be taken.
use libfuzzer_sys::fuzz_target;
use stewpot_media::{pdf, picture};

fuzz_target!(|b: &[u8]| {
    if let Ok(p) = picture(b) {
        assert_eq!(picture(&p.bytes).as_ref(), Ok(&p));
    }
    if let Ok(p) = pdf::read(b) {
        assert!((1..=pdf::MAX_PAGES).contains(&p.pages));
    }
});
