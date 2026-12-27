use ferrix_cli::{
    BlenderExportedGlb, CliError, ProjectTemplate, blender_doctor, create_project, delete_project,
    detect_blender_addon, discover_projects, install_blender_addon, install_blender_addon_auto,
    pin_engine_version, pull_project_scene, register_exported_glbs, rename_project,
    summarize_cache, verify_project_assets,
};
use ferrix_storage::{AssetCache, AssetEntry, AssetFormat, AssetLock, sha256_hex};
use std::{collections::BTreeSet, fs, path::PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ferrix_cli_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn scaffold_discover_pin_and_sparse_pull_project() {
    let root = temp_dir("lifecycle");
    let proj_dir = root.join("horror_demo");
    let manifest = create_project(
        &proj_dir,
        "Horror Demo",
        ProjectTemplate::HorrorSlice,
        "0.1.0",
    )
    .unwrap();
    assert_eq!(manifest.name, "Horror Demo");
    assert_eq!(manifest.template, ProjectTemplate::HorrorSlice);

    // Refuses to overwrite existing project.
    assert!(matches!(
        create_project(&proj_dir, "Horror Demo", ProjectTemplate::Starter, "0.1.0"),
        Err(CliError::AlreadyExists(_))
    ));

    // Rejects invalid project names and versions.
    assert!(matches!(
        create_project(
            &root.join("bad"),
            "../evil",
            ProjectTemplate::Empty,
            "0.1.0"
        ),
        Err(CliError::InvalidProjectName)
    ));
    assert!(matches!(
        pin_engine_version(&proj_dir, "bad version!"),
        Err(CliError::InvalidVersion(_))
    ));

    // Pin engine version and rename project; verify discovery picks up both.
    let pinned = pin_engine_version(&proj_dir, "0.2.0-beta.1").unwrap();
    assert_eq!(pinned.engine_version, "0.2.0-beta.1");
    let renamed = rename_project(&proj_dir, "Nightmare Corridor").unwrap();
    assert_eq!(renamed.name, "Nightmare Corridor");

    // Verify HorrorSlice wrote its distinct template scene to scenes/main.ron.
    let scene_path = ferrix_cli::resolve_main_scene(&proj_dir);
    assert!(scene_path.ends_with("scenes/main.ron"));
    let scene_ron = fs::read_to_string(&scene_path).unwrap();
    assert!(scene_ron.contains("Emergency Fuse Box"));

    // Verify legacy projects that only have `.ferrix/sandbox.ron` still resolve cleanly.
    let legacy_dir = root.join("legacy_proj");
    fs::create_dir_all(legacy_dir.join(".ferrix")).unwrap();
    fs::write(legacy_dir.join(".ferrix/sandbox.ron"), &scene_ron).unwrap();
    assert_eq!(
        ferrix_cli::resolve_main_scene_rel(&legacy_dir),
        ferrix_cli::LEGACY_MAIN_SCENE
    );

    let discovered = discover_projects(std::slice::from_ref(&root));
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].manifest.name, "Nightmare Corridor");
    assert_eq!(discovered[0].manifest.engine_version, "0.2.0-beta.1");

    // Ingest an asset into a shared cache, record it in assets.lock, pull and verify.
    let cache = AssetCache::new(root.join("cache"));
    let data = b"compressed horror corridor mesh";
    let sha = cache.ingest(data).unwrap();
    let mut lock = AssetLock::new();
    lock.insert(
        "assets/corridor.fxgm".into(),
        AssetEntry {
            sha256: sha,
            size: data.len() as u64,
            format: AssetFormat::PackedMesh,
            scenes: BTreeSet::from(["corridor".into()]),
        },
    )
    .unwrap();
    fs::write(proj_dir.join("assets.lock"), lock.to_ron().unwrap()).unwrap();

    let report = pull_project_scene(&proj_dir, "corridor", &cache).unwrap();
    assert_eq!(report.linked + report.copied, 1);
    assert_eq!(
        verify_project_assets(&proj_dir, Some("corridor")).unwrap(),
        1
    );
    let summary = summarize_cache(&cache);
    assert_eq!(summary.object_count, 1);
    assert_eq!(summary.total_bytes, data.len() as u64);

    // Deleting a non-project directory is rejected; deleting the valid project removes it.
    assert!(matches!(
        delete_project(&root.join("not_a_project")),
        Err(CliError::NotAProject(_))
    ));
    delete_project(&proj_dir).unwrap();
    assert!(!proj_dir.exists());
    assert_eq!(discover_projects(std::slice::from_ref(&root)).len(), 0);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn blender_addon_install_copies_python_package() {
    let root = temp_dir("blender");
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let addons = root.join("addons");
    let before = detect_blender_addon(&repo_root, Some(&addons));
    assert!(before.source_dir.is_some());
    assert!(before.installed_dir.is_none());

    let installed = install_blender_addon(&repo_root, &addons).unwrap();
    assert!(installed.join("__init__.py").exists());

    let after = detect_blender_addon(&repo_root, Some(&addons));
    assert_eq!(after.installed_dir, Some(installed));

    // Auto-install with explicit override and doctor report serialization.
    let addons_auto = root.join("addons_auto");
    let installed_auto = install_blender_addon_auto(&repo_root, Some(&addons_auto)).unwrap();
    let report = blender_doctor(&repo_root, Some(&addons_auto));
    assert_eq!(report.addons_dir, Some(addons_auto));
    assert_eq!(report.addon_status.installed_dir, Some(installed_auto));
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"addon_status\""));
    assert!(json.contains("\"live_session\""));

    // Registering exported GLBs updates assets.lock and passes `verify_project_assets`.
    let proj_dir = root.join("export_lock_proj");
    create_project(&proj_dir, "ExportLock", ProjectTemplate::Empty, "0.2.0").unwrap();
    let glb_rel = "assets/levels/barn/barn_core.glb";
    let glb_abs = proj_dir.join(glb_rel);
    fs::create_dir_all(glb_abs.parent().unwrap()).unwrap();
    let glb_bytes = b"glTF-mock-payload";
    fs::write(&glb_abs, glb_bytes).unwrap();
    let count = register_exported_glbs(
        &proj_dir,
        "barn",
        &[BlenderExportedGlb {
            path: glb_rel.into(),
            sha256: sha256_hex(glb_bytes),
            bytes: glb_bytes.len() as u64,
            triangles: 12,
            timeline: "All".into(),
            pack: "Core".into(),
            quality_tier: "All".into(),
            instanced: false,
        }],
    )
    .unwrap();
    assert_eq!(count, 1);
    assert_eq!(verify_project_assets(&proj_dir, Some("barn")).unwrap(), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_schema_command_emits_all_six_draft_2020_12_files() {
    let root = temp_dir("schema");
    let out_dir = root.join("schemas");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ferrix"))
        .args(["schema", "--out"])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "ferrix schema failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        report.get("out_dir").and_then(serde_json::Value::as_str),
        Some(out_dir.to_string_lossy().as_ref())
    );
    let reported_files: Vec<&str> = report
        .get("files")
        .and_then(serde_json::Value::as_array)
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        reported_files,
        ferrix_scene::schemas::SCHEMA_FILES.as_slice()
    );

    for file in ferrix_scene::schemas::SCHEMA_FILES {
        let path = out_dir.join(file);
        assert!(
            path.is_file(),
            "missing generated schema {}",
            path.display()
        );
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            doc.get("$schema").and_then(serde_json::Value::as_str),
            Some(ferrix_scene::schemas::JSON_SCHEMA_DRAFT_2020_12)
        );
        assert!(
            doc.get("properties")
                .is_some_and(serde_json::Value::is_object)
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_play_and_open_scene_validate_phase3_flags() {
    let root = temp_dir("play_flags");
    let proj_dir = root.join("play_proj");
    create_project(&proj_dir, "PlayFlags", ProjectTemplate::Starter, "0.2.0").unwrap();
    let proj_arg = proj_dir.to_string_lossy().into_owned();

    // `--help` advertises `ferrix schema` and the upgraded `ferrix play` / `open scene` flags.
    let help = std::process::Command::new(env!("CARGO_BIN_EXE_ferrix"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8(help.stdout).unwrap();
    for needle in [
        "ferrix schema",
        "--state all|past|present|ash|double_exposure",
        "--spawn ID",
        "--flags PATH.ron",
        "--dev-overlay",
        "--capture-out FILE.png",
    ] {
        assert!(
            help_text.contains(needle),
            "expected {needle:?} in --help output:\n{help_text}"
        );
    }

    let run_ferrix = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_ferrix"))
            .args(args)
            .output()
            .unwrap()
    };

    for prefix in [
        vec!["play", "--project", proj_arg.as_str()],
        vec!["open", "scene", "--project", proj_arg.as_str()],
    ] {
        let mut args = prefix.clone();
        args.extend(["--state", "bogus"]);
        let out = run_ferrix(&args);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("invalid --state"),
            "expected invalid --state in stderr: {stderr}"
        );

        for flag_name in ["--state", "--spawn", "--flags"] {
            let mut missing = prefix.clone();
            missing.push(flag_name);
            let out = run_ferrix(&missing);
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(&format!("missing value for {flag_name}")),
                "expected missing value for {flag_name} in stderr: {stderr}"
            );
        }

        let mut missing_flags = prefix.clone();
        missing_flags.extend(["--flags", "data/saves/missing.ron"]);
        let out = run_ferrix(&missing_flags);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("missing --flags file"),
            "expected missing --flags file in stderr: {stderr}"
        );

        let mut dev_flag = prefix.clone();
        dev_flag.extend(["--state", "past", "--dev-overlay", "--not-a-play-flag"]);
        let out = run_ferrix(&dev_flag);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("unknown play option: --not-a-play-flag"),
            "expected --state past & --dev-overlay accepted before unknown flag, got: {stderr}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
#[allow(clippy::too_many_lines)]
fn cli_saves_cook_pack_audio_sync_and_strict_check_end_to_end() {
    let root = temp_dir("phase5_e2e");
    let proj = root.join("hintless_slice");
    create_project(&proj, "HintlessSlice", ProjectTemplate::Starter, "0.2.0").unwrap();
    let proj_arg = proj.to_string_lossy().into_owned();
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let run_ferrix = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_ferrix"))
            .args(args)
            .output()
            .unwrap()
    };

    // `--help` advertises all Phase 2/4/5 subcommands and flags.
    let help = run_ferrix(&["--help"]);
    assert!(help.status.success());
    let help_text = String::from_utf8(help.stdout).unwrap();
    for needle in [
        "ferrix saves test",
        "ferrix audio-sync",
        "ferrix cook --project DIR [--target",
        "ferrix pack --project DIR",
        "ferrix check --project DIR [--scene PATH] [--strict] [--demo]",
    ] {
        assert!(
            help_text.contains(needle),
            "expected {needle:?} in --help:\n{help_text}"
        );
    }

    // 1. `ferrix saves test --dir <repo>/data/saves --json` verifies repo v1 & v2 fixtures -> v3.
    let saves_dir = repo_root.join("data/saves");
    let saves_arg = saves_dir.to_string_lossy().into_owned();
    let saves_out = run_ferrix(&["saves", "test", "--dir", &saves_arg, "--json"]);
    assert!(
        saves_out.status.success(),
        "ferrix saves test failed: {}",
        String::from_utf8_lossy(&saves_out.stderr)
    );
    let saves_json: serde_json::Value =
        serde_json::from_slice(&saves_out.stdout).expect("valid saves JSON");
    assert_eq!(saves_json["ok"], serde_json::json!(true));
    assert!(saves_json["total"].as_u64().unwrap_or(0) >= 2);

    // 2. `ferrix cook --project <proj> --target steamdeck --json` succeeds and records target.
    fs::write(proj.join("assets/barn.glb"), b"glb-bytes").unwrap();
    let cook_out = run_ferrix(&[
        "cook",
        "--project",
        &proj_arg,
        "--target",
        "steamdeck",
        "--json",
    ]);
    assert!(
        cook_out.status.success(),
        "ferrix cook --target failed: {}",
        String::from_utf8_lossy(&cook_out.stderr)
    );
    let cook_json: serde_json::Value =
        serde_json::from_slice(&cook_out.stdout).expect("valid cook JSON");
    assert_eq!(cook_json["target"], serde_json::json!("steamdeck"));

    // 3. `ferrix audio-sync --project <proj> --json` parses SPEAKER + ENTITY (MARY) + [cue].
    fs::create_dir_all(proj.join("data/dialogue")).unwrap();
    fs::create_dir_all(proj.join("assets/audio")).unwrap();
    fs::write(
        proj.join("data/dialogue/ep01.dialogue"),
        "ELENA: Stay back. [ep01_elena_01]\nENTITY (MARY): Open the door. [ep01_mimic_01]\n",
    )
    .unwrap();
    // Minimal 44-byte + 48000-byte (0.5s 48kHz mono 16-bit PCM) WAV.
    let mut wav = Vec::with_capacity(44 + 48_000);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + 48_000).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&96_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.resize(44 + 48_000, 0);
    fs::write(proj.join("assets/audio/ep01_elena_01.wav"), &wav).unwrap();
    fs::write(
        proj.join("assets/audio/ep01_mimic_01.opus"),
        b"OggS\x00\x02OpusHead-stub",
    )
    .unwrap();

    let sync_out = run_ferrix(&["audio-sync", "--project", &proj_arg, "--json"]);
    assert!(
        sync_out.status.success(),
        "ferrix audio-sync failed: {}",
        String::from_utf8_lossy(&sync_out.stderr)
    );
    let sync_json: serde_json::Value =
        serde_json::from_slice(&sync_out.stdout).expect("valid audio-sync JSON");
    assert_eq!(sync_json["total_lines"], serde_json::json!(2));
    assert_eq!(sync_json["total_mimic_lines"], serde_json::json!(1));
    assert!(proj.join("data/dialogue/ep01.ron").is_file());

    // 4. `ferrix pack --project <proj> --demo --target windows-rt --out <dist> --json`.
    let pak_out_dir = proj.join("dist/demo");
    let pak_out_arg = pak_out_dir.to_string_lossy().into_owned();
    let pack_out = run_ferrix(&[
        "pack",
        "--project",
        &proj_arg,
        "--demo",
        "--target",
        "windows-rt",
        "--out",
        &pak_out_arg,
        "--json",
    ]);
    assert!(
        pack_out.status.success(),
        "ferrix pack --demo failed: {}",
        String::from_utf8_lossy(&pack_out.stderr)
    );
    assert!(pak_out_dir.join("core.pak").is_file());
    assert!(pak_out_dir.join("ep01.pak").is_file());

    // 5. `ferrix check --strict --demo --json` passes cleanly, then rejects an ep02 spoiler.
    let check_ok = run_ferrix(&[
        "check",
        "--project",
        &proj_arg,
        "--strict",
        "--demo",
        "--json",
    ]);
    assert!(
        check_ok.status.success(),
        "expected clean strict demo check to pass: stdout={} stderr={}",
        String::from_utf8_lossy(&check_ok.stdout),
        String::from_utf8_lossy(&check_ok.stderr)
    );
    let ok_json: serde_json::Value =
        serde_json::from_slice(&check_ok.stdout).expect("valid strict check JSON");
    assert_eq!(ok_json["ok"], serde_json::json!(true));

    fs::write(proj.join("assets/ep02_spoiler.glb"), b"secret").unwrap();
    let check_fail = run_ferrix(&[
        "check",
        "--project",
        &proj_arg,
        "--strict",
        "--demo",
        "--json",
    ]);
    assert!(!check_fail.status.success());
    let fail_json: serde_json::Value =
        serde_json::from_slice(&check_fail.stdout).expect("valid failing strict check JSON");
    assert_eq!(fail_json["ok"], serde_json::json!(false));
    assert!(fail_json["error_count"].as_u64().unwrap_or(0) >= 1);

    let _ = fs::remove_dir_all(&root);
}
