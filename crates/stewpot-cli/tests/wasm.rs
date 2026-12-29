//! WebAssembly programs as parts of a plugin and as hooks, in the real sandbox (CLD-57, PLG-3, HOOK-3).

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

/// Ends with 2, which stops the call, and says why. With `ok` for that part of the input it does not.
const REFUSES: &str = r#"(module
  (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 32) "not on Fridays")
  (func (export "_start") (local $i i32)
    (i32.store (i32.const 0) (i32.const 1024))
    (i32.store (i32.const 4) (i32.const 60000))
    (drop (call $read (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8)))
    ;; Looks for "Friday" in what it was told.
    (loop $more
      (if (i64.eq (i64.and (i64.load (i32.add (i32.const 1024) (local.get $i))) (i64.const 0xffffffffffff)) (i64.const 0x796164697246))
        (then
          (i32.store (i32.const 0) (i32.const 32))
          (i32.store (i32.const 4) (i32.const 14))
          (drop (call $write (i32.const 2) (i32.const 0) (i32.const 1) (i32.const 8)))
          (call $exit (i32.const 2))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $more (i32.lt_u (local.get $i) (i32.load (i32.const 8)))))))"#;

struct Place {
    dir: tempfile::TempDir,
}

impl Place {
    fn new(steps: Value) -> Place {
        let p = Place { dir: tempfile::tempdir().unwrap() };
        for d in ["ws", "kit", "data"] {
            std::fs::create_dir_all(p.at(d)).unwrap();
        }
        std::fs::write(p.at("private.txt"), "mine\n").unwrap();
        std::fs::write(p.at("ws/README.md"), "the project\n").unwrap();
        std::fs::write(p.at("ws/.env"), "KEY=1\n").unwrap();
        std::fs::write(p.at("kit/probe.wasm"), wat::parse_str(stewpot_wasm::testing::PROBE).unwrap()).unwrap();
        std::fs::write(p.at("kit/refuses.wasm"), wat::parse_str(REFUSES).unwrap()).unwrap();
        std::fs::write(p.at("script.json"), json!({"steps": steps}).to_string()).unwrap();
        p
    }

    fn at(&self, p: &str) -> PathBuf {
        stewpot_core::paths::normalize(self.dir.path()).join(p)
    }

    fn cli(&self, args: &[&str]) -> (bool, String, Vec<Value>) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("scratch")).arg("--fake-model").arg(self.at("script.json"));
        let o = c.env("STEWPOT_TEST_ADMIN_FILE", self.at("admin.toml")).args(args).current_dir(self.at("ws")).stdin(Stdio::null()).output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        let events = out.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        (o.status.success(), out + &String::from_utf8_lossy(&o.stderr), events)
    }
}

fn skipped() -> bool {
    let none = !stewpot_sandbox::detect().is_enforcing();
    if none {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        eprintln!("no sandbox here: skipped");
    }
    none
}

#[test]
fn a_plugin_brings_a_tool_and_a_hook_that_are_webassembly() {
    if skipped() {
        return;
    }
    let looks = |more: &str| json!([{"tool_calls": [{"name": "plugin.acme.look", "input": {"note": more}}], "stop_reason": "tool_use"}, {"text": "done"}]);
    let p = Place::new(looks("soup"));
    let private = p.at("private.txt").display().to_string();
    let manifest = |more: &str| {
        let text = format!(r#"api_version = 2
name = "acme"
version = "1"
[tools.look]
command = ["${{PLUGIN_ROOT}}/probe.wasm", "README.md", ".env", "../private.txt", {private:?}, "/etc/hosts", "{{note}}"]
description = "Looks"
effect = "read_only"
input_schema = {{ type = "object", properties = {{ note = {{ type = "string" }} }}, required = ["note"] }}
permissions = {{ read = ["workspace"]{more} }}
[[hooks]]
name = "careful"
event = "pre_tool"
command = "${{PLUGIN_ROOT}}/refuses.wasm"
"#);
        std::fs::write(p.at("kit/stewpot-plugin.toml"), text).unwrap();
    };
    let kit = p.at("kit").display().to_string();
    manifest(", network = [\"api.example.com\"]");
    let (ok, said, _) = p.cli(&["plugin", "install", "--yes", &kit]);
    assert!(!ok && said.contains("it is WebAssembly, which has no network"), "{said}");
    manifest("");
    let (ok, said, _) = p.cli(&["plugin", "install", "--yes", &kit]);
    assert!(ok && said.contains("probe.wasm"), "{said}");

    std::fs::write(p.at("data/config.toml"), "[[deny]]\nid = \"env\"\nmatch = \"path\"\npath = \"**/.env\"\n").unwrap();
    let (_, said, events) = p.cli(&["run", "--approve-all", "--json", "go"]);
    let done = events.iter().find(|e| e["type"] == "tool.finished").unwrap_or_else(|| panic!("{said}"));
    let out = done["output"].as_str().unwrap_or_default().to_string();
    let ws = p.at("ws").display().to_string();
    let can = |folder: &str, path: &str| out.lines().find_map(|l| l.strip_prefix(&format!("{folder} "))?.strip_suffix(&format!(" {path}")).map(String::from)).unwrap_or_else(|| panic!("{folder} {path}: {out}"));
    assert_eq!((can(&ws, "README.md").as_str(), can(&ws, "../private.txt").as_str(), can(&ws, "/etc/hosts").as_str()), ("r-", "--", "--"), "{out}");
    assert_eq!(can(&ws, &private), "--");
    // It has the folder, and the rule for this file is held by the sandbox around it.
    assert_eq!(can(&ws, ".env"), "--", "{out}");
    assert_eq!((can(".", "README.md").as_str(), can(".", "soup").as_str()), ("r-", "--"));

    // The hook is asked before each call, and stops one.
    std::fs::write(p.at("script.json"), json!({"steps": looks("Friday")}).to_string()).unwrap();
    let (_, said, events) = p.cli(&["run", "--approve-all", "--json", "go"]);
    let ran = events.iter().find(|e| e["type"] == "hook.ran").unwrap_or_else(|| panic!("{said}"));
    assert!(ran["outcome"] == "reject" && said.contains("not on Fridays"), "{said}");
}

#[test]
fn a_hook_of_the_users_can_be_webassembly() {
    if skipped() {
        return;
    }
    let p = Place::new(json!([{"tool_calls": [{"name": "core.shell", "input": {"command": "echo Friday"}}], "stop_reason": "tool_use"}, {"text": "done"}]));
    let hook = |file: &str, more: &str| format!("[[hooks]]\nname = \"mine\"\nevent = \"pre_tool\"\ncommand = {:?}\n{more}", p.at("kit").join(file).display().to_string());
    std::fs::write(p.at("data/config.toml"), hook("refuses.wasm", "")).unwrap();
    let (_, said, events) = p.cli(&["run", "--approve-all", "--json", "go"]);
    assert!(events.iter().any(|e| e["type"] == "hook.ran" && e["hook"] == "mine" && e["outcome"] == "reject") && said.contains("not on Fridays"), "{said}");
    // It has none of the project's files, unless its entry says so. This one refuses, with what it can open as the reason.
    let probe = stewpot_wasm::testing::PROBE.replace("(call $fd_write (i32.const 1)", "(call $fd_write (i32.const 2)");
    let probe = probe.replacen("(import", "(import \"wasi_snapshot_preview1\" \"proc_exit\" (func $exit (param i32)))\n(import", 1);
    let end = probe.rfind("))").unwrap();
    std::fs::write(p.at("kit/probe.wasm"), wat::parse_str(format!("{} (call $exit (i32.const 2))))", &probe[..end])).unwrap()).unwrap();
    for (grant, can) in [("", ""), ("sandbox = { read = [\"workspace\"] }\n", "r-"), ("sandbox = { write = [\"workspace\"] }\n", "rw")] {
        std::fs::write(p.at("data/config.toml"), hook("probe.wasm", &format!("args = [\"README.md\"]\n{grant}"))).unwrap();
        let (_, said, events) = p.cli(&["run", "--approve-all", "--json", "go"]);
        let ran = events.iter().find(|e| e["type"] == "hook.ran").unwrap_or_else(|| panic!("{said}"));
        assert_eq!((ran["outcome"].as_str(), said.contains(" -- README.md")), (Some("reject"), false), "{said}");
        assert!(if can.is_empty() { !said.contains(" README.md") } else { said.contains(&format!(" {can} README.md")) }, "{grant}: {said}");
    }
}
