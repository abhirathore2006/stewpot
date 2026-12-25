#![no_main]
//! Globs, path containment and path cleaning, against simple reference versions.
use libfuzzer_sys::fuzz_target;
use stewpot_core::paths::{normalize, to_policy_path};
use stewpot_policy::{glob_match, is_clean_abs, is_under};

/// Textbook dynamic-programming glob.
fn slow_glob(p: &[char], t: &[char]) -> bool {
    let mut row = vec![false; t.len() + 1];
    row[0] = true;
    for &c in p {
        let mut next = vec![false; t.len() + 1];
        next[0] = c == '*' && row[0];
        for i in 1..=t.len() {
            next[i] = if c == '*' { row[i] || next[i - 1] } else { row[i - 1] && (c == '?' || c == t[i - 1]) };
        }
        row = next;
    }
    row[t.len()]
}

fuzz_target!(|d: (&str, &str)| {
    let (a, b) = d;
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ca.len() * cb.len() < 10_000 {
        assert_eq!(glob_match(a, b), slow_glob(&ca, &cb), "{a:?} {b:?}");
    }
    if is_clean_abs(a) && is_clean_abs(b) && a.starts_with('/') && b.starts_with('/') {
        let segs = |s: &str| s.split('/').filter(|x| !x.is_empty()).map(String::from).collect::<Vec<_>>();
        assert_eq!(is_under(a, b), segs(b).starts_with(&segs(a)), "{a:?} {b:?}");
    }
    // Nothing under /fuzz-none exists, so this is the lexical part only.
    if !a.contains(['\\', '\0']) {
        let p = to_policy_path(&normalize(std::path::Path::new(&format!("/fuzz-none/{a}"))));
        assert!(is_clean_abs(&p), "{a:?} became {p:?}");
    }
});
