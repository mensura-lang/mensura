//! `mensura mcp` speaks MCP over stdio (`docs/toolkit/09-mcp.md`): one
//! session through `initialize`, `tools/list`, a `check` call, and a
//! `resources/read`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn a_session_initializes_lists_checks_and_reads() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mensura"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts");
    let program = "unit M { id: int }\\nstore s { unit { M } attr* { x: real } }\\n\
                   view v { s |> map_bags |_, b| (.n = #b) }\\n";
    let requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"check","arguments":{{"source":"{program}"}}}}}}"#
        ),
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"mensura://reference"}}"#.to_string(),
    ];
    let mut stdin = child.stdin.take().expect("piped");
    for r in &requests {
        writeln!(stdin, "{r}").expect("writable");
    }
    stdin.flush().expect("flushes");
    let mut responses = std::collections::BTreeMap::new();
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    while responses.len() < 4 {
        let line = lines.next().expect("a response").expect("readable");
        let value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
        if let Some(id) = value["id"].as_u64() {
            responses.insert(id, value);
        }
    }
    drop(stdin);
    let _ = child.wait();

    assert_eq!(responses[&1]["result"]["serverInfo"]["name"], "mensura");
    assert!(
        responses[&1]["result"]["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("mensura://reference"))
    );
    let tools: Vec<&str> = responses[&2]["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for name in [
        "check",
        "describe",
        "inspect",
        "run",
        "scaffold",
        "docs_search",
        "docs_read",
    ] {
        assert!(tools.contains(&name), "{name}: {tools:?}");
    }
    let check = &responses[&3]["result"];
    assert_eq!(check["structuredContent"]["ok"], false);
    assert_eq!(check["structuredContent"]["diagnostics"][0]["line"], 3);
    assert!(
        responses[&4]["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|s| s.starts_with("# Syntax reference"))
    );
}
