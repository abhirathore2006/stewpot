//! The crate that decides does nothing else (VER-2), and is written so that a proof system can read it (VER-6).

use std::path::Path;

/// The source without comments, texts and tests.
fn code(text: &str) -> String {
    let text = text.split("#[cfg(test)]").next().unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    lines.join("\n").split('"').step_by(2).collect::<Vec<_>>().join("\"\"")
}

#[test]
fn it_does_nothing_but_decide() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let needs = manifest.split("[dependencies]").nth(1).unwrap().split("\n[").next().unwrap();
    assert_eq!(needs.trim(), "", "it needs no other crate");
    assert!(!root.join("build.rs").exists() && !manifest.contains("proc-macro"));
    let mut files = 0;
    for f in std::fs::read_dir(root.join("src")).unwrap() {
        let path = f.unwrap().path();
        assert!(path.extension().is_some_and(|e| e == "rs"), "look into {} too", path.display());
        let text = code(&std::fs::read_to_string(&path).unwrap());
        files += 1;
        // Of the standard library, only what this names, so that nothing comes in under another name.
        for used in text.split("std::").skip(1) {
            assert!(["net::IpAddr", "fmt::", "error::Error"].iter().any(|ok| used.starts_with(ok)), "{} uses std::{}", path.display(), used.lines().next().unwrap());
        }
        for no in ["use std;", "use std as", "ToSocketAddrs", "to_socket_addrs", "async ", ".await", "unsafe ", "extern ", "print!", "println!", "dbg!", "include!", "include_str!", "static mut"] {
            assert!(!text.contains(no), "{} has {no}", path.display());
        }
    }
    assert!(files >= 8, "{files}");
    assert!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap().contains("#![forbid(unsafe_code)]"));
}
