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

#[test]
#[allow(clippy::too_many_lines)]
fn authoring_tools_create_glb_prefabs_hud_and_play_headlessly() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".ferrix");
    std::fs::create_dir(&dir).unwrap();
    let scene_path = dir.join("sandbox.ron");
    std::fs::write(
        &scene_path,
        include_str!("../../../examples/physics/.ferrix/sandbox.ron"),
    )
    .unwrap();
    let server = Server::open(root.path()).unwrap();

    // 1. Procedural B-Rep mesh -> .glb + spawn with ferrix.mesh
    let mesh = call(
        &server,
        "mesh_create",
        json!({
            "shape": "cylinder",
            "file": "assets/ai_pillar.glb",
            "size": 1.2,
            "height": 2.4,
            "modifiers": [{"op": "subdivide", "levels": 1}],
            "color": [0.9, 0.35, 0.2],
            "spawn_id": 50,
            "spawn_name": "AI Pillar",
            "translation": [2.0, 1.2, -3.0],
            "revision": 0
        }),
    );
    assert_eq!(mesh["file"], "assets/ai_pillar.glb");
    assert!(root.path().join("assets/ai_pillar.glb").is_file());
    assert!(mesh["triangles"].as_u64().unwrap() > 0);

    // 2. Save entity 50 as a prefab, list it, and instantiate a copy at a new position
    let saved = call(
        &server,
        "prefab_tool",
        json!({"action": "save", "name": "pillar", "id": 50}),
    );
    assert_eq!(saved["saved"], true);
    let list = call(&server, "prefab_tool", json!({"action": "list"}));
    assert_eq!(list["prefabs"], json!(["pillar"]));

    let inst = call(
        &server,
        "prefab_tool",
        json!({
            "action": "instantiate",
            "name": "pillar",
            "revision": 1,
            "translation": [-2.0, 1.2, -3.0],
            "name_override": "AI Pillar Copy"
        }),
    );
    assert_eq!(inst["spawned_ids"].as_array().unwrap().len(), 1);

    // Save scene so headless play and editor see both pillars
    call(
        &server,
        "scene_diff_sync",
        json!({"revision": 2, "action": "save"}),
    );

    // 3. Individual HUD widget transactions (dry-run leaves disk clean, save syncs RON + JSON)
    let hud_dry = call(
        &server,
        "hud_apply_tx",
        json!({
            "operations": [
                {"op": "add", "id": "objective", "kind": "label", "text": "Reach the pillar", "x": 20, "y": 20, "width": 220, "height": 32}
            ],
            "save": false
        }),
    );
    assert_eq!(hud_dry["saved"], false);
    assert!(!dir.join("hud.ron").exists());

    let hud_save = call(
        &server,
        "hud_apply_tx",
        json!({
            "operations": [
                {"op": "add", "id": "objective", "kind": "label", "text": "Reach the pillar", "x": 20, "y": 20, "width": 220, "height": 32},
                {"op": "update", "id": "objective", "text": "Explore!", "y": 24}
            ],
            "save": true
        }),
    );
    assert_eq!(hud_save["saved"], true);
    assert!(dir.join("hud.ron").is_file());
    assert!(dir.join("hud.json").is_file());

    // 4. Headless 120 Hz AI gameplay session
    let started = call(&server, "game_play", json!({"action": "start"}));
    assert_eq!(started["active"], true);
    let start_z = started["state"]["player_pos"][2].as_f64().unwrap();

    let stepped = call(
        &server,
        "game_play",
        json!({
            "action": "step",
            "ticks": 120,
            "input": {"forward": 1.0, "sprint": true}
        }),
    );
    let end_z = stepped["state"]["player_pos"][2].as_f64().unwrap();
    assert!(
        (end_z - start_z).abs() > 0.25,
        "player should move during 120 Hz headless play: start_z={start_z}, end_z={end_z}"
    );
    let ended = call(&server, "game_play", json!({"action": "stop"}));
    assert_eq!(ended["active"], false);

    // 5. Headless play-test script assertions (pass + fail)
    let pass_script: ferrix_mcp::PlayTestScript = serde_json::from_value(json!({
        "steps": [
            {"ticks": 60, "input": {"forward": 1.0}, "assert": {"grounded": true}}
        ]
    }))
    .unwrap();
    let report = ferrix_mcp::run_play_test(&scene_path, &pass_script, None).unwrap();
    assert_eq!(report["passed"], true);

    let fail_script: ferrix_mcp::PlayTestScript = serde_json::from_value(json!({
        "steps": [
            {"ticks": 10, "input": {}, "assert": {"min_x": 999.0}}
        ]
    }))
    .unwrap();
    assert!(ferrix_mcp::run_play_test(&scene_path, &fail_script, None).is_err());
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn full_scene_capture_renders_glb_lights_and_hud() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".ferrix");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("sandbox.ron"),
        include_str!("../../../examples/physics/.ferrix/sandbox.ron"),
    )
    .unwrap();
    let server = Server::open(root.path()).unwrap();
    call(
        &server,
        "mesh_create",
        json!({
            "shape": "sphere",
            "file": "assets/orb.glb",
            "size": 1.4,
            "color": [0.95, 0.4, 0.15],
            "spawn_id": 60,
            "spawn_name": "Orb",
            "translation": [0.0, 1.0, 0.0],
            "revision": 0
        }),
    );
    call(
        &server,
        "scene_diff_sync",
        json!({"revision": 1, "action": "save"}),
    );
    call(
        &server,
        "hud_apply_tx",
        json!({
            "operations": [
                {"op": "add", "id": "banner", "kind": "label", "text": "AI VIEW", "x": 16, "y": 16, "width": 160, "height": 28, "fill": [0.1, 0.2, 0.35, 0.9]}
            ],
            "save": true
        }),
    );

    let out_png = root.path().join("scene.png");
    let res = server
        .execute(
            "viewport_inspect",
            json!({
                "mode": "scene",
                "width": 512,
                "height": 384,
                "focus_id": 60,
                "output_path": out_png.to_string_lossy()
            }),
        )
        .unwrap();
    assert!(out_png.is_file());
    let img_b64 = res
        .content
        .iter()
        .find_map(|c| c.as_image().map(|i| i.data.as_str()))
        .unwrap();
    let bytes = STANDARD.decode(img_b64).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");

    // Also verify first-person POV PNG capture from headless 120 Hz gameplay
    let pov_png = root.path().join("pov.png");
    call(&server, "game_play", json!({"action": "start"}));
    let pov_res = server
        .execute(
            "game_play",
            json!({
                "action": "step",
                "ticks": 30,
                "input": {"forward": 1.0},
                "capture_pov": true,
                "width": 512,
                "height": 384,
                "output_path": pov_png.to_string_lossy()
            }),
        )
        .unwrap();
    assert!(pov_png.is_file());
    assert!(pov_res.content.iter().any(|c| c.as_image().is_some()));
}
