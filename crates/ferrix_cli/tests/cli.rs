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
