//! Blender 5.0+ executable/add-on discovery, installation, MCP/headless tool execution,
//! and incremental multi-collection `.blend` -> `.glb` + `.ron` export for Ferrix CLI.
use crate::project::CliError;
use ferrix_storage::{AssetEntry, AssetFormat, AssetLock, sha256_hex};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Minimum supported Blender major version.
pub const MIN_BLENDER_MAJOR: u32 = 5;

/// Maximum JSON request size accepted by the Blender MCP TCP server (512 KiB).
pub const MAX_REQUEST_BYTES: usize = 524_288;

/// Maximum JSON response size accepted from the Blender MCP TCP server (1 MiB).
pub const MAX_RESPONSE_BYTES: usize = 1_048_576;

/// Project-relative cache file recording incremental `.blend` export hashes and outputs.
pub const EXPORT_STATE_REL: &str = ".ferrix_cache/blender_export_state.ron";

/// Schema version for [`BlenderExportState`].
pub const EXPORT_STATE_VERSION: u32 = 1;

const EXPORT_JSON_PREFIX: &str = "__FERRIX_EXPORT__:";
const EXEC_RESULT_PREFIX: &str = "__FERRIX_RESULT__:";
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const TCP_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const TCP_READ_TIMEOUT: Duration = Duration::from_secs(60);

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Status of the Ferrix Blender AI MCP Add-on package in the local workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderAddonStatus {
    pub source_dir: Option<PathBuf>,
    pub zip_path: Option<PathBuf>,
    pub installed_dir: Option<PathBuf>,
}

/// Reachability and validation status of the live Blender MCP TCP session file.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderLiveSessionStatus {
    pub session_file: PathBuf,
    pub exists: bool,
    pub port: Option<u16>,
    pub token_valid: bool,
    pub reachable: bool,
    pub active: bool,
}

/// Structured diagnostics returned by [`blender_doctor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderDoctorReport {
    pub executable: Option<PathBuf>,
    pub version: Option<(u32, u32, u32)>,
    pub version_string: Option<String>,
    pub version_ok: bool,
    pub addons_dir: Option<PathBuf>,
    pub addon_status: BlenderAddonStatus,
    pub manifest_version: Option<String>,
    pub source_manifest_version: Option<String>,
    pub installed_manifest_version: Option<String>,
    pub live_session: BlenderLiveSessionStatus,
}

/// Request options for [`exec_blender_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlenderExecOptions {
    pub tool: String,
    pub args: serde_json::Value,
    pub blend_path: Option<PathBuf>,
    pub headless: bool,
    pub save_blend: bool,
}

/// Options for [`export_blender_project`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlenderExportOptions {
    pub project_dir: PathBuf,
    pub blend_file: Option<PathBuf>,
    pub scene_name: Option<String>,
    pub changed_only: bool,
    pub save_ids: bool,
}

/// One exported `.glb` payload reported by `tools/export_glb.py`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderExportedGlb {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub triangles: u64,
    pub timeline: String,
    pub pack: String,
    pub quality_tier: String,
    #[serde(default)]
    pub instanced: bool,
}

/// Per-`.blend` export outcome included in [`BlenderExportReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderExportSceneResult {
    pub blend_file: String,
    pub scene: String,
    pub scene_ron: String,
    pub overrides_ron: String,
    pub entities: usize,
    pub glb_files: Vec<BlenderExportedGlb>,
    pub warnings: Vec<String>,
    pub skipped: bool,
}

/// Aggregate result of [`export_blender_project`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderExportReport {
    pub project_dir: PathBuf,
    pub exported_count: usize,
    pub skipped_count: usize,
    pub registered_glbs: usize,
    pub scenes: Vec<BlenderExportSceneResult>,
    pub warnings: Vec<String>,
}

/// Cached incremental export entry persisted in `.ferrix_cache/blender_export_state.ron`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderExportStateEntry {
    pub blend_sha256: String,
    pub scene: String,
    pub scene_ron: String,
    pub overrides_ron: String,
    pub entities: usize,
    pub glb_files: Vec<BlenderExportedGlb>,
}

/// Incremental Blender export state persisted under `.ferrix_cache/blender_export_state.ron`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderExportState {
    pub version: u32,
    pub entries: BTreeMap<String, BlenderExportStateEntry>,
}

impl Default for BlenderExportState {
    fn default() -> Self {
        Self {
            version: EXPORT_STATE_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct SessionFile {
    port: u16,
    token: String,
}

#[derive(Debug, Deserialize)]
struct ExportEnvelope {
    scene: String,
    scene_ron: String,
    overrides_ron: String,
    entities: usize,
    #[serde(default)]
    glb_files: Vec<BlenderExportedGlb>,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostOs {
    MacOs,
    Windows,
    Linux,
}

impl HostOs {
    const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

struct TempRunnerDir(PathBuf);

impl TempRunnerDir {
    fn create() -> Result<Self, CliError> {
        let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            env::temp_dir().join(format!("ferrix_blender_exec_{}_{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRunnerDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn io_other(msg: impl Into<String>) -> CliError {
    CliError::Io(io::Error::other(msg.into()))
}

fn io_invalid_input(msg: impl Into<String>) -> CliError {
    CliError::Io(io::Error::new(io::ErrorKind::InvalidInput, msg.into()))
}

/// Locate the Ferrix Blender add-on source/ZIP under `repo_root` and check `addons_dir`.
#[must_use]
pub fn detect_blender_addon(repo_root: &Path, addons_dir: Option<&Path>) -> BlenderAddonStatus {
    let src = repo_root.join("tools/blender/ferrix_blender");
    let zip = repo_root.join("target/ferrix_blender.zip");
    let installed = addons_dir
        .map(|d| d.join("ferrix_blender"))
        .filter(|p| p.join("__init__.py").exists());
    BlenderAddonStatus {
        source_dir: src.join("__init__.py").exists().then_some(src),
        zip_path: zip.exists().then_some(zip),
        installed_dir: installed,
    }
}

/// Install the `tools/blender/ferrix_blender` package into `addons_dir/ferrix_blender`.
/// # Errors
/// Returns [`CliError`] if the add-on source is missing or file copy fails.
pub fn install_blender_addon(repo_root: &Path, addons_dir: &Path) -> Result<PathBuf, CliError> {
    let src = repo_root.join("tools/blender/ferrix_blender");
    if !src.join("__init__.py").exists() {
        return Err(CliError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Blender add-on source not found at {}", src.display()),
        )));
    }
    let dest = addons_dir.join("ferrix_blender");
    fs::create_dir_all(&dest)?;
    copy_dir_recursive(&src, &dest)?;
    Ok(dest)
}

/// Auto-detect the Blender 5.0+ add-on directory (or use `addons_override`) and install `ferrix_blender`.
/// # Errors
/// Returns [`CliError`] if the add-on directory cannot be resolved or file copy fails.
pub fn install_blender_addon_auto(
    repo_root: &Path,
    addons_override: Option<&Path>,
) -> Result<PathBuf, CliError> {
    let target_dir = if let Some(dir) = addons_override {
        dir.to_path_buf()
    } else {
        let exe = detect_blender_executable();
        let version = exe.as_deref().and_then(probe_blender_version);
        detect_blender_addons_dir(version).ok_or_else(|| {
            io_other("unable to determine Blender 5.0+ add-ons directory; pass --dir <path>")
        })?
    };
    install_blender_addon(repo_root, &target_dir)
}

/// Parse a Blender `--version` stdout string (for example `Blender 5.3.1`) into `(major, minor, patch)`.
#[must_use]
pub fn parse_blender_version(output: &str) -> Option<(u32, u32, u32)> {
    for line in output.lines() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("Blender ")
            .or_else(|| trimmed.strip_prefix("blender "))?;
        let token = rest.split_whitespace().next()?;
        if let Some(parsed) = parse_version_triple(token) {
            return Some(parsed);
        }
    }
    None
}

fn parse_version_triple(token: &str) -> Option<(u32, u32, u32)> {
    let mut parts = token.split('.');
    let major = parse_leading_u32(parts.next()?)?;
    let minor = parse_leading_u32(parts.next()?)?;
    let patch = match parts.next() {
        Some(raw) => parse_leading_u32(raw).unwrap_or(0),
        None => 0,
    };
    Some((major, minor, patch))
}

fn parse_leading_u32(raw: &str) -> Option<u32> {
    let digits_end = raw.bytes().take_while(u8::is_ascii_digit).count();
    if digits_end == 0 {
        return None;
    }
    raw[..digits_end].parse::<u32>().ok()
}

/// Parse the top-level `version = "..."` string from a Blender 5.0 `blender_manifest.toml`.
#[must_use]
pub fn parse_blender_manifest_version(toml_source: &str) -> Option<String> {
    for line in toml_source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, raw_value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "version" {
            continue;
        }
        let value = strip_toml_inline_comment(raw_value.trim()).trim();
        let unquoted = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?;
        let cleaned = unquoted.trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    None
}

fn strip_toml_inline_comment(raw: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &raw[..idx],
            _ => {}
        }
    }
    raw
}

fn read_manifest_version(addon_dir: &Path) -> Option<String> {
    let manifest = addon_dir.join("blender_manifest.toml");
    let raw = fs::read_to_string(manifest).ok()?;
    parse_blender_manifest_version(&raw)
}

fn is_valid_hex_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
}

/// Resolve the Blender MCP live session file path (`FERRIX_BLENDER_SESSION` or `~/.ferrix-blender/session.json`).
#[must_use]
pub fn default_session_file() -> PathBuf {
    if let Some(override_path) = env::var_os("FERRIX_BLENDER_SESSION").filter(|s| !s.is_empty()) {
        return PathBuf::from(override_path);
    }
    user_home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ferrix-blender")
        .join("session.json")
}

/// Probe a Blender MCP `session.json` file for valid port, 64-char hex token, and local TCP reachability.
#[must_use]
pub fn probe_blender_live_session(session_file: Option<&Path>) -> BlenderLiveSessionStatus {
    let path = session_file.map_or_else(default_session_file, Path::to_path_buf);
    let Ok(raw) = fs::read_to_string(&path) else {
        return BlenderLiveSessionStatus {
            session_file: path,
            exists: false,
            port: None,
            token_valid: false,
            reachable: false,
            active: false,
        };
    };
    let Ok(parsed) = serde_json::from_str::<SessionFile>(&raw) else {
        return BlenderLiveSessionStatus {
            session_file: path,
            exists: true,
            port: None,
            token_valid: false,
            reachable: false,
            active: false,
        };
    };
    let port = (parsed.port > 0).then_some(parsed.port);
    let token_valid = is_valid_hex_token(&parsed.token);
    let reachable = port.is_some_and(|p| {
        let addr = SocketAddr::from(([127, 0, 0, 1], p));
        TcpStream::connect_timeout(&addr, TCP_PROBE_TIMEOUT).is_ok()
    });
    let active = port.is_some() && token_valid && reachable;
    BlenderLiveSessionStatus {
        session_file: path,
        exists: true,
        port,
        token_valid,
        reachable,
        active,
    }
}

fn blender_executable_candidates_for(
    os: HostOs,
    env_override: Option<&Path>,
    home: Option<&Path>,
    program_files: Option<&Path>,
    local_app_data: Option<&Path>,
    path_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = env_override {
        candidates.push(path.to_path_buf());
    }
    match os {
        HostOs::MacOs => {
            candidates.push(PathBuf::from(
                "/Applications/Blender.app/Contents/MacOS/Blender",
            ));
            if let Some(h) = home {
                candidates.push(h.join("Applications/Blender.app/Contents/MacOS/Blender"));
            }
        }
        HostOs::Windows => {
            for base in [
                program_files.map(|p| p.join("Blender Foundation")),
                local_app_data.map(|p| p.join("Programs").join("Blender Foundation")),
            ]
            .into_iter()
            .flatten()
            {
                candidates.extend(discover_windows_blender_5_exes(&base));
            }
        }
        HostOs::Linux => {}
    }
    let bin_name = if os == HostOs::Windows {
        "blender.exe"
    } else {
        "blender"
    };
    for dir in path_dirs {
        candidates.push(dir.join(bin_name));
    }
    candidates
}

fn discover_windows_blender_5_exes(foundation_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(foundation_dir) else {
        return Vec::new();
    };
    let mut found: Vec<((u32, u32, u32), PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let rest = name_str
            .strip_prefix("Blender ")
            .or_else(|| name_str.strip_prefix("blender "));
        if let Some(ver_str) = rest {
            if let Some(ver) = parse_version_triple(ver_str.trim()) {
                if ver.0 >= MIN_BLENDER_MAJOR {
                    found.push((ver, entry.path().join("blender.exe")));
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Auto-detect the local Blender 5.0+ executable path.
///
/// Search order: `FERRIX_BLENDER` env var -> OS standard Blender 5.x install paths -> `blender` on `PATH`.
#[must_use]
pub fn detect_blender_executable() -> Option<PathBuf> {
    let env_override = env::var_os("FERRIX_BLENDER")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let home = user_home_dir();
    let program_files = env::var_os("ProgramFiles")
        .or_else(|| env::var_os("PROGRAMFILES"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let local_app_data = env::var_os("LOCALAPPDATA")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let path_dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();

    let candidates = blender_executable_candidates_for(
        HostOs::current(),
        env_override.as_deref(),
        home.as_deref(),
        program_files.as_deref(),
        local_app_data.as_deref(),
        &path_dirs,
    );
    candidates.into_iter().find(|p| p.is_file())
}

/// Probe `blender --version` for the given executable path.
#[must_use]
pub fn probe_blender_version(executable: &Path) -> Option<(u32, u32, u32)> {
    let output = Command::new(executable).arg("--version").output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some(v) = parse_blender_version(&stdout) {
        return Some(v);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_blender_version(&stderr)
}

fn discover_blender_5_version_dirs(config_base: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(config_base) else {
        return Vec::new();
    };
    let mut versions: Vec<((u32, u32), String)> = Vec::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if let Some((maj, min, _)) = parse_version_triple(&name_str) {
            if maj >= MIN_BLENDER_MAJOR {
                versions.push(((maj, min), name_str.into_owned()));
            }
        }
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    versions.into_iter().map(|(_, s)| s).collect()
}

fn blender_addons_candidates_for(
    os: HostOs,
    detected_version: Option<(u32, u32, u32)>,
    home: Option<&Path>,
    appdata: Option<&Path>,
    xdg_config: Option<&Path>,
) -> Vec<PathBuf> {
    let config_base = match os {
        HostOs::MacOs => home.map(|h| h.join("Library/Application Support/Blender")),
        HostOs::Windows => appdata
            .map(|a| a.join("Blender Foundation").join("Blender"))
            .or_else(|| {
                home.map(|h| {
                    h.join("AppData")
                        .join("Roaming")
                        .join("Blender Foundation")
                        .join("Blender")
                })
            }),
        HostOs::Linux => xdg_config
            .map(|x| x.join("blender"))
            .or_else(|| home.map(|h| h.join(".config").join("blender"))),
    };

    let Some(base) = config_base else {
        return Vec::new();
    };

    let mut version_labels = Vec::new();
    if let Some((maj, min, _)) = detected_version {
        if maj >= MIN_BLENDER_MAJOR {
            version_labels.push(format!("{maj}.{min}"));
        }
    }
    if version_labels.is_empty() {
        for discovered in discover_blender_5_version_dirs(&base) {
            if !version_labels.contains(&discovered) {
                version_labels.push(discovered);
            }
        }
        if !version_labels.iter().any(|v| v == "5.0") {
            version_labels.push("5.0".to_owned());
        }
    }

    let mut candidates = Vec::new();
    for ver in version_labels {
        let ver_dir = base.join(&ver);
        candidates.push(ver_dir.join("scripts").join("addons"));
        candidates.push(ver_dir.join("extensions").join("user_default"));
    }
    candidates
}

fn select_best_addons_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    if let Some(installed) = candidates
        .iter()
        .find(|dir| dir.join("ferrix_blender").join("__init__.py").is_file())
    {
        return Some(installed.clone());
    }
    if let Some(existing) = candidates.iter().find(|dir| dir.is_dir()) {
        return Some(existing.clone());
    }
    candidates.first().cloned()
}

/// Auto-detect the target Blender 5.x user add-ons / extensions directory for the current OS.
#[must_use]
pub fn detect_blender_addons_dir(detected_version: Option<(u32, u32, u32)>) -> Option<PathBuf> {
    let home = user_home_dir();
    let appdata = env::var_os("APPDATA")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let xdg_config = env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let candidates = blender_addons_candidates_for(
        HostOs::current(),
        detected_version,
        home.as_deref(),
        appdata.as_deref(),
        xdg_config.as_deref(),
    );
    select_best_addons_dir(&candidates)
}

/// Run comprehensive Blender 5.0+ environment, add-on, manifest, and live MCP session checks.
#[must_use]
pub fn blender_doctor(repo_root: &Path, addons_override: Option<&Path>) -> BlenderDoctorReport {
    let executable = detect_blender_executable();
    let version = executable.as_deref().and_then(probe_blender_version);
    let version_string = version.map(|(maj, min, patch)| format!("{maj}.{min}.{patch}"));
    let version_ok = version.is_some_and(|(maj, _, _)| maj >= MIN_BLENDER_MAJOR);
    let addons_dir = addons_override
        .map(Path::to_path_buf)
        .or_else(|| detect_blender_addons_dir(version));
    let addon_status = detect_blender_addon(repo_root, addons_dir.as_deref());
    let source_manifest_version = addon_status
        .source_dir
        .as_deref()
        .and_then(read_manifest_version);
    let installed_manifest_version = addon_status
        .installed_dir
        .as_deref()
        .and_then(read_manifest_version);
    let manifest_version = installed_manifest_version
        .clone()
        .or_else(|| source_manifest_version.clone());
    let live_session = probe_blender_live_session(None);

    BlenderDoctorReport {
        executable,
        version,
        version_string,
        version_ok,
        addons_dir,
        addon_status,
        manifest_version,
        source_manifest_version,
        installed_manifest_version,
        live_session,
    }
}

fn call_live_session_file(
    session_path: &Path,
    tool: &str,
    args: &serde_json::Value,
) -> Result<Option<serde_json::Value>, CliError> {
    let Ok(raw) = fs::read_to_string(session_path) else {
        return Ok(None);
    };
    let parsed: SessionFile = serde_json::from_str(&raw)
        .map_err(|e| io_invalid_input(format!("malformed Blender session file: {e}")))?;
    if parsed.port == 0 || !is_valid_hex_token(&parsed.token) {
        return Err(io_invalid_input(
            "invalid Blender session file (port must be > 0 and token must be 64 hex chars)",
        ));
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], parsed.port));
    let Ok(stream) = TcpStream::connect_timeout(&addr, TCP_CONNECT_TIMEOUT) else {
        return Ok(None);
    };
    send_tcp_tool_request(stream, &parsed.token, tool, args).map(Some)
}

fn send_tcp_tool_request(
    mut stream: TcpStream,
    token: &str,
    tool: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value, CliError> {
    stream.set_write_timeout(Some(TCP_WRITE_TIMEOUT))?;
    stream.set_read_timeout(Some(TCP_READ_TIMEOUT))?;

    let mut payload = serde_json::to_vec(&serde_json::json!({
        "token": token,
        "name": tool,
        "args": args,
    }))
    .map_err(|e| io_invalid_input(format!("failed to encode Blender MCP request: {e}")))?;
    payload.push(b'\n');
    if payload.len() > MAX_REQUEST_BYTES {
        return Err(io_invalid_input(format!(
            "Blender MCP request ({} bytes) exceeds {MAX_REQUEST_BYTES}-byte limit",
            payload.len()
        )));
    }

    stream.write_all(&payload)?;
    stream.flush()?;

    let mut response = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        response.extend_from_slice(&chunk[..n]);
        if response.len() > MAX_RESPONSE_BYTES {
            return Err(io_other(format!(
                "Blender MCP response exceeded {MAX_RESPONSE_BYTES}-byte limit"
            )));
        }
        if chunk[..n].contains(&b'\n') {
            break;
        }
    }

    let line = response.split(|b| *b == b'\n').next().unwrap_or(&response);
    let parsed: serde_json::Value = serde_json::from_slice(line)
        .map_err(|e| io_other(format!("invalid JSON from Blender MCP server: {e}")))?;
    if let Some(err) = parsed.get("error").and_then(serde_json::Value::as_str) {
        return Err(io_other(format!("Blender MCP error: {err}")));
    }
    parsed
        .get("value")
        .cloned()
        .ok_or_else(|| io_other("Blender MCP response missing `value` field"))
}

fn find_addon_parent_dir(repo_root: &Path, addons_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(override_dir) = env::var_os("FERRIX_BLENDER_ADDON_DIR").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(override_dir);
        if path.join("ferrix_blender/__init__.py").is_file() {
            return Some(path);
        }
        if path.join("__init__.py").is_file() {
            if let Some(parent) = path.parent() {
                return Some(parent.to_path_buf());
            }
        }
    }
    let repo_tools = repo_root.join("tools/blender");
    if repo_tools.join("ferrix_blender/__init__.py").is_file() {
        return Some(repo_tools);
    }
    let checkout_tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/blender");
    if checkout_tools.join("ferrix_blender/__init__.py").is_file() {
        return Some(checkout_tools);
    }
    if let Some(dir) = addons_dir {
        if dir.join("ferrix_blender/__init__.py").is_file() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

fn find_export_script(repo_root: &Path) -> Option<PathBuf> {
    let direct = repo_root.join("tools/export_glb.py");
    if direct.is_file() {
        return Some(direct);
    }
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/export_glb.py");
    if checkout.is_file() {
        return Some(checkout);
    }
    None
}

fn require_blender_5() -> Result<PathBuf, CliError> {
    let exe = detect_blender_executable().ok_or_else(|| {
        io_other("Blender 5.0+ executable not found; install Blender 5.0+ or set FERRIX_BLENDER")
    })?;
    if let Some((maj, min, patch)) = probe_blender_version(&exe) {
        if maj < MIN_BLENDER_MAJOR {
            return Err(io_other(format!(
                "Blender {maj}.{min}.{patch} at {} is unsupported; Ferrix requires Blender {MIN_BLENDER_MAJOR}.0+",
                exe.display()
            )));
        }
    }
    Ok(exe)
}

fn parse_prefixed_json<T: for<'de> Deserialize<'de>>(
    stdout: &str,
    prefix: &str,
    label: &str,
) -> Result<T, CliError> {
    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return serde_json::from_str::<T>(rest.trim())
                .map_err(|e| io_other(format!("failed to parse {label} JSON: {e}")));
        }
    }
    Err(io_other(format!(
        "missing `{prefix}` output line from Blender ({label})"
    )))
}

const HEADLESS_EXEC_RUNNER_PY: &str = r#"import json
import sys
from pathlib import Path

sep = sys.argv.index("--")
addon_parent = sys.argv[sep + 1]
payload_path = Path(sys.argv[sep + 2])
sys.path.insert(0, addon_parent)

import bpy
from ferrix_blender import actions

payload = json.loads(payload_path.read_text(encoding="utf-8"))
result = actions.call(payload["tool"], payload["args"])
if payload.get("save_blend"):
    target = payload.get("blend_path") or bpy.data.filepath
    if not target:
        raise ValueError("Cannot save blend file without --blend path")
    target_path = Path(target).resolve()
    target_path.parent.mkdir(parents=True, exist_ok=True)
    bpy.ops.wm.save_as_mainfile(filepath=str(target_path))

print("__FERRIX_RESULT__:" + json.dumps(result, separators=(",", ":")))
"#;

/// Execute a `ferrix_blender` MCP tool either against the active live Blender TCP session or
/// via headless `blender --background` fallback.
///
/// Uses the live TCP session only when `!req.headless && req.blend_path.is_none()` and a valid
/// active session is reachable; otherwise executes headlessly via `ferrix_blender.actions.call`.
///
/// # Errors
/// Returns [`CliError`] if the tool invocation fails, Blender 5.0+ is unavailable, or output
/// cannot be parsed.
pub fn exec_blender_tool(
    repo_root: &Path,
    req: &BlenderExecOptions,
) -> Result<serde_json::Value, CliError> {
    exec_blender_tool_with_session(repo_root, req, None)
}

fn exec_blender_tool_with_session(
    repo_root: &Path,
    req: &BlenderExecOptions,
    session_override: Option<&Path>,
) -> Result<serde_json::Value, CliError> {
    if req.tool.trim().is_empty() {
        return Err(io_invalid_input("tool name must not be empty"));
    }

    if !req.headless && req.blend_path.is_none() {
        let session_path = session_override.map_or_else(default_session_file, Path::to_path_buf);
        if let Some(value) = call_live_session_file(&session_path, &req.tool, &req.args)? {
            return Ok(value);
        }
    }

    let blender = require_blender_5()?;
    let version = probe_blender_version(&blender);
    let addons_dir = detect_blender_addons_dir(version);
    let addon_parent = find_addon_parent_dir(repo_root, addons_dir.as_deref()).ok_or_else(|| {
        io_other("could not locate `ferrix_blender` add-on directory; run `ferrix blender install` or run from a Ferrix checkout")
    })?;

    if let Some(blend_path) = &req.blend_path {
        if !blend_path.is_file() && !req.save_blend {
            return Err(CliError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Blender file not found at {}", blend_path.display()),
            )));
        }
    }

    let temp_dir = TempRunnerDir::create()?;
    let runner_path = temp_dir.path().join("runner.py");
    let payload_path = temp_dir.path().join("payload.json");
    fs::write(&runner_path, HEADLESS_EXEC_RUNNER_PY)?;

    let payload = serde_json::json!({
        "tool": req.tool,
        "args": req.args,
        "save_blend": req.save_blend,
        "blend_path": req.blend_path.as_ref().map(|p| p.display().to_string()),
    });
    fs::write(
        &payload_path,
        serde_json::to_vec(&payload)
            .map_err(|e| io_invalid_input(format!("failed to serialize tool args: {e}")))?,
    )?;

    let mut cmd = Command::new(&blender);
    cmd.args(["--background", "--factory-startup", "--disable-autoexec"]);
    if let Some(blend_path) = &req.blend_path {
        if blend_path.is_file() {
            cmd.arg(blend_path);
        }
    }
    cmd.args(["--python-exit-code", "1", "--python"]);
    cmd.arg(&runner_path);
    cmd.arg("--");
    cmd.arg(&addon_parent);
    cmd.arg(&payload_path);

    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io_other(format!(
            "headless Blender tool `{}` failed ({}): {}",
            req.tool,
            output.status,
            summarize_process_error(&stderr, &stdout)
        )));
    }
    parse_prefixed_json(&stdout, EXEC_RESULT_PREFIX, "Blender tool result")
}

fn summarize_process_error(stderr: &str, stdout: &str) -> String {
    let err_trimmed = stderr.trim();
    if !err_trimmed.is_empty() {
        return truncate_tail(err_trimmed, 800);
    }
    let out_trimmed = stdout.trim();
    if !out_trimmed.is_empty() {
        return truncate_tail(out_trimmed, 800);
    }
    "no diagnostic output".to_owned()
}

fn truncate_tail(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    s.chars().skip(count - max_chars).collect()
}

/// Register exported `.glb` files in `<project_dir>/assets.lock` using [`AssetFormat::Glb`] and
/// the given `scene` tag, preserving existing lock entries and other scene tags.
///
/// # Errors
/// Returns [`CliError`] if `assets.lock` cannot be read, validated, or written.
pub fn register_exported_glbs(
    project_dir: &Path,
    scene: &str,
    glbs: &[BlenderExportedGlb],
) -> Result<usize, CliError> {
    if glbs.is_empty() {
        return Ok(0);
    }
    let lock_path = project_dir.join("assets.lock");
    let mut lock = if lock_path.is_file() {
        AssetLock::from_ron(&fs::read_to_string(&lock_path)?)?
    } else {
        AssetLock::new()
    };

    for glb in glbs {
        let logical_path = glb.path.replace('\\', "/");
        let sha256 = glb.sha256.to_ascii_lowercase();
        let mut scenes = lock
            .assets
            .get(&logical_path)
            .map(|existing| existing.scenes.clone())
            .unwrap_or_default();
        scenes.insert(scene.to_owned());
        lock.insert(
            logical_path,
            AssetEntry {
                sha256,
                size: glb.bytes,
                format: AssetFormat::Glb,
                scenes,
            },
        )?;
    }

    let rendered = lock.to_ron()?;
    atomic_write(&lock_path, &rendered)?;
    Ok(glbs.len())
}

fn load_export_state(project_dir: &Path) -> BlenderExportState {
    let path = project_dir.join(EXPORT_STATE_REL);
    let Ok(raw) = fs::read_to_string(path) else {
        return BlenderExportState::default();
    };
    ron::from_str::<BlenderExportState>(&raw)
        .ok()
        .filter(|state| state.version == EXPORT_STATE_VERSION)
        .unwrap_or_default()
}

fn save_export_state(project_dir: &Path, state: &BlenderExportState) -> Result<(), CliError> {
    let path = project_dir.join(EXPORT_STATE_REL);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let config = ron::ser::PrettyConfig::new()
        .depth_limit(usize::MAX)
        .new_line("\n")
        .indentor("  ");
    let mut rendered = ron::ser::to_string_pretty(state, config)?;
    rendered.push('\n');
    atomic_write(&path, &rendered)
}

fn atomic_write(path: &Path, contents: &str) -> Result<(), CliError> {
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{file_name}.tmp"));
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn should_skip_scan_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "target"
            | ".ferrix_cache"
            | "dist"
            | "exports"
            | ".ferrix_exports"
            | "node_modules"
    )
}

fn scan_blend_files(root: &Path) -> Result<Vec<PathBuf>, CliError> {
    let mut found = Vec::new();
    scan_blend_files_recursive(root, &mut found)?;
    found.sort();
    Ok(found)
}

fn scan_blend_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CliError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let name = entry.file_name();
            if should_skip_scan_dir(&name.to_string_lossy()) {
                continue;
            }
            scan_blend_files_recursive(&path, out)?;
        } else if file_type.is_file() {
            let is_blend = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("blend"));
            if is_blend {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn normalize_blend_key(project_dir: &Path, blend_path: &Path) -> String {
    let canonical_proj =
        fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let canonical_blend = fs::canonicalize(blend_path).unwrap_or_else(|_| blend_path.to_path_buf());
    canonical_blend
        .strip_prefix(&canonical_proj)
        .unwrap_or(blend_path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn can_skip_blend_export<'a>(
    project_dir: &Path,
    state: &'a BlenderExportState,
    blend_key: &str,
    blend_sha256: &str,
    scene_override: Option<&str>,
) -> Option<&'a BlenderExportStateEntry> {
    let entry = state.entries.get(blend_key)?;
    if entry.blend_sha256 != blend_sha256 {
        return None;
    }
    if let Some(requested_scene) = scene_override {
        if entry.scene != requested_scene {
            return None;
        }
    }
    if !project_dir.join(&entry.scene_ron).is_file() {
        return None;
    }
    for glb in &entry.glb_files {
        let glb_path = project_dir.join(&glb.path);
        let Ok(bytes) = fs::read(&glb_path) else {
            return None;
        };
        if sha256_hex(&bytes) != glb.sha256.to_ascii_lowercase() {
            return None;
        }
    }
    Some(entry)
}

fn resolve_blend_targets(
    project_dir: &Path,
    explicit_blend: Option<&Path>,
) -> Result<Vec<PathBuf>, CliError> {
    let Some(explicit) = explicit_blend else {
        return scan_blend_files(project_dir);
    };
    let resolved = if explicit.is_absolute() || explicit.is_file() {
        explicit.to_path_buf()
    } else {
        project_dir.join(explicit)
    };
    if !resolved.is_file() {
        return Err(CliError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Blender file not found at {}", resolved.display()),
        )));
    }
    Ok(vec![resolved])
}

fn run_single_blend_export(
    blender: &Path,
    script: &Path,
    project_dir: &Path,
    blend_path: &Path,
    blend_key: &str,
    opts: &BlenderExportOptions,
) -> Result<ExportEnvelope, CliError> {
    let mut cmd = Command::new(blender);
    cmd.args(["-b", "--factory-startup", "--disable-autoexec"]);
    cmd.arg(blend_path);
    cmd.args(["--python-exit-code", "1", "--python"]);
    cmd.arg(script);
    cmd.args(["--", "--project"]);
    cmd.arg(project_dir);
    if let Some(scene_name) = &opts.scene_name {
        cmd.args(["--scene", scene_name]);
    }
    if opts.save_ids {
        cmd.arg("--save-ids");
    }

    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io_other(format!(
            "Blender export failed for `{blend_key}` ({}): {}",
            output.status,
            summarize_process_error(&stderr, &stdout)
        )));
    }
    parse_prefixed_json(&stdout, EXPORT_JSON_PREFIX, "Blender export")
}

fn cached_blender_tools(
    repo_root: &Path,
    blender_exe: &mut Option<PathBuf>,
    export_script: &mut Option<PathBuf>,
) -> Result<(PathBuf, PathBuf), CliError> {
    let blender = if let Some(path) = blender_exe.as_ref() {
        path.clone()
    } else {
        let found = require_blender_5()?;
        *blender_exe = Some(found.clone());
        found
    };
    let script = if let Some(path) = export_script.as_ref() {
        path.clone()
    } else {
        let found = find_export_script(repo_root).ok_or_else(|| {
            io_other("could not locate `tools/export_glb.py` in repository checkout")
        })?;
        *export_script = Some(found.clone());
        found
    };
    Ok((blender, script))
}

fn skipped_scene_result(
    blend_file: String,
    cached: &BlenderExportStateEntry,
) -> BlenderExportSceneResult {
    BlenderExportSceneResult {
        blend_file,
        scene: cached.scene.clone(),
        scene_ron: cached.scene_ron.clone(),
        overrides_ron: cached.overrides_ron.clone(),
        entities: cached.entities,
        glb_files: cached.glb_files.clone(),
        warnings: Vec::new(),
        skipped: true,
    }
}

/// Export one or all `.blend` files under `opts.project_dir` via `tools/export_glb.py`,
/// registering exported `.glb` files in `<project>/assets.lock` and updating the
/// incremental export state in `.ferrix_cache/blender_export_state.ron`.
///
/// # Errors
/// Returns [`CliError`] if `project_dir` or an explicit `blend_file` is missing, Blender 5.0+
/// or `tools/export_glb.py` is unavailable, export fails, or updating `assets.lock` fails.
pub fn export_blender_project(
    repo_root: &Path,
    opts: &BlenderExportOptions,
) -> Result<BlenderExportReport, CliError> {
    if !opts.project_dir.is_dir() {
        return Err(CliError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "project directory not found at {}",
                opts.project_dir.display()
            ),
        )));
    }
    let project_dir =
        fs::canonicalize(&opts.project_dir).unwrap_or_else(|_| opts.project_dir.clone());
    let blend_files = resolve_blend_targets(&project_dir, opts.blend_file.as_deref())?;
    if blend_files.is_empty() {
        return Ok(BlenderExportReport {
            project_dir,
            exported_count: 0,
            skipped_count: 0,
            registered_glbs: 0,
            scenes: Vec::new(),
            warnings: Vec::new(),
        });
    }

    let mut state = load_export_state(&project_dir);
    let mut state_dirty = false;
    let mut blender_exe: Option<PathBuf> = None;
    let mut export_script: Option<PathBuf> = None;
    let mut report = BlenderExportReport {
        project_dir: project_dir.clone(),
        exported_count: 0,
        skipped_count: 0,
        registered_glbs: 0,
        scenes: Vec::new(),
        warnings: Vec::new(),
    };

    for blend_path in blend_files {
        let blend_key = normalize_blend_key(&project_dir, &blend_path);
        let pre_hash = sha256_hex(&fs::read(&blend_path)?);

        if opts.changed_only {
            if let Some(cached) = can_skip_blend_export(
                &project_dir,
                &state,
                &blend_key,
                &pre_hash,
                opts.scene_name.as_deref(),
            ) {
                report.skipped_count += 1;
                report.scenes.push(skipped_scene_result(blend_key, cached));
                continue;
            }
        }

        let (blender, script) =
            cached_blender_tools(repo_root, &mut blender_exe, &mut export_script)?;
        let envelope = run_single_blend_export(
            &blender,
            &script,
            &project_dir,
            &blend_path,
            &blend_key,
            opts,
        )?;
        report.registered_glbs +=
            register_exported_glbs(&project_dir, &envelope.scene, &envelope.glb_files)?;

        let post_hash = if opts.save_ids {
            sha256_hex(&fs::read(&blend_path)?)
        } else {
            pre_hash
        };
        state.entries.insert(
            blend_key.clone(),
            BlenderExportStateEntry {
                blend_sha256: post_hash,
                scene: envelope.scene.clone(),
                scene_ron: envelope.scene_ron.clone(),
                overrides_ron: envelope.overrides_ron.clone(),
                entities: envelope.entities,
                glb_files: envelope.glb_files.clone(),
            },
        );
        state_dirty = true;
        report.exported_count += 1;
        report.warnings.extend(envelope.warnings.iter().cloned());
        report.scenes.push(BlenderExportSceneResult {
            blend_file: blend_key,
            scene: envelope.scene,
            scene_ron: envelope.scene_ron,
            overrides_ron: envelope.overrides_ron,
            entities: envelope.entities,
            glb_files: envelope.glb_files,
            warnings: envelope.warnings,
            skipped: false,
        });
    }

    if state_dirty {
        save_export_state(&project_dir, &state)?;
    }
    Ok(report)
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), CliError> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        let from = entry.path();
        let to = dest.join(name);
        if from.is_dir() {
            fs::create_dir_all(&to)?;
            copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeSet,
        io::{BufRead, BufReader},
        net::TcpListener,
        thread,
    };

    #[test]
    fn parses_blender_version_strings() {
        assert_eq!(
            parse_blender_version("Blender 5.3.1\n\tbuild date: 2026-01-01\n"),
            Some((5, 3, 1))
        );
        assert_eq!(
            parse_blender_version("Blender 5.0.0 Alpha\r\nbuild hash: abcdef\r\n"),
            Some((5, 0, 0))
        );
        assert_eq!(parse_blender_version("Blender 5.2\n"), Some((5, 2, 0)));
        assert_eq!(parse_blender_version("Blender 4.4.3\n"), Some((4, 4, 3)));
        assert_eq!(parse_blender_version("not blender output"), None);
    }

    #[test]
    fn parses_blender_manifest_toml_version() {
        let manifest = r#"
schema_version = "1.0.0"
id = "ferrix_blender"
version = "0.2.5" # inline comment
name = "Ferrix MCP"
blender_version_min = "5.0.0"

[permissions]
version = "9.9.9"
network = "Localhost MCP bridge"
"#;
        assert_eq!(
            parse_blender_manifest_version(manifest),
            Some("0.2.5".to_owned())
        );
        assert_eq!(
            parse_blender_manifest_version("version = '1.0.0'\n"),
            Some("1.0.0".to_owned())
        );
        assert_eq!(
            parse_blender_manifest_version("[permissions]\nversion = \"1.0.0\"\n"),
            None
        );
    }

    #[test]
    fn discovers_cross_platform_executable_and_addon_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let prog_files = tmp.path().join("ProgramFiles");
        let appdata = tmp.path().join("AppData");
        let xdg = tmp.path().join("xdg");
        let path_bin = tmp.path().join("bin");

        // Windows Blender 5.0 and 5.3 sorting (newest 5.x first).
        fs::create_dir_all(prog_files.join("Blender Foundation/Blender 5.0")).unwrap();
        fs::create_dir_all(prog_files.join("Blender Foundation/Blender 5.3")).unwrap();
        fs::create_dir_all(prog_files.join("Blender Foundation/Blender 4.2")).unwrap();

        let win_exes = blender_executable_candidates_for(
            HostOs::Windows,
            Some(Path::new("/custom/blender.exe")),
            Some(&home),
            Some(&prog_files),
            None,
            std::slice::from_ref(&path_bin),
        );
        assert_eq!(win_exes[0], PathBuf::from("/custom/blender.exe"));
        assert_eq!(
            win_exes[1],
            prog_files.join("Blender Foundation/Blender 5.3/blender.exe")
        );
        assert_eq!(
            win_exes[2],
            prog_files.join("Blender Foundation/Blender 5.0/blender.exe")
        );
        assert!(!win_exes.iter().any(|p| p.to_string_lossy().contains("4.2")));

        let mac_exes = blender_executable_candidates_for(
            HostOs::MacOs,
            None,
            Some(&home),
            None,
            None,
            std::slice::from_ref(&path_bin),
        );
        assert_eq!(
            mac_exes[0],
            PathBuf::from("/Applications/Blender.app/Contents/MacOS/Blender")
        );
        assert_eq!(mac_exes.last(), Some(&path_bin.join("blender")));

        let mac_addons =
            blender_addons_candidates_for(HostOs::MacOs, Some((5, 3, 1)), Some(&home), None, None);
        assert_eq!(
            mac_addons[0],
            home.join("Library/Application Support/Blender/5.3/scripts/addons")
        );
        assert_eq!(
            mac_addons[1],
            home.join("Library/Application Support/Blender/5.3/extensions/user_default")
        );

        let win_addons = blender_addons_candidates_for(
            HostOs::Windows,
            Some((5, 1, 0)),
            Some(&home),
            Some(&appdata),
            None,
        );
        assert_eq!(
            win_addons[0],
            appdata.join("Blender Foundation/Blender/5.1/scripts/addons")
        );

        let linux_addons = blender_addons_candidates_for(
            HostOs::Linux,
            Some((5, 2, 0)),
            Some(&home),
            None,
            Some(&xdg),
        );
        assert_eq!(linux_addons[0], xdg.join("blender/5.2/scripts/addons"));

        // Prefer directory where ferrix_blender is already installed.
        fs::create_dir_all(mac_addons[1].join("ferrix_blender")).unwrap();
        fs::write(mac_addons[1].join("ferrix_blender/__init__.py"), "# init\n").unwrap();
        assert_eq!(
            select_best_addons_dir(&mac_addons),
            Some(mac_addons[1].clone())
        );
    }

    #[test]
    fn registers_exported_glbs_into_assets_lock_preserving_scene_tags() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path();
        let payload_a = b"glb-core-bytes";
        let payload_b = b"glb-past-bytes";
        let sha_a = sha256_hex(payload_a);
        let sha_b = sha256_hex(payload_b);

        let first = vec![BlenderExportedGlb {
            path: "assets/levels/barn/barn_core.glb".into(),
            sha256: sha_a.clone(),
            bytes: payload_a.len() as u64,
            triangles: 120,
            timeline: "All".into(),
            pack: "Core".into(),
            quality_tier: "All".into(),
            instanced: false,
        }];
        assert_eq!(register_exported_glbs(proj, "barn", &first).unwrap(), 1);

        // Second scene sharing an instanced GLB preserves the earlier scene tag.
        let second = vec![
            BlenderExportedGlb {
                path: "assets/levels/barn/barn_core.glb".into(),
                sha256: sha_a.clone(),
                bytes: payload_a.len() as u64,
                triangles: 120,
                timeline: "All".into(),
                pack: "Core".into(),
                quality_tier: "All".into(),
                instanced: true,
            },
            BlenderExportedGlb {
                path: "assets/levels/barn/barn_past.glb".into(),
                sha256: sha_b.clone(),
                bytes: payload_b.len() as u64,
                triangles: 64,
                timeline: "Past".into(),
                pack: "Ep01".into(),
                quality_tier: "All".into(),
                instanced: false,
            },
        ];
        assert_eq!(
            register_exported_glbs(proj, "barn_alt", &second).unwrap(),
            2
        );

        let lock =
            AssetLock::from_ron(&fs::read_to_string(proj.join("assets.lock")).unwrap()).unwrap();
        assert_eq!(lock.assets.len(), 2);
        let core = &lock.assets["assets/levels/barn/barn_core.glb"];
        assert_eq!(core.format, AssetFormat::Glb);
        assert_eq!(core.sha256, sha_a);
        assert_eq!(
            core.scenes,
            BTreeSet::from(["barn".to_owned(), "barn_alt".to_owned()])
        );
        let past = &lock.assets["assets/levels/barn/barn_past.glb"];
        assert_eq!(past.sha256, sha_b);
        assert_eq!(past.scenes, BTreeSet::from(["barn_alt".to_owned()]));
    }

    #[test]
    fn incremental_export_state_skips_unchanged_and_invalidates_on_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path();
        fs::create_dir_all(proj.join("scenes")).unwrap();
        fs::create_dir_all(proj.join("assets/levels/hall")).unwrap();

        let blend_path = proj.join("hall.blend");
        fs::write(&blend_path, b"blend-v1").unwrap();
        let blend_hash = sha256_hex(b"blend-v1");

        let glb_bytes = b"glb-v1";
        let glb_sha = sha256_hex(glb_bytes);
        let glb_rel = "assets/levels/hall/hall_core.glb";
        fs::write(proj.join(glb_rel), glb_bytes).unwrap();
        fs::write(
            proj.join("scenes/hall.ron"),
            "(version: 1, kind: Scene, entities: [])\n",
        )
        .unwrap();

        let mut state = BlenderExportState::default();
        state.entries.insert(
            "hall.blend".into(),
            BlenderExportStateEntry {
                blend_sha256: blend_hash.clone(),
                scene: "hall".into(),
                scene_ron: "scenes/hall.ron".into(),
                overrides_ron: "scenes/hall.overrides.ron".into(),
                entities: 3,
                glb_files: vec![BlenderExportedGlb {
                    path: glb_rel.into(),
                    sha256: glb_sha,
                    bytes: glb_bytes.len() as u64,
                    triangles: 42,
                    timeline: "All".into(),
                    pack: "Core".into(),
                    quality_tier: "All".into(),
                    instanced: false,
                }],
            },
        );
        save_export_state(proj, &state).unwrap();
        let loaded = load_export_state(proj);
        assert_eq!(loaded, state);

        // Unchanged project with intact outputs is skipped even without Blender installed.
        let report = export_blender_project(
            proj,
            &BlenderExportOptions {
                project_dir: proj.to_path_buf(),
                blend_file: None,
                scene_name: None,
                changed_only: true,
                save_ids: false,
            },
        )
        .unwrap();
        assert_eq!(report.exported_count, 0);
        assert_eq!(report.skipped_count, 1);
        assert!(report.scenes[0].skipped);

        // Different --scene override invalidates the cache.
        assert!(
            can_skip_blend_export(proj, &loaded, "hall.blend", &blend_hash, Some("other_hall"))
                .is_none()
        );

        // Modified .blend hash invalidates the cache.
        assert!(
            can_skip_blend_export(proj, &loaded, "hall.blend", &sha256_hex(b"blend-v2"), None)
                .is_none()
        );

        // Tampered or missing .glb invalidates the cache.
        fs::write(proj.join(glb_rel), b"glb-tampered").unwrap();
        assert!(can_skip_blend_export(proj, &loaded, "hall.blend", &blend_hash, None).is_none());

        // Restore GLB and remove scene .ron -> invalidates cache.
        fs::write(proj.join(glb_rel), glb_bytes).unwrap();
        assert!(can_skip_blend_export(proj, &loaded, "hall.blend", &blend_hash, None).is_some());
        fs::remove_file(proj.join("scenes/hall.ron")).unwrap();
        assert!(can_skip_blend_export(proj, &loaded, "hall.blend", &blend_hash, None).is_none());
    }

    #[test]
    fn mock_tcp_session_executes_tool_and_validates_errors() {
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_token = token.to_owned();

        let server = thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    // Connect-only reachability probe from probe_blender_live_session.
                    continue;
                }
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let reply = if req["token"] != expected_token {
                    serde_json::json!({"error": "Invalid session"})
                } else if req["name"] == "blender_scene" {
                    serde_json::json!({"value": [{"name": "Cube", "vertices": 8}]})
                } else {
                    serde_json::json!({"error": "Unknown tool"})
                };
                let mut bytes = serde_json::to_vec(&reply).unwrap();
                bytes.push(b'\n');
                stream.write_all(&bytes).unwrap();
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let session_path = tmp.path().join("session.json");
        fs::write(
            &session_path,
            serde_json::json!({"port": port, "token": token}).to_string(),
        )
        .unwrap();

        // 1. Live session probe succeeds.
        let status = probe_blender_live_session(Some(&session_path));
        assert!(status.exists);
        assert_eq!(status.port, Some(port));
        assert!(status.token_valid);
        assert!(status.reachable);
        assert!(status.active);

        // 2. Valid tool call via exec_blender_tool_with_session returns value over TCP.
        let result = exec_blender_tool_with_session(
            tmp.path(),
            &BlenderExecOptions {
                tool: "blender_scene".into(),
                args: serde_json::json!({}),
                blend_path: None,
                headless: false,
                save_blend: false,
            },
            Some(&session_path),
        )
        .unwrap();
        assert_eq!(result[0]["name"], "Cube");

        // 3. Unknown tool surfaces Blender MCP error instead of silently succeeding.
        let err = exec_blender_tool_with_session(
            tmp.path(),
            &BlenderExecOptions {
                tool: "blender_bogus".into(),
                args: serde_json::json!({}),
                blend_path: None,
                headless: false,
                save_blend: false,
            },
            Some(&session_path),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Unknown tool"), "unexpected error: {err}");

        server.join().unwrap();

        // Oversized request (> 512 KiB) is rejected before writing.
        let huge = "x".repeat(MAX_REQUEST_BYTES + 128);
        let dummy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dummy_port = dummy_listener.local_addr().unwrap().port();
        fs::write(
            &session_path,
            serde_json::json!({"port": dummy_port, "token": token}).to_string(),
        )
        .unwrap();
        let cap_err = exec_blender_tool_with_session(
            tmp.path(),
            &BlenderExecOptions {
                tool: "blender_mesh".into(),
                args: serde_json::json!({"blob": huge}),
                blend_path: None,
                headless: false,
                save_blend: false,
            },
            Some(&session_path),
        )
        .unwrap_err()
        .to_string();
        assert!(
            cap_err.contains("524288"),
            "unexpected cap error: {cap_err}"
        );
    }

    #[test]
    fn scans_blend_files_skipping_excluded_directories_and_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("art/levels")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::create_dir_all(root.join(".ferrix_cache")).unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::create_dir_all(root.join("exports")).unwrap();

        fs::write(root.join("art/levels/barn.blend"), b"ok").unwrap();
        fs::write(root.join("art/levels/barn.blend1"), b"backup").unwrap();
        fs::write(root.join(".git/ignored.blend"), b"skip").unwrap();
        fs::write(root.join("target/ignored.blend"), b"skip").unwrap();
        fs::write(root.join(".ferrix_cache/ignored.blend"), b"skip").unwrap();
        fs::write(root.join("dist/ignored.blend"), b"skip").unwrap();
        fs::write(root.join("exports/ignored.blend"), b"skip").unwrap();

        let scanned = scan_blend_files(root).unwrap();
        assert_eq!(scanned, vec![root.join("art/levels/barn.blend")]);
    }

    #[test]
    fn probe_session_reports_missing_and_malformed_session_files() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.json");
        let missing_status = probe_blender_live_session(Some(&missing));
        assert!(!missing_status.exists);
        assert!(!missing_status.active);

        let bad_token = tmp.path().join("bad.json");
        fs::write(&bad_token, r#"{"port": 12345, "token": "not-hex"}"#).unwrap();
        let bad_status = probe_blender_live_session(Some(&bad_token));
        assert!(bad_status.exists);
        assert!(!bad_status.token_valid);
        assert!(!bad_status.active);
    }

    #[test]
    fn parses_export_json_envelope_with_blender_chatter() {
        let stdout = concat!(
            "Blender 5.3.1 (hash abcdef)\n",
            "Read blend: \"/tmp/barn.blend\"\n",
            "__FERRIX_EXPORT__:{\"scene\":\"barn\",\"scene_ron\":\"scenes/barn.ron\",",
            "\"overrides_ron\":\"scenes/barn.overrides.ron\",\"entities\":4,",
            "\"glb_files\":[{\"path\":\"assets/levels/barn/barn_core.glb\",",
            "\"sha256\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",",
            "\"bytes\":512,\"triangles\":24,\"timeline\":\"All\",\"pack\":\"Core\",",
            "\"quality_tier\":\"All\",\"instanced\":false}],",
            "\"warnings\":[\"orphan SceneId 99\"]}\n",
            "Blender quit\n"
        );
        let env: ExportEnvelope =
            parse_prefixed_json(stdout, EXPORT_JSON_PREFIX, "Blender export").unwrap();
        assert_eq!(env.scene, "barn");
        assert_eq!(env.entities, 4);
        assert_eq!(env.glb_files.len(), 1);
        assert_eq!(env.warnings, vec!["orphan SceneId 99"]);
    }
}
