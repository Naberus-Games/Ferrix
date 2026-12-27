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
    assert_eq!(tools.len(), 20);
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

#[test]
fn batch_requires_explicit_final_save() {
    let project = tempfile::tempdir().unwrap();
    let run = |batch: Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
            .arg(project.path())
            .arg("--batch")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(batch.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let edit = json!({"name":"ecs_apply_tx","arguments":{"revision":0,"operations":[{"op":"move","id":2,"translation":[3,2,1]}]}});
    let query = json!({"name":"ecs_query","arguments":{"id":2}});
    let save = json!({"name":"scene_diff_sync","arguments":{"action":"save","revision":1}});
    let path = project.path().join(".ferrix/sandbox.ron");
    assert!(run(json!([edit, query])).status.success());
    assert!(!run(json!([edit, save, query])).status.success());
    assert!(!path.exists());
    assert!(run(json!([edit, save])).status.success());
    let result = run(json!([query]));
    let response: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        response[0]["entities"][0]["transform"]["translation"],
        json!([3.0, 2.0, 1.0])
    );
}

#[test]
fn play_test_handles_null_and_piped_stdin() {
    let project = tempfile::tempdir().unwrap();
    let dir = project.path().join(".ferrix");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("sandbox.ron"),
        include_str!("../../../examples/physics/.ferrix/sandbox.ron"),
    )
    .unwrap();

    // Null stdin uses default PlayTestScript without blocking.
    let null_out = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
        .arg(project.path())
        .arg("--play-test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        null_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&null_out.stderr)
    );
    let report: Value = serde_json::from_slice(&null_out.stdout).unwrap();
    assert_eq!(report["passed"], true);

    // Piped JSON script is parsed and evaluated cleanly.
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
        .arg(project.path())
        .arg("--play-test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"steps":[{"ticks":15,"input":{"forward":1.0},"assert":{"grounded":true}}]}"#,
        )
        .unwrap();
    let piped_out = child.wait_with_output().unwrap();
    assert!(
        piped_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&piped_out.stderr)
    );
    let piped_report: Value = serde_json::from_slice(&piped_out.stdout).unwrap();
    assert_eq!(piped_report["passed"], true);
    assert_eq!(piped_report["total_ticks"], 15);
}
