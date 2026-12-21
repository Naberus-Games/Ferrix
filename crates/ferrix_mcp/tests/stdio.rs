use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn discover_and_call_over_stdio() {
    let root = tempfile::tempdir().unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
        .arg(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut request = |id: u32, method: &str, params: Value| {
        let message = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(input, "{message}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let mut response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert!(response["error"].is_null(), "{response}");
        if id == 1 {
            writeln!(
                input,
                r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
            )
            .unwrap();
        }
        response["result"].take()
    };
    let init = request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
    );
    assert!(init["capabilities"]["tools"].is_object());
    let list = request(2, "tools/list", json!({}));
    let tools = list["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    let invalid = request(
        3,
        "tools/call",
        json!({"name":"ecs_apply_tx","arguments":{"revision":0,"operations":[]}}),
    );
    assert_eq!(invalid["isError"], true);
    let result = request(
        4,
        "tools/call",
        json!({"name":"ecs_query","arguments":{"id":2}}),
    );
    assert_eq!(result["structuredContent"]["entities"][0]["name"], "Cube");
    drop(input);
    assert!(server.wait().unwrap().success());
}
