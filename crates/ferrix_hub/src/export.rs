//! One-click desktop and mobile export packaging for Ferrix projects.
//!
//! Produces deterministic bundle layouts with SHA-256 manifests while strictly
//! excluding raw `.blend` projects, `.git` metadata, and editor/MCP-only files.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Supported desktop and mobile distribution bundle targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportTarget {
    MacosApp,
    LinuxBundle,
    WindowsBundle,
    IosBundle,
    AndroidBundle,
}

impl ExportTarget {
    /// Parse a CLI target string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "macos" | "macos-app" | "mac" => Some(Self::MacosApp),
            "linux" | "linux-bundle" => Some(Self::LinuxBundle),
            "windows" | "windows-bundle" | "win" => Some(Self::WindowsBundle),
            "ios" | "ios-bundle" => Some(Self::IosBundle),
            "android" | "android-bundle" => Some(Self::AndroidBundle),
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
            Self::AndroidBundle => Self::MacosApp,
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
        }
    }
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
}

/// Deterministic manifest written into every exported bundle (`export_manifest.ron`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportManifest {
    pub app_name: String,
    pub bundle_id: String,
    pub version: String,
    pub target: ExportTarget,
    pub scene_entry: String,
    pub files: BTreeMap<String, ExportFileEntry>,
}

/// Single packaged file record inside [`ExportManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFileEntry {
    pub bytes: u64,
    pub sha256: String,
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
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("project directory does not exist: {0}")]
    MissingProject(PathBuf),
    #[error("export I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest serialization failed: {0}")]
    Ron(#[from] ron::Error),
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
        ".ferrix/editor.toml" | ".ferrix/editor.ron" | ".ferrix/viewport.wgsl" | ".ferrix/mcp.json"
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

fn collect_files(
    root: &Path,
    dir: &Path,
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
        if is_excluded_path(rel) {
            *excluded += 1;
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_files(root, &path, out, excluded)?;
        } else if ft.is_file() {
            if should_package_file(rel) {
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
    }
    Ok(())
}

fn resolve_bundle_paths(
    options: &ExportOptions,
    slug: &str,
) -> (PathBuf, PathBuf, Option<PathBuf>) {
    match options.target {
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
    }
}

/// Package a Ferrix project into a self-contained desktop or mobile bundle.
///
/// # Errors
/// Returns [`ExportError`] if the project directory is missing or writing fails.
pub fn export_project(options: &ExportOptions) -> Result<ExportReport, ExportError> {
    if !options.project_dir.exists() {
        return Err(ExportError::MissingProject(options.project_dir.clone()));
    }
    let slug = sanitize_slug(&options.app_name);
    let bundle_id = if options.bundle_id.trim().is_empty() {
        format!("com.ferrix.{slug}")
    } else {
        options.bundle_id.clone()
    };

    let (bundle_root, data_root, bin_dest) = resolve_bundle_paths(options, &slug);

    if bundle_root.exists() {
        fs::remove_dir_all(&bundle_root)?;
    }
    fs::create_dir_all(&data_root)?;

    let mut rel_files = Vec::new();
    let mut excluded_count = 0usize;
    collect_files(
        &options.project_dir,
        &options.project_dir,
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

    let manifest = ExportManifest {
        app_name: options.app_name.clone(),
        bundle_id,
        version: options.version.clone(),
        target: options.target,
        scene_entry: ".ferrix/sandbox.ron".into(),
        files: manifest_files,
    };
    let pretty = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut manifest_ron = ron::ser::to_string_pretty(&manifest, pretty)?;
    manifest_ron.push('\n');
    let manifest_sha256 = sha256_hex(manifest_ron.as_bytes());
    fs::write(data_root.join("export_manifest.ron"), &manifest_ron)?;

    Ok(ExportReport {
        bundle_root,
        target: options.target,
        file_count: manifest.files.len(),
        total_bytes,
        excluded_count,
        included_binary,
        manifest_sha256,
    })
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
}
