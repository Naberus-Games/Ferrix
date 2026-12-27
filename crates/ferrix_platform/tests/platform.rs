use ferrix_platform::{
    AppLifecycle, DefaultLifecycle, InputMode, LATEST_SAVE_VERSION, LifecycleEvent, LifecycleState,
    LocalSaveStore, MigrationRegistry, OfflineStorefront, PlatformError, SaveDocument, SavePayload,
    SaveStore, SaveVersion, Storefront, default_shared_save_root, test_save_fixtures,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

#[test]
fn shared_save_path_is_identical_for_demo_and_full_game() {
    let demo_root = default_shared_save_root("Hintless");
    let full_root = default_shared_save_root("Hintless");
    assert_eq!(demo_root, full_root);
    assert!(demo_root.ends_with("Hintless/Saves") || demo_root.ends_with("Hintless\\Saves"));
}

#[test]
fn local_save_store_atomic_writes_user_scopes_and_checksum_verification() {
    let dir = tempfile::tempdir().unwrap();
    let shared_root = dir.path().join("Hintless").join("Saves");

    // Demo writes under a user-scoped Steam64 subdirectory.
    let demo_store =
        LocalSaveStore::new("Hintless", &shared_root, Some("76561198000000001".into())).unwrap();
    let other_user =
        LocalSaveStore::new("Hintless", &shared_root, Some("76561198000000002".into())).unwrap();

    let mut payload = SavePayload::new("slot_01");
    payload.active_scene = "scenes/wilson_barn.ron".into();
    payload.active_timeline = "ash".into();
    payload.flags.insert("ch1_completed".into(), true);
    payload.counters.insert("batteries".into(), 3);
    payload.strings.insert("checkpoint".into(), "loft".into());
    payload.unlocked_chapters.insert("ep01".into());
    payload
        .deferred_achievements
        .insert("ach_ch1_complete".into());

    let header = demo_store.write_slot("slot_01", &payload).unwrap();
    assert_eq!(header.version, SaveVersion(LATEST_SAVE_VERSION));
    assert_eq!(header.app_id, "Hintless");
    assert_eq!(header.slot, "slot_01");
    assert_eq!(header.sha256.len(), 64);

    // Other user does not see user 1's slots.
    assert_eq!(other_user.list_slots().unwrap(), Vec::<String>::new());
    assert_eq!(demo_store.list_slots().unwrap(), vec!["slot_01".to_owned()]);

    // Full-Game build opening the same shared save root + user ID reads it cleanly.
    let full_store =
        LocalSaveStore::new("Hintless", &shared_root, Some("76561198000000001".into())).unwrap();
    assert_eq!(full_store.save_root(), shared_root.as_path());
    let loaded = full_store.read_slot("slot_01").unwrap();
    assert_eq!(loaded, payload);

    // Tampering with payload content on disk triggers ChecksumMismatch.
    let slot_file = full_store.slot_path("slot_01").unwrap();
    let tampered = fs::read_to_string(&slot_file)
        .unwrap()
        .replace("\"loft\"", "\"tampered\"");
    fs::write(&slot_file, tampered).unwrap();
    assert!(matches!(
        full_store.read_slot("slot_01"),
        Err(PlatformError::ChecksumMismatch { .. })
    ));

    // Deleting the slot succeeds once and returns false when already absent.
    assert!(full_store.delete_slot("slot_01").unwrap());
    assert!(!full_store.delete_slot("slot_01").unwrap());
    assert!(matches!(
        full_store.read_slot("slot_01"),
        Err(PlatformError::SlotNotFound(_))
    ));

    // Unsafe slot or user identifiers are rejected.
    assert!(matches!(
        full_store.slot_path("../escape"),
        Err(PlatformError::InvalidIdentifier(_))
    ));
    assert!(matches!(
        LocalSaveStore::new("Hintless", &shared_root, Some("bad/user".into())),
        Err(PlatformError::InvalidIdentifier(_))
    ));
}

#[test]
fn demo_to_full_game_save_migration_and_deferred_achievements() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalSaveStore::new("Hintless", dir.path(), None).unwrap();

    // Seed a legacy v1 Demo save file directly on disk.
    let v1_ron = r#"(
  version: 1,
  slot: "demo_ep01",
  active_scene: "scenes/wilson_barn.ron",
  active_timeline: "",
  flags: {
    "demo_complete": true,
  },
  counters: {
    "notes": 3,
  },
  strings: {},
)
"#;
    fs::create_dir_all(store.effective_dir()).unwrap();
    fs::write(store.slot_path("demo_ep01").unwrap(), v1_ron).unwrap();

    // Reading through LocalSaveStore migrates v1 -> v2 -> v3 automatically.
    let mut migrated = store.read_slot("demo_ep01").unwrap();
    assert_eq!(migrated.version, SaveVersion(3));
    assert_eq!(migrated.active_timeline, "present");
    assert_eq!(migrated.flags.get("ch1_completed"), Some(&true));
    assert!(migrated.unlocked_chapters.contains("ep01"));
    assert!(migrated.deferred_achievements.contains("ach_ch1_complete"));

    // Demo storefront keeps achievements deferred and hides post-ep01 depots.
    let mut demo_sf = OfflineStorefront::demo()
        .with_user_id("76561198000000001")
        .with_depot("ep02");
    assert_eq!(demo_sf.name(), "offline");
    assert_eq!(demo_sf.user_id(), Some("76561198000000001"));
    assert!(demo_sf.is_demo_build());
    assert!(demo_sf.is_depot_installed("core"));
    assert!(demo_sf.is_depot_installed("ep01"));
    assert!(!demo_sf.is_depot_installed("ep02"));
    assert_eq!(
        demo_sf.installed_depots(),
        BTreeSet::from(["core".into(), "ep01".into()])
    );
    assert!(!demo_sf.unlock_achievement("ach_ch1_complete").unwrap());
    assert_eq!(
        demo_sf.sync_deferred_achievements(&mut migrated).unwrap(),
        Vec::<String>::new()
    );
    assert!(migrated.deferred_achievements.contains("ach_ch1_complete"));

    // Full-Game storefront unlocks deferred achievements once and exposes entitled depots.
    let mut full_sf = OfflineStorefront::full_game().with_depots(["core", "ep01", "ep02", "ep03"]);
    assert!(!full_sf.is_demo_build());
    assert!(full_sf.is_depot_installed("ep02"));
    assert!(full_sf.is_depot_installed("ep03"));
    assert!(!full_sf.is_depot_installed("ep04"));

    let unlocked = full_sf.sync_deferred_achievements(&mut migrated).unwrap();
    assert_eq!(unlocked, vec!["ach_ch1_complete".to_owned()]);
    assert!(full_sf.is_achievement_unlocked("ach_ch1_complete"));
    assert!(migrated.deferred_achievements.is_empty());

    // Second sync is idempotent (already unlocked).
    let unlocked_again = full_sf.sync_deferred_achievements(&mut migrated).unwrap();
    assert_eq!(unlocked_again, Vec::<String>::new());

    // Saving the migrated v3 payload persists a valid checksummed SaveDocument.
    let header = store.write_slot("demo_ep01", &migrated).unwrap();
    let doc_text = fs::read_to_string(store.slot_path("demo_ep01").unwrap()).unwrap();
    let parsed_doc = SaveDocument::from_ron(&doc_text).unwrap();
    parsed_doc.verify_checksum().unwrap();
    assert_eq!(parsed_doc.header, header);
}

#[test]
fn workspace_save_fixtures_in_data_saves_migrate_cleanly() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixtures_dir = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("data")
        .join("saves");
    let report = test_save_fixtures(&fixtures_dir).unwrap();
    assert!(report.all_passed(), "fixture report failed: {report:#?}");
    assert_eq!(report.total, 2);
    assert_eq!(report.passed, 2);
    assert_eq!(report.failed, 0);

    let v1 = report
        .fixtures
        .iter()
        .find(|f| f.path == "demo_ep01_v1.sav")
        .unwrap();
    assert_eq!(v1.source_version, Some(1));
    assert_eq!(v1.target_version, Some(LATEST_SAVE_VERSION));
    assert_eq!(v1.steps_applied, 2);
    assert!(v1.unlocked_chapters.contains("ep01"));
    assert!(v1.deferred_achievements.contains("ach_ch1_complete"));

    let v2 = report
        .fixtures
        .iter()
        .find(|f| f.path == "ep02_v2.sav")
        .unwrap();
    assert_eq!(v2.source_version, Some(2));
    assert_eq!(v2.target_version, Some(LATEST_SAVE_VERSION));
    assert_eq!(v2.steps_applied, 1);
    assert!(v2.unlocked_chapters.contains("ep01"));
}

#[test]
fn fixture_runner_reports_downgrade_or_corrupt_save_failures() {
    let dir = tempfile::tempdir().unwrap();
    let future_save = r#"(
  version: 99,
  slot: "future_slot",
  active_scene: "scenes/main.ron",
  active_timeline: "present",
  flags: {},
  counters: {},
  strings: {},
)
"#;
    fs::write(dir.path().join("future.sav"), future_save).unwrap();
    let report = test_save_fixtures(dir.path()).unwrap();
    assert!(!report.ok);
    assert_eq!(report.total, 1);
    assert_eq!(report.failed, 1);
    assert!(
        report.fixtures[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("downgrade"))
    );

    // Custom empty migration registry reports MissingMigration.
    let empty = MigrationRegistry::new();
    let v1 = SavePayload {
        version: SaveVersion(1),
        slot: "s".into(),
        active_scene: String::new(),
        active_timeline: String::new(),
        flags: BTreeMap::new(),
        counters: BTreeMap::new(),
        strings: BTreeMap::new(),
        unlocked_chapters: BTreeSet::new(),
        deferred_achievements: BTreeSet::new(),
    };
    assert!(matches!(
        empty.migrate(v1),
        Err(PlatformError::MissingMigration { from: 1, to: 2 })
    ));
}

#[test]
fn lifecycle_handles_suspend_resume_focus_and_gamepad_hotplug() {
    let mut lc = DefaultLifecycle::new();
    assert_eq!(lc.state(), LifecycleState::Active);
    assert_eq!(lc.input_mode(), InputMode::KeyboardMouse);
    assert!(!lc.should_pause_audio());
    assert!(!lc.should_pause_render());
    assert!(!lc.should_use_controller_focus());

    // Losing focus moves to Backgrounded (keeps audio/render running by default).
    assert_eq!(
        lc.handle_event(LifecycleEvent::FocusLost),
        LifecycleState::Backgrounded
    );
    assert!(!lc.should_pause_audio());
    assert!(!lc.should_pause_render());

    // Suspending pauses both audio and rendering; FocusLost does not clear Suspended.
    assert_eq!(
        lc.handle_event(LifecycleEvent::Suspended),
        LifecycleState::Suspended
    );
    assert!(lc.should_pause_audio());
    assert!(lc.should_pause_render());
    assert_eq!(
        lc.handle_event(LifecycleEvent::FocusLost),
        LifecycleState::Suspended
    );
    assert!(lc.should_pause_render());

    // Resuming restores Active state and unpauses audio and render.
    assert_eq!(
        lc.handle_event(LifecycleEvent::Resumed),
        LifecycleState::Active
    );
    assert!(!lc.should_pause_audio());
    assert!(!lc.should_pause_render());

    // Gamepad hot-plug tracks connected count and switches InputMode.
    lc.handle_event(LifecycleEvent::GamepadConnected);
    assert_eq!(lc.connected_gamepads(), 1);
    assert_eq!(lc.input_mode(), InputMode::Gamepad);
    assert!(lc.should_use_controller_focus());

    lc.handle_event(LifecycleEvent::GamepadConnected);
    assert_eq!(lc.connected_gamepads(), 2);
    lc.handle_event(LifecycleEvent::GamepadDisconnected);
    assert_eq!(lc.connected_gamepads(), 1);
    assert_eq!(lc.input_mode(), InputMode::Gamepad);

    lc.handle_event(LifecycleEvent::GamepadDisconnected);
    assert_eq!(lc.connected_gamepads(), 0);
    assert_eq!(lc.input_mode(), InputMode::KeyboardMouse);

    // Optional background audio mute mode.
    let mut bg_mute = DefaultLifecycle::new().with_pause_audio_in_background(true);
    bg_mute.handle_event(LifecycleEvent::FocusLost);
    assert!(bg_mute.should_pause_audio());
    assert!(!bg_mute.should_pause_render());
    bg_mute.handle_event(LifecycleEvent::FocusGained);
    assert!(!bg_mute.should_pause_audio());
}
