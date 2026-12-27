use ferrix_platform::{
    LATEST_SAVE_VERSION, PlatformError, SavePayload, SaveStore, SaveVersion, Storefront,
};
use ferrix_platform_steam::{
    CloudConflictPolicy, CloudConflictWinner, STEAM_ACHIEVEMENTS_CACHE_FILE,
    STEAM_CLOUD_MANIFEST_FILE, SteamAchievementCache, SteamAppConfig, SteamCloudManifest,
    SteamCloudSaveStore, SteamCloudStatus, SteamDepotMap, SteamStorefront, SteamUserId,
    parse_app_manifest_acf, read_steam_appid_file, steam_library_folders,
    steam_sdk_feature_enabled,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

fn hintless_steam_config(is_demo: bool) -> SteamAppConfig {
    let depots = SteamDepotMap::from_entries([
        (2_401_231, "core"),
        (2_401_232, "ep01"),
        (2_401_233, "ep02"),
        (2_401_234, "ep03"),
        (2_401_235, "ep04"),
        (2_401_236, "ep05"),
        (2_401_237, "ep06"),
    ]);

    SteamAppConfig {
        app_id: 2_401_230,
        demo_app_id: Some(2_401_239),
        is_demo,
        depot_to_pack: depots.into_inner(),
        achievement_map: BTreeMap::from([
            ("ch1_completed".to_owned(), "ACH_CH1_COMPLETE".to_owned()),
            ("ep02_completed".to_owned(), "ACH_EP02_COMPLETE".to_owned()),
        ]),
    }
}

#[test]
fn parse_app_manifest_acf_extracts_installed_and_mounted_depots_and_rejects_malformed() {
    // Include CRLF line endings, comments, InstalledDepots + MountedDepots, and LastOwner.
    let acf = "\u{feff}// Valve Steam AppManifest\r\n\
\"AppState\"\r\n\
{\r\n\
\t\"appid\"\t\t\"2401230\"\r\n\
\t\"Universe\"\t\t\"1\"\r\n\
\t\"name\"\t\t\"Hintless\"\r\n\
\t\"StateFlags\"\t\t\"4\"\r\n\
\t\"installdir\"\t\t\"Hintless\"\r\n\
\t\"buildid\"\t\t\"15901234\"\r\n\
\t\"LastOwner\"\t\t\"76561198000000042\"\r\n\
\t\"InstalledDepots\"\r\n\
\t{\r\n\
\t\t\"2401231\"\r\n\
\t\t{\r\n\
\t\t\t\"manifest\"\t\t\"8291045671234567890\"\r\n\
\t\t\t\"size\"\t\t\"1234567890\"\r\n\
\t\t}\r\n\
\t\t\"2401232\"\r\n\
\t\t{\r\n\
\t\t\t\"manifest\"\t\t\"8291045671234567891\"\r\n\
\t\t\t\"size\"\t\t\"987654321\"\r\n\
\t\t}\r\n\
\t\t\"2401233\"\r\n\
\t\t{\r\n\
\t\t\t\"manifest\"\t\t\"8291045671234567892\"\r\n\
\t\t\t\"size\"\t\t\"654321098\"\r\n\
\t\t\t\"dlcappid\"\t\t\"2401240\"\r\n\
\t\t}\r\n\
\t}\r\n\
\t\"MountedDepots\"\r\n\
\t{\r\n\
\t\t\"2401231\"\t\t\"8291045671234567890\"\r\n\
\t\t\"2401234\"\t\t\"8291045671234567893\"\r\n\
\t}\r\n\
}\r\n";

    let manifest = parse_app_manifest_acf(acf).unwrap();
    assert_eq!(manifest.app_id, 2_401_230);
    assert_eq!(manifest.name, "Hintless");
    assert_eq!(manifest.install_dir, "Hintless");
    assert!(manifest.is_fully_installed());
    assert_eq!(manifest.build_id, Some(15_901_234));
    assert_eq!(
        manifest.last_owner,
        Some(SteamUserId(76_561_198_000_000_042))
    );
    assert_eq!(manifest.installed_depots.len(), 3);
    assert_eq!(
        manifest.installed_depots[&2_401_233].dlc_app_id,
        Some(2_401_240)
    );
    assert_eq!(
        manifest.installed_depots[&2_401_231].size_bytes,
        Some(1_234_567_890)
    );
    assert_eq!(
        manifest.all_depot_ids(),
        BTreeSet::from([2_401_231, 2_401_232, 2_401_233, 2_401_234])
    );
    assert!(manifest.has_depot(2_401_234));
    assert!(!manifest.has_depot(2_401_237));

    // Malformed ACF inputs fail cleanly without panicking.
    assert!(parse_app_manifest_acf("\"AppState\" { \"appid\" \"2401230\"").is_err());
    assert!(parse_app_manifest_acf("\"OtherRoot\" { \"appid\" \"2401230\" }").is_err());
    assert!(parse_app_manifest_acf("\"AppState\" { \"appid\" \"not_a_num\" }").is_err());
    assert!(parse_app_manifest_acf("\"AppState\" { \"appid\" \"unterminated }").is_err());
}

#[test]
fn steam_storefront_detects_episodic_dlc_depots_from_acf_and_library_folders() {
    let dir = tempfile::tempdir().unwrap();
    let primary_steam = dir.path().join("steam_primary");
    let secondary_lib = dir.path().join("steam_sd_card");
    fs::create_dir_all(primary_steam.join("steamapps")).unwrap();
    fs::create_dir_all(secondary_lib.join("steamapps")).unwrap();

    // Point primary libraryfolders.vdf to a secondary library (e.g. Steam Deck microSD).
    let escaped_secondary = secondary_lib.display().to_string().replace('\\', "\\\\");
    let library_vdf = format!(
        "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{escaped_secondary}\"\n\t}}\n}}\n"
    );
    fs::write(
        primary_steam.join("steamapps").join("libraryfolders.vdf"),
        library_vdf,
    )
    .unwrap();

    let folders = steam_library_folders(&primary_steam).unwrap();
    assert_eq!(folders.len(), 2);
    assert_eq!(folders[1], secondary_lib);

    // Install core + ep01..ep06 in Full-Game manifest (omitting ep05 to test partial ownership).
    let full_acf = r#"
"AppState"
{
    "appid"         "2401230"
    "name"          "Hintless"
    "StateFlags"    "4"
    "LastOwner"     "76561198000000111"
    "InstalledDepots"
    {
        "2401231" { "manifest" "100" }
        "2401232" { "manifest" "101" }
        "2401233" { "manifest" "102" "dlcappid" "2401241" }
        "2401234" { "manifest" "103" "dlcappid" "2401242" }
        "2401235" { "manifest" "104" "dlcappid" "2401243" }
        "2401237" { "manifest" "106" "dlcappid" "2401245" }
    }
}
"#;
    fs::write(
        secondary_lib
            .join("steamapps")
            .join("appmanifest_2401230.acf"),
        full_acf,
    )
    .unwrap();

    let app_dir = dir.path().join("game_bin");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(app_dir.join("steam_appid.txt"), "2401230\r\n").unwrap();
    assert_eq!(read_steam_appid_file(&app_dir).unwrap(), Some(2_401_230));

    let sf = SteamStorefront::detect(
        hintless_steam_config(false),
        Some(&app_dir),
        Some(&primary_steam),
        None,
    )
    .unwrap();

    assert_eq!(sf.name(), "steam");
    assert!(!sf.is_offline_fallback());
    assert!(!sf.is_demo_build());
    assert_eq!(sf.detected_appid_file(), Some(2_401_230));
    assert_eq!(sf.user_id(), Some("76561198000000111"));
    assert_eq!(
        sf.installed_depots(),
        BTreeSet::from([
            "core".to_owned(),
            "ep01".to_owned(),
            "ep02".to_owned(),
            "ep03".to_owned(),
            "ep04".to_owned(),
            "ep06".to_owned(),
        ])
    );
    assert!(sf.is_depot_installed("core"));
    assert!(sf.is_depot_installed("ep01"));
    assert!(sf.is_depot_installed("ep02"));
    assert!(sf.is_depot_installed("ep06"));
    assert!(!sf.is_depot_installed("ep05"));

    // Demo build ALWAYS blocks post-ep01 depots even if explicitly injected.
    let demo_sf = SteamStorefront::new(hintless_steam_config(true)).with_installed_depot_ids([
        2_401_231, 2_401_232, 2_401_233, 2_401_234, 2_401_235, 2_401_236, 2_401_237,
    ]);
    assert!(demo_sf.is_demo_build());
    assert!(demo_sf.is_depot_installed("core"));
    assert!(demo_sf.is_depot_installed("ep01"));
    for blocked in ["ep02", "ep03", "ep04", "ep05", "ep06"] {
        assert!(!demo_sf.is_depot_installed(blocked));
    }
    assert_eq!(
        demo_sf.installed_depots(),
        BTreeSet::from(["core".to_owned(), "ep01".to_owned()])
    );
}

#[test]
fn steam_storefront_offline_fallback_when_steam_and_appid_absent() {
    let dir = tempfile::tempdir().unwrap();
    let empty_app_dir = dir.path().join("no_appid");
    let empty_steam_dir = dir.path().join("no_steam");
    fs::create_dir_all(&empty_app_dir).unwrap();
    fs::create_dir_all(&empty_steam_dir).unwrap();

    assert_eq!(read_steam_appid_file(&empty_app_dir).unwrap(), None);

    let sf = SteamStorefront::detect(
        hintless_steam_config(false),
        Some(&empty_app_dir),
        Some(&empty_steam_dir),
        None,
    )
    .unwrap();
    assert!(sf.is_offline_fallback());
    assert_eq!(sf.detected_appid_file(), None);
    assert_eq!(sf.app_manifest(), None);
    assert!(sf.is_depot_installed("core"));
    assert!(sf.is_depot_installed("ep01"));
    assert!(!sf.is_depot_installed("ep02"));

    // Invalid steam_appid.txt is reported clearly.
    fs::write(empty_app_dir.join("steam_appid.txt"), "0\n").unwrap();
    assert!(matches!(
        read_steam_appid_file(&empty_app_dir),
        Err(PlatformError::Validation { .. })
    ));

    // Confirm feature-gate helper reflects compilation mode cleanly.
    assert_eq!(steam_sdk_feature_enabled(), cfg!(feature = "steam-sdk"));
}

#[test]
fn user_scoped_shared_saves_v1_to_v3_migration_and_cloud_mirror_sync() {
    let dir = tempfile::tempdir().unwrap();
    let shared_root_a = dir.path().join("machine_a").join("Hintless").join("Saves");
    let shared_root_b = dir.path().join("machine_b").join("Hintless").join("Saves");
    let cloud_mirror = dir.path().join("steam_cloud_mirror");

    let user_a = SteamUserId::parse("76561198000000001").unwrap();
    let user_b = SteamUserId::new(76_561_198_000_000_002).unwrap();
    assert_eq!(user_a.as_dir_name(), "76561198000000001");
    assert!(SteamUserId::new(0).is_err());

    // Machine A Demo build and Full-Game build point at the exact same <shared_root>/<64BitSteamID>/.
    let demo_store_a = SteamCloudSaveStore::new("Hintless", &shared_root_a, user_a).unwrap();
    let full_store_a = SteamCloudSaveStore::new("Hintless", &shared_root_a, user_a).unwrap();
    let other_user_store = SteamCloudSaveStore::new("Hintless", &shared_root_a, user_b).unwrap();

    assert_eq!(demo_store_a.save_root(), full_store_a.save_root());
    assert_eq!(
        demo_store_a.effective_dir(),
        shared_root_a.join("76561198000000001")
    );
    assert_eq!(demo_store_a.effective_dir(), full_store_a.effective_dir());

    // Seed a legacy v1 Demo save file directly under user A's scoped directory.
    let v1_ron = r#"(
  version: 1,
  slot: "demo_ep01",
  active_scene: "scenes/wilson_barn.ron",
  active_timeline: "",
  flags: {
    "demo_complete": true,
    "flashlight_acquired": true,
  },
  counters: {
    "batteries_collected": 2,
  },
  strings: {
    "last_checkpoint": "barn_exit",
  },
)
"#;
    fs::create_dir_all(demo_store_a.effective_dir()).unwrap();
    fs::write(demo_store_a.slot_path("demo_ep01").unwrap(), v1_ron).unwrap();

    // Pending cloud upload detects the untracked legacy v1 save.
    let pending = demo_store_a.pending_cloud_uploads().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].slot, "demo_ep01");
    assert_eq!(pending[0].status, SteamCloudStatus::PendingUpload);

    // Full-Game opening the same shared store migrates v1 -> v2 -> v3 cleanly!
    let migrated = full_store_a.read_slot("demo_ep01").unwrap();
    assert_eq!(migrated.version, SaveVersion(LATEST_SAVE_VERSION));
    assert_eq!(migrated.active_timeline, "present");
    assert_eq!(migrated.flags.get("ch1_completed"), Some(&true));
    assert!(migrated.unlocked_chapters.contains("ep01"));
    assert!(migrated.deferred_achievements.contains("ach_ch1_complete"));

    // User B cannot see User A's saves.
    assert_eq!(other_user_store.list_slots().unwrap(), Vec::<String>::new());

    // Persist migrated v3 save and verify deterministic steam_cloud_manifest.ron tracking.
    full_store_a.write_slot("demo_ep01", &migrated).unwrap();
    let manifest_path = full_store_a.manifest_path();
    assert!(manifest_path.ends_with(STEAM_CLOUD_MANIFEST_FILE));
    let manifest_text = fs::read_to_string(&manifest_path).unwrap();
    let parsed_manifest = SteamCloudManifest::from_ron(&manifest_text).unwrap();
    assert_eq!(parsed_manifest.to_ron().unwrap(), manifest_text);
    assert_eq!(
        parsed_manifest.slots["demo_ep01"].status,
        SteamCloudStatus::PendingUpload
    );
    assert_eq!(parsed_manifest.slots["demo_ep01"].local_revision, 1);

    // Mark synced updates manifest cleanly.
    let synced_entry = full_store_a.mark_synced("demo_ep01").unwrap();
    assert_eq!(synced_entry.status, SteamCloudStatus::Synced);
    assert_eq!(synced_entry.synced_revision, 1);
    assert_eq!(full_store_a.pending_cloud_uploads().unwrap().len(), 0);

    // Mutate locally so revision advances to 2 (PendingUpload), then sync to cloud mirror.
    let mut updated = migrated;
    updated.counters.insert("batteries_collected".into(), 5);
    full_store_a.write_slot("demo_ep01", &updated).unwrap();
    assert_eq!(
        full_store_a.slot_status("demo_ep01").unwrap(),
        Some(SteamCloudStatus::PendingUpload)
    );

    let push_report = full_store_a
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    assert_eq!(push_report.uploaded, vec!["demo_ep01".to_owned()]);
    assert_eq!(push_report.conflicts.len(), 0);
    assert_eq!(full_store_a.pending_cloud_uploads().unwrap().len(), 0);

    // Machine B (fresh install for same SteamUserId) pulls from cloud mirror and reads identical v3 save!
    let store_b = SteamCloudSaveStore::new("Hintless", &shared_root_b, user_a).unwrap();
    let pull_report = store_b
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    assert_eq!(pull_report.downloaded, vec!["demo_ep01".to_owned()]);
    assert_eq!(store_b.read_slot("demo_ep01").unwrap(), updated);
}

#[test]
fn cloud_mirror_conflict_newest_revision_prefer_local_and_delete_propagation() {
    let dir = tempfile::tempdir().unwrap();
    let shared_root_a = dir.path().join("machine_a").join("Hintless").join("Saves");
    let shared_root_b = dir.path().join("machine_b").join("Hintless").join("Saves");
    let cloud_mirror = dir.path().join("steam_cloud_mirror");
    let user_a = SteamUserId::parse("76561198000000001").unwrap();

    let full_store_a = SteamCloudSaveStore::new("Hintless", &shared_root_a, user_a).unwrap();
    let store_b = SteamCloudSaveStore::new("Hintless", &shared_root_b, user_a).unwrap();

    let mut base = SavePayload::new("demo_ep01");
    base.active_scene = "scenes/wilson_barn.ron".into();
    base.counters.insert("batteries_collected".into(), 5);
    full_store_a.write_slot("demo_ep01", &base).unwrap();
    full_store_a
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    store_b
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();

    // Create a true conflict: Machine A edits twice (rev 3), Machine B edits once (rev 2).
    let mut edit_a = base.clone();
    edit_a.strings.insert("checkpoint".into(), "a_v1".into());
    full_store_a.write_slot("demo_ep01", &edit_a).unwrap();
    edit_a.strings.insert("checkpoint".into(), "a_v2".into());
    full_store_a.write_slot("demo_ep01", &edit_a).unwrap();
    full_store_a
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();

    let mut edit_b = base;
    edit_b
        .strings
        .insert("checkpoint".into(), "b_offline".into());
    store_b.write_slot("demo_ep01", &edit_b).unwrap();

    // NewestRevision picks Cloud (rev 3 > rev 2).
    let conflict_newest = store_b
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    assert_eq!(conflict_newest.conflicts.len(), 1);
    assert_eq!(
        conflict_newest.conflicts[0].winner,
        CloudConflictWinner::Cloud
    );
    assert_eq!(
        store_b.read_slot("demo_ep01").unwrap().strings["checkpoint"],
        "a_v2"
    );

    // Diverge again and verify PreferLocal deterministically overwrites Cloud.
    let mut local_win_payload = edit_a.clone();
    local_win_payload
        .strings
        .insert("checkpoint".into(), "prefer_local_branch".into());
    store_b.write_slot("demo_ep01", &local_win_payload).unwrap();

    let mut remote_branch_payload = edit_a;
    remote_branch_payload
        .strings
        .insert("checkpoint".into(), "remote_branch".into());
    full_store_a
        .write_slot("demo_ep01", &remote_branch_payload)
        .unwrap();
    full_store_a
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();

    let conflict_local = store_b
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::PreferLocal)
        .unwrap();
    assert_eq!(conflict_local.conflicts.len(), 1);
    assert_eq!(
        conflict_local.conflicts[0].winner,
        CloudConflictWinner::Local
    );
    assert_eq!(
        store_b.read_slot("demo_ep01").unwrap().strings["checkpoint"],
        "prefer_local_branch"
    );

    // Deleting a synced slot creates a PendingDelete tombstone and propagates to cloud mirror.
    assert!(store_b.delete_slot("demo_ep01").unwrap());
    assert_eq!(store_b.pending_cloud_deletes().unwrap().len(), 1);
    let del_report = store_b
        .sync_from_cloud_mirror(&cloud_mirror, CloudConflictPolicy::PreferLocal)
        .unwrap();
    assert_eq!(del_report.deleted_remotely, vec!["demo_ep01".to_owned()]);
    assert_eq!(store_b.pending_cloud_deletes().unwrap().len(), 0);
}

#[test]
fn demo_ch1_completed_to_full_game_ach_ch1_complete_deferred_unlock_and_offline_cache() {
    let dir = tempfile::tempdir().unwrap();
    let shared_saves = dir.path().join("Hintless").join("Saves");
    let cache_dir = dir.path().join("steam_cache");
    let user_id = SteamUserId(76_561_198_000_000_777);

    // 1. Player completes Chapter 1 in the Demo build.
    let demo_store = SteamCloudSaveStore::new("Hintless", &shared_saves, user_id).unwrap();
    let mut demo_save = SavePayload::new("slot_01");
    demo_save.active_scene = "scenes/wilson_barn.ron".into();
    demo_save.flags.insert("ch1_completed".into(), true);
    demo_save.unlocked_chapters.insert("ep01".into());

    let mut demo_sf = SteamStorefront::new(hintless_steam_config(true))
        .with_steam_user_id(user_id)
        .with_achievement_cache_dir(&cache_dir)
        .unwrap();

    // Demo build MUST NOT unlock storefront achievements directly; it defers them in the save.
    assert!(!demo_sf.unlock_achievement("ch1_completed").unwrap());
    let demo_unlocked = demo_sf.sync_deferred_achievements(&mut demo_save).unwrap();
    assert_eq!(demo_unlocked, Vec::<String>::new());
    assert!(!demo_sf.is_achievement_unlocked("ACH_CH1_COMPLETE"));
    assert!(demo_save.deferred_achievements.contains("ch1_completed"));

    // Save Demo progress to the shared <root>/<64BitSteamID>/ slot.
    demo_store.write_slot("slot_01", &demo_save).unwrap();

    // 2. Player buys and launches the Full-Game build offline (no Steam client running).
    let full_store = SteamCloudSaveStore::new("Hintless", &shared_saves, user_id).unwrap();
    let mut full_save = full_store.read_slot("slot_01").unwrap();

    let mut full_sf = SteamStorefront::new(hintless_steam_config(false))
        .with_steam_user_id(user_id)
        .with_achievement_cache_dir(&cache_dir)
        .unwrap();

    let newly_unlocked = full_sf.sync_deferred_achievements(&mut full_save).unwrap();
    assert_eq!(newly_unlocked, vec!["ACH_CH1_COMPLETE".to_owned()]);
    assert!(full_sf.is_achievement_unlocked("ACH_CH1_COMPLETE"));
    assert!(full_sf.is_achievement_unlocked("ch1_completed"));
    assert!(full_save.deferred_achievements.is_empty());

    // Offline achievement cache file is written deterministically to disk.
    let cache_file = cache_dir.join(STEAM_ACHIEVEMENTS_CACHE_FILE);
    assert!(cache_file.is_file());
    let cache_text = fs::read_to_string(&cache_file).unwrap();
    let parsed_cache = SteamAchievementCache::from_ron(&cache_text).unwrap();
    assert_eq!(parsed_cache.to_ron().unwrap(), cache_text);
    assert_eq!(parsed_cache.app_id, 2_401_230);
    assert_eq!(parsed_cache.steam_user_id, Some(user_id));
    assert!(parsed_cache.unlocked.contains("ACH_CH1_COMPLETE"));

    // 3. Restarting Full-Game loads steam_achievements_cache.ron so sync is idempotent.
    let mut full_sf_restarted = SteamStorefront::new(hintless_steam_config(false))
        .with_steam_user_id(user_id)
        .with_achievement_cache_dir(&cache_dir)
        .unwrap();
    assert!(full_sf_restarted.is_achievement_unlocked("ACH_CH1_COMPLETE"));
    let second_sync = full_sf_restarted
        .sync_deferred_achievements(&mut full_save)
        .unwrap();
    assert_eq!(second_sync, Vec::<String>::new());

    // 4. Legacy v1 migrated save (which contains BOTH flags["ch1_completed"] and
    // deferred_achievements["ach_ch1_complete"]) resolves cleanly to a SINGLE "ACH_CH1_COMPLETE".
    let fresh_cache_dir = dir.path().join("steam_cache_v1");
    let v1_store =
        SteamCloudSaveStore::new("Hintless", dir.path().join("v1_saves"), user_id).unwrap();
    fs::create_dir_all(v1_store.effective_dir()).unwrap();
    fs::write(
        v1_store.slot_path("demo_v1").unwrap(),
        r#"(
  version: 1,
  slot: "demo_v1",
  active_scene: "scenes/wilson_barn.ron",
  active_timeline: "",
  flags: {
    "demo_complete": true,
  },
  counters: {},
  strings: {},
)
"#,
    )
    .unwrap();
    let mut migrated_v3 = v1_store.read_slot("demo_v1").unwrap();
    let mut full_sf_v1 = SteamStorefront::new(hintless_steam_config(false))
        .with_steam_user_id(user_id)
        .with_achievement_cache_dir(&fresh_cache_dir)
        .unwrap();
    let v1_unlocked = full_sf_v1
        .sync_deferred_achievements(&mut migrated_v3)
        .unwrap();
    assert_eq!(v1_unlocked, vec!["ACH_CH1_COMPLETE".to_owned()]);
    assert!(migrated_v3.deferred_achievements.is_empty());
}

#[test]
fn cloud_conflict_prefer_cloud_tie_break_remote_delete_and_manifest_user_guard() {
    let dir = tempfile::tempdir().unwrap();
    let root_a = dir.path().join("a").join("Saves");
    let root_b = dir.path().join("b").join("Saves");
    let mirror = dir.path().join("mirror");
    let user = SteamUserId(76_561_198_000_000_999);
    let wrong_user = SteamUserId(76_561_198_000_000_888);

    // Account ID and From/Display conversions.
    assert_eq!(u64::from(user), 76_561_198_000_000_999);
    assert_eq!(user.to_string(), "76561198000000999");
    assert_eq!(user.account_id(), 39_735_271);
    assert_eq!(SteamUserId(0x0110_0001_0000_03E7).account_id(), 999);

    // Depot map lookup & active_app_id switching.
    let demo_cfg = hintless_steam_config(true);
    let full_cfg = hintless_steam_config(false);
    assert_eq!(demo_cfg.active_app_id(), 2_401_239);
    assert_eq!(full_cfg.active_app_id(), 2_401_230);
    let depot_map = full_cfg.depot_map();
    assert_eq!(depot_map.pack_for_depot(2_401_233), Some("ep02"));
    assert_eq!(depot_map.depot_for_pack("EP06"), Some(2_401_237));

    // Shared default save root matches Demo and Full-Game identically.
    let shared_demo = SteamCloudSaveStore::shared_default("Hintless", user).unwrap();
    let shared_full = SteamCloudSaveStore::shared_default("Hintless", user).unwrap();
    assert_eq!(shared_demo.save_root(), shared_full.save_root());
    assert_eq!(shared_demo.effective_dir(), shared_full.effective_dir());

    let store_a = SteamCloudSaveStore::new("Hintless", &root_a, user).unwrap();
    let store_b = SteamCloudSaveStore::new("Hintless", &root_b, user).unwrap();

    // Baseline sync at revision 1.
    let mut base = SavePayload::new("slot_conflict");
    base.strings.insert("tag".into(), "base".into());
    store_a.write_slot("slot_conflict", &base).unwrap();
    store_a
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    store_b
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();

    // Diverge at equal revisions (both rev 2): NewestRevision tie-breaks deterministically to Local.
    let mut a_v2 = base.clone();
    a_v2.strings.insert("tag".into(), "from_a_rev2".into());
    store_a.write_slot("slot_conflict", &a_v2).unwrap();
    store_a
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();

    let mut b_v2 = base.clone();
    b_v2.strings.insert("tag".into(), "from_b_rev2".into());
    store_b.write_slot("slot_conflict", &b_v2).unwrap();

    let tie_report = store_b
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    assert_eq!(tie_report.conflicts.len(), 1);
    assert_eq!(tie_report.conflicts[0].winner, CloudConflictWinner::Local);
    assert_eq!(
        store_b.read_slot("slot_conflict").unwrap().strings["tag"],
        "from_b_rev2"
    );

    // Diverge again and verify PreferCloud overwrites local deterministically.
    store_a
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::PreferCloud)
        .unwrap();
    let mut a_v4 = base.clone();
    a_v4.strings.insert("tag".into(), "cloud_wins".into());
    store_a.write_slot("slot_conflict", &a_v4).unwrap();
    store_a
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::PreferLocal)
        .unwrap();

    let mut b_v4 = base;
    b_v4.strings.insert("tag".into(), "local_loses".into());
    store_b.write_slot("slot_conflict", &b_v4).unwrap();

    let cloud_win = store_b
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::PreferCloud)
        .unwrap();
    assert_eq!(cloud_win.conflicts.len(), 1);
    assert_eq!(cloud_win.conflicts[0].winner, CloudConflictWinner::Cloud);
    assert_eq!(
        store_b.read_slot("slot_conflict").unwrap().strings["tag"],
        "cloud_wins"
    );

    // Delete on A -> push deletion -> clean B receives remote deletion (`deleted_locally`).
    assert!(store_a.delete_slot("slot_conflict").unwrap());
    store_a
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    let remote_del = store_b
        .sync_from_cloud_mirror(&mirror, CloudConflictPolicy::NewestRevision)
        .unwrap();
    assert_eq!(remote_del.deleted_locally, vec!["slot_conflict".to_owned()]);
    assert_eq!(store_b.list_slots().unwrap(), Vec::<String>::new());

    // Tampered manifest with mismatched SteamUserId fails validation cleanly.
    let bad_manifest = SteamCloudManifest::new("Hintless", wrong_user);
    fs::write(store_a.manifest_path(), bad_manifest.to_ron().unwrap()).unwrap();
    assert!(matches!(
        store_a.load_manifest(),
        Err(PlatformError::Validation { .. })
    ));
}
