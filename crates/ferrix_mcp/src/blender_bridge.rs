//! Pure-Rust Blender 5.0+ MCP bridge with live TCP session client and
//! automatic headless `blender --background` batch fallback.

use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Maximum UTF-8 byte length of a single newline-delimited TCP request (512 KiB).
pub const MAX_REQUEST_BYTES: usize = 524_288;
/// Maximum UTF-8 byte length of a single newline-delimited TCP response (1 MiB).
pub const MAX_RESPONSE_BYTES: usize = 1_048_576;
/// Stdout marker line prefix emitted by the disposable headless Python runner.
pub const RESULT_PREFIX: &str = "__FERRIX_RESULT__:";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(120);
const EMBEDDED_TOOLS_JSON: &str = include_str!("../../../tools/blender/ferrix_blender/tools.json");

const HEADLESS_RUNNER_PY: &str = r#"import json
import sys
from pathlib import Path

PREFIX = "__FERRIX_RESULT__:"
req = json.loads(Path(__file__).with_name("request.json").read_text(encoding="utf-8"))
addon_parent = req["addon_parent"]
if addon_parent not in sys.path:
    sys.path.insert(0, addon_parent)

try:
    import bpy
    from ferrix_blender import actions

    value = actions.call(req["name"], req["args"])
    if req.get("save_blend"):
        blend_path = req.get("blend_path") or bpy.data.filepath
        if not blend_path:
            raise ValueError("Cannot save blend file without a blend path")
        bpy.ops.wm.save_as_mainfile(filepath=str(blend_path))
    print(PREFIX + json.dumps({"value": value}), flush=True)
except Exception as exc:
    print(PREFIX + json.dumps({"error": str(exc)[:1024]}), flush=True)
    sys.exit(1)
"#;

/// Session endpoint persisted by the Blender add-on at `~/.ferrix-blender/session.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlenderSession {
    pub port: u16,
    pub token: String,
}

/// Configuration for routing `blender_*` MCP tool calls to live Blender or headless batch mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlenderBridgeConfig {
    /// Optional explicit path to a `session.json` file (overrides `FERRIX_BLENDER_SESSION` and home lookup).
    pub session_path: Option<PathBuf>,
    /// Optional `.blend` file to open (or create when `save_blend` is true) in headless mode.
    pub blend_path: Option<PathBuf>,
    /// Force headless `blender --background` execution even when a live session file exists.
    pub headless: bool,
    /// Save the `.blend` file after executing the tool in headless mode.
    pub save_blend: bool,
    /// Optional explicit path to the Blender 5.0+ executable (overrides auto-detection).
    pub blender_bin: Option<PathBuf>,
    /// Optional explicit parent directory containing `ferrix_blender/actions.py`.
    pub addon_parent_dir: Option<PathBuf>,
    /// Optional Ferrix project root used as an additional search root for `tools/blender`.
    pub project_root: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmbeddedTool {
    name: String,
    description: String,
    input_schema: Map<String, Value>,
}

#[derive(Serialize)]
struct WireRequest<'a> {
    token: &'a str,
    name: &'a str,
    args: &'a Value,
}

enum LiveError {
    /// No active live listener could be reached; automatic headless fallback is allowed.
    Unavailable(String),
    /// Protocol, validation, size-limit, or Blender tool execution error; do not mask via fallback.
    Protocol(String),
}

impl LiveError {
    fn into_message(self) -> String {
        match self {
            Self::Unavailable(msg) | Self::Protocol(msg) => msg,
        }
    }
}

/// Load all embedded `blender_*` tool schemas compiled from `tools/blender/ferrix_blender/tools.json`.
///
/// # Panics
/// Panics only if the compile-time embedded `tools.json` is malformed JSON.
#[must_use]
pub fn blender_tools() -> Vec<Tool> {
    let defs: Vec<EmbeddedTool> = serde_json::from_str(EMBEDDED_TOOLS_JSON)
        .expect("embedded Blender tools.json must be valid");
    defs.into_iter()
        .map(|def| Tool::new(def.name, def.description, def.input_schema))
        .collect()
}

/// Resolve the Blender session JSON path from an explicit override, `FERRIX_BLENDER_SESSION`,
/// `HOME`, or `USERPROFILE`.
#[must_use]
pub fn session_file_path(override_path: Option<&Path>) -> Option<PathBuf> {
    session_file_path_from(
        override_path,
        env::var_os("FERRIX_BLENDER_SESSION").as_deref(),
        env::var_os("HOME").as_deref(),
        env::var_os("USERPROFILE").as_deref(),
    )
}

fn session_file_path_from(
    override_path: Option<&Path>,
    env_session: Option<&OsStr>,
    home: Option<&OsStr>,
    userprofile: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = override_path {
        return Some(path.to_path_buf());
    }
    if let Some(val) = env_session {
        if !val.is_empty() {
            return Some(PathBuf::from(val));
        }
    }
    let home_dir = home
        .filter(|v| !v.is_empty())
        .or_else(|| userprofile.filter(|v| !v.is_empty()))?;
    Some(
        PathBuf::from(home_dir)
            .join(".ferrix-blender")
            .join("session.json"),
    )
}

/// Validate a parsed [`BlenderSession`]: requires `port > 0` and a 64-character ASCII hex `token`.
///
/// # Errors
/// Returns a descriptive error if `port == 0` or `token` is not 64 hex digits.
pub fn validate_session(session: &BlenderSession) -> Result<(), String> {
    if session.port == 0 {
        return Err("invalid Blender session port: expected port > 0".into());
    }
    if session.token.len() != 64 || !session.token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid Blender session token: expected 64 hex characters, got {} bytes",
            session.token.len()
        ));
    }
    Ok(())
}

/// Read and validate a [`BlenderSession`] from `path`.
///
/// # Errors
/// Returns an error if the file cannot be read, contains invalid JSON, or fails validation.
pub fn read_session(path: &Path) -> Result<BlenderSession, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read Blender session {}: {e}", path.display()))?;
    let session: BlenderSession = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid Blender session JSON {}: {e}", path.display()))?;
    validate_session(&session)?;
    Ok(session)
}

/// Encode a newline-delimited JSON TCP request and enforce the 512 KiB ([`MAX_REQUEST_BYTES`]) cap.
///
/// # Errors
/// Returns an error if serialization fails or the encoded request exceeds [`MAX_REQUEST_BYTES`].
pub fn encode_request(token: &str, name: &str, args: &Value) -> Result<String, String> {
    let mut payload = serde_json::to_string(&WireRequest { token, name, args })
        .map_err(|e| format!("failed to encode Blender request: {e}"))?;
    payload.push('\n');
    if payload.len() > MAX_REQUEST_BYTES {
        return Err(format!(
            "Blender request exceeds {MAX_REQUEST_BYTES} byte (512 KiB) limit ({} bytes)",
            payload.len()
        ));
    }
    Ok(payload)
}

/// Send one tool request to a live [`BlenderSession`] over `127.0.0.1`.
///
/// # Errors
/// Returns an error on invalid session metadata, oversized request/response, TCP timeout/disconnect,
/// malformed JSON, or an error returned by Blender.
pub fn call_session(session: &BlenderSession, name: &str, args: &Value) -> Result<Value, String> {
    call_session_inner(session, name, args).map_err(LiveError::into_message)
}

/// Read a session file at `path` and send one tool request to the live Blender listener.
///
/// # Errors
/// Returns an error if the session file is missing/invalid or the live TCP request fails.
pub fn call_session_file(path: &Path, name: &str, args: &Value) -> Result<Value, String> {
    call_session_file_inner(path, name, args).map_err(LiveError::into_message)
}

fn call_session_file_inner(path: &Path, name: &str, args: &Value) -> Result<Value, LiveError> {
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(LiveError::Unavailable(format!(
                "session file not found at {}",
                path.display()
            )));
        }
        Err(err) => {
            return Err(LiveError::Protocol(format!(
                "failed to read Blender session {}: {err}",
                path.display()
            )));
        }
    };
    let session: BlenderSession = serde_json::from_str(&raw).map_err(|e| {
        LiveError::Protocol(format!(
            "invalid Blender session JSON {}: {e}",
            path.display()
        ))
    })?;
    call_session_inner(&session, name, args)
}

fn call_session_inner(
    session: &BlenderSession,
    name: &str,
    args: &Value,
) -> Result<Value, LiveError> {
    validate_session(session).map_err(LiveError::Protocol)?;
    let payload = encode_request(&session.token, name, args).map_err(LiveError::Protocol)?;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), session.port);
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|e| LiveError::Unavailable(format!("cannot connect to Blender at {addr}: {e}")))?;
    stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .map_err(|e| LiveError::Protocol(format!("failed to set write timeout: {e}")))?;
    stream
        .set_read_timeout(Some(READ_TIMEOUT))
        .map_err(|e| LiveError::Protocol(format!("failed to set read timeout: {e}")))?;
    stream
        .write_all(payload.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| LiveError::Protocol(format!("failed to send Blender request: {e}")))?;

    let line = read_bounded_line(&mut stream)?;
    parse_wire_response(&line).map_err(LiveError::Protocol)
}

fn read_bounded_line<R: Read>(reader: &mut R) -> Result<Vec<u8>, LiveError> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| LiveError::Protocol(format!("failed reading Blender response: {e}")))?;
        if n == 0 {
            return Err(LiveError::Protocol(
                "Blender disconnected before completing response. Check the scene before retrying."
                    .into(),
            ));
        }
        if buf.len() + n > MAX_RESPONSE_BYTES {
            let remaining = MAX_RESPONSE_BYTES - buf.len();
            if let Some(pos) = chunk[..remaining.min(n)].iter().position(|&b| b == b'\n') {
                buf.extend_from_slice(&chunk[..pos]);
                return Ok(buf);
            }
            return Err(LiveError::Protocol(format!(
                "Blender response exceeds {MAX_RESPONSE_BYTES} byte (1 MiB) limit"
            )));
        }
        if let Some(pos) = chunk[..n].iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&chunk[..pos]);
            return Ok(buf);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn parse_wire_response(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| format!("Blender response was not valid UTF-8: {e}"))?
        .trim();
    let parsed: Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON from Blender: {e}"))?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| "expected JSON object in Blender response".to_owned())?;
    if let Some(err) = obj.get("error") {
        if let Some(msg) = err.as_str() {
            return Err(msg.to_owned());
        }
        if !err.is_null() {
            return Err(err.to_string());
        }
    }
    obj.get("value")
        .cloned()
        .ok_or_else(|| "Blender response missing 'value' or 'error' field".to_owned())
}

/// Parse a `blender --version` stdout string (for example `"Blender 5.3.1"`) into `(major, minor, patch)`.
#[must_use]
pub fn parse_blender_version(output: &str) -> Option<(u32, u32, u32)> {
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("Blender ")
            .or_else(|| trimmed.strip_prefix("blender "))
        else {
            continue;
        };
        let Some(token) = rest.split_whitespace().next() else {
            continue;
        };
        let mut parts = token.split('.');
        let (Some(maj_s), Some(min_s)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(major), Ok(minor)) = (maj_s.parse::<u32>(), min_s.parse::<u32>()) else {
            continue;
        };
        let patch = parts
            .next()
            .and_then(|p| p.parse::<u32>().ok())
            .unwrap_or(0);
        return Some((major, minor, patch));
    }
    None
}

fn detect_blender_version(exe: &Path) -> Result<(u32, u32, u32), String> {
    let output = Command::new(exe)
        .arg("--version")
        .output()
        .map_err(|e| format!("failed to run {} --version: {e}", exe.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{} --version exited with {}",
            exe.display(),
            output.status
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_blender_version(&stdout).ok_or_else(|| {
        format!(
            "could not parse Blender version from {} --version output",
            exe.display()
        )
    })
}

fn find_in_path(binary_name: &OsStr) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let with_exe = candidate.with_extension("exe");
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

fn windows_blender_candidates(program_files: &Path) -> Vec<PathBuf> {
    let foundation = program_files.join("Blender Foundation");
    let Ok(entries) = fs::read_dir(&foundation) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.to_ascii_lowercase().starts_with("blender 5."))
        })
        .collect();
    dirs.sort();
    dirs.reverse();
    dirs.into_iter()
        .map(|dir| dir.join("blender.exe"))
        .filter(|exe| exe.is_file())
        .collect()
}

/// Locate a Blender 5.0+ executable using:
/// `FERRIX_BLENDER` -> macOS `/Applications/Blender.app/Contents/MacOS/Blender` ->
/// Windows `%ProgramFiles%\Blender Foundation\Blender 5.*\blender.exe` -> `blender` on `PATH`.
#[must_use]
pub fn find_blender_executable() -> Option<PathBuf> {
    if let Some(val) = env::var_os("FERRIX_BLENDER") {
        if !val.is_empty() {
            let path = PathBuf::from(&val);
            if path.is_file() {
                return Some(path);
            }
            if let Some(found) = find_in_path(&val) {
                return Some(found);
            }
        }
    }
    let mac = Path::new("/Applications/Blender.app/Contents/MacOS/Blender");
    if mac.is_file() {
        return Some(mac.to_path_buf());
    }
    if let Some(pf) = env::var_os("ProgramFiles") {
        if !pf.is_empty() {
            if let Some(found) = windows_blender_candidates(Path::new(&pf))
                .into_iter()
                .next()
            {
                return Some(found);
            }
        }
    }
    find_in_path(OsStr::new("blender")).or_else(|| find_in_path(OsStr::new("blender.exe")))
}

fn normalize_addon_parent(candidate: &Path) -> Option<PathBuf> {
    if candidate
        .join("ferrix_blender")
        .join("actions.py")
        .is_file()
    {
        return Some(candidate.to_path_buf());
    }
    if candidate
        .file_name()
        .is_some_and(|name| name == OsStr::new("ferrix_blender"))
        && candidate.join("actions.py").is_file()
    {
        return candidate.parent().map(Path::to_path_buf);
    }
    None
}

fn blender_5_version_subdirs(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.starts_with("5."))
        })
        .collect();
    dirs.sort();
    dirs.reverse();
    dirs
}

fn installed_addon_parents() -> Vec<PathBuf> {
    let mut parents = Vec::new();
    let mut roots = Vec::new();
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home_path = PathBuf::from(home);
        roots.push(home_path.join("Library/Application Support/Blender"));
        roots.push(home_path.join(".config/blender"));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(xdg).join("blender"));
    }
    if let Some(appdata) = env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(appdata).join("Blender Foundation/Blender"));
    }
    for root in roots {
        for ver_dir in blender_5_version_subdirs(&root) {
            parents.push(ver_dir.join("scripts/addons"));
            parents.push(ver_dir.join("extensions/user_default"));
        }
    }
    parents
}

/// Locate the parent directory containing `ferrix_blender/actions.py`.
///
/// Checks `explicit`, `FERRIX_BLENDER_ADDON_DIR`, `project_root` / `current_dir` / `current_exe`
/// ancestor `tools/blender` checkouts, `CARGO_MANIFEST_DIR/../../tools/blender`, and installed
/// Blender 5.x add-on directories.
#[must_use]
pub fn find_addon_parent_dir(
    explicit: Option<&Path>,
    project_root: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        if let Some(parent) = normalize_addon_parent(dir) {
            return Some(parent);
        }
    }
    if let Some(val) = env::var_os("FERRIX_BLENDER_ADDON_DIR") {
        if !val.is_empty() {
            if let Some(parent) = normalize_addon_parent(Path::new(&val)) {
                return Some(parent);
            }
        }
    }
    let mut search_roots = Vec::new();
    if let Some(root) = project_root {
        search_roots.push(root.to_path_buf());
    }
    if let Ok(cwd) = env::current_dir() {
        search_roots.push(cwd);
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            search_roots.push(parent.to_path_buf());
        }
    }
    for start in search_roots {
        for ancestor in start.ancestors() {
            let candidate = ancestor.join("tools/blender");
            if let Some(parent) = normalize_addon_parent(&candidate) {
                return Some(parent);
            }
        }
    }
    let manifest_tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/blender");
    if let Some(parent) = normalize_addon_parent(&manifest_tools) {
        return Some(parent);
    }
    for candidate in installed_addon_parents() {
        if let Some(parent) = normalize_addon_parent(&candidate) {
            return Some(parent);
        }
    }
    None
}

/// Build the CLI argument list passed to Blender for headless batch execution.
#[must_use]
pub fn build_headless_args(blend_path: Option<&Path>, runner_script: &Path) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--background"),
        OsString::from("--factory-startup"),
        OsString::from("--disable-autoexec"),
    ];
    if let Some(blend) = blend_path {
        args.push(blend.as_os_str().to_os_string());
    }
    args.push(OsString::from("--python-exit-code"));
    args.push(OsString::from("1"));
    args.push(OsString::from("--python"));
    args.push(runner_script.as_os_str().to_os_string());
    args
}

/// Parse the `__FERRIX_RESULT__:<json>` payload emitted to stdout by the headless Python runner.
///
/// # Errors
/// Returns an error if no result line is found, the JSON is malformed, or Blender reported an error.
pub fn parse_headless_stdout(stdout: &str) -> Result<Value, String> {
    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if let Some(payload) = trimmed.strip_prefix(RESULT_PREFIX) {
            return parse_wire_response(payload.as_bytes());
        }
    }
    Err(format!(
        "headless Blender execution did not emit a {RESULT_PREFIX} response line"
    ))
}

fn resolve_headless_blend_path(cfg: &BlenderBridgeConfig) -> Result<Option<&Path>, String> {
    match &cfg.blend_path {
        Some(path) if path.is_file() => Ok(Some(path.as_path())),
        Some(path) if cfg.save_blend => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!(
                            "failed to create parent directory {}: {e}",
                            parent.display()
                        )
                    })?;
                }
            }
            Ok(None)
        }
        Some(path) => Err(format!("blend file not found: {}", path.display())),
        None => Ok(None),
    }
}

fn interpret_headless_output(output: &std::process::Output) -> Result<Value, String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_headless_stdout(&stdout) {
        Ok(value) => {
            if !output.status.success() {
                return Err(format!(
                    "headless Blender exited with {} despite returning a value",
                    output.status
                ));
            }
            Ok(value)
        }
        Err(parse_err) => {
            if output.status.success() || !parse_err.contains(RESULT_PREFIX) {
                return Err(parse_err);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            if detail.is_empty() {
                Err(format!(
                    "headless Blender exited with {}: {parse_err}",
                    output.status
                ))
            } else {
                Err(format!(
                    "headless Blender exited with {}: {detail}",
                    output.status
                ))
            }
        }
    }
}

/// Execute a `blender_*` tool via headless `blender --background` using a disposable runner in a `TempDir`.
///
/// # Errors
/// Returns an error if Blender 5.0+ or `ferrix_blender` cannot be found, the `.blend` path is
/// missing when `save_blend` is false, the request exceeds [`MAX_REQUEST_BYTES`], or Blender fails.
pub fn call_headless(cfg: &BlenderBridgeConfig, name: &str, args: &Value) -> Result<Value, String> {
    let args_bytes =
        serde_json::to_vec(args).map_err(|e| format!("failed to serialize Blender args: {e}"))?;
    if args_bytes.len() > MAX_REQUEST_BYTES {
        return Err(format!(
            "Blender request exceeds {MAX_REQUEST_BYTES} byte (512 KiB) limit"
        ));
    }

    let (blender_exe, check_version) = match &cfg.blender_bin {
        Some(exe) => (exe.clone(), false),
        None => (
            find_blender_executable().ok_or_else(|| {
                "Blender 5.0+ executable not found (set FERRIX_BLENDER or install Blender 5.0+)"
                    .to_owned()
            })?,
            true,
        ),
    };
    if check_version {
        if let Ok((major, minor, patch)) = detect_blender_version(&blender_exe) {
            if major < 5 {
                return Err(format!(
                    "found Blender {major}.{minor}.{patch} at {}, but Ferrix requires Blender 5.0+",
                    blender_exe.display()
                ));
            }
        }
    }

    let addon_parent = find_addon_parent_dir(
        cfg.addon_parent_dir.as_deref(),
        cfg.project_root.as_deref(),
    )
    .ok_or_else(|| {
        "could not locate ferrix_blender add-on (set FERRIX_BLENDER_ADDON_DIR or run `ferrix blender install`)"
            .to_owned()
    })?;

    let open_blend = resolve_headless_blend_path(cfg)?;

    let temp = tempfile::tempdir()
        .map_err(|e| format!("failed to create headless Blender temp directory: {e}"))?;
    let request_path = temp.path().join("request.json");
    let runner_path = temp.path().join("runner.py");
    let payload = json!({
        "addon_parent": addon_parent.to_string_lossy(),
        "name": name,
        "args": args,
        "save_blend": cfg.save_blend,
        "blend_path": cfg.blend_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
    });
    fs::write(
        &request_path,
        serde_json::to_vec(&payload)
            .map_err(|e| format!("failed to encode headless request: {e}"))?,
    )
    .map_err(|e| format!("failed to write headless request: {e}"))?;
    fs::write(&runner_path, HEADLESS_RUNNER_PY)
        .map_err(|e| format!("failed to write headless runner script: {e}"))?;

    let cli_args = build_headless_args(open_blend, &runner_path);
    let output = Command::new(&blender_exe)
        .args(&cli_args)
        .output()
        .map_err(|e| format!("failed to spawn {}: {e}", blender_exe.display()))?;

    interpret_headless_output(&output)
}

/// Dispatch a `blender_*` MCP tool call using live TCP when available, automatically falling back
/// to headless `blender --background` batch execution when no live session can be reached (or when
/// `headless` / `blend_path` is explicitly configured).
///
/// # Errors
/// Returns an error if arguments are not a JSON object, if live protocol/validation fails, or if
/// both live and headless execution fail.
pub fn call(cfg: &BlenderBridgeConfig, name: &str, args: &Value) -> Result<Value, String> {
    if !args.is_object() {
        return Err("expected an argument object".into());
    }
    if cfg.headless || cfg.blend_path.is_some() {
        return call_headless(cfg, name, args);
    }

    let Some(session_path) = session_file_path(cfg.session_path.as_deref()) else {
        return call_headless(cfg, name, args);
    };

    match call_session_file_inner(&session_path, name, args) {
        Ok(value) => Ok(value),
        Err(LiveError::Protocol(err)) => Err(err),
        Err(LiveError::Unavailable(live_err)) => call_headless(cfg, name, args).map_err(|h_err| {
            format!(
                "live Blender session unavailable ({live_err}; open Blender and choose Ferrix > Start MCP); headless fallback failed: {h_err}"
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_path_precedence_respects_override_env_and_home() {
        let explicit = Path::new("/tmp/custom-session.json");
        assert_eq!(
            session_file_path_from(
                Some(explicit),
                Some(OsStr::new("/env/session.json")),
                Some(OsStr::new("/home/u")),
                Some(OsStr::new("C:\\Users\\u")),
            ),
            Some(explicit.to_path_buf())
        );
        assert_eq!(
            session_file_path_from(
                None,
                Some(OsStr::new("/env/session.json")),
                Some(OsStr::new("/home/u")),
                None,
            ),
            Some(PathBuf::from("/env/session.json"))
        );
        assert_eq!(
            session_file_path_from(None, None, Some(OsStr::new("/home/u")), None),
            Some(PathBuf::from("/home/u/.ferrix-blender/session.json"))
        );
        assert_eq!(
            session_file_path_from(
                None,
                Some(OsStr::new("")),
                None,
                Some(OsStr::new("/users/win")),
            ),
            Some(PathBuf::from("/users/win/.ferrix-blender/session.json"))
        );
        assert_eq!(session_file_path_from(None, None, None, None), None);
    }

    #[test]
    fn parses_blender_version_strings() {
        assert_eq!(
            parse_blender_version("Blender 5.3.1\n\tbuild date: 2026-01-01\n"),
            Some((5, 3, 1))
        );
        assert_eq!(
            parse_blender_version("Blender 5.0.0 Alpha"),
            Some((5, 0, 0))
        );
        assert_eq!(parse_blender_version("Blender 4.2"), Some((4, 2, 0)));
        assert_eq!(parse_blender_version("not blender"), None);
    }

    #[test]
    fn parses_windows_and_addon_version_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let pf = tmp.path().join("ProgramFiles");
        let b50 = pf.join("Blender Foundation/Blender 5.0");
        let b53 = pf.join("Blender Foundation/Blender 5.3");
        let b42 = pf.join("Blender Foundation/Blender 4.2");
        fs::create_dir_all(&b50).unwrap();
        fs::create_dir_all(&b53).unwrap();
        fs::create_dir_all(&b42).unwrap();
        fs::write(b50.join("blender.exe"), b"").unwrap();
        fs::write(b53.join("blender.exe"), b"").unwrap();
        fs::write(b42.join("blender.exe"), b"").unwrap();
        let found = windows_blender_candidates(&pf);
        assert_eq!(
            found,
            vec![b53.join("blender.exe"), b50.join("blender.exe")]
        );
    }
}
