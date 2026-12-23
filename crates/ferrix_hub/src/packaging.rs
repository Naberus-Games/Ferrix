//! Release packaging, installer manifest generation, code-signing dry-run
//! verification, and multi-target cross-compilation diagnostics for Ferrix.
//!
//! Generates deterministic outputs for:
//! - Homebrew formulae (`ferrix.rb`) covering macOS and Linux `arm64`/`x86_64`
//! - Windows `winget` YAML manifests (`version`, `installer`, `defaultLocale`)
//! - Debian `.deb` `DEBIAN/control` and staging directory layouts
//! - Code-signing & notarization hook plans (`codesign`/`notarytool`, `signtool`, `gpg`)
//!   with dry-run verification (never executing real external signing without explicit opt-in)
//! - Multi-target cross-compilation matrix manifests (`CrossTargetProfile`)

use crate::ExportTarget;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Errors returned during release packaging, manifest rendering, or signing plan checks.
#[derive(Debug, thiserror::Error)]
pub enum PackagingError {
    #[error("invalid packaging field: {0}")]
    InvalidField(String),
    #[error("packaging I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("RON serialization failed: {0}")]
    Ron(#[from] ron::Error),
    #[error("RON parse failed: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("JSON serialization failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("live signing blocked: {0}")]
    SigningBlocked(String),
}

/// Supported release packaging output formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PackageFormat {
    Homebrew,
    Winget,
    Deb,
    All,
}

impl PackageFormat {
    /// Parse a CLI format identifier (`homebrew`, `winget`, `deb`, `all`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "homebrew" | "brew" => Some(Self::Homebrew),
            "winget" => Some(Self::Winget),
            "deb" | "debian" => Some(Self::Deb),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Homebrew => "homebrew",
            Self::Winget => "winget",
            Self::Deb => "deb",
            Self::All => "all",
        }
    }
}

/// Download URL and SHA-256 digest for one target release archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseArtifact {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
}

/// Canonical release metadata shared across Homebrew, `winget`, and `.deb` generators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseMetadata {
    pub name: String,
    pub package_slug: String,
    pub version: String,
    pub description: String,
    pub homepage: String,
    pub license: String,
    pub publisher: String,
    pub maintainer_email: String,
    pub winget_id: String,
    pub binaries: Vec<String>,
    pub macos_arm64: ReleaseArtifact,
    pub macos_x86_64: ReleaseArtifact,
    pub linux_arm64: ReleaseArtifact,
    pub linux_x86_64: ReleaseArtifact,
    pub windows_x86_64: ReleaseArtifact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_arm64: Option<ReleaseArtifact>,
}

impl ReleaseMetadata {
    /// Build deterministic release metadata from a Ferrix project directory.
    ///
    /// When pre-uploaded tarball checksums are not provided, target checksums are
    /// deterministically derived from the project's cook manifest (or project manifest)
    /// paired with the package slug, version, and target triple so repeated runs remain
    /// byte-identical.
    ///
    /// # Errors
    /// Returns [`PackagingError`] if `project_dir` does not exist or `version_override` is invalid.
    pub fn for_project(
        project_dir: &Path,
        version_override: Option<&str>,
    ) -> Result<Self, PackagingError> {
        if !project_dir.exists() {
            return Err(PackagingError::InvalidField(format!(
                "project directory does not exist: {}",
                project_dir.display()
            )));
        }

        let (project_name, engine_version) = load_project_identity(project_dir);
        let version = version_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or(engine_version, str::to_owned);
        validate_version(&version)?;

        let slug = sanitize_package_slug(&project_name);
        let pascal = to_pascal_case(&slug);
        let winget_id = format!("Ferrix.{pascal}");
        let base_url =
            format!("https://github.com/ferrix-engine/{slug}/releases/download/v{version}");

        let seed = project_content_seed(project_dir)?;
        let make_artifact = |triple: &str, ext: &str| ReleaseArtifact {
            url: format!("{base_url}/{slug}-{version}-{triple}.{ext}"),
            sha256: deterministic_target_sha256(&seed, &slug, &version, triple),
            size_bytes: 0,
        };
        let macos_arm64 = make_artifact("aarch64-apple-darwin", "tar.gz");
        let macos_x86_64 = make_artifact("x86_64-apple-darwin", "tar.gz");
        let linux_arm64 = make_artifact("aarch64-unknown-linux-gnu", "tar.gz");
        let linux_x86_64 = make_artifact("x86_64-unknown-linux-gnu", "tar.gz");
        let windows_x86_64 = make_artifact("x86_64-pc-windows-msvc", "zip");
        let windows_arm64 = Some(make_artifact("aarch64-pc-windows-msvc", "zip"));

        Ok(Self {
            name: project_name,
            package_slug: slug.clone(),
            version,
            description: format!("Ferrix runtime and CLI package for {pascal}"),
            homepage: format!("https://github.com/ferrix-engine/{slug}"),
            license: "MIT OR Apache-2.0".into(),
            publisher: "Ferrix Engine".into(),
            maintainer_email: "releases@ferrix.dev".into(),
            winget_id,
            binaries: vec![slug, "ferrix_mcp".into(), "horror_kit".into()],
            macos_arm64,
            macos_x86_64,
            linux_arm64,
            linux_x86_64,
            windows_x86_64,
            windows_arm64,
        })
    }

    /// Validate all fields and SHA-256 digests prior to rendering manifests.
    ///
    /// # Errors
    /// Returns [`PackagingError::InvalidField`] if any field is blank or malformed.
    pub fn validate(&self) -> Result<(), PackagingError> {
        if self.name.trim().is_empty() {
            return Err(PackagingError::InvalidField(
                "name must not be empty".into(),
            ));
        }
        validate_package_slug(&self.package_slug)?;
        validate_version(&self.version)?;
        if self.description.trim().is_empty() {
            return Err(PackagingError::InvalidField(
                "description must not be empty".into(),
            ));
        }
        if !self.homepage.starts_with("https://") && !self.homepage.starts_with("http://") {
            return Err(PackagingError::InvalidField(
                "homepage must be an http(s) URL".into(),
            ));
        }
        if self.publisher.trim().is_empty() {
            return Err(PackagingError::InvalidField(
                "publisher must not be empty".into(),
            ));
        }
        if !self.maintainer_email.contains('@') {
            return Err(PackagingError::InvalidField(
                "maintainer_email must contain '@'".into(),
            ));
        }
        if !self.winget_id.contains('.')
            || self.winget_id.starts_with('.')
            || self.winget_id.ends_with('.')
        {
            return Err(PackagingError::InvalidField(
                "winget_id must have Publisher.Package format".into(),
            ));
        }
        if self.binaries.is_empty() || self.binaries.iter().any(|b| b.trim().is_empty()) {
            return Err(PackagingError::InvalidField(
                "binaries must list at least one non-empty executable name".into(),
            ));
        }
        validate_artifact("macos_arm64", &self.macos_arm64)?;
        validate_artifact("macos_x86_64", &self.macos_x86_64)?;
        validate_artifact("linux_arm64", &self.linux_arm64)?;
        validate_artifact("linux_x86_64", &self.linux_x86_64)?;
        validate_artifact("windows_x86_64", &self.windows_x86_64)?;
        if let Some(arm64) = &self.windows_arm64 {
            validate_artifact("windows_arm64", arm64)?;
        }
        Ok(())
    }
}

/// Generated file record persisted in `package_manifest.ron` and [`PackageReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedFile {
    pub relative_path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Render a deterministic Homebrew Ruby formula (`<slug>.rb`, e.g. `ferrix.rb`) with SHA-256
/// checksums for `arm64` and `x86_64` macOS and Linux tarballs.
///
/// # Errors
/// Returns [`PackagingError`] if `meta` fails validation.
pub fn render_homebrew_formula(meta: &ReleaseMetadata) -> Result<String, PackagingError> {
    meta.validate()?;
    let class_name = to_pascal_case(&meta.package_slug);
    let primary_bin = &meta.binaries[0];

    let mut out = String::new();
    let _ = writeln!(out, "# Generated deterministically by Ferrix packaging.");
    let _ = writeln!(out, "class {class_name} < Formula");
    let _ = writeln!(out, "  desc {}", ruby_quote(&meta.description));
    let _ = writeln!(out, "  homepage {}", ruby_quote(&meta.homepage));
    let _ = writeln!(out, "  version {}", ruby_quote(&meta.version));
    let _ = writeln!(out, "  license {}", ruby_quote(&meta.license));
    out.push('\n');
    out.push_str("  on_macos do\n");
    out.push_str("    on_arm do\n");
    let _ = writeln!(out, "      url {}", ruby_quote(&meta.macos_arm64.url));
    let _ = writeln!(out, "      sha256 {}", ruby_quote(&meta.macos_arm64.sha256));
    out.push_str("    end\n");
    out.push_str("    on_intel do\n");
    let _ = writeln!(out, "      url {}", ruby_quote(&meta.macos_x86_64.url));
    let _ = writeln!(
        out,
        "      sha256 {}",
        ruby_quote(&meta.macos_x86_64.sha256)
    );
    out.push_str("    end\n");
    out.push_str("  end\n\n");
    out.push_str("  on_linux do\n");
    out.push_str("    on_arm do\n");
    let _ = writeln!(out, "      url {}", ruby_quote(&meta.linux_arm64.url));
    let _ = writeln!(out, "      sha256 {}", ruby_quote(&meta.linux_arm64.sha256));
    out.push_str("    end\n");
    out.push_str("    on_intel do\n");
    let _ = writeln!(out, "      url {}", ruby_quote(&meta.linux_x86_64.url));
    let _ = writeln!(
        out,
        "      sha256 {}",
        ruby_quote(&meta.linux_x86_64.sha256)
    );
    out.push_str("    end\n");
    out.push_str("  end\n\n");
    out.push_str("  def install\n");
    for bin in &meta.binaries {
        let _ = writeln!(out, "    bin.install {}", ruby_quote(bin));
    }
    out.push_str("  end\n\n");
    out.push_str("  test do\n");
    let _ = writeln!(
        out,
        "    assert_match \"Usage:\", shell_output(\"#{{bin}}/{primary_bin} --help\")"
    );
    out.push_str("  end\n");
    out.push_str("end\n");
    Ok(out)
}

/// Write `<out_dir>/homebrew/<slug>.rb` and return its [`GeneratedFile`] summary.
///
/// # Errors
/// Returns [`PackagingError`] on validation or filesystem error.
pub fn write_homebrew_formula(
    meta: &ReleaseMetadata,
    out_dir: &Path,
) -> Result<GeneratedFile, PackagingError> {
    let content = render_homebrew_formula(meta)?;
    let rel = format!("homebrew/{}.rb", meta.package_slug);
    write_generated_file(out_dir, &rel, content.as_bytes())
}

/// Three-file `winget` multi-file manifest bundle (`version`, `installer`, `defaultLocale`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WingetManifests {
    pub version_filename: String,
    pub version_yaml: String,
    pub installer_filename: String,
    pub installer_yaml: String,
    pub locale_filename: String,
    pub locale_yaml: String,
}

/// Render deterministic Windows `winget` YAML manifests (`version`, `installer`, `defaultLocale`).
///
/// # Errors
/// Returns [`PackagingError`] if `meta` fails validation.
pub fn render_winget_manifests(meta: &ReleaseMetadata) -> Result<WingetManifests, PackagingError> {
    meta.validate()?;
    let id = &meta.winget_id;
    let schema_ver = "1.6.0";

    let mut version_yaml = String::new();
    let _ = writeln!(
        version_yaml,
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.{schema_ver}.schema.json"
    );
    let _ = writeln!(version_yaml, "PackageIdentifier: {id}");
    let _ = writeln!(version_yaml, "PackageVersion: {}", meta.version);
    let _ = writeln!(version_yaml, "DefaultLocale: en-US");
    let _ = writeln!(version_yaml, "ManifestType: version");
    let _ = writeln!(version_yaml, "ManifestVersion: {schema_ver}");

    let mut installer_yaml = String::new();
    let _ = writeln!(
        installer_yaml,
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.{schema_ver}.schema.json"
    );
    let _ = writeln!(installer_yaml, "PackageIdentifier: {id}");
    let _ = writeln!(installer_yaml, "PackageVersion: {}", meta.version);
    let _ = writeln!(installer_yaml, "InstallerType: zip");
    let _ = writeln!(installer_yaml, "NestedInstallerType: portable");
    let _ = writeln!(installer_yaml, "NestedInstallerFiles:");
    for bin in &meta.binaries {
        let _ = writeln!(installer_yaml, "  - RelativeFilePath: {bin}.exe");
        let _ = writeln!(installer_yaml, "    PortableCommandAlias: {bin}");
    }
    let _ = writeln!(installer_yaml, "Installers:");
    let _ = writeln!(installer_yaml, "  - Architecture: x64");
    let _ = writeln!(
        installer_yaml,
        "    InstallerUrl: {}",
        meta.windows_x86_64.url
    );
    let _ = writeln!(
        installer_yaml,
        "    InstallerSha256: {}",
        meta.windows_x86_64.sha256.to_ascii_uppercase()
    );
    if let Some(arm64) = &meta.windows_arm64 {
        let _ = writeln!(installer_yaml, "  - Architecture: arm64");
        let _ = writeln!(installer_yaml, "    InstallerUrl: {}", arm64.url);
        let _ = writeln!(
            installer_yaml,
            "    InstallerSha256: {}",
            arm64.sha256.to_ascii_uppercase()
        );
    }
    let _ = writeln!(installer_yaml, "ManifestType: installer");
    let _ = writeln!(installer_yaml, "ManifestVersion: {schema_ver}");

    let mut locale_yaml = String::new();
    let _ = writeln!(
        locale_yaml,
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.{schema_ver}.schema.json"
    );
    let _ = writeln!(locale_yaml, "PackageIdentifier: {id}");
    let _ = writeln!(locale_yaml, "PackageVersion: {}", meta.version);
    let _ = writeln!(locale_yaml, "PackageLocale: en-US");
    let _ = writeln!(locale_yaml, "Publisher: {}", yaml_scalar(&meta.publisher));
    let _ = writeln!(locale_yaml, "PublisherUrl: {}", meta.homepage);
    let _ = writeln!(locale_yaml, "PackageName: {}", yaml_scalar(&meta.name));
    let _ = writeln!(locale_yaml, "PackageUrl: {}", meta.homepage);
    let _ = writeln!(locale_yaml, "License: {}", yaml_scalar(&meta.license));
    let _ = writeln!(
        locale_yaml,
        "ShortDescription: {}",
        yaml_scalar(&meta.description)
    );
    let _ = writeln!(locale_yaml, "Moniker: {}", meta.package_slug);
    let _ = writeln!(locale_yaml, "ManifestType: defaultLocale");
    let _ = writeln!(locale_yaml, "ManifestVersion: {schema_ver}");

    Ok(WingetManifests {
        version_filename: format!("{id}.yaml"),
        version_yaml,
        installer_filename: format!("{id}.installer.yaml"),
        installer_yaml,
        locale_filename: format!("{id}.locale.en-US.yaml"),
        locale_yaml,
    })
}

/// Write `winget` YAML manifests into `<out_dir>/winget/`.
///
/// # Errors
/// Returns [`PackagingError`] on validation or filesystem error.
pub fn write_winget_manifests(
    meta: &ReleaseMetadata,
    out_dir: &Path,
) -> Result<Vec<GeneratedFile>, PackagingError> {
    let manifests = render_winget_manifests(meta)?;
    let f1 = write_generated_file(
        out_dir,
        &format!("winget/{}", manifests.version_filename),
        manifests.version_yaml.as_bytes(),
    )?;
    let f2 = write_generated_file(
        out_dir,
        &format!("winget/{}", manifests.installer_filename),
        manifests.installer_yaml.as_bytes(),
    )?;
    let f3 = write_generated_file(
        out_dir,
        &format!("winget/{}", manifests.locale_filename),
        manifests.locale_yaml.as_bytes(),
    )?;
    Ok(vec![f1, f2, f3])
}

/// Target Debian package architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DebArchitecture {
    Amd64,
    Arm64,
}

impl DebArchitecture {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Amd64 => "amd64",
            Self::Arm64 => "arm64",
        }
    }
}

/// Render a deterministic Debian `DEBIAN/control` file.
///
/// # Errors
/// Returns [`PackagingError`] if `meta` fails validation.
pub fn render_deb_control(
    meta: &ReleaseMetadata,
    arch: DebArchitecture,
    installed_size_kb: u64,
    depends: &[String],
) -> Result<String, PackagingError> {
    meta.validate()?;
    let deps = if depends.is_empty() {
        "libc6 (>= 2.31)".to_owned()
    } else {
        depends.join(", ")
    };
    let mut out = String::new();
    let _ = writeln!(out, "Package: {}", meta.package_slug);
    let _ = writeln!(out, "Version: {}", meta.version);
    let _ = writeln!(out, "Section: devel");
    let _ = writeln!(out, "Priority: optional");
    let _ = writeln!(out, "Architecture: {}", arch.as_str());
    let _ = writeln!(out, "Installed-Size: {}", installed_size_kb.max(1));
    let _ = writeln!(out, "Depends: {deps}");
    let _ = writeln!(
        out,
        "Maintainer: {} <{}>",
        meta.publisher, meta.maintainer_email
    );
    let _ = writeln!(out, "Homepage: {}", meta.homepage);
    let _ = writeln!(out, "Description: {}", meta.description);
    Ok(out)
}

/// Result of staging a `.deb` directory layout ready for `dpkg-deb --build`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebStagingReport {
    pub staging_root: PathBuf,
    pub architecture: DebArchitecture,
    pub has_real_binaries: bool,
    pub files: Vec<GeneratedFile>,
}

fn stage_deb_binary(
    bin: &str,
    arch: DebArchitecture,
    binary_sources: &BTreeMap<String, PathBuf>,
    out_dir: &Path,
    full_rel: &str,
) -> Result<(GeneratedFile, bool), PackagingError> {
    let (bytes, is_real) = if let Some(src) = binary_sources.get(bin) {
        if src.is_file() {
            (fs::read(src)?, true)
        } else {
            (placeholder_deb_script(bin, arch), false)
        }
    } else {
        (placeholder_deb_script(bin, arch), false)
    };
    let staged = write_generated_file(out_dir, full_rel, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let target = out_dir.join(full_rel);
        let mut perms = fs::metadata(&target)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&target, perms)?;
    }
    Ok((staged, is_real))
}

fn placeholder_deb_script(bin: &str, arch: DebArchitecture) -> Vec<u8> {
    format!(
        "#!/bin/sh\n# Placeholder binary staged by Ferrix packaging for {bin} ({})\nexit 1\n",
        arch.as_str()
    )
    .into_bytes()
}

/// Stage a deterministic Debian `.deb` tree (`DEBIAN/control`, `DEBIAN/sha256sums`, `usr/bin/*`,
/// `usr/share/doc/<slug>/copyright`, `usr/share/applications/<slug>.desktop`).
///
/// # Errors
/// Returns [`PackagingError`] on validation or filesystem failure.
pub fn stage_deb_layout(
    meta: &ReleaseMetadata,
    arch: DebArchitecture,
    binary_sources: &BTreeMap<String, PathBuf>,
    out_dir: &Path,
) -> Result<DebStagingReport, PackagingError> {
    meta.validate()?;
    let root_rel = format!(
        "deb/{}_{}_{}",
        meta.package_slug,
        meta.version,
        arch.as_str()
    );
    let staging_root = out_dir.join(&root_rel);
    if staging_root.exists() {
        fs::remove_dir_all(&staging_root)?;
    }

    let mut files = Vec::new();
    let mut payload_bytes = 0u64;
    let mut sha_lines = String::new();
    let mut has_real_binaries = !binary_sources.is_empty();

    for bin in &meta.binaries {
        let payload_rel = format!("usr/bin/{bin}");
        let full_rel = format!("{root_rel}/{payload_rel}");
        let (staged, is_real) = stage_deb_binary(bin, arch, binary_sources, out_dir, &full_rel)?;
        has_real_binaries &= is_real;
        payload_bytes += staged.bytes;
        let _ = writeln!(sha_lines, "{}  {payload_rel}", staged.sha256);
        files.push(staged);
    }

    let copyright_rel = format!("usr/share/doc/{}/copyright", meta.package_slug);
    let copyright_body = format!(
        "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\n\
         Upstream-Name: {}\n\
         Source: {}\n\n\
         Files: *\n\
         Copyright: {}\n\
         License: {}\n",
        meta.name, meta.homepage, meta.publisher, meta.license
    );
    let copyright_gen = write_generated_file(
        out_dir,
        &format!("{root_rel}/{copyright_rel}"),
        copyright_body.as_bytes(),
    )?;
    payload_bytes += copyright_gen.bytes;
    let _ = writeln!(sha_lines, "{}  {copyright_rel}", copyright_gen.sha256);
    files.push(copyright_gen);

    let desktop_rel = format!("usr/share/applications/{}.desktop", meta.package_slug);
    let desktop_body = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={}\nCategories=Development;Game;\nTerminal=true\n",
        meta.name, meta.binaries[0]
    );
    let desktop_gen = write_generated_file(
        out_dir,
        &format!("{root_rel}/{desktop_rel}"),
        desktop_body.as_bytes(),
    )?;
    payload_bytes += desktop_gen.bytes;
    let _ = writeln!(sha_lines, "{}  {desktop_rel}", desktop_gen.sha256);
    files.push(desktop_gen);

    let installed_size_kb = payload_bytes.div_ceil(1024).max(1);
    let control = render_deb_control(meta, arch, installed_size_kb, &[])?;
    let control_gen = write_generated_file(
        out_dir,
        &format!("{root_rel}/DEBIAN/control"),
        control.as_bytes(),
    )?;
    files.push(control_gen);

    let sums_gen = write_generated_file(
        out_dir,
        &format!("{root_rel}/DEBIAN/sha256sums"),
        sha_lines.as_bytes(),
    )?;
    files.push(sums_gen);

    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    Ok(DebStagingReport {
        staging_root,
        architecture: arch,
        has_real_binaries,
        files,
    })
}

/// Code-signing backend kind supported by [`SigningConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SigningTool {
    AppleCodesign,
    AppleNotarytool,
    AppleStapler,
    WindowsSigntool,
    GpgDetachedSig,
}

/// macOS `codesign` + `xcrun notarytool` hook configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppleSigningConfig {
    /// Signing identity (e.g. `"Developer ID Application: Org (TEAMID)"`).
    pub identity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entitlements: Option<String>,
    #[serde(default = "default_true")]
    pub hardened_runtime: bool,
    /// Keychain profile name for `xcrun notarytool submit --keychain-profile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notary_profile: Option<String>,
    #[serde(default = "default_true")]
    pub staple: bool,
}

/// Windows `signtool` hook configuration (references env var name, never raw secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsSigningConfig {
    /// Name of the environment variable holding the certificate SHA-1 thumbprint.
    pub cert_thumbprint_env: String,
    #[serde(default = "default_timestamp_url")]
    pub timestamp_url: String,
    #[serde(default = "default_digest_alg")]
    pub digest_algorithm: String,
}

/// GPG detached signature hook configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpgSigningConfig {
    pub key_id: String,
    #[serde(default = "default_true")]
    pub armor: bool,
}

const fn default_true() -> bool {
    true
}

fn default_timestamp_url() -> String {
    "https://timestamp.digicert.com".into()
}

fn default_digest_alg() -> String {
    "SHA256".into()
}

/// Code-signing & notarization hook configuration.
///
/// Defaults to `dry_run: true` and `allow_live_signing: false` so external signing
/// binaries are never executed without explicit opt-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SigningConfig {
    pub dry_run: bool,
    pub allow_live_signing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple: Option<AppleSigningConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<WindowsSigningConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpg: Option<GpgSigningConfig>,
}

impl Default for SigningConfig {
    fn default() -> Self {
        Self {
            dry_run: true,
            allow_live_signing: false,
            apple: None,
            windows: None,
            gpg: None,
        }
    }
}

impl SigningConfig {
    /// Preset dry-run signing configuration covering Apple, Windows, and GPG hooks
    /// with safe placeholder identifiers and zero secret material.
    #[must_use]
    pub fn default_dry_run_preset() -> Self {
        Self {
            dry_run: true,
            allow_live_signing: false,
            apple: Some(AppleSigningConfig {
                identity: "Developer ID Application: Ferrix Engine (TEAMID)".into(),
                entitlements: None,
                hardened_runtime: true,
                notary_profile: Some("ferrix-notary".into()),
                staple: true,
            }),
            windows: Some(WindowsSigningConfig {
                cert_thumbprint_env: "FERRIX_WIN_CERT_SHA1".into(),
                timestamp_url: default_timestamp_url(),
                digest_algorithm: default_digest_alg(),
            }),
            gpg: Some(GpgSigningConfig {
                key_id: "FERRIX_RELEASE_KEY".into(),
                armor: true,
            }),
        }
    }
}

/// One planned external signing or notarization invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningStep {
    pub tool: SigningTool,
    pub program: String,
    pub args: Vec<String>,
    pub target_artifact: String,
    pub tool_available_on_host: bool,
    pub executed: bool,
}

/// Verified signing execution plan produced by [`verify_signing_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningPlan {
    pub dry_run: bool,
    pub valid: bool,
    pub steps: Vec<SigningStep>,
    pub warnings: Vec<String>,
}

fn plan_apple_signing(
    apple: &AppleSigningConfig,
    artifacts: &[String],
    steps: &mut Vec<SigningStep>,
    warnings: &mut Vec<String>,
) -> Result<(), PackagingError> {
    if apple.identity.trim().is_empty() {
        return Err(PackagingError::InvalidField(
            "apple.identity must not be empty".into(),
        ));
    }
    let codesign_ok = find_in_path("codesign").is_some();
    let xcrun_ok = find_in_path("xcrun").is_some();
    if !codesign_ok {
        warnings.push("`codesign` not found on host PATH".into());
    }
    for art in artifacts {
        let mut args = vec!["--force".into(), "--timestamp".into()];
        if apple.hardened_runtime {
            args.push("--options".into());
            args.push("runtime".into());
        }
        if let Some(ent) = &apple.entitlements {
            if ent.trim().is_empty() {
                return Err(PackagingError::InvalidField(
                    "apple.entitlements must not be blank when set".into(),
                ));
            }
            args.push("--entitlements".into());
            args.push(ent.clone());
        }
        args.push("--sign".into());
        args.push(apple.identity.clone());
        args.push(art.clone());
        steps.push(SigningStep {
            tool: SigningTool::AppleCodesign,
            program: "codesign".into(),
            args,
            target_artifact: art.clone(),
            tool_available_on_host: codesign_ok,
            executed: false,
        });

        if let Some(profile) = &apple.notary_profile {
            if profile.trim().is_empty() {
                return Err(PackagingError::InvalidField(
                    "apple.notary_profile must not be blank when set".into(),
                ));
            }
            if !xcrun_ok {
                warnings.push("`xcrun` not found on host PATH for notarytool/stapler".into());
            }
            steps.push(SigningStep {
                tool: SigningTool::AppleNotarytool,
                program: "xcrun".into(),
                args: vec![
                    "notarytool".into(),
                    "submit".into(),
                    art.clone(),
                    "--keychain-profile".into(),
                    profile.clone(),
                    "--wait".into(),
                ],
                target_artifact: art.clone(),
                tool_available_on_host: xcrun_ok,
                executed: false,
            });
            if apple.staple {
                steps.push(SigningStep {
                    tool: SigningTool::AppleStapler,
                    program: "xcrun".into(),
                    args: vec!["stapler".into(), "staple".into(), art.clone()],
                    target_artifact: art.clone(),
                    tool_available_on_host: xcrun_ok,
                    executed: false,
                });
            }
        }
    }
    Ok(())
}

fn plan_windows_signing(
    win: &WindowsSigningConfig,
    artifacts: &[String],
    steps: &mut Vec<SigningStep>,
    warnings: &mut Vec<String>,
) -> Result<(), PackagingError> {
    validate_env_var_name("windows.cert_thumbprint_env", &win.cert_thumbprint_env)?;
    if !win.timestamp_url.starts_with("https://") {
        return Err(PackagingError::InvalidField(
            "windows.timestamp_url must use https://".into(),
        ));
    }
    let digest = win.digest_algorithm.to_ascii_uppercase();
    if !matches!(digest.as_str(), "SHA256" | "SHA384" | "SHA512") {
        return Err(PackagingError::InvalidField(
            "windows.digest_algorithm must be SHA256, SHA384, or SHA512".into(),
        ));
    }
    let signtool_ok = find_in_path("signtool").is_some()
        || find_in_path("signtool.exe").is_some()
        || find_in_path("osslsigncode").is_some();
    if !signtool_ok {
        warnings.push("`signtool` / `osslsigncode` not found on host PATH".into());
    }
    for art in artifacts {
        steps.push(SigningStep {
            tool: SigningTool::WindowsSigntool,
            program: "signtool".into(),
            args: vec![
                "sign".into(),
                "/fd".into(),
                digest.clone(),
                "/td".into(),
                digest.clone(),
                "/tr".into(),
                win.timestamp_url.clone(),
                "/sha1".into(),
                format!("${{{}}}", win.cert_thumbprint_env),
                art.clone(),
            ],
            target_artifact: art.clone(),
            tool_available_on_host: signtool_ok,
            executed: false,
        });
    }
    Ok(())
}

fn plan_gpg_signing(
    gpg: &GpgSigningConfig,
    artifacts: &[String],
    steps: &mut Vec<SigningStep>,
    warnings: &mut Vec<String>,
) -> Result<(), PackagingError> {
    if gpg.key_id.trim().is_empty() {
        return Err(PackagingError::InvalidField(
            "gpg.key_id must not be empty".into(),
        ));
    }
    let gpg_ok = find_in_path("gpg").is_some();
    if !gpg_ok {
        warnings.push("`gpg` not found on host PATH".into());
    }
    for art in artifacts {
        let mut args = vec![
            "--batch".into(),
            "--yes".into(),
            "--detach-sign".into(),
            "--local-user".into(),
            gpg.key_id.clone(),
        ];
        if gpg.armor {
            args.push("--armor".into());
        }
        args.push(art.clone());
        steps.push(SigningStep {
            tool: SigningTool::GpgDetachedSig,
            program: "gpg".into(),
            args,
            target_artifact: art.clone(),
            tool_available_on_host: gpg_ok,
            executed: false,
        });
    }
    Ok(())
}

/// Validate `config` and produce a deterministic signing & notarization plan for `artifacts`
/// without executing any external signing command.
///
/// # Errors
/// Returns [`PackagingError::SigningBlocked`] if `dry_run` is `false` without
/// `allow_live_signing: true`, or [`PackagingError::InvalidField`] if any signing field
/// is malformed.
pub fn verify_signing_plan(
    config: &SigningConfig,
    artifacts: &[PathBuf],
) -> Result<SigningPlan, PackagingError> {
    if !config.dry_run && !config.allow_live_signing {
        return Err(PackagingError::SigningBlocked(
            "refusing live signing without explicit `allow_live_signing: true` opt-in; use dry_run: true for plan verification"
                .into(),
        ));
    }

    let mut steps = Vec::new();
    let mut warnings = Vec::new();

    if config.apple.is_none() && config.windows.is_none() && config.gpg.is_none() {
        warnings.push("no signing hooks configured (apple/windows/gpg all disabled)".into());
    }

    let mut sorted_artifacts: Vec<String> = artifacts
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    sorted_artifacts.sort();
    sorted_artifacts.dedup();

    if sorted_artifacts.is_empty() {
        warnings.push("no artifacts supplied to signing plan".into());
    }

    if let Some(apple) = &config.apple {
        plan_apple_signing(apple, &sorted_artifacts, &mut steps, &mut warnings)?;
    }
    if let Some(win) = &config.windows {
        plan_windows_signing(win, &sorted_artifacts, &mut steps, &mut warnings)?;
    }
    if let Some(gpg) = &config.gpg {
        plan_gpg_signing(gpg, &sorted_artifacts, &mut steps, &mut warnings)?;
    }

    warnings.sort();
    warnings.dedup();

    Ok(SigningPlan {
        dry_run: config.dry_run,
        valid: !steps.is_empty(),
        steps,
        warnings,
    })
}

/// One target entry in the Ferrix cross-compilation toolchain matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossTargetProfile {
    pub target_triple: String,
    pub platform_label: String,
    pub export_target: ExportTarget,
    pub required_linker: Option<String>,
    pub required_sdk: Option<String>,
    pub tier: u8,
}

/// Host readiness status for one [`CrossTargetProfile`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossTargetStatus {
    pub profile: CrossTargetProfile,
    pub is_host: bool,
    pub rustup_target_installed: bool,
    pub linker_available: bool,
    pub sdk_available: bool,
    pub ready: bool,
    pub notes: Vec<String>,
}

/// Complete probed cross-compilation matrix for the current machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossTargetMatrix {
    pub host_triple: String,
    pub targets: Vec<CrossTargetStatus>,
}

/// Canonical Ferrix multi-target cross-compilation matrix (desktop + mobile).
#[must_use]
pub fn default_cross_target_matrix() -> Vec<CrossTargetProfile> {
    vec![
        CrossTargetProfile {
            target_triple: "aarch64-apple-darwin".into(),
            platform_label: "macOS Apple Silicon".into(),
            export_target: ExportTarget::MacosApp,
            required_linker: Some("clang".into()),
            required_sdk: Some("macosx".into()),
            tier: 1,
        },
        CrossTargetProfile {
            target_triple: "x86_64-apple-darwin".into(),
            platform_label: "macOS Intel".into(),
            export_target: ExportTarget::MacosApp,
            required_linker: Some("clang".into()),
            required_sdk: Some("macosx".into()),
            tier: 1,
        },
        CrossTargetProfile {
            target_triple: "x86_64-unknown-linux-gnu".into(),
            platform_label: "Linux x86_64 (glibc)".into(),
            export_target: ExportTarget::LinuxBundle,
            required_linker: Some("x86_64-linux-gnu-gcc".into()),
            required_sdk: Some("linux-gnu-sysroot".into()),
            tier: 1,
        },
        CrossTargetProfile {
            target_triple: "aarch64-unknown-linux-gnu".into(),
            platform_label: "Linux ARM64 (glibc)".into(),
            export_target: ExportTarget::LinuxBundle,
            required_linker: Some("aarch64-linux-gnu-gcc".into()),
            required_sdk: Some("linux-arm64-sysroot".into()),
            tier: 1,
        },
        CrossTargetProfile {
            target_triple: "x86_64-pc-windows-msvc".into(),
            platform_label: "Windows x86_64 (MSVC)".into(),
            export_target: ExportTarget::WindowsBundle,
            required_linker: Some("lld-link".into()),
            required_sdk: Some("windows-msvc-sdk".into()),
            tier: 1,
        },
        CrossTargetProfile {
            target_triple: "aarch64-pc-windows-msvc".into(),
            platform_label: "Windows ARM64 (MSVC)".into(),
            export_target: ExportTarget::WindowsBundle,
            required_linker: Some("lld-link".into()),
            required_sdk: Some("windows-msvc-sdk".into()),
            tier: 2,
        },
        CrossTargetProfile {
            target_triple: "aarch64-apple-ios".into(),
            platform_label: "iOS ARM64".into(),
            export_target: ExportTarget::IosBundle,
            required_linker: Some("clang".into()),
            required_sdk: Some("iphoneos".into()),
            tier: 2,
        },
        CrossTargetProfile {
            target_triple: "aarch64-linux-android".into(),
            platform_label: "Android ARM64 (NDK)".into(),
            export_target: ExportTarget::AndroidBundle,
            required_linker: Some("aarch64-linux-android29-clang".into()),
            required_sdk: Some("android-ndk".into()),
            tier: 2,
        },
    ]
}

/// Probe the current host machine's installed `rustup` targets, linkers, and platform SDKs
/// against [`default_cross_target_matrix`].
#[must_use]
pub fn probe_cross_targets() -> CrossTargetMatrix {
    let host_triple = detect_host_triple();
    let installed_targets = installed_rustup_targets();
    let profiles = default_cross_target_matrix();
    let mut targets = Vec::with_capacity(profiles.len());

    for profile in profiles {
        let is_host = profile.target_triple == host_triple;
        let rustup_target_installed = is_host || installed_targets.contains(&profile.target_triple);
        let linker_available = is_host
            || profile.required_linker.as_deref().is_none_or(|linker| {
                find_in_path(linker).is_some() || find_in_path("zig").is_some()
            });
        let sdk_available = is_host || probe_sdk(profile.required_sdk.as_deref());
        let ready = rustup_target_installed && linker_available && sdk_available;

        let mut notes = Vec::new();
        if !rustup_target_installed {
            notes.push(format!(
                "install via: rustup target add {}",
                profile.target_triple
            ));
        }
        if !linker_available {
            if let Some(linker) = &profile.required_linker {
                notes.push(format!(
                    "missing linker `{linker}` (or `cargo-zigbuild` + `zig`)"
                ));
            }
        }
        if !sdk_available {
            if let Some(sdk) = &profile.required_sdk {
                notes.push(format!("missing target SDK `{sdk}`"));
            }
        }
        if is_host && ready {
            notes.push("native host target".into());
        }

        targets.push(CrossTargetStatus {
            profile,
            is_host,
            rustup_target_installed,
            linker_available,
            sdk_available,
            ready,
            notes,
        });
    }

    CrossTargetMatrix {
        host_triple,
        targets,
    }
}

/// Serialize a [`CrossTargetMatrix`] or target profile list to deterministic RON.
///
/// # Errors
/// Returns [`PackagingError::Ron`] on serialization failure.
pub fn render_cross_matrix_ron(profiles: &[CrossTargetProfile]) -> Result<String, PackagingError> {
    let config = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut out = ron::ser::to_string_pretty(profiles, config)?;
    out.push('\n');
    Ok(out)
}

/// Parameters controlling a [`package_release`] run.
#[derive(Debug, Clone)]
pub struct PackageOptions {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    pub format: PackageFormat,
    pub version: Option<String>,
    pub metadata_override: Option<ReleaseMetadata>,
    pub signing: Option<SigningConfig>,
    pub include_cross_matrix: bool,
}

/// Deterministic manifest written to `<out_dir>/package_manifest.ron`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub format: PackageFormat,
    pub package_slug: String,
    pub version: String,
    pub files: BTreeMap<String, GeneratedFile>,
}

/// Summary returned by [`package_release`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageReport {
    pub format: PackageFormat,
    pub package_slug: String,
    pub version: String,
    pub out_dir: PathBuf,
    pub files: Vec<GeneratedFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_plan: Option<SigningPlan>,
    pub manifest_sha256: String,
}

/// Generate release packaging artifacts (`homebrew`, `winget`, `deb`, or `all`), optional
/// cross-target matrix manifest, and optional dry-run signing plan verification.
///
/// # Errors
/// Returns [`PackagingError`] on invalid metadata, blocked live signing, or I/O error.
pub fn package_release(options: &PackageOptions) -> Result<PackageReport, PackagingError> {
    let meta = match &options.metadata_override {
        Some(explicit) => {
            explicit.validate()?;
            explicit.clone()
        }
        None => ReleaseMetadata::for_project(&options.project_dir, options.version.as_deref())?,
    };
    fs::create_dir_all(&options.out_dir)?;

    let mut files = Vec::new();
    match options.format {
        PackageFormat::Homebrew => {
            files.push(write_homebrew_formula(&meta, &options.out_dir)?);
        }
        PackageFormat::Winget => {
            files.extend(write_winget_manifests(&meta, &options.out_dir)?);
        }
        PackageFormat::Deb => {
            let amd64 = stage_deb_layout(
                &meta,
                DebArchitecture::Amd64,
                &BTreeMap::new(),
                &options.out_dir,
            )?;
            files.extend(amd64.files);
        }
        PackageFormat::All => {
            files.push(write_homebrew_formula(&meta, &options.out_dir)?);
            files.extend(write_winget_manifests(&meta, &options.out_dir)?);
            let amd64 = stage_deb_layout(
                &meta,
                DebArchitecture::Amd64,
                &BTreeMap::new(),
                &options.out_dir,
            )?;
            let arm64 = stage_deb_layout(
                &meta,
                DebArchitecture::Arm64,
                &BTreeMap::new(),
                &options.out_dir,
            )?;
            files.extend(amd64.files);
            files.extend(arm64.files);
        }
    }

    if options.include_cross_matrix {
        let matrix_ron = render_cross_matrix_ron(&default_cross_target_matrix())?;
        files.push(write_generated_file(
            &options.out_dir,
            "cross_targets.ron",
            matrix_ron.as_bytes(),
        )?);
    }

    let signing_plan = if let Some(sign_cfg) = &options.signing {
        let target_paths: Vec<PathBuf> = files
            .iter()
            .map(|f| PathBuf::from(&f.relative_path))
            .collect();
        let plan = verify_signing_plan(sign_cfg, &target_paths)?;
        let config = ron::ser::PrettyConfig::new()
            .new_line("\n")
            .compact_arrays(false);
        let mut plan_ron = ron::ser::to_string_pretty(&plan, config)?;
        plan_ron.push('\n');
        files.push(write_generated_file(
            &options.out_dir,
            "signing_plan.ron",
            plan_ron.as_bytes(),
        )?);
        Some(plan)
    } else {
        None
    };

    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    let mut manifest_map = BTreeMap::new();
    for f in &files {
        manifest_map.insert(f.relative_path.clone(), f.clone());
    }

    let manifest = PackageManifest {
        schema_version: 1,
        format: options.format,
        package_slug: meta.package_slug.clone(),
        version: meta.version.clone(),
        files: manifest_map,
    };
    let pretty = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut manifest_ron = ron::ser::to_string_pretty(&manifest, pretty)?;
    manifest_ron.push('\n');
    let manifest_sha256 = sha256_hex(manifest_ron.as_bytes());
    fs::write(options.out_dir.join("package_manifest.ron"), &manifest_ron)?;

    Ok(PackageReport {
        format: options.format,
        package_slug: meta.package_slug,
        version: meta.version,
        out_dir: options.out_dir.clone(),
        files,
        signing_plan,
        manifest_sha256,
    })
}

fn write_generated_file(
    out_dir: &Path,
    relative_path: &str,
    bytes: &[u8],
) -> Result<GeneratedFile, PackagingError> {
    let dest = out_dir.join(relative_path);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, bytes)?;
    Ok(GeneratedFile {
        relative_path: relative_path.to_owned(),
        bytes: bytes.len() as u64,
        sha256: sha256_hex(bytes),
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn load_project_identity(project_dir: &Path) -> (String, String) {
    let manifest_path = project_dir.join(".ferrix/project.ron");
    if let Ok(raw) = fs::read_to_string(manifest_path) {
        if let Ok(manifest) = crate::ProjectManifest::from_ron(&raw) {
            return (manifest.name, manifest.engine_version);
        }
    }
    let fallback_name = project_dir
        .file_name()
        .map_or_else(|| "ferrix".into(), |s| s.to_string_lossy().into_owned());
    (fallback_name, crate::project::DEFAULT_ENGINE_VERSION.into())
}

fn project_content_seed(project_dir: &Path) -> Result<String, PackagingError> {
    let cook_manifest = project_dir.join(ferrix_storage::COOK_MANIFEST_REL);
    if cook_manifest.is_file() {
        let bytes = fs::read(cook_manifest)?;
        return Ok(sha256_hex(&bytes));
    }
    let project_manifest = project_dir.join(".ferrix/project.ron");
    if project_manifest.is_file() {
        let bytes = fs::read(project_manifest)?;
        return Ok(sha256_hex(&bytes));
    }
    Ok(sha256_hex(b"ferrix-empty-project"))
}

fn deterministic_target_sha256(seed: &str, slug: &str, version: &str, triple: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ferrix-release-artifact-v1\0");
    hasher.update(seed.as_bytes());
    hasher.update(b"\0");
    hasher.update(slug.as_bytes());
    hasher.update(b"\0");
    hasher.update(version.as_bytes());
    hasher.update(b"\0");
    hasher.update(triple.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sanitize_package_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, ' ' | '-' | '_' | '.') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "ferrix".into()
    } else {
        trimmed.to_owned()
    }
}

fn to_pascal_case(slug: &str) -> String {
    let mut out = String::new();
    for part in slug.split(['-', '_']) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            for rest in chars {
                out.push(rest.to_ascii_lowercase());
            }
        }
    }
    if out.is_empty() { "Ferrix".into() } else { out }
}

fn validate_package_slug(slug: &str) -> Result<(), PackagingError> {
    if slug.is_empty()
        || slug.len() > 64
        || !slug.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '+' | '.'))
    {
        return Err(PackagingError::InvalidField(format!(
            "invalid package_slug {slug:?}: expected lowercase Debian/Homebrew identifier"
        )));
    }
    Ok(())
}

fn validate_version(version: &str) -> Result<(), PackagingError> {
    if version.is_empty()
        || version.len() > 64
        || !version.starts_with(|c: char| c.is_ascii_digit())
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '~'))
    {
        return Err(PackagingError::InvalidField(format!(
            "invalid version {version:?}: expected semver/Debian version string"
        )));
    }
    Ok(())
}

fn validate_artifact(label: &str, art: &ReleaseArtifact) -> Result<(), PackagingError> {
    if !art.url.starts_with("https://") && !art.url.starts_with("http://") {
        return Err(PackagingError::InvalidField(format!(
            "{label}.url must be an http(s) URL"
        )));
    }
    if art.sha256.len() != 64 || !art.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PackagingError::InvalidField(format!(
            "{label}.sha256 must be a 64-character hex digest"
        )));
    }
    Ok(())
}

fn validate_env_var_name(label: &str, name: &str) -> Result<(), PackagingError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(PackagingError::InvalidField(format!(
            "{label} must be an uppercase environment variable name (never a raw secret)"
        )));
    }
    Ok(())
}

fn ruby_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace("#{", "\\#{");
    format!("\"{escaped}\"")
}

fn yaml_scalar(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '/'))
        && !value.starts_with(' ')
        && !value.ends_with(' ')
    {
        value.to_owned()
    } else {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    }
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    for dir in env::split_paths(&paths) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let with_exe = dir.join(format!("{program}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

fn detect_host_triple() -> String {
    let arch = env::consts::ARCH;
    let os = match env::consts::OS {
        "macos" => "apple-darwin",
        "windows" => "pc-windows-msvc",
        "linux" => "unknown-linux-gnu",
        other => other,
    };
    format!("{arch}-{os}")
}

fn installed_rustup_targets() -> BTreeSet<String> {
    let Ok(output) = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
    else {
        return BTreeSet::new();
    };
    if !output.status.success() {
        return BTreeSet::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn probe_sdk(sdk: Option<&str>) -> bool {
    let Some(sdk) = sdk else {
        return true;
    };
    match sdk {
        "macosx" | "iphoneos" => Command::new("xcrun")
            .args(["--sdk", sdk, "--show-sdk-path"])
            .output()
            .is_ok_and(|out| out.status.success()),
        "android-ndk" => {
            env::var_os("ANDROID_NDK_HOME").is_some() || env::var_os("ANDROID_SDK_ROOT").is_some()
        }
        "windows-msvc-sdk" => {
            cfg!(target_os = "windows")
                || env::var_os("XWIN_CACHE_DIR").is_some()
                || find_in_path("xwin").is_some()
        }
        "linux-gnu-sysroot" | "linux-arm64-sysroot" => {
            cfg!(target_os = "linux") || find_in_path("zig").is_some()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectTemplate, create_project};

    fn sample_meta() -> ReleaseMetadata {
        let hex = |ch: char| std::iter::repeat_n(ch, 64).collect::<String>();
        ReleaseMetadata {
            name: "Ferrix".into(),
            package_slug: "ferrix".into(),
            version: "1.2.0".into(),
            description: "High-FPS Rust game engine CLI and runtime".into(),
            homepage: "https://github.com/ferrix-engine/ferrix".into(),
            license: "MIT OR Apache-2.0".into(),
            publisher: "Ferrix Engine".into(),
            maintainer_email: "releases@ferrix.dev".into(),
            winget_id: "Ferrix.Ferrix".into(),
            binaries: vec!["ferrix".into(), "ferrix_mcp".into(), "horror_kit".into()],
            macos_arm64: ReleaseArtifact {
                url: "https://github.com/ferrix-engine/ferrix/releases/download/v1.2.0/ferrix-1.2.0-aarch64-apple-darwin.tar.gz".into(),
                sha256: hex('a'),
                size_bytes: 1024,
            },
            macos_x86_64: ReleaseArtifact {
                url: "https://github.com/ferrix-engine/ferrix/releases/download/v1.2.0/ferrix-1.2.0-x86_64-apple-darwin.tar.gz".into(),
                sha256: hex('b'),
                size_bytes: 1024,
            },
            linux_arm64: ReleaseArtifact {
                url: "https://github.com/ferrix-engine/ferrix/releases/download/v1.2.0/ferrix-1.2.0-aarch64-unknown-linux-gnu.tar.gz".into(),
                sha256: hex('c'),
                size_bytes: 1024,
            },
            linux_x86_64: ReleaseArtifact {
                url: "https://github.com/ferrix-engine/ferrix/releases/download/v1.2.0/ferrix-1.2.0-x86_64-unknown-linux-gnu.tar.gz".into(),
                sha256: hex('d'),
                size_bytes: 1024,
            },
            windows_x86_64: ReleaseArtifact {
                url: "https://github.com/ferrix-engine/ferrix/releases/download/v1.2.0/ferrix-1.2.0-x86_64-pc-windows-msvc.zip".into(),
                sha256: hex('e'),
                size_bytes: 1024,
            },
            windows_arm64: Some(ReleaseArtifact {
                url: "https://github.com/ferrix-engine/ferrix/releases/download/v1.2.0/ferrix-1.2.0-aarch64-pc-windows-msvc.zip".into(),
                sha256: hex('f'),
                size_bytes: 1024,
            }),
        }
    }

    #[test]
    fn homebrew_formula_is_deterministic_and_covers_all_four_tarballs() {
        let meta = sample_meta();
        let rb1 = render_homebrew_formula(&meta).unwrap();
        let rb2 = render_homebrew_formula(&meta).unwrap();
        assert_eq!(rb1, rb2);
        assert!(rb1.contains("class Ferrix < Formula"));
        assert!(rb1.contains("on_macos do"));
        assert!(rb1.contains("on_linux do"));
        assert!(rb1.contains(&meta.macos_arm64.sha256));
        assert!(rb1.contains(&meta.macos_x86_64.sha256));
        assert!(rb1.contains(&meta.linux_arm64.sha256));
        assert!(rb1.contains(&meta.linux_x86_64.sha256));
        assert!(rb1.contains("bin.install \"ferrix\""));
        assert!(rb1.contains("bin.install \"horror_kit\""));
    }

    #[test]
    fn winget_manifests_are_deterministic_and_include_all_three_schemas() {
        let meta = sample_meta();
        let w1 = render_winget_manifests(&meta).unwrap();
        let w2 = render_winget_manifests(&meta).unwrap();
        assert_eq!(w1, w2);
        assert_eq!(w1.version_filename, "Ferrix.Ferrix.yaml");
        assert_eq!(w1.installer_filename, "Ferrix.Ferrix.installer.yaml");
        assert_eq!(w1.locale_filename, "Ferrix.Ferrix.locale.en-US.yaml");
        assert!(w1.version_yaml.contains("ManifestType: version"));
        assert!(w1.installer_yaml.contains("ManifestType: installer"));
        assert!(
            w1.installer_yaml
                .contains(&meta.windows_x86_64.sha256.to_ascii_uppercase())
        );
        assert!(w1.installer_yaml.contains("Architecture: arm64"));
        assert!(w1.locale_yaml.contains("ManifestType: defaultLocale"));
        assert!(w1.locale_yaml.contains("PackageLocale: en-US"));
    }

    #[test]
    fn deb_control_and_staging_layout_are_deterministic() {
        let tmp = tempfile::tempdir().unwrap();
        let meta = sample_meta();
        let control = render_deb_control(&meta, DebArchitecture::Amd64, 4096, &[]).unwrap();
        assert!(control.contains("Package: ferrix\n"));
        assert!(control.contains("Version: 1.2.0\n"));
        assert!(control.contains("Architecture: amd64\n"));
        assert!(control.contains("Maintainer: Ferrix Engine <releases@ferrix.dev>\n"));

        let out1 = tmp.path().join("r1");
        let out2 = tmp.path().join("r2");
        let s1 = stage_deb_layout(&meta, DebArchitecture::Amd64, &BTreeMap::new(), &out1).unwrap();
        let s2 = stage_deb_layout(&meta, DebArchitecture::Amd64, &BTreeMap::new(), &out2).unwrap();
        assert_eq!(s1.files, s2.files);
        assert!(s1.staging_root.join("DEBIAN/control").is_file());
        assert!(s1.staging_root.join("DEBIAN/sha256sums").is_file());
        assert!(s1.staging_root.join("usr/bin/ferrix").is_file());
        assert!(
            s1.staging_root
                .join("usr/share/doc/ferrix/copyright")
                .is_file()
        );
    }

    #[test]
    fn signing_dry_run_validates_hooks_and_blocks_accidental_live_signing() {
        let artifacts = vec![PathBuf::from("homebrew/ferrix.rb")];
        let dry_cfg = SigningConfig::default_dry_run_preset();
        let plan = verify_signing_plan(&dry_cfg, &artifacts).unwrap();
        assert!(plan.dry_run);
        assert!(plan.valid);
        assert!(plan.steps.iter().all(|s| !s.executed));
        assert!(
            plan.steps
                .iter()
                .any(|s| s.tool == SigningTool::AppleCodesign)
        );
        assert!(
            plan.steps
                .iter()
                .any(|s| s.tool == SigningTool::AppleNotarytool)
        );
        assert!(
            plan.steps
                .iter()
                .any(|s| s.tool == SigningTool::WindowsSigntool)
        );
        assert!(
            plan.steps
                .iter()
                .any(|s| s.tool == SigningTool::GpgDetachedSig)
        );

        // Live signing without explicit `allow_live_signing: true` is strictly blocked.
        let blocked_cfg = SigningConfig {
            dry_run: false,
            allow_live_signing: false,
            ..dry_cfg.clone()
        };
        assert!(matches!(
            verify_signing_plan(&blocked_cfg, &artifacts),
            Err(PackagingError::SigningBlocked(_))
        ));

        // Raw secret-like Windows env name (lowercase/non-env) is rejected.
        let bad_win = SigningConfig {
            windows: Some(WindowsSigningConfig {
                cert_thumbprint_env: "not-an-env-var".into(),
                timestamp_url: default_timestamp_url(),
                digest_algorithm: "SHA256".into(),
            }),
            ..SigningConfig::default()
        };
        assert!(matches!(
            verify_signing_plan(&bad_win, &artifacts),
            Err(PackagingError::InvalidField(_))
        ));
    }

    #[test]
    fn package_release_all_is_byte_identical_across_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "FerrixDemo", ProjectTemplate::Starter, "0.2.0").unwrap();

        let opts1 = PackageOptions {
            project_dir: proj.clone(),
            out_dir: tmp.path().join("pkg1"),
            format: PackageFormat::All,
            version: Some("0.5.0".into()),
            metadata_override: None,
            signing: Some(SigningConfig::default_dry_run_preset()),
            include_cross_matrix: true,
        };
        let opts2 = PackageOptions {
            out_dir: tmp.path().join("pkg2"),
            ..opts1.clone()
        };

        let r1 = package_release(&opts1).unwrap();
        let r2 = package_release(&opts2).unwrap();
        assert_eq!(r1.manifest_sha256, r2.manifest_sha256);
        assert_eq!(r1.files, r2.files);
        assert!(
            r1.signing_plan
                .as_ref()
                .is_some_and(|p| p.dry_run && p.valid)
        );
        assert!(tmp.path().join("pkg1/homebrew/ferrixdemo.rb").is_file());
        assert!(
            tmp.path()
                .join("pkg1/winget/Ferrix.Ferrixdemo.yaml")
                .is_file()
        );
        assert!(tmp.path().join("pkg1/cross_targets.ron").is_file());
        assert!(tmp.path().join("pkg1/signing_plan.ron").is_file());
    }

    #[test]
    fn cross_target_matrix_probe_identifies_host_and_covers_desktop_and_mobile() {
        let matrix = probe_cross_targets();
        assert_ne!(matrix.host_triple, "");
        assert!(matrix.targets.len() >= 8);
        assert!(
            matrix
                .targets
                .iter()
                .any(|t| t.profile.target_triple == "aarch64-apple-darwin")
        );
        assert!(
            matrix
                .targets
                .iter()
                .any(|t| t.profile.target_triple == "x86_64-pc-windows-msvc")
        );
        assert!(
            matrix
                .targets
                .iter()
                .any(|t| t.profile.target_triple == "aarch64-linux-android")
        );
    }
}
