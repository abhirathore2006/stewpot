#![no_main]
//! Messages and tool lists from MCP servers.
use libfuzzer_sys::fuzz_target;
use stewpot_mcp::{fuzz_message, tools::{map_call_result, sanitize, tool_name, url_host}, RemoteTool};

fuzz_target!(|s: &str| {
    let _ = url_host(s);
    let n = tool_name(s, s);
    assert_eq!(n, tool_name(&sanitize(s), &sanitize(s)));
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
        let _ = RemoteTool::parse(&v);
        let _ = map_call_result(&v);
        fuzz_message(v);
    }
});
