//! Measure what the recognition of sensitive information finds in the files below a folder, and how
//! fast (MSK-1). `cargo run --release -p stewpot-core --example scan -- [--all] DIR...`
//!
//! It prints the form and the place of each finding, never the value.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use stewpot_core::detect::{Detector, CREDENTIALS, FORMS};

fn main() {
    let (mut all, mut quiet) = (false, false);
    let mut dirs: Vec<PathBuf> = vec![];
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--all" => all = true,
            "--quiet" => quiet = true,
            _ => dirs.push(a.into()),
        }
    }
    let d = Detector::new(FORMS.iter().enumerate().filter(|(_, f)| all || f.kind == CREDENTIALS).map(|(i, _)| i), vec![]);
    let (mut files, mut lines, mut bytes, mut took) = (0, 0, 0, Duration::ZERO);
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    while let Some(p) = dirs.pop() {
        if p.is_symlink() || p.file_name().is_some_and(|n| n == ".git" || n == "target" || n == "node_modules") {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&p) {
            dirs.extend(entries.flatten().map(|e| e.path()));
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        let start = Instant::now();
        let found = d.find(&text);
        took += start.elapsed();
        (files, lines, bytes) = (files + 1, lines + text.lines().count(), bytes + text.len());
        for f in found {
            let name = FORMS[f.form].name;
            *counts.entry(name).or_default() += 1;
            if !quiet {
                println!("{}:{}: {name}, {} characters", p.display(), text[..f.at.start].matches('\n').count() + 1, f.at.len());
            }
        }
    }
    println!("{files} files, {lines} lines, {:.1} MB in {:.2?} ({:.0} MB/s): {counts:?}", bytes as f64 / 1e6, took, bytes as f64 / 1e6 / took.as_secs_f64());
}
