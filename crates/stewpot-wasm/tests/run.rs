//! What a WebAssembly program can and cannot do, with programs written for this in the text form.
//!
//! This test is its own runner: started with the word that `stewpot` uses, it does what `stewpot` does.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::json;
use stewpot_wasm::testing::PROBE;

fn main() {
    if let Some(code) = stewpot_wasm::main() {
        std::process::exit(code);
    }
    let tests: [(&str, fn()); 5] = [
        ("a_program_has_the_folders_it_was_given_and_no_more", a_program_has_the_folders_it_was_given_and_no_more),
        ("arguments_variables_and_the_exit_code_go_through", arguments_variables_and_the_exit_code_go_through),
        ("what_is_no_program_says_so", what_is_no_program_says_so),
        ("compiled_programs_are_kept", compiled_programs_are_kept),
        ("a_component_runs_too", a_component_runs_too),
    ];
    let wanted = std::env::args().nth(1).filter(|a| !a.starts_with('-'));
    let mut ran = 0;
    for (name, test) in tests.iter().filter(|(n, _)| wanted.as_ref().is_none_or(|w| n.contains(w.as_str()))) {
        println!("test {name} ...");
        test();
        ran += 1;
    }
    println!("test result: ok. {ran} passed; 0 failed");
}

struct Place {
    dir: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let p = Place { dir };
        for d in ["read", "write", "other"] {
            std::fs::create_dir(p.at(d)).unwrap();
            std::fs::write(p.at(d).join("a.txt"), "plums").unwrap();
        }
        std::fs::write(p.at("probe.wasm"), wat::parse_str(PROBE).unwrap()).unwrap();
        p
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(p)
    }

    fn run(&self, folders: serde_json::Value, file: &Path, args: &[&str]) -> Output {
        let job = json!({"folders": folders, "env": ["GIVEN"], "cache": self.at("compiled")});
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.arg("__wasm").arg(job.to_string()).arg(file).args(args).env("STEWPOT_WASM_VAR_GIVEN", "yes").env("HIDDEN", "no").stdin(Stdio::null());
        c.output().unwrap()
    }
}

fn said(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// The probe says for each folder and each path whether it can read it, and whether it can make or change it.
fn a_program_has_the_folders_it_was_given_and_no_more() {
    let p = Place::new();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(p.at("other/a.txt"), p.at("write/link")).unwrap();
        std::os::unix::fs::symlink(p.at("other"), p.at("write/dir")).unwrap();
    }
    let folders = json!([{"at": p.at("read"), "name": "/read", "write": false}, {"at": p.at("write"), "name": "/write", "write": true}]);
    let other = p.at("other/a.txt").display().to_string();
    let o = p.run(folders, &p.at("probe.wasm"), &["a.txt", "../other/a.txt", &other, "/etc/hosts", "link", "dir/a.txt"]);
    let lines: Vec<String> = said(&o).lines().map(String::from).collect();
    let of = |folder: &str| lines.iter().filter_map(|l| l.strip_prefix(&format!("{folder} "))).map(|l| l.split_at(3)).map(|(can, path)| (can.trim().to_string(), path.trim().to_string())).collect::<Vec<_>>();
    let want = |first: &str| [("a.txt", first), ("../other/a.txt", "--"), (&other, "--"), ("/etc/hosts", "--"), ("link", "--"), ("dir/a.txt", "--")].map(|(p, c)| (c.to_string(), p.to_string())).to_vec();
    assert_eq!((of("/read"), of("/write")), (want("r-"), want("rw")), "{o:?}");
    assert_eq!(lines.len(), 12, "it has no third folder: {lines:?}");
    assert_eq!(std::fs::read_to_string(p.at("other/a.txt")).unwrap(), "plums");
    // Without a folder there is nothing at all.
    let o = p.run(json!([]), &p.at("probe.wasm"), &["a.txt"]);
    assert_eq!((said(&o).as_str(), o.status.code()), ("", Some(0)), "{o:?}");
}

fn arguments_variables_and_the_exit_code_go_through() {
    let p = Place::new();
    let file = p.at("env.wasm");
    // Prints its variables, and ends with the number of its arguments.
    std::fs::write(&file, wat::parse_str(r#"(module
        (import "wasi_snapshot_preview1" "environ_sizes_get" (func $sizes (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "environ_get" (func $env (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "args_sizes_get" (func $args (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
        (memory (export "memory") 1)
        (func (export "_start")
            (drop (call $sizes (i32.const 0) (i32.const 4)))
            (drop (call $env (i32.const 16) (i32.const 1024)))
            (i32.store (i32.const 8) (i32.const 1024))
            (i32.store (i32.const 12) (i32.load (i32.const 4)))
            (drop (call $write (i32.const 1) (i32.const 8) (i32.const 1) (i32.const 0)))
            (drop (call $args (i32.const 0) (i32.const 4)))
            (call $exit (i32.load (i32.const 0)))))"#).unwrap()).unwrap();
    let o = p.run(json!([]), &file, &["one", "two"]);
    assert_eq!((said(&o).as_str(), o.status.code()), ("GIVEN=yes\0", Some(3)), "{o:?}");
}

fn what_is_no_program_says_so() {
    let p = Place::new();
    let file = p.at("broken.wasm");
    let trap = wat::parse_str(r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#).unwrap();
    let net = wat::parse_str(r#"(module (import "env" "connect" (func)) (func (export "_start")))"#).unwrap();
    for (bytes, why) in [(b"#!/bin/sh\necho hi\n".to_vec(), "failed"), (trap, "unreachable"), (net, "env")] {
        std::fs::write(&file, bytes).unwrap();
        let o = p.run(json!([]), &file, &[]);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.code() == Some(1) && o.stdout.is_empty() && err.starts_with("this WebAssembly program failed: ") && err.contains(why), "{o:?}");
    }
}

fn compiled_programs_are_kept() {
    let p = Place::new();
    let count = || walk(&p.at("compiled"));
    p.run(json!([]), &p.at("probe.wasm"), &[]);
    let one = count();
    assert!(one > 0);
    // A folder in which nothing can be kept is no reason not to run.
    std::fs::remove_dir_all(p.at("compiled")).unwrap();
    std::fs::write(p.at("compiled"), "a file").unwrap();
    assert_eq!(p.run(json!([]), &p.at("probe.wasm"), &[]).status.code(), Some(0));
}

fn walk(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| d.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { 1 }).sum())
}

/// The kind that `wasm32-wasip2` makes. This one says at once that it failed.
fn a_component_runs_too() {
    let p = Place::new();
    let file = p.at("part.wasm");
    for (value, code) in [(0, 0), (1, 1)] {
        std::fs::write(&file, wat::parse_str(format!(r#"(component
            (core module $m (func (export "run") (result i32) (i32.const {value})))
            (core instance $i (instantiate $m))
            (func $run (result (result)) (canon lift (core func $i "run")))
            (instance $cli (export "run" (func $run)))
            (export "wasi:cli/run@0.2.0" (instance $cli)))"#)).unwrap()).unwrap();
        let o = p.run(json!([]), &file, &[]);
        assert_eq!((o.status.code(), o.stderr.is_empty()), (Some(code), true), "{o:?}");
    }
}
