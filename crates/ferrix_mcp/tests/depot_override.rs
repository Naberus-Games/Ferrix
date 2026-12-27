use ferrix_core::prelude::{DocumentKind, Name, SceneId, Transform, World};
use ferrix_mcp::{Server, tools, tools_with_blender};
use ferrix_render::scene::MeshAsset;
use ferrix_scene::{
    LightClass, MaterialSlots, MeshShape, PackId, PointLight, QualityTier, SceneOverrides, Script,
    ScriptKind, SpawnPoint, TimelineState, TriggerVolume, Visual, load_world_with_overrides,
    overrides_path_for_scene, registry,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn call(server: &Server, name: &str, args: Value) -> Value {
    server
        .execute(name, args)
        .unwrap()
        .structured_content
        .unwrap()
}

fn write_clean_starter_project(root: &Path) {
    fs::create_dir_all(root.join(".ferrix")).unwrap();
    fs::create_dir_all(root.join("scenes")).unwrap();
    fs::create_dir_all(root.join("assets/meshes")).unwrap();
    fs::create_dir_all(root.join("assets/materials")).unwrap();
    fs::create_dir_all(root.join("assets/audio")).unwrap();
    fs::create_dir_all(root.join("scripts")).unwrap();

    fs::write(
        root.join(".ferrix/project.ron"),
        "(version: 1, name: \"Starter\", engine_version: \"0.1.0\", template: Starter, asset_remote: None, main_scene: Some(\"scenes/main.ron\"))\n",
    )
    .unwrap();
    fs::write(root.join("assets/meshes/crate.glb"), b"glTF").unwrap();
    fs::write(root.join("assets/materials/wood.mat.ron"), "()\n").unwrap();
    fs::write(root.join("assets/audio/hum.ogg"), b"OggS").unwrap();
    fs::write(
        root.join("scripts/door_open.fx"),
        "fn _process(node, dt) {\n    node\n}\n",
    )
    .unwrap();

    let reg = registry().unwrap();
    let mut world = World::new();
    world.spawn((
        SceneId(1),
        Name("PlayerSpawn".into()),
        Transform::from_xyz(0.0, 0.0, 2.0),
        SpawnPoint {
            id: "player_start".into(),
            timeline: TimelineState::All,
            yaw: 0.0,
        },
        PackId::Core,
    ));
    let e2 = world.spawn((
        SceneId(2),
        Name("LanternCrate".into()),
        Transform::from_xyz(0.0, 1.0, -3.0),
        Visual {
            shape: MeshShape::Box,
            color: [0.8, 0.6, 0.4],
            roughness: 0.5,
            emissive: 0.1,
        },
        PointLight {
            color: [1.0, 0.9, 0.75],
            intensity: 3.0,
            range: 10.0,
        },
        LightClass::ColdLight,
    ));
    world.insert(e2, MeshAsset::new(root, "assets/meshes/crate.glb".into()));
    world.insert(
        e2,
        MaterialSlots::from_primary("assets/materials/wood.mat.ron"),
    );
    world.insert(
        e2,
        Script {
            kind: ScriptKind::Custom,
            speed: 1.0,
            amplitude: 0.2,
            file: "scripts/door_open.fx".into(),
        },
    );
    world.insert(
        e2,
        TriggerVolume {
            id: "trig_door".into(),
            bounds: [2.0, 2.0, 2.0],
            timeline: TimelineState::All,
            once: true,
            script_hook: "scripts/door_open.fx".into(),
        },
    );
    world.insert(e2, PackId::Ep01);
    world.insert(e2, QualityTier::All);
    reg.edit_extra(
        &mut world,
        e2,
        "ferrix.audio",
        Some(
            "(file: \"assets/audio/hum.ogg\", volume_db: -10.0, range: 12.0, autoplay: true, looping: true)",
        ),
    )
    .unwrap();

    reg.save(&world, DocumentKind::Scene, root.join("scenes/main.ron"))
        .unwrap();
}

#[test]
fn tool_catalog_exposes_20_native_and_46_with_blender() {
    let native = tools();
    assert_eq!(native.len(), 20);
    assert!(native.iter().any(|t| t.name.as_ref() == "validate_depot"));
    assert!(native.iter().any(|t| t.name.as_ref() == "override_patch"));
    assert_eq!(tools_with_blender().len(), 46);
}

#[test]
fn validate_depot_clean_starter_project_passes() {
    let dir = tempfile::tempdir().unwrap();
    write_clean_starter_project(dir.path());
    let server = Server::open(dir.path()).unwrap();

    let report = call(&server, "validate_depot", json!({"demo": true}));
    assert_eq!(report["ok"], true, "unexpected findings: {report}");
    assert_eq!(report["demo"], true);
    assert_eq!(report["error_count"], 0);
    assert_eq!(report["warning_count"], 0);
    assert_eq!(report["findings"].as_array().unwrap().len(), 0);
}

#[test]
fn validate_depot_demo_catches_ep02_pack_and_asset_spoiler_leak() {
    let dir = tempfile::tempdir().unwrap();
    write_clean_starter_project(dir.path());
    fs::create_dir_all(dir.path().join("assets/ep02")).unwrap();
    fs::write(dir.path().join("assets/ep02/secret_key.glb"), b"glTF").unwrap();

    let server = Server::open(dir.path()).unwrap();
    call(
        &server,
        "ecs_apply_tx",
        json!({
            "revision": 0,
            "operations": [
                {"op": "set_component", "id": 2, "key": "ferrix.pack", "ron": "Ep02"}
            ]
        }),
    );

    // Non-demo mode on scenes/main.ron does not flag Ep02 spoilers.
    let full = call(&server, "validate_depot", json!({"demo": false}));
    assert_eq!(full["ok"], true, "unexpected findings: {full}");

    // Demo mode catches both PackId::Ep02 and assets/ep02/secret_key.glb.
    let demo = call(&server, "validate_depot", json!({"demo": true}));
    assert_eq!(demo["ok"], false);
    assert!(demo["error_count"].as_u64().unwrap() >= 2);
    let findings = demo["findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| {
        f["gate"] == "spoiler_leak" && f["severity"] == "error" && f["path_or_id"] == "SceneId(2)"
    }));
    assert!(findings.iter().any(|f| {
        f["gate"] == "spoiler_leak"
            && f["severity"] == "error"
            && f["path_or_id"] == "assets/ep02/secret_key.glb"
    }));
}

#[test]
fn validate_depot_catches_uppercase_asset_broken_fx_hook_and_dist_blend() {
    let dir = tempfile::tempdir().unwrap();
    write_clean_starter_project(dir.path());

    // 1. Uppercase asset filename (in a separate clean temp dir to also test capital `Assets/`).
    let upper_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(upper_dir.path().join("Assets")).unwrap();
    fs::write(upper_dir.path().join("Assets/Bad.glb"), b"glTF").unwrap();
    let upper_server = Server::open(upper_dir.path()).unwrap();
    let upper_report = call(&upper_server, "validate_depot", json!({}));
    assert_eq!(upper_report["ok"], false);
    let upper_findings = upper_report["findings"].as_array().unwrap();
    assert!(
        upper_findings.iter().any(|f| {
            f["gate"] == "portability"
                && f["severity"] == "error"
                && f["path_or_id"]
                    .as_str()
                    .is_some_and(|p| p.ends_with("Bad.glb"))
        }),
        "expected uppercase portability error, got: {upper_report}"
    );

    // 2. Broken .fx script hook + raw .blend under dist/ + RtOnly without FallbackBaked on steamdeck.
    fs::create_dir_all(dir.path().join("dist")).unwrap();
    fs::write(dir.path().join("dist/raw_level.blend"), b"BLENDER").unwrap();

    let server = Server::open(dir.path()).unwrap();
    call(
        &server,
        "ecs_apply_tx",
        json!({
            "revision": 0,
            "operations": [
                {
                    "op": "set_component",
                    "id": 2,
                    "key": "ferrix.trigger",
                    "ron": "(id: \"trig_broken\", bounds: (1.0, 1.0, 1.0), timeline: All, once: false, script_hook: \"scripts/missing_hook.fx\")"
                },
                {
                    "op": "set_component",
                    "id": 2,
                    "key": "ferrix.quality_tier",
                    "ron": "RtOnly"
                }
            ]
        }),
    );

    let report = call(&server, "validate_depot", json!({"target": "steamdeck"}));
    assert_eq!(report["ok"], false);
    let findings = report["findings"].as_array().unwrap();

    assert!(
        findings.iter().any(|f| {
            f["gate"] == "reference_integrity"
                && f["severity"] == "error"
                && f["path_or_id"] == "SceneId(2):scripts/missing_hook.fx"
        }),
        "expected broken script_hook error, got: {report}"
    );
    assert!(
        findings.iter().any(|f| {
            f["gate"] == "portability"
                && f["severity"] == "error"
                && f["path_or_id"] == "dist/raw_level.blend"
        }),
        "expected raw .blend error, got: {report}"
    );
    assert!(
        findings.iter().any(|f| {
            f["gate"] == "portability"
                && f["severity"] == "error"
                && f["path_or_id"] == "SceneId(2)"
                && f["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("FallbackBaked"))
        }),
        "expected RtOnly FallbackBaked coverage error, got: {report}"
    );

    // Reject unknown target cleanly.
    assert!(
        server
            .execute("validate_depot", json!({"target": "atari-2600"}))
            .is_err()
    );
}

#[test]
fn validate_depot_catches_missing_emitter_and_empty_spawn_id() {
    let dir = tempfile::tempdir().unwrap();
    write_clean_starter_project(dir.path());
    let server = Server::open(dir.path()).unwrap();

    call(
        &server,
        "ecs_apply_tx",
        json!({
            "revision": 0,
            "operations": [
                {
                    "op": "set_component",
                    "id": 1,
                    "key": "ferrix.spawn",
                    "ron": "(id: \"\", timeline: All, yaw: 0.0)"
                },
                {
                    "op": "set_component",
                    "id": 2,
                    "key": "ferrix.audio",
                    "ron": "(file: \"assets/audio/missing.ogg\", volume_db: -6.0, range: 10.0, autoplay: true, looping: false)"
                }
            ]
        }),
    );

    let report = call(&server, "validate_depot", json!({}));
    assert_eq!(report["ok"], false);
    let findings = report["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| { f["gate"] == "reference_integrity" && f["path_or_id"] == "SceneId(1)" })
    );
    assert!(findings.iter().any(|f| {
        f["gate"] == "reference_integrity"
            && f["path_or_id"] == "SceneId(2):assets/audio/missing.ogg"
    }));
}

#[test]
#[allow(clippy::too_many_lines)]
fn override_patch_merges_atomically_preserves_base_scene_supports_dry_run_and_reports_orphans() {
    let dir = tempfile::tempdir().unwrap();
    write_clean_starter_project(dir.path());
    let base_scene = dir.path().join("scenes/main.ron");
    let sidecar = overrides_path_for_scene(&base_scene);
    let base_bytes_before = fs::read(&base_scene).unwrap();
    assert!(!sidecar.exists());

    let server = Server::open(dir.path()).unwrap();

    // 1. Dry-run (`save: false`) validates and computes orphans without writing disk.
    let dry = call(
        &server,
        "override_patch",
        json!({
            "environment": {
                "fog_density": 0.06,
                "exposure": 1.25
            },
            "entities": {
                "2": {
                    "roughness": 0.25,
                    "emissive": 1.8
                },
                "999": {
                    "light_intensity": 4.0
                }
            },
            "save": false
        }),
    );
    assert_eq!(dry["overrides_path"], "scenes/main.overrides.ron");
    assert_eq!(dry["saved"], false);
    assert_eq!(dry["entity_count"], 2);
    assert_eq!(dry["orphan_ids"], json!([999]));
    assert!(
        !sidecar.exists(),
        "dry-run must not write overrides to disk"
    );
    assert_eq!(fs::read(&base_scene).unwrap(), base_bytes_before);

    // 2. Persist initial environment + SceneId(2) + orphan SceneId(999) overrides.
    let saved = call(
        &server,
        "override_patch",
        json!({
            "environment": {
                "fog_color": [0.05, 0.08, 0.12],
                "fog_density": 0.06,
                "exposure": 1.25
            },
            "entities": {
                "2": {
                    "roughness": 0.25,
                    "light_intensity": 6.5,
                    "light_class": "FlameAsh"
                },
                "999": {
                    "emissive": 2.0
                }
            }
        }),
    );
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["entity_count"], 2);
    assert_eq!(saved["orphan_ids"], json!([999]));
    assert!(sidecar.is_file());
    assert_eq!(
        fs::read(&base_scene).unwrap(),
        base_bytes_before,
        "override_patch must NEVER mutate base scenes/main.ron"
    );

    // 3. Incremental second patch merges new fields, preserves prior fields, and removes orphan 999.
    let merged = call(
        &server,
        "override_patch",
        json!({
            "environment": {
                "spotlight_intensity": 16.0
            },
            "entities": {
                "2": {
                    "emissive": 2.4
                }
            },
            "remove_entities": [999]
        }),
    );
    assert_eq!(merged["saved"], true);
    assert_eq!(merged["entity_count"], 1);
    assert_eq!(merged["orphan_ids"], json!([]));
    assert_eq!(fs::read(&base_scene).unwrap(), base_bytes_before);

    // 4. Verify persisted `.overrides.ron` loads cleanly via `ferrix_scene` and layers onto base world.
    let loaded_overrides = SceneOverrides::load(&sidecar).unwrap();
    assert_eq!(loaded_overrides.environment.fog_density, Some(0.06));
    assert_eq!(loaded_overrides.environment.exposure, Some(1.25));
    assert_eq!(loaded_overrides.environment.spotlight_intensity, Some(16.0));
    let patch2 = loaded_overrides.entities.get(&2).unwrap();
    assert_eq!(patch2.roughness, Some(0.25));
    assert_eq!(patch2.light_intensity, Some(6.5));
    assert_eq!(patch2.light_class, Some(LightClass::FlameAsh));
    assert_eq!(patch2.emissive, Some(2.4));

    let reg = registry().unwrap();
    let (layered_world, _, orphans) = load_world_with_overrides(&reg, &base_scene).unwrap();
    assert_eq!(orphans, Vec::<u64>::new());
    let e2 = layered_world
        .query::<SceneId>()
        .find(|(_, s)| s.0 == 2)
        .unwrap()
        .0;
    assert!((layered_world.get::<Visual>(e2).unwrap().roughness - 0.25).abs() < 1e-6);
    assert!((layered_world.get::<Visual>(e2).unwrap().emissive - 2.4).abs() < 1e-6);
    assert!((layered_world.get::<PointLight>(e2).unwrap().intensity - 6.5).abs() < 1e-6);
    assert_eq!(
        layered_world.get::<LightClass>(e2),
        Some(&LightClass::FlameAsh)
    );
    assert_eq!(fs::read(&base_scene).unwrap(), base_bytes_before);

    // 5. Reject invalid SceneId(0) cleanly without mutating disk.
    let sidecar_before = fs::read(&sidecar).unwrap();
    assert!(
        server
            .execute(
                "override_patch",
                json!({"entities": {"0": {"emissive": 1.0}}})
            )
            .is_err()
    );
    assert_eq!(fs::read(&sidecar).unwrap(), sidecar_before);
}

#[test]
fn validate_depot_ep01_scene_catches_ep03_even_when_demo_false_and_fallback_baked_satisfies_steamdeck()
 {
    let dir = tempfile::tempdir().unwrap();
    write_clean_starter_project(dir.path());

    let reg = registry().unwrap();
    let mut world = World::new();
    world.spawn((
        SceneId(10),
        Name("Ep03Leak".into()),
        Transform::IDENTITY,
        PackId::Ep03,
        QualityTier::RtOnly,
    ));
    world.spawn((
        SceneId(11),
        Name("BakedProbe".into()),
        Transform::IDENTITY,
        PackId::Ep01,
        QualityTier::FallbackBaked,
    ));
    let ep01_scene = dir.path().join("scenes/ep01_barn.ron");
    reg.save(&world, DocumentKind::Scene, &ep01_scene).unwrap();

    let server = Server::open(dir.path()).unwrap();
    let report = call(
        &server,
        "validate_depot",
        json!({
            "demo": false,
            "scene": "scenes/ep01_barn.ron",
            "target": "steamdeck"
        }),
    );
    assert_eq!(report["ok"], false);
    let findings = report["findings"].as_array().unwrap();
    // Ep03 in ep01_barn.ron must be flagged as spoiler_leak even with demo=false.
    assert!(
        findings
            .iter()
            .any(|f| { f["gate"] == "spoiler_leak" && f["path_or_id"] == "SceneId(10)" })
    );
    // Because SceneId(11) provides FallbackBaked coverage, steamdeck portability gate passes.
    assert!(!findings.iter().any(|f| f["gate"] == "portability"));
}
