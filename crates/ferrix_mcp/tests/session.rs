use ferrix_mcp::Server;
use serde_json::{Value, json};

fn call(s: &Server, name: &str, args: Value) -> Value {
    s.execute(name, args).unwrap().structured_content.unwrap()
}

fn query(s: &Server) -> Value {
    call(s, "ecs_query", json!({}))
}

#[test]
fn rejected_edits_preserve_world_and_history() {
    let root = tempfile::tempdir().unwrap();
    let s = Server::open(root.path()).unwrap();
    let before = query(&s);
    for invalid in [
        json!({"op":"despawn","id":999}),
        json!({"op":"despawn","id":2}),
        json!({"op":"transform","id":2,"translation":[0,0,0],"rotation":[0,0,0,0],"scale":[1,1,1]}),
        json!({"op":"rename","id":2,"name":"test","extra":0}),
    ] {
        assert!(
            s.execute(
                "ecs_apply_tx",
                json!({"revision":0,"operations":[{"op":"rename","id":1,"name":"changed"},invalid]})
            )
            .is_err()
        );
        assert_eq!(query(&s), before);
    }
    assert!(
        s.execute("playtest_step", json!({"revision":0,"ticks":601}))
            .is_err()
    );
    assert!(s.execute("ecs_query", json!({"wrong":true})).is_err());
}

#[test]
fn batch_uses_stable_ids_and_one_history_slot() {
    let root = tempfile::tempdir().unwrap();
    let s = Server::open(root.path()).unwrap();
    let before = query(&s);
    call(
        &s,
        "ecs_apply_tx",
        json!({"revision":0,"operations":[
            {"op":"spawn","id":5,"name":"Moving","translation":[1,2,3]},
            {"op":"velocity","id":5,"value":[0,1,0]},
            {"op":"despawn","id":1},{"op":"remove_velocity","id":2}
        ]}),
    );
    let after = query(&s);
    assert_eq!(after["entities"][0]["id"], 2);
    let filter = call(
        &s,
        "ecs_query",
        json!({"name":"Moving","component":"velocity"}),
    );
    assert_eq!(filter["entities"], json!([after["entities"][1]]));
    assert_eq!(
        filter["entities"][0]["sandbox.velocity"],
        json!([0.0, 1.0, 0.0])
    );
    call(&s, "scene_history", json!({"revision":1,"action":"undo"}));
    assert_eq!(query(&s)["entities"], before["entities"]);
    call(&s, "scene_history", json!({"revision":2,"action":"redo"}));
    assert_eq!(query(&s)["entities"], after["entities"]);
}

#[test]
fn step_batches_match_and_concurrent_stale_edits_fail() {
    let root = tempfile::tempdir().unwrap();
    let s = Server::open(root.path()).unwrap();
    let other = s.clone();
    let step = || json!({"revision":0,"ticks":60,"cube_velocity":[6,0,0]});
    let handle = std::thread::spawn(move || other.execute("playtest_step", step()).is_ok());
    assert_ne!(
        s.execute("playtest_step", step()).is_ok(),
        handle.join().unwrap()
    );
    let once = query(&s);
    assert_eq!(once["tick"], 60);
    assert!(
        (once["entities"][1]["transform"]["translation"][0]
            .as_f64()
            .unwrap()
            - 6.)
            .abs()
            < 0.00001
    );
    call(&s, "scene_history", json!({"revision":1,"action":"undo"}));
    for revision in 2..4 {
        call(&s, "playtest_step", json!({"revision":revision,"ticks":30}));
    }
    assert_eq!(query(&s)["entities"], once["entities"]);
    assert_eq!(query(&s)["redo"], false);
}

#[test]
fn panel_validation_is_atomic() {
    let root = tempfile::tempdir().unwrap();
    let s = Server::open(root.path()).unwrap();
    let mut panel = json!({"id":"parent","rect":[10,10,30,30],"rgb":[1,2,3],"children":[{"id":"child","rect":[2,2,28,28],"rgb":[4,5,6]}]});
    call(&s, "ui_apply_tx", json!({"revision":0,"panels":[panel]}));
    let before = query(&s);
    for (id, width) in [("child", 29), ("parent", 28)] {
        panel["children"][0]["id"] = json!(id);
        panel["children"][0]["rect"][2] = json!(width);
        assert!(
            s.execute("ui_apply_tx", json!({"revision":1,"panels":[panel]}))
                .is_err()
        );
        assert_eq!(before, query(&s));
    }
}

#[test]
fn save_detects_external_changes_and_reload_is_undoable() {
    let root = tempfile::tempdir().unwrap();
    let s = Server::open(root.path()).unwrap();
    let other = Server::open(root.path()).unwrap();
    call(&s, "playtest_step", json!({"revision":0,"ticks":1}));
    let diff = || call(&s, "scene_diff_sync", json!({"action":"diff"}));
    assert_eq!(diff()["changes"][0]["id"], 2);
    assert_eq!(diff()["saved"], false);
    call(&s, "scene_diff_sync", json!({"revision":1,"action":"save"}));
    assert_eq!(diff()["changes"], json!([]));
    assert_eq!(diff()["external_change"], false);
    assert!(
        other
            .execute("scene_diff_sync", json!({"revision":0,"action":"save"}))
            .is_err()
    );
    let before = query(&other);
    call(
        &other,
        "scene_diff_sync",
        json!({"revision":0,"action":"reload"}),
    );
    assert_eq!(query(&other)["entities"], query(&s)["entities"]);
    call(
        &other,
        "scene_history",
        json!({"revision":1,"action":"undo"}),
    );
    assert_eq!(query(&other)["entities"], before["entities"]);
    assert_eq!(
        query(&Server::open(root.path()).unwrap())["entities"],
        query(&s)["entities"]
    );
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn capture_composites_relative_panels() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let root = tempfile::tempdir().unwrap();
    let s = Server::open(root.path()).unwrap();
    call(
        &s,
        "ui_apply_tx",
        json!({"revision":0,"panels":[
            {"id":"outer","rect":[10,10,30,30],"rgb":[255,0,0],"children":[
                {"id":"inner","rect":[5,5,10,10],"rgb":[0,255,0]}]}
        ]}),
    );
    let result = s.execute("viewport_inspect", json!({})).unwrap();
    assert_eq!(result.structured_content.unwrap()["revision"], 1);
    let image = serde_json::to_value(&result.content[1]).unwrap();
    assert_eq!(image["mimeType"], "image/png");
    let bytes = STANDARD.decode(image["data"].as_str().unwrap()).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (768, 512));
    let pixel = |x: usize, y: usize| {
        let i = (y * 768 + x) * 4;
        &pixels[i..i + 3]
    };
    assert_eq!(pixel(10, 10), [255, 0, 0]);
    assert_eq!(pixel(15, 15), [0, 255, 0]);
    assert_eq!(pixel(25, 25), [255, 0, 0]);
    assert_ne!(pixel(384, 256), pixel(0, 0));
}

#[test]
fn project_edits_preserve_registered_components_and_validate_hierarchy() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".ferrix");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("sandbox.ron");
    let src = include_str!("../../../examples/physics/.ferrix/sandbox.ron");
    std::fs::write(&path, src).unwrap();
    let server = Server::open(root.path()).unwrap();
    let before = query(&server);
    let ball = &before["entities"][1];
    assert!(ball["components"]["ferrix.body"].is_string());
    for op in [
        json!({"op":"set_component","id":2,"key":"ferrix.parent","ron":"2"}),
        json!({"op":"set_component","id":2,"key":"ferrix.body","ron":"bad"}),
        json!({"op":"remove_component","id":2,"key":"unknown"}),
    ] {
        assert!(server.execute("ecs_apply_tx",json!({"revision":0,"operations":[{"op":"move","id":2,"translation":[1,2,3]},op]})).is_err());
        assert_eq!(before, query(&server));
    }
    call(
        &server,
        "ecs_apply_tx",
        json!({"revision":0,"operations":[
            {"op":"move","id":2,"translation":[1,2,3]},
            {"op":"remove_component","id":1,"key":"ferrix.visual"},
            {"op":"set_component","id":3,"key":"ferrix.visual","ron":ball["components"]["ferrix.visual"]}
        ]}),
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), src);
    call(
        &server,
        "scene_diff_sync",
        json!({"revision":1,"action":"save"}),
    );
    let after = query(&Server::open(root.path()).unwrap());
    assert_eq!(ball["components"], after["entities"][1]["components"]);
    assert_eq!(
        ball["transform"]["scale"],
        after["entities"][1]["transform"]["scale"]
    );
    assert_eq!(
        after["entities"][1]["transform"]["translation"],
        json!([1.0, 2.0, 3.0])
    );
    assert!(after["entities"][0]["components"]["ferrix.visual"].is_null());
    assert_eq!(
        after["entities"][2]["components"]["ferrix.visual"],
        ball["components"]["ferrix.visual"]
    );
}
