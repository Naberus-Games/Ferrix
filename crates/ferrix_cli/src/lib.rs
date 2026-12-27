#![forbid(unsafe_code)]
//! Ferrix CLI core library: project scaffolding, discovery, toolchain pinning,
//! sparse asset pulling via `ferrix_storage`, GitHub CLI auth detection, and
//! Blender AI MCP Add-on installation.

pub mod audio_sync;
pub mod auth;
pub mod blender;
pub mod depot;
pub mod export;
pub mod packaging;
pub mod plugins;
pub mod project;
pub mod updater;

pub use audio_sync::{
    AudioSyncOptions, AudioSyncReport, AudioSyncTableSummary, DIALOGUE_TABLE_VERSION, DialogueLine,
    DialogueTable, ParsedDialogueLine, measure_audio_duration_secs, parse_dialogue_script,
    sync_audio_dialogue,
};
pub use auth::{AuthStatus, detect_gh_auth};
pub use blender::{
    BlenderAddonStatus, BlenderDoctorReport, BlenderExecOptions, BlenderExportOptions,
    BlenderExportReport, BlenderExportSceneResult, BlenderExportState, BlenderExportStateEntry,
    BlenderExportedGlb, BlenderLiveSessionStatus, EXPORT_STATE_REL, MAX_REQUEST_BYTES,
    MAX_RESPONSE_BYTES, MIN_BLENDER_MAJOR, blender_doctor, default_session_file,
    detect_blender_addon, detect_blender_addons_dir, detect_blender_executable, exec_blender_tool,
    export_blender_project, install_blender_addon, install_blender_addon_auto,
    parse_blender_manifest_version, parse_blender_version, probe_blender_live_session,
    probe_blender_version, register_exported_glbs,
};
pub use depot::{
    DEPOT_MANIFEST_VERSION, DepotManifest, DepotPackOptions, DepotPackReport, FindingSeverity,
    StrictCheckReport, ValidationFinding, ValidationGate, pack_depot, validate_project_strict,
};
pub use export::{
    CustomExport, ExportError, ExportFileEntry, ExportManifest, ExportOptions, ExportPreset,
    ExportPresetStore, ExportPreview, ExportReport, ExportTarget, cook_project, export_project,
    is_excluded_path, load_export_presets, preview_export, remove_export_preset,
    save_export_presets, upsert_export_preset,
};
pub use packaging::{
    AppleSigningConfig, CrossTargetMatrix, CrossTargetProfile, CrossTargetStatus, DebArchitecture,
    DebStagingReport, GeneratedFile, GpgSigningConfig, PackageFormat, PackageManifest,
    PackageOptions, PackageReport, PackagingError, ReleaseArtifact, ReleaseMetadata, SigningConfig,
    SigningPlan, SigningStep, SigningTool, WindowsSigningConfig, WingetManifests,
    default_cross_target_matrix, package_release, probe_cross_targets, render_cross_matrix_ron,
    render_deb_control, render_homebrew_formula, render_winget_manifests, stage_deb_layout,
    verify_signing_plan, write_homebrew_formula, write_winget_manifests,
};
pub use plugins::{
    CatalogEntry, InstalledPlugin, PluginManagerError, install_plugin, list_installed_plugins,
    remove_plugin, search_catalog,
};
pub use project::{
    CacheSummary, CliError, DEFAULT_MAIN_SCENE, DiscoveredProject, LEGACY_MAIN_SCENE,
    ProjectManifest, ProjectTemplate, create_project, delete_project, discover_projects,
    pin_engine_version, pull_project_scene, rename_project, resolve_main_scene,
    resolve_main_scene_rel, reveal_in_file_manager, set_project_icon, summarize_cache,
    verify_project_assets,
};
pub use updater::{
    ReleaseChannel, ToolchainRecord, UpdaterError, UpdaterState, load_updater_state,
    rollback_toolchain, switch_channel,
};
