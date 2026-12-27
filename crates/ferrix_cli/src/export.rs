//! One-click desktop and mobile export packaging for Ferrix projects.
//!
//! Produces deterministic bundle layouts with SHA-256 manifests while strictly
//! excluding raw `.blend` projects, `.git` metadata, and editor/MCP-only files.

use ferrix_storage::{CookOptions, CookReport, StorageError, run_incremental_cook};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Supported desktop, mobile, and custom distribution bundle targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportTarget {
    MacosApp,
    LinuxBundle,
    WindowsBundle,
    IosBundle,
    AndroidBundle,
    Custom,
}

impl ExportTarget {
    /// Parse a CLI target string (`macos-app`, `linux-bundle`, `windows-bundle`,
    /// `ios-bundle`, `android-bundle`, `custom`, or `custom:<name>`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::parse_with_custom(raw).map(|(target, _)| target)
    }

    /// Parse a CLI target string, returning the optional custom target name for `custom:<name>`.
    #[must_use]
    pub fn parse_with_custom(raw: &str) -> Option<(Self, Option<String>)> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("custom:") {
            let name = rest.trim();
            if name.is_empty() {
                return None;
            }
            return Some((Self::Custom, Some(sanitize_slug(name))));
        }
        match lower.as_str() {
            "macos" | "macos-app" | "mac" => Some((Self::MacosApp, None)),
            "linux" | "linux-bundle" => Some((Self::LinuxBundle, None)),
            "windows" | "windows-bundle" | "win" => Some((Self::WindowsBundle, None)),
            "ios" | "ios-bundle" => Some((Self::IosBundle, None)),
            "android" | "android-bundle" => Some((Self::AndroidBundle, None)),
            "custom" => Some((Self::Custom, Some("custom".into()))),
            _ => None,
        }
    }

    /// Default target for the current host OS.
    #[must_use]
    pub const fn host_default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacosApp
        }
        #[cfg(target_os = "windows")]
        {
            Self::WindowsBundle
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::LinuxBundle
        }
    }

    /// Cycle through targets for quick editor target switching.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::MacosApp => Self::LinuxBundle,
            Self::LinuxBundle => Self::WindowsBundle,
            Self::WindowsBundle => Self::IosBundle,
            Self::IosBundle => Self::AndroidBundle,
            Self::AndroidBundle => Self::Custom,
            Self::Custom => Self::MacosApp,
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::MacosApp => "macos-app",
            Self::LinuxBundle => "linux-bundle",
            Self::WindowsBundle => "windows-bundle",
            Self::IosBundle => "ios-bundle",
            Self::AndroidBundle => "android-bundle",
            Self::Custom => "custom",
        }
    }

    pub const ALL: [Self; 6] = [
        Self::MacosApp,
        Self::WindowsBundle,
        Self::LinuxBundle,
        Self::IosBundle,
        Self::AndroidBundle,
        Self::Custom,
    ];

    /// Whether this target can execute the current host machine's native runtime binary.
    #[must_use]
    pub const fn is_host_native(self) -> bool {
        matches!(self, Self::Custom) || self as u8 == Self::host_default() as u8
    }

    #[must_use]
    pub const fn category(self) -> &'static str {
        match self {
            Self::MacosApp | Self::LinuxBundle | Self::WindowsBundle => "Desktop",
            Self::IosBundle | Self::AndroidBundle => "Mobile",
            Self::Custom => "Custom",
        }
    }

    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::MacosApp => "macOS",
            Self::LinuxBundle => "Linux",
            Self::WindowsBundle => "Windows",
            Self::IosBundle => "iOS",
            Self::AndroidBundle => "Android",
            Self::Custom => "Custom",
        }
    }

    #[must_use]
    pub const fn default_preset_name(self) -> &'static str {
        match self {
            Self::MacosApp => "macos-release",
            Self::LinuxBundle => "linux-release",
            Self::WindowsBundle => "windows-release",
            Self::IosBundle => "ios-bundle",
            Self::AndroidBundle => "android-bundle",
            Self::Custom => "custom-package",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MacosApp => "macOS .app",
            Self::LinuxBundle => "Linux",
            Self::WindowsBundle => "Windows",
            Self::IosBundle => "iOS",
            Self::AndroidBundle => "Android",
            Self::Custom => "Custom",
        }
    }
}

/// Customization options for custom export targets and project-specific bundle layouts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomExport {
    /// Custom target identifier (e.g. `"steam-deck"`, `"itch-release"`, `"mod-pack"`).
    pub target_name: Option<String>,
    /// Optional custom subdirectory inside the bundle where game data is placed.
    pub data_subdir: Option<String>,
    /// Extra project-relative files or directories to include in the bundle.
    pub include_paths: Vec<String>,
    /// Extra project-relative prefixes or `*.ext` patterns to exclude from the bundle.
    pub exclude_patterns: Vec<String>,
    /// Custom key-value metadata written into `export_manifest.ron`.
    pub metadata: BTreeMap<String, String>,
    /// Optional post-export shell command run after packaging with `FERRIX_EXPORT_*` env vars.
    pub post_export_hook: Option<String>,
}

/// Parameters controlling an export packaging run.
#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub project_dir: PathBuf,
    pub output_dir: PathBuf,
    pub target: ExportTarget,
    pub app_name: String,
    pub bundle_id: String,
    pub version: String,
    pub runtime_binary: Option<PathBuf>,
    /// Optional custom game icon (`.png`, `.icns`, or `.ico`). Falls back to
    /// `.ferrix/project.ron`'s `icon` field, then the default Ferrix game icon.
    pub icon_path: Option<PathBuf>,
    /// Optional custom target layout, file filters, manifest metadata, and post-export hook.
    pub custom: CustomExport,
}

/// Deterministic manifest written into every exported bundle (`export_manifest.ron`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportManifest {
    pub app_name: String,
    pub bundle_id: String,
    pub version: String,
    pub target: ExportTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_target: Option<String>,
    pub scene_entry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cook_manifest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    pub files: BTreeMap<String, ExportFileEntry>,
}

/// Single packaged file record inside [`ExportManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFileEntry {
    pub bytes: u64,
    pub sha256: String,
}

/// Dry-run pre-flight summary of what [`export_project`] would package without writing files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPreview {
    pub bundle_root: PathBuf,
    pub data_root: PathBuf,
    pub bundle_id: String,
    pub target: ExportTarget,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub excluded_count: usize,
    pub will_include_binary: bool,
    pub host_compatible: bool,
    pub warnings: Vec<String>,
}

/// Summary returned after a successful export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportReport {
    pub bundle_root: PathBuf,
    pub target: ExportTarget,
    pub file_count: usize,
    pub total_bytes: u64,
    pub excluded_count: usize,
    pub included_binary: bool,
    pub manifest_sha256: String,
    pub cook: CookReport,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("project directory does not exist: {0}")]
    MissingProject(PathBuf),
    #[error("export I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest serialization failed: {0}")]
    Ron(#[from] ron::Error),
    #[error("preset parse failed: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("invalid export preset: {0}")]
    InvalidPreset(String),
    #[error("post-export hook failed: {0}")]
    HookFailed(String),
    #[error("incremental asset cook failed: {0}")]
    Cook(#[from] StorageError),
}

/// Run incremental dependency cooking on `project_dir`, updating `.ferrix_cache/cook_manifest.ron`.
///
/// # Errors
/// Returns [`ExportError::MissingProject`] or [`ExportError::Cook`] if scanning or cooking fails.
pub fn cook_project(project_dir: &Path, options: &CookOptions) -> Result<CookReport, ExportError> {
    if !project_dir.exists() {
        return Err(ExportError::MissingProject(project_dir.to_path_buf()));
    }
    Ok(run_incremental_cook(project_dir, options)?)
}

fn sanitize_slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, ' ' | '-' | '_') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "ferrix-game".into()
    } else {
        trimmed.to_owned()
    }
}

/// Returns `true` if a project-relative path must be excluded from shipping bundles.
#[must_use]
pub fn is_excluded_path(rel: &Path) -> bool {
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "target" | "exports" | ".ferrix_cache" | "node_modules" | ".DS_Store"
        ) {
            return true;
        }
    }
    if let Some(ext) = rel.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if lower == "blend" || lower.starts_with("blend") {
            return true;
        }
    }
    let normalized = rel.to_string_lossy().replace('\\', "/");
    matches!(
        normalized.as_str(),
        ".ferrix/editor.toml"
            | ".ferrix/editor.ron"
            | ".ferrix/export.ron"
            | ".ferrix/viewport.wgsl"
            | ".ferrix/mcp.json"
    )
}

fn should_package_file(rel: &Path) -> bool {
    if is_excluded_path(rel) {
        return false;
    }
    let normalized = rel.to_string_lossy().replace('\\', "/");
    normalized == "assets.lock"
        || normalized == ".ferrix/sandbox.ron"
        || normalized == ".ferrix/hud.ron"
        || normalized == ".ferrix/hud.json"
        || normalized == ".ferrix/project.ron"
        || normalized.starts_with("assets/")
        || normalized.starts_with("scripts/")
        || normalized.starts_with("scenes/")
        || normalized.starts_with("prefabs/")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn matches_custom_pattern(normalized: &str, pattern: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    let pat = pat.trim_start_matches("./");
    if pat.is_empty() {
        return false;
    }
    if let Some(ext) = pat.strip_prefix("*.") {
        return Path::new(normalized)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(ext));
    }
    let clean = pat.trim_end_matches('/');
    normalized == clean
        || normalized
            .strip_prefix(clean)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn collect_files(
    root: &Path,
    dir: &Path,
    custom: &CustomExport,
    out: &mut Vec<PathBuf>,
    excluded: &mut usize,
) -> Result<(), std::io::Error> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let normalized = rel.to_string_lossy().replace('\\', "/");
        if is_excluded_path(rel)
            || custom
                .exclude_patterns
                .iter()
                .any(|p| matches_custom_pattern(&normalized, p))
        {
            *excluded += 1;
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_files(root, &path, custom, out, excluded)?;
        } else if ft.is_file() {
            let included = should_package_file(rel)
                || custom
                    .include_paths
                    .iter()
                    .any(|p| matches_custom_pattern(&normalized, p));
            if included {
                out.push(rel.to_path_buf());
            } else {
                *excluded += 1;
            }
        }
    }
    Ok(())
}

const GAME_ICON_ICNS: &[u8] = include_bytes!("../../../assets/icons/ferrix_game.icns");
const GAME_ICON_PNG: &[u8] = include_bytes!("../../../assets/icons/ferrix_game.png");
const GAME_ICON_ICO: &[u8] = include_bytes!("../../../assets/icons/ferrix_game.ico");

fn resolve_custom_icon(options: &ExportOptions) -> Option<PathBuf> {
    if let Some(p) = &options.icon_path {
        let candidate = if p.is_absolute() {
            p.clone()
        } else {
            options.project_dir.join(p)
        };
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let manifest_path = options.project_dir.join(".ferrix/project.ron");
    let raw = fs::read_to_string(manifest_path).ok()?;
    let manifest = crate::ProjectManifest::from_ron(&raw).ok()?;
    let icon = manifest.icon?;
    let p = PathBuf::from(icon);
    let candidate = if p.is_absolute() {
        p
    } else {
        options.project_dir.join(p)
    };
    candidate.is_file().then_some(candidate)
}

fn wrap_png_as_ico(png_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + png_bytes.len());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    out.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    out.extend_from_slice(&[0, 0, 0, 0]); // 256x256 PNG frame
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    #[allow(clippy::cast_possible_truncation)]
    let len = png_bytes.len() as u32;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // offset
    out.extend_from_slice(png_bytes);
    out
}

fn custom_icon_bytes_for(custom: Option<&Path>, ext_wanted: &str) -> Option<Vec<u8>> {
    let path = custom?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if ext == ext_wanted {
        return fs::read(path).ok();
    }
    // Check sibling with the exact platform extension (e.g. `icon.icns` next to `icon.png`).
    let sibling = path.with_extension(ext_wanted);
    if sibling.is_file() {
        return fs::read(sibling).ok();
    }
    if ext_wanted == "ico" && ext == "png" {
        return fs::read(path).ok().map(|b| wrap_png_as_ico(&b));
    }
    None
}

fn write_platform_metadata(
    bundle_root: &Path,
    options: &ExportOptions,
    bundle_id: &str,
    slug: &str,
) -> Result<(), std::io::Error> {
    let custom = resolve_custom_icon(options);
    let custom_ref = custom.as_deref();
    match options.target {
        ExportTarget::MacosApp => {
            let res = bundle_root.join("Contents").join("Resources");
            let icon_file = if let Some(icns) = custom_icon_bytes_for(custom_ref, "icns") {
                fs::write(res.join("AppIcon.icns"), icns)?;
                "AppIcon"
            } else if let Some(png) = custom_icon_bytes_for(custom_ref, "png") {
                fs::write(res.join("AppIcon.png"), png)?;
                "AppIcon.png"
            } else {
                fs::write(res.join("AppIcon.icns"), GAME_ICON_ICNS)?;
                "AppIcon"
            };
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>CFBundleName</key><string>{}</string>\n\
                 <key>CFBundleIdentifier</key><string>{bundle_id}</string>\n\
                 <key>CFBundleVersion</key><string>{}</string>\n\
                 <key>CFBundleExecutable</key><string>{slug}</string>\n\
                 <key>CFBundleIconFile</key><string>{icon_file}</string>\n\
                 <key>CFBundlePackageType</key><string>APPL</string>\n\
                 <key>NSHighResolutionCapable</key><true/>\n\
                 </dict></plist>\n",
                options.app_name, options.version
            );
            fs::write(bundle_root.join("Contents").join("Info.plist"), plist)?;
        }
        ExportTarget::IosBundle => {
            let png =
                custom_icon_bytes_for(custom_ref, "png").unwrap_or_else(|| GAME_ICON_PNG.to_vec());
            fs::write(bundle_root.join("AppIcon.png"), png)?;
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>CFBundleName</key><string>{}</string>\n\
                 <key>CFBundleIdentifier</key><string>{bundle_id}</string>\n\
                 <key>CFBundleVersion</key><string>{}</string>\n\
                 <key>CFBundleIconFiles</key><array><string>AppIcon.png</string></array>\n\
                 <key>UIRequiredDeviceCapabilities</key><array><string>metal</string><string>arm64</string></array>\n\
                 </dict></plist>\n",
                options.app_name, options.version
            );
            fs::write(bundle_root.join("Info.plist"), plist)?;
        }
        ExportTarget::AndroidBundle => {
            let mipmap = bundle_root.join("res").join("mipmap-xxxhdpi");
            fs::create_dir_all(&mipmap)?;
            let png =
                custom_icon_bytes_for(custom_ref, "png").unwrap_or_else(|| GAME_ICON_PNG.to_vec());
            fs::write(mipmap.join("ic_launcher.png"), png)?;
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
                 <manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"{bundle_id}\">\n\
                 <uses-feature android:name=\"android.hardware.vulkan.level\" android:required=\"true\" />\n\
                 <application android:label=\"{}\" android:icon=\"@mipmap/ic_launcher\" />\n\
                 </manifest>\n",
                options.app_name
            );
            fs::write(bundle_root.join("AndroidManifest.xml"), xml)?;
        }
        ExportTarget::WindowsBundle => {
            let ico =
                custom_icon_bytes_for(custom_ref, "ico").unwrap_or_else(|| GAME_ICON_ICO.to_vec());
            fs::write(bundle_root.join("app.ico"), ico)?;
        }
        ExportTarget::LinuxBundle => {
            let png =
                custom_icon_bytes_for(custom_ref, "png").unwrap_or_else(|| GAME_ICON_PNG.to_vec());
            fs::write(bundle_root.join("app.png"), png)?;
            let desktop = format!(
                "[Desktop Entry]\nType=Application\nName={}\nExec=./{slug}\nIcon=app.png\nCategories=Game;\n",
                options.app_name
            );
            fs::write(bundle_root.join(format!("{slug}.desktop")), desktop)?;
        }
        ExportTarget::Custom => {}
    }
    Ok(())
}

fn validate_relative_subdir(raw: &str) -> Result<PathBuf, ExportError> {
    let p = PathBuf::from(raw.trim());
    if raw.trim().is_empty() || p.is_absolute() {
        return Err(ExportError::InvalidPreset(
            "custom data_subdir must be a relative path".into(),
        ));
    }
    if !p.components().all(|c| {
        matches!(
            c,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    }) {
        return Err(ExportError::InvalidPreset(
            "custom data_subdir must not contain '..' segments".into(),
        ));
    }
    Ok(p)
}

fn resolve_bundle_paths(
    options: &ExportOptions,
    slug: &str,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>), ExportError> {
    Ok(match options.target {
        ExportTarget::MacosApp => {
            let root = options.output_dir.join(format!("{}.app", options.app_name));
            let contents = root.join("Contents");
            (
                root,
                contents.join("Resources"),
                Some(contents.join("MacOS").join(slug)),
            )
        }
        ExportTarget::LinuxBundle => {
            let root = options.output_dir.join(format!("{slug}-linux"));
            (root.clone(), root.join("data"), Some(root.join(slug)))
        }
        ExportTarget::WindowsBundle => {
            let root = options.output_dir.join(format!("{slug}-windows"));
            (
                root.clone(),
                root.join("data"),
                Some(root.join(format!("{slug}.exe"))),
            )
        }
        ExportTarget::IosBundle => {
            let root = options.output_dir.join(format!("{slug}-ios.app"));
            (root.clone(), root.join("data"), None)
        }
        ExportTarget::AndroidBundle => {
            let root = options.output_dir.join(format!("{slug}-android"));
            (root.clone(), root.join("assets"), None)
        }
        ExportTarget::Custom => {
            let tag = sanitize_slug(options.custom.target_name.as_deref().unwrap_or("custom"));
            let root = options.output_dir.join(format!("{slug}-{tag}"));
            let data = if let Some(sub) = options.custom.data_subdir.as_deref() {
                root.join(validate_relative_subdir(sub)?)
            } else {
                root.clone()
            };
            let bin = root.join(format!("{slug}{}", std::env::consts::EXE_SUFFIX));
            (root, data, Some(bin))
        }
    })
}

/// Inspect what [`export_project`] will package without creating or modifying files on disk.
///
/// # Errors
/// Returns [`ExportError`] if the project directory is missing or custom target paths are invalid.
pub fn preview_export(options: &ExportOptions) -> Result<ExportPreview, ExportError> {
    if !options.project_dir.exists() {
        return Err(ExportError::MissingProject(options.project_dir.clone()));
    }
    let slug = sanitize_slug(&options.app_name);
    let bundle_id = if options.bundle_id.trim().is_empty() {
        format!("com.ferrix.{slug}")
    } else {
        options.bundle_id.clone()
    };
    let (bundle_root, data_root, bin_dest) = resolve_bundle_paths(options, &slug)?;

    let mut rel_files = Vec::new();
    let mut excluded_count = 0usize;
    collect_files(
        &options.project_dir,
        &options.project_dir,
        &options.custom,
        &mut rel_files,
        &mut excluded_count,
    )?;

    let mut files = Vec::with_capacity(rel_files.len());
    let mut total_bytes = 0u64;
    for rel in &rel_files {
        let meta = fs::metadata(options.project_dir.join(rel))?;
        total_bytes += meta.len();
        files.push(rel.to_string_lossy().replace('\\', "/"));
    }

    let mut will_include_binary = false;
    if bin_dest.is_some() {
        if let Some(src_bin) = &options.runtime_binary {
            if src_bin.is_file() {
                total_bytes += fs::metadata(src_bin)?.len();
                will_include_binary = true;
            }
        }
    }

    let host_compatible = options.target.is_host_native();
    let mut warnings = Vec::new();
    let entry_rel = crate::project::resolve_main_scene_rel(&options.project_dir);
    if !options.project_dir.join(&entry_rel).is_file() {
        warnings.push(format!(
            "No saved {entry_rel} found yet; save the scene first."
        ));
    }
    if !host_compatible {
        warnings.push(format!(
            "Cross-target ({}) packages data & platform layout; target SDK/binary required to run.",
            options.target.label()
        ));
    } else if bin_dest.is_some() && !will_include_binary {
        warnings.push(
            "Packaging data bundle without executable (build horror_kit or enable Runtime Binary)."
                .into(),
        );
    }
    if let Some(icon) = &options.icon_path {
        let resolved = if icon.is_absolute() {
            icon.clone()
        } else {
            options.project_dir.join(icon)
        };
        if !resolved.is_file() {
            warnings.push(format!(
                "Custom icon {} not found; default Ferrix icon will be used.",
                icon.display()
            ));
        }
    }

    Ok(ExportPreview {
        bundle_root,
        data_root,
        bundle_id,
        target: options.target,
        files,
        total_bytes,
        excluded_count,
        will_include_binary,
        host_compatible,
        warnings,
    })
}

/// Package a Ferrix project into a self-contained desktop or mobile bundle.
///
/// # Errors
/// Returns [`ExportError`] if the project directory is missing or writing fails.
#[allow(clippy::too_many_lines)]
pub fn export_project(options: &ExportOptions) -> Result<ExportReport, ExportError> {
    if !options.project_dir.exists() {
        return Err(ExportError::MissingProject(options.project_dir.clone()));
    }
    let cook = run_incremental_cook(&options.project_dir, &CookOptions::default())?;
    let slug = sanitize_slug(&options.app_name);
    let bundle_id = if options.bundle_id.trim().is_empty() {
        format!("com.ferrix.{slug}")
    } else {
        options.bundle_id.clone()
    };

    let (bundle_root, data_root, bin_dest) = resolve_bundle_paths(options, &slug)?;

    if bundle_root.exists() {
        fs::remove_dir_all(&bundle_root)?;
    }
    fs::create_dir_all(&data_root)?;

    let mut rel_files = Vec::new();
    let mut excluded_count = 0usize;
    collect_files(
        &options.project_dir,
        &options.project_dir,
        &options.custom,
        &mut rel_files,
        &mut excluded_count,
    )?;

    let mut manifest_files = BTreeMap::new();
    let mut total_bytes = 0u64;

    for rel in &rel_files {
        let src = options.project_dir.join(rel);
        let dst = data_root.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = fs::read(&src)?;
        fs::write(&dst, &bytes)?;
        let len = bytes.len() as u64;
        total_bytes += len;
        let key = rel.to_string_lossy().replace('\\', "/");
        manifest_files.insert(
            key,
            ExportFileEntry {
                bytes: len,
                sha256: sha256_hex(&bytes),
            },
        );
    }

    let mut included_binary = false;
    if let (Some(dst_bin), Some(src_bin)) = (&bin_dest, &options.runtime_binary) {
        if src_bin.is_file() {
            if let Some(parent) = dst_bin.parent() {
                fs::create_dir_all(parent)?;
            }
            let bytes = fs::read(src_bin)?;
            fs::write(dst_bin, &bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mut perms = fs::metadata(dst_bin)?.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(dst_bin, perms)?;
            }
            total_bytes += bytes.len() as u64;
            included_binary = true;
        }
    }

    write_platform_metadata(&bundle_root, options, &bundle_id, &slug)?;

    let scene_entry = crate::project::resolve_main_scene_rel(&options.project_dir);
    let manifest = ExportManifest {
        app_name: options.app_name.clone(),
        bundle_id,
        version: options.version.clone(),
        target: options.target,
        custom_target: (options.target == ExportTarget::Custom)
            .then(|| sanitize_slug(options.custom.target_name.as_deref().unwrap_or("custom"))),
        scene_entry,
        cook_manifest_sha256: Some(cook.manifest_sha256.clone()),
        metadata: options.custom.metadata.clone(),
        files: manifest_files,
    };
    let pretty = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut manifest_ron = ron::ser::to_string_pretty(&manifest, pretty)?;
    manifest_ron.push('\n');
    let manifest_sha256 = sha256_hex(manifest_ron.as_bytes());
    let manifest_path = data_root.join("export_manifest.ron");
    fs::write(&manifest_path, &manifest_ron)?;

    if let Some(hook) = options
        .custom
        .post_export_hook
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let target_id = if options.target == ExportTarget::Custom {
            format!(
                "custom:{}",
                sanitize_slug(options.custom.target_name.as_deref().unwrap_or("custom"))
            )
        } else {
            options.target.slug().to_owned()
        };
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", hook]);
            c
        } else {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", hook]);
            c
        };
        let status = cmd
            .current_dir(&bundle_root)
            .env("FERRIX_EXPORT_BUNDLE", &bundle_root)
            .env("FERRIX_EXPORT_DATA", &data_root)
            .env("FERRIX_EXPORT_MANIFEST", &manifest_path)
            .env("FERRIX_EXPORT_PROJECT", &options.project_dir)
            .env("FERRIX_EXPORT_TARGET", target_id)
            .env("FERRIX_EXPORT_APP_NAME", &options.app_name)
            .status()
            .map_err(|e| ExportError::HookFailed(e.to_string()))?;
        if !status.success() {
            return Err(ExportError::HookFailed(format!(
                "hook exited with {status}"
            )));
        }
    }

    Ok(ExportReport {
        bundle_root,
        target: options.target,
        file_count: manifest.files.len(),
        total_bytes,
        excluded_count,
        included_binary,
        manifest_sha256,
        cook,
    })
}

/// Reusable named export configuration persisted in `.ferrix/export.ron`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPreset {
    pub name: String,
    pub target: ExportTarget,
    pub app_name: String,
    #[serde(default)]
    pub bundle_id: String,
    #[serde(default = "default_preset_version")]
    pub version: String,
    #[serde(default)]
    pub out_dir: String,
    #[serde(default)]
    pub debug: bool,
    #[serde(default = "default_include_runtime")]
    pub include_runtime: bool,
    #[serde(default)]
    pub icon_path: Option<String>,
    #[serde(default)]
    pub custom: CustomExport,
}

const fn default_include_runtime() -> bool {
    true
}

fn default_preset_version() -> String {
    "0.1.0".into()
}

/// Versioned preset collection persisted at `<project>/.ferrix/export.ron`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPresetStore {
    pub version: u32,
    pub presets: BTreeMap<String, ExportPreset>,
}

impl Default for ExportPresetStore {
    fn default() -> Self {
        Self {
            version: 1,
            presets: BTreeMap::new(),
        }
    }
}

fn presets_path(project_dir: &Path) -> PathBuf {
    project_dir.join(".ferrix").join("export.ron")
}

/// Load `<project>/.ferrix/export.ron`, returning an empty store when absent.
///
/// # Errors
/// Returns IO or RON parse errors.
pub fn load_export_presets(project_dir: &Path) -> Result<ExportPresetStore, ExportError> {
    let path = presets_path(project_dir);
    if !path.is_file() {
        return Ok(ExportPresetStore::default());
    }
    let raw = fs::read_to_string(&path)?;
    let store: ExportPresetStore = ron::from_str(&raw)?;
    if store.version != 1 {
        return Err(ExportError::InvalidPreset(format!(
            "unsupported export preset version {}",
            store.version
        )));
    }
    Ok(store)
}

/// Atomically persist `store` to `<project>/.ferrix/export.ron`.
///
/// # Errors
/// Returns serialization or filesystem errors.
pub fn save_export_presets(
    project_dir: &Path,
    store: &ExportPresetStore,
) -> Result<(), ExportError> {
    let path = presets_path(project_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let pretty = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut ron = ron::ser::to_string_pretty(store, pretty)?;
    ron.push('\n');
    let tmp = path.with_extension("ron.tmp");
    fs::write(&tmp, ron)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Validate and insert/update one named export preset in `.ferrix/export.ron`.
///
/// # Errors
/// Rejects blank or malformed preset names and returns IO/RON errors.
pub fn upsert_export_preset(
    project_dir: &Path,
    mut preset: ExportPreset,
) -> Result<ExportPresetStore, ExportError> {
    let trimmed = preset.name.trim().to_owned();
    preset.name = trimmed;
    if preset.name.is_empty()
        || preset.name.len() > 64
        || !preset
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ExportError::InvalidPreset(
            "preset name must be 1..=64 ASCII alphanumeric, '-', '_', or '.' characters".into(),
        ));
    }
    if preset.app_name.trim().is_empty() {
        preset.app_name = "FerrixGame".into();
    }
    if preset.version.trim().is_empty() {
        preset.version = default_preset_version();
    }
    let mut store = load_export_presets(project_dir)?;
    store.presets.insert(preset.name.clone(), preset);
    save_export_presets(project_dir, &store)?;
    Ok(store)
}

/// Remove a named export preset from `.ferrix/export.ron`.
///
/// # Errors
/// Returns an error if the preset does not exist or IO fails.
pub fn remove_export_preset(
    project_dir: &Path,
    name: &str,
) -> Result<ExportPresetStore, ExportError> {
    let mut store = load_export_presets(project_dir)?;
    if store.presets.remove(name.trim()).is_none() {
        return Err(ExportError::InvalidPreset(format!(
            "unknown preset {name:?}"
        )));
    }
    save_export_presets(project_dir, &store)?;
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectTemplate, create_project};

    #[test]
    fn export_excludes_blend_and_editor_files_and_writes_deterministic_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();
        fs::create_dir_all(proj.join("assets")).unwrap();
        fs::write(proj.join("assets/hero.glb"), b"glb-bytes").unwrap();
        fs::write(proj.join("assets/hero.blend"), b"raw-blend-must-exclude").unwrap();
        fs::write(proj.join(".ferrix/editor.toml"), b"theme = 'dark'").unwrap();
        fs::write(proj.join(".ferrix/sandbox.ron"), b"(version: 1)").unwrap();

        let out = tmp.path().join("exports");
        let opts = ExportOptions {
            project_dir: proj.clone(),
            output_dir: out.clone(),
            target: ExportTarget::MacosApp,
            app_name: "DemoGame".into(),
            bundle_id: String::new(),
            version: "0.1.0".into(),
            runtime_binary: None,
            icon_path: None,
            custom: CustomExport::default(),
        };
        let r1 = export_project(&opts).unwrap();
        let r2 = export_project(&opts).unwrap();
        assert_eq!(r1.manifest_sha256, r2.manifest_sha256);
        assert!(r1.bundle_root.join("Contents/Info.plist").is_file());
        assert!(
            r1.bundle_root
                .join("Contents/Resources/AppIcon.icns")
                .is_file()
        );
        assert!(
            r1.bundle_root
                .join("Contents/Resources/assets/hero.glb")
                .is_file()
        );
        assert!(
            !r1.bundle_root
                .join("Contents/Resources/assets/hero.blend")
                .exists()
        );
        assert!(
            !r1.bundle_root
                .join("Contents/Resources/.ferrix/editor.toml")
                .exists()
        );

        // Custom user game icon persisted in project.ron flows into exported bundles.
        let custom_png = b"\x89PNG\r\n\x1a\ncustom-game-icon";
        fs::write(proj.join("assets/my_icon.png"), custom_png).unwrap();
        crate::set_project_icon(&proj, Some("assets/my_icon.png")).unwrap();
        let android = export_project(&ExportOptions {
            target: ExportTarget::AndroidBundle,
            ..opts
        })
        .unwrap();
        assert!(android.bundle_root.join("AndroidManifest.xml").is_file());
        assert!(
            android
                .bundle_root
                .join("assets/export_manifest.ron")
                .is_file()
        );
        assert_eq!(
            fs::read(
                android
                    .bundle_root
                    .join("res/mipmap-xxxhdpi/ic_launcher.png")
            )
            .unwrap(),
            custom_png
        );
    }

    #[test]
    fn export_presets_roundtrip_validate_and_stay_excluded_from_bundles() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();

        assert!(load_export_presets(&proj).unwrap().presets.is_empty());
        assert!(
            upsert_export_preset(
                &proj,
                ExportPreset {
                    name: "bad name!".into(),
                    target: ExportTarget::MacosApp,
                    app_name: "DemoGame".into(),
                    bundle_id: String::new(),
                    version: "0.1.0".into(),
                    out_dir: "dist/mac".into(),
                    debug: false,
                    include_runtime: true,
                    icon_path: None,
                    custom: CustomExport::default(),
                },
            )
            .is_err()
        );

        let store = upsert_export_preset(
            &proj,
            ExportPreset {
                name: "release-mac".into(),
                target: ExportTarget::MacosApp,
                app_name: "DemoGame".into(),
                bundle_id: "com.ferrix.demogame".into(),
                version: "1.2.0".into(),
                out_dir: "dist/mac".into(),
                debug: false,
                include_runtime: true,
                icon_path: None,
                custom: CustomExport::default(),
            },
        )
        .unwrap();
        assert_eq!(store.presets.len(), 1);
        let loaded = load_export_presets(&proj).unwrap();
        assert_eq!(loaded, store);
        assert!(is_excluded_path(Path::new(".ferrix/export.ron")));

        let after_remove = remove_export_preset(&proj, "release-mac").unwrap();
        assert!(after_remove.presets.is_empty());
    }

    #[test]
    fn custom_export_supports_custom_layout_filters_metadata_and_hook() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();
        fs::create_dir_all(proj.join("assets/dev")).unwrap();
        fs::write(proj.join("assets/hero.glb"), b"glb-bytes").unwrap();
        fs::write(proj.join("assets/dev/scratch.glb"), b"dev-only").unwrap();
        fs::write(proj.join("assets/concept.psd"), b"psd-only").unwrap();
        fs::write(proj.join("README.txt"), b"custom extra readme").unwrap();

        let mut metadata = BTreeMap::new();
        metadata.insert("channel".into(), "itch-demo".into());
        let report = export_project(&ExportOptions {
            project_dir: proj.clone(),
            output_dir: tmp.path().join("custom_out"),
            target: ExportTarget::Custom,
            app_name: "DemoGame".into(),
            bundle_id: "com.ferrix.demo".into(),
            version: "0.2.0".into(),
            runtime_binary: None,
            icon_path: None,
            custom: CustomExport {
                target_name: Some("itch-demo".into()),
                data_subdir: Some("content".into()),
                include_paths: vec!["README.txt".into()],
                exclude_patterns: vec!["assets/dev/".into(), "*.psd".into()],
                metadata,
                post_export_hook: Some(
                    if cfg!(windows) {
                        "echo %FERRIX_EXPORT_TARGET%>hook_ran.txt"
                    } else {
                        "echo \"$FERRIX_EXPORT_TARGET\" > hook_ran.txt"
                    }
                    .into(),
                ),
            },
        })
        .unwrap();

        assert!(report.bundle_root.ends_with("demogame-itch-demo"));
        assert!(report.bundle_root.join("content/README.txt").is_file());
        assert!(report.bundle_root.join("content/assets/hero.glb").is_file());
        assert!(
            !report
                .bundle_root
                .join("content/assets/dev/scratch.glb")
                .exists()
        );
        assert!(
            !report
                .bundle_root
                .join("content/assets/concept.psd")
                .exists()
        );
        let manifest_src =
            fs::read_to_string(report.bundle_root.join("content/export_manifest.ron")).unwrap();
        assert!(manifest_src.contains("itch-demo"));
        let hook_out = fs::read_to_string(report.bundle_root.join("hook_ran.txt")).unwrap();
        assert_eq!(hook_out.trim(), "custom:itch-demo");
    }

    #[test]
    fn preview_export_matches_packaged_files_and_reports_warnings() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();
        fs::write(proj.join("assets/hero.blend"), b"raw-blend").unwrap();

        let opts = ExportOptions {
            project_dir: proj.clone(),
            output_dir: tmp.path().join("exports"),
            target: ExportTarget::IosBundle,
            app_name: "DemoGame".into(),
            bundle_id: String::new(),
            version: "0.1.0".into(),
            runtime_binary: None,
            icon_path: Some(PathBuf::from("assets/missing.png")),
            custom: CustomExport::default(),
        };
        let preview = preview_export(&opts).unwrap();
        assert!(!preview.bundle_root.exists());
        assert_eq!(preview.bundle_id, "com.ferrix.demogame");
        assert!(!preview.host_compatible);
        assert!(!preview.will_include_binary);
        assert!(preview.excluded_count >= 1);
        assert!(preview.warnings.iter().any(|w| w.contains("Cross-target")));
        assert!(preview.warnings.iter().any(|w| w.contains("Custom icon")));

        let report = export_project(&opts).unwrap();
        assert_eq!(preview.files.len(), report.file_count);
        assert_eq!(preview.bundle_root, report.bundle_root);
    }

    #[test]
    fn export_integrates_incremental_cook_cache_and_transitive_invalidation() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.1.0").unwrap();
        fs::create_dir_all(proj.join("assets")).unwrap();
        fs::write(proj.join("assets/hero.glb"), b"glb-v1").unwrap();
        fs::write(
            proj.join("scenes/main.ron"),
            b"(version: 1, mesh: \"assets/hero.glb\")",
        )
        .unwrap();

        let opts = ExportOptions {
            project_dir: proj.clone(),
            output_dir: tmp.path().join("exports"),
            target: ExportTarget::LinuxBundle,
            app_name: "DemoGame".into(),
            bundle_id: "com.ferrix.demogame".into(),
            version: "0.1.0".into(),
            runtime_binary: None,
            icon_path: None,
            custom: CustomExport::default(),
        };

        let first = export_project(&opts).unwrap();
        assert!(first.cook.cooked >= 2);
        assert_eq!(first.cook.cached, 0);
        assert!(proj.join(ferrix_storage::COOK_MANIFEST_REL).is_file());
        assert!(!first.bundle_root.join("data/.ferrix_cache").exists());

        let second = export_project(&opts).unwrap();
        assert_eq!(second.cook.cooked, 0);
        assert_eq!(second.cook.cached, first.cook.cooked);
        assert_eq!(first.manifest_sha256, second.manifest_sha256);

        // Editing hero.glb transitively invalidates hero.glb -> scenes/main.ron -> .ferrix/project.ron
        // while keeping unrelated HUD/script artifacts cached.
        fs::write(proj.join("assets/hero.glb"), b"glb-v2").unwrap();
        let third = export_project(&opts).unwrap();
        assert_eq!(
            third
                .cook
                .items
                .iter()
                .find(|i| i.path == "assets/hero.glb")
                .map(|i| (i.decision, i.reason)),
            Some((
                ferrix_storage::CookDecision::Cook,
                ferrix_storage::CookInvalidationReason::SourceChanged
            ))
        );
        assert_eq!(
            third
                .cook
                .items
                .iter()
                .find(|i| i.path == "scenes/main.ron")
                .map(|i| (i.decision, i.reason)),
            Some((
                ferrix_storage::CookDecision::Cook,
                ferrix_storage::CookInvalidationReason::DependencyChanged
            ))
        );
        assert!(third.cook.cached >= 1);
        assert_ne!(second.manifest_sha256, third.manifest_sha256);
    }
}
