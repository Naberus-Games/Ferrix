use ferrix_mcp::{
    Server,
    blender_bridge::{
        BlenderBridgeConfig, BlenderSession, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, RESULT_PREFIX,
        blender_tools, build_headless_args, call_session, call_session_file, encode_request,
        parse_headless_stdout, validate_session,
    },
    tools, tools_with_blender,
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    thread,
};

const VALID_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_VALID_TOKEN: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn spawn_mock_blender(expected_token: &'static str, reply: Value) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        let response = if req["token"].as_str() == Some(expected_token) {
            json!({ "value": reply })
        } else {
            json!({ "error": "Invalid session" })
        };
        let mut bytes = serde_json::to_vec(&response).unwrap();
        bytes.push(b'\n');
        stream.write_all(&bytes).unwrap();
        stream.flush().unwrap();
    });
    (port, handle)
}

#[test]
fn valid_token_round_trip_succeeds() {
    let expected = json!([{
        "name": "Cube",
        "vertices": 8,
        "faces": 6,
        "modifiers": [],
        "uv": ["UVMap"],
        "shapes": []
    }]);
    let (port, handle) = spawn_mock_blender(VALID_TOKEN, expected.clone());
    let session = BlenderSession {
        port,
        token: VALID_TOKEN.into(),
    };
    let result = call_session(&session, "blender_scene", &json!({})).unwrap();
    assert_eq!(result, expected);
    handle.join().unwrap();
}

#[test]
fn invalid_token_is_rejected_by_server() {
    let (port, handle) = spawn_mock_blender(VALID_TOKEN, json!([]));
    let session = BlenderSession {
        port,
        token: OTHER_VALID_TOKEN.into(),
    };
    let err = call_session(&session, "blender_scene", &json!({})).unwrap_err();
    assert!(err.contains("Invalid session"), "unexpected error: {err}");
    handle.join().unwrap();
}

#[test]
fn malformed_token_and_zero_port_are_rejected_locally() {
    for bad in [
        BlenderSession {
            port: 0,
            token: VALID_TOKEN.into(),
        },
        BlenderSession {
            port: 12345,
            token: "short".into(),
        },
        BlenderSession {
            port: 12345,
            token: "z".repeat(64),
        },
        BlenderSession {
            port: 12345,
            token: format!("{VALID_TOKEN}0"),
        },
    ] {
        assert!(
            validate_session(&bad).is_err(),
            "expected failure for {bad:?}"
        );
        assert!(call_session(&bad, "blender_scene", &json!({})).is_err());
    }
}

#[test]
fn enforces_512kib_request_byte_limit() {
    let huge = "a".repeat(MAX_REQUEST_BYTES);
    let err = encode_request(VALID_TOKEN, "blender_primitive", &json!({"name": huge})).unwrap_err();
    assert!(err.contains("512 KiB"), "unexpected error: {err}");

    let session = BlenderSession {
        port: 9,
        token: VALID_TOKEN.into(),
    };
    let call_err = call_session(&session, "blender_primitive", &json!({"name": huge})).unwrap_err();
    assert!(call_err.contains("512 KiB"), "unexpected error: {call_err}");
}

#[test]
fn enforces_1mib_response_byte_limit() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let mut payload = vec![b'x'; MAX_RESPONSE_BYTES + 64];
        payload.push(b'\n');
        let _ = stream.write_all(&payload);
        let _ = stream.flush();
    });

    let session = BlenderSession {
        port,
        token: VALID_TOKEN.into(),
    };
    let err = call_session(&session, "blender_scene", &json!({})).unwrap_err();
    assert!(err.contains("1 MiB"), "unexpected error: {err}");
    handle.join().unwrap();
}

#[test]
fn server_with_blender_lists_and_dispatches_blender_scene() {
    let tmp = tempfile::tempdir().unwrap();
    let session_path = tmp.path().join("session.json");
    let expected = json!([{"name": "Pillar", "vertices": 24, "faces": 12}]);
    let (port, handle) = spawn_mock_blender(VALID_TOKEN, expected.clone());
    fs::write(
        &session_path,
        serde_json::to_string(&json!({"port": port, "token": VALID_TOKEN})).unwrap(),
    )
    .unwrap();

    // Embedded tool catalog sanity check.
    let all_tools = tools_with_blender();
    let native_count = tools().len();
    let blender_count = blender_tools().len();
    assert_eq!(blender_count, 26);
    assert_eq!(all_tools.len(), native_count + blender_count);

    for required in [
        "blender_scene_tree",
        "blender_collection_scaffold",
        "blender_move_to_collection",
        "blender_set_ferrix_props",
        "blender_assign_scene_ids",
        "blender_place_marker",
        "blender_generate_collision_proxies",
        "blender_batch_normalize",
        "blender_duplicate_timeline_variant",
        "blender_pbr_material",
        "blender_bake_maps",
        "blender_validate_scene",
        "blender_export_scene",
    ] {
        assert!(
            all_tools.iter().any(|t| t.name.as_ref() == required),
            "missing Phase 4 tool {required}"
        );
    }

    let facs_tool = all_tools
        .iter()
        .find(|t| t.name.as_ref() == "blender_facs")
        .expect("blender_facs tool must exist");
    let facs_channels = facs_tool
        .input_schema
        .get("properties")
        .and_then(|v| v.get("channel"))
        .and_then(|v| v.get("enum"))
        .and_then(Value::as_array)
        .expect("blender_facs.channel enum must be an array");
    assert_eq!(facs_channels.len(), 52);
    for sample in ["mouthSmileLeft", "eyeWideLeft", "jawLeft", "tongueOut"] {
        assert!(
            facs_channels.iter().any(|v| v.as_str() == Some(sample)),
            "missing ARKit/FACS channel {sample}"
        );
    }

    // Without Blender enabled, `blender_scene` is rejected.
    let plain = Server::open_scene(tmp.path(), None).unwrap();
    assert!(plain.execute("blender_scene", json!({})).is_err());

    // With Blender enabled, `blender_scene` dispatches over the live mock TCP bridge.
    let cfg = BlenderBridgeConfig {
        session_path: Some(session_path.clone()),
        ..BlenderBridgeConfig::default()
    };
    let server = Server::open_scene_with_blender(tmp.path(), None, Some(cfg)).unwrap();
    let res = server.execute("blender_scene", json!({})).unwrap();
    assert_eq!(res.structured_content, Some(expected));
    handle.join().unwrap();

    // Direct session file helper error on corrupt JSON.
    let bad_session = tmp.path().join("bad_session.json");
    fs::write(&bad_session, "{not json").unwrap();
    assert!(call_session_file(&bad_session, "blender_scene", &json!({})).is_err());
}

#[test]
fn headless_args_and_stdout_parsing() {
    let blend = Path::new("/tmp/level.blend");
    let runner = Path::new("/tmp/runner.py");
    let args = build_headless_args(Some(blend), runner);
    assert_eq!(
        args,
        vec![
            OsStr::new("--background"),
            OsStr::new("--factory-startup"),
            OsStr::new("--disable-autoexec"),
            OsStr::new("/tmp/level.blend"),
            OsStr::new("--python-exit-code"),
            OsStr::new("1"),
            OsStr::new("--python"),
            OsStr::new("/tmp/runner.py"),
        ]
    );

    let no_blend_args = build_headless_args(None, runner);
    assert_eq!(no_blend_args.len(), 7);
    assert!(
        !no_blend_args
            .iter()
            .any(|a| a == OsStr::new("/tmp/level.blend"))
    );

    let ok_stdout = format!(
        "Blender 5.3.1 (hash deadbeef)\nRead blend: /tmp/level.blend\n{RESULT_PREFIX}{{\"value\":[{{\"name\":\"Cube\"}}]}}\nBlender quit\n"
    );
    assert_eq!(
        parse_headless_stdout(&ok_stdout).unwrap(),
        json!([{"name": "Cube"}])
    );

    let err_stdout = format!("Blender 5.3.1\n{RESULT_PREFIX}{{\"error\":\"Invalid vertex\"}}\n");
    let err = parse_headless_stdout(&err_stdout).unwrap_err();
    assert_eq!(err, "Invalid vertex");

    assert!(parse_headless_stdout("Blender 5.3.1\nBlender quit\n").is_err());
}

#[test]
fn routing_triggers_headless_fallback_only_when_live_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_blend = tmp.path().join("does_not_exist.blend");

    // 1. Explicit `blend_path` skips live TCP and enters headless immediately.
    let (port, handle) = spawn_mock_blender(VALID_TOKEN, json!([]));
    let live_session = tmp.path().join("live_session.json");
    fs::write(
        &live_session,
        serde_json::to_string(&json!({"port": port, "token": VALID_TOKEN})).unwrap(),
    )
    .unwrap();
    let cfg_blend = BlenderBridgeConfig {
        session_path: Some(live_session.clone()),
        blend_path: Some(missing_blend.clone()),
        blender_bin: Some(tmp.path().join("fake_blender")),
        ..BlenderBridgeConfig::default()
    };
    let server_blend = Server::open_scene_with_blender(tmp.path(), None, Some(cfg_blend)).unwrap();
    let err = server_blend
        .execute("blender_scene", json!({}))
        .unwrap_err();
    assert!(err.contains("blend file not found"), "unexpected: {err}");

    // 2. Live server error does NOT fall back to headless.
    let wrong_session = tmp.path().join("wrong_session.json");
    fs::write(
        &wrong_session,
        serde_json::to_string(&json!({"port": port, "token": OTHER_VALID_TOKEN})).unwrap(),
    )
    .unwrap();
    let cfg_bad_tok = BlenderBridgeConfig {
        session_path: Some(wrong_session),
        blender_bin: Some(tmp.path().join("fake_blender")),
        ..BlenderBridgeConfig::default()
    };
    let server_bad_tok =
        Server::open_scene_with_blender(tmp.path(), None, Some(cfg_bad_tok)).unwrap();
    let err = server_bad_tok
        .execute("blender_scene", json!({}))
        .unwrap_err();
    assert!(err.contains("Invalid session"), "unexpected: {err}");
    assert!(
        !err.contains("headless fallback"),
        "live protocol error should not trigger headless fallback: {err}"
    );
    handle.join().unwrap();

    // 3. Stale session pointing to a closed port falls back to headless automatically.
    let closed_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let stale_session = tmp.path().join("stale_session.json");
    fs::write(
        &stale_session,
        serde_json::to_string(&json!({"port": closed_port, "token": VALID_TOKEN})).unwrap(),
    )
    .unwrap();
    let cfg_stale = BlenderBridgeConfig {
        session_path: Some(stale_session),
        blender_bin: Some(tmp.path().join("nonexistent_blender_binary")),
        ..BlenderBridgeConfig::default()
    };
    let server_stale = Server::open_scene_with_blender(tmp.path(), None, Some(cfg_stale)).unwrap();
    let err = server_stale
        .execute("blender_scene", json!({}))
        .unwrap_err();
    assert!(
        err.contains("live Blender session unavailable")
            && err.contains("headless fallback failed"),
        "expected live-unavailable + headless-fallback message, got: {err}"
    );
}

#[test]
fn cli_flags_work_for_tools_and_batch_with_blender() {
    let tmp = tempfile::tempdir().unwrap();
    // 1. `--tools --with-blender` exposes native + 26 blender tools.
    let tools_out = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
        .arg(tmp.path())
        .args(["--with-blender", "--tools"])
        .output()
        .unwrap();
    assert!(tools_out.status.success());
    let listed: Vec<Value> = serde_json::from_slice(&tools_out.stdout).unwrap();
    assert_eq!(listed.len(), tools_with_blender().len());
    assert!(listed.iter().any(|t| t["name"] == "blender_scene"));

    // 2. `--batch --with-blender` dispatches `blender_scene` via `FERRIX_BLENDER_SESSION`.
    let session_path = tmp.path().join("session.json");
    let expected = json!([{"name": "BatchCube"}]);
    let (port, handle) = spawn_mock_blender(VALID_TOKEN, expected.clone());
    fs::write(
        &session_path,
        serde_json::to_string(&json!({"port": port, "token": VALID_TOKEN})).unwrap(),
    )
    .unwrap();
    let mut batch_child = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
        .arg(tmp.path())
        .args(["--with-blender", "--batch"])
        .env("FERRIX_BLENDER_SESSION", &session_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    batch_child
        .stdin
        .take()
        .unwrap()
        .write_all(
            json!([{"name": "blender_scene", "arguments": {}}])
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let batch_out = batch_child.wait_with_output().unwrap();
    assert!(
        batch_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&batch_out.stderr)
    );
    let batch_json: Value = serde_json::from_slice(&batch_out.stdout).unwrap();
    assert_eq!(batch_json, json!([expected]));
    handle.join().unwrap();
}

#[test]
fn cli_stdio_with_blender_lists_and_calls_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let session_path = tmp.path().join("session.json");
    let expected_stdio = json!([{"name": "StdioCube"}]);
    let (port, handle) = spawn_mock_blender(VALID_TOKEN, expected_stdio.clone());
    fs::write(
        &session_path,
        serde_json::to_string(&json!({"port": port, "token": VALID_TOKEN})).unwrap(),
    )
    .unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_ferrix_mcp"))
        .arg(tmp.path())
        .arg("--with-blender")
        .env("FERRIX_BLENDER_SESSION", &session_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut request = |id: u32, method: &str, params: Value| {
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(input, "{msg}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let mut resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(resp["id"], id);
        assert!(resp["error"].is_null(), "{resp}");
        if id == 1 {
            writeln!(
                input,
                r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
            )
            .unwrap();
        }
        resp["result"].take()
    };
    let _ = request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
    );
    let list = request(2, "tools/list", json!({}));
    assert_eq!(
        list["tools"].as_array().unwrap().len(),
        tools_with_blender().len()
    );
    let call_res = request(
        3,
        "tools/call",
        json!({"name": "blender_scene", "arguments": {}}),
    );
    assert_eq!(call_res["isError"], false);
    assert_eq!(call_res["structuredContent"], expected_stdio);
    drop(input);
    assert!(server.wait().unwrap().success());
    handle.join().unwrap();
}
