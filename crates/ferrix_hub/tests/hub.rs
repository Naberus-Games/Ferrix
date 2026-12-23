use ferrix_hub::{
    HubError, ProjectTemplate, create_project, delete_project, detect_blender_addon,
    discover_projects, install_blender_addon, pin_engine_version, pull_project_scene,
    rename_project, summarize_cache, verify_project_assets,
};
use ferrix_storage::{AssetCache, AssetEntry, AssetFormat, AssetLock};
use std::{collections::BTreeSet, fs, path::PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ferrix_hub_{tag}_{}", std::process::id()));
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
        Err(HubError::AlreadyExists(_))
    ));

    // Rejects invalid project names and versions.
    assert!(matches!(
        create_project(
            &root.join("bad"),
            "../evil",
            ProjectTemplate::Empty,
            "0.1.0"
        ),
        Err(HubError::InvalidProjectName)
    ));
    assert!(matches!(
        pin_engine_version(&proj_dir, "bad version!"),
        Err(HubError::InvalidVersion(_))
    ));

    // Pin engine version and rename project; verify discovery picks up both.
    let pinned = pin_engine_version(&proj_dir, "0.2.0-beta.1").unwrap();
    assert_eq!(pinned.engine_version, "0.2.0-beta.1");
    let renamed = rename_project(&proj_dir, "Nightmare Corridor").unwrap();
    assert_eq!(renamed.name, "Nightmare Corridor");

    // Verify HorrorSlice wrote its distinct template scene to scenes/main.ron.
    let scene_path = ferrix_hub::resolve_main_scene(&proj_dir);
    assert!(scene_path.ends_with("scenes/main.ron"));
    let scene_ron = fs::read_to_string(&scene_path).unwrap();
    assert!(scene_ron.contains("Emergency Fuse Box"));

    // Verify legacy projects that only have `.ferrix/sandbox.ron` still resolve cleanly.
    let legacy_dir = root.join("legacy_proj");
    fs::create_dir_all(legacy_dir.join(".ferrix")).unwrap();
    fs::write(legacy_dir.join(".ferrix/sandbox.ron"), &scene_ron).unwrap();
    assert_eq!(
        ferrix_hub::resolve_main_scene_rel(&legacy_dir),
        ferrix_hub::LEGACY_MAIN_SCENE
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
        Err(HubError::NotAProject(_))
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

    let _ = fs::remove_dir_all(&root);
}
