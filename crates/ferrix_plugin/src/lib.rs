//! Zero-trust sandboxed WebAssembly plugin runtime (`wasmtime`) for Ferrix.
//!
//! Enforces strict fuel metering, memory caps, SHA-256 manifest verification,
//! and explicit host capability bindings for custom inspector fields, gizmo
//! draw calls, procedural generators, and asset importers.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// Functional category of a Ferrix WebAssembly plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PluginKind {
    Inspector,
    Gizmo,
    Generator,
    Importer,
}

/// Explicit host capability granted to a sandboxed plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PluginPermission {
    ReadScene,
    EmitInspector,
    EmitGizmos,
    GenerateAsset,
    ImportAsset,
}

/// Execution limits enforced on every plugin invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLimits {
    pub max_fuel: u64,
    pub max_memory_bytes: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            max_fuel: 500_000,
            max_memory_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Declarative RON manifest stored alongside a `.wasm` plugin (`plugin.ron`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub entry_wasm: String,
    pub sha256: String,
    pub kind: PluginKind,
    #[serde(default)]
    pub permissions: BTreeSet<PluginPermission>,
    #[serde(default)]
    pub limits: SandboxLimits,
}

impl PluginManifest {
    /// Validate manifest invariants before loading or installing.
    ///
    /// # Errors
    /// Returns [`PluginError::InvalidManifest`] if required fields or limits are invalid.
    pub fn validate(&self) -> Result<(), PluginError> {
        if self.id.trim().is_empty()
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(PluginError::InvalidManifest("invalid plugin id".into()));
        }
        if self.name.trim().is_empty() || self.version.trim().is_empty() {
            return Err(PluginError::InvalidManifest(
                "name and version are required".into(),
            ));
        }
        if self.entry_wasm.trim().is_empty()
            || self.entry_wasm.contains("..")
            || Path::new(&self.entry_wasm).is_absolute()
        {
            return Err(PluginError::InvalidManifest(
                "entry_wasm must be a safe relative path".into(),
            ));
        }
        if self.limits.max_fuel == 0 || self.limits.max_memory_bytes < 65_536 {
            return Err(PluginError::InvalidManifest(
                "sandbox limits must allow at least 1 fuel and 64 KiB memory".into(),
            ));
        }
        Ok(())
    }
}

/// Custom inspector field emitted by a sandboxed plugin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginInspectorField {
    pub field_id: i32,
    pub value: f32,
    pub min: f32,
    pub max: f32,
}

/// 3D viewport gizmo line segment emitted by a sandboxed plugin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginGizmoSegment {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub color: [f32; 3],
}

/// Collected host output from a single sandboxed plugin invocation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostOutput {
    pub fields: Vec<PluginInspectorField>,
    pub gizmos: Vec<PluginGizmoSegment>,
    pub log_codes: Vec<i32>,
    pub fuel_consumed: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("plugin I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("plugin manifest parse failed: {0}")]
    Parse(#[from] ron::error::SpannedError),
    #[error("invalid plugin manifest: {0}")]
    InvalidManifest(String),
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("permission denied: {0:?}")]
    PermissionDenied(PluginPermission),
    #[error("plugin exhausted fuel budget")]
    FuelExhausted,
    #[error("plugin runtime error: {0}")]
    Runtime(String),
    #[error("wasmtime runtime feature is disabled")]
    RuntimeDisabled,
}

/// Compute lowercase hex SHA-256 digest of bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Load and verify a plugin manifest and its WebAssembly payload from `dir`.
///
/// # Errors
/// Returns [`PluginError`] if `plugin.ron` or the `.wasm` payload is missing,
/// invalid, or fails SHA-256 verification.
pub fn read_verified_plugin(dir: &Path) -> Result<(PluginManifest, Vec<u8>), PluginError> {
    let manifest_path = dir.join("plugin.ron");
    let raw = fs::read_to_string(&manifest_path)?;
    let manifest: PluginManifest = ron::from_str(&raw)?;
    manifest.validate()?;
    let wasm_path: PathBuf = dir.join(&manifest.entry_wasm);
    let bytes = fs::read(&wasm_path)?;
    if !manifest.sha256.is_empty() {
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(&manifest.sha256) {
            return Err(PluginError::ChecksumMismatch {
                expected: manifest.sha256,
                actual,
            });
        }
    }
    Ok((manifest, bytes))
}

/// Compiled, verified plugin ready for sandboxed invocation.
pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    #[cfg(feature = "runtime")]
    module: wasmtime::Module,
    #[cfg(not(feature = "runtime"))]
    _bytes: Vec<u8>,
}

/// Sandboxed WebAssembly plugin host.
pub struct PluginHost {
    #[cfg(feature = "runtime")]
    engine: wasmtime::Engine,
}

#[cfg(feature = "runtime")]
struct StoreData {
    permissions: BTreeSet<PluginPermission>,
    output: HostOutput,
    limiter: wasmtime::StoreLimits,
}

impl PluginHost {
    /// Construct a new sandboxed [`PluginHost`] with fuel metering enabled.
    ///
    /// # Errors
    /// Returns [`PluginError::Runtime`] if engine initialization fails.
    pub fn new() -> Result<Self, PluginError> {
        #[cfg(feature = "runtime")]
        {
            let mut cfg = wasmtime::Config::new();
            cfg.consume_fuel(true);
            let engine =
                wasmtime::Engine::new(&cfg).map_err(|e| PluginError::Runtime(e.to_string()))?;
            Ok(Self { engine })
        }
        #[cfg(not(feature = "runtime"))]
        {
            Ok(Self {})
        }
    }

    /// Verify and compile a plugin from in-memory `.wasm` or `.wat` bytes.
    ///
    /// # Errors
    /// Returns [`PluginError`] on invalid manifest, checksum mismatch, or invalid module.
    pub fn load_bytes(
        &self,
        manifest: PluginManifest,
        bytes: &[u8],
    ) -> Result<LoadedPlugin, PluginError> {
        manifest.validate()?;
        if !manifest.sha256.is_empty() {
            let actual = sha256_hex(bytes);
            if !actual.eq_ignore_ascii_case(&manifest.sha256) {
                return Err(PluginError::ChecksumMismatch {
                    expected: manifest.sha256,
                    actual,
                });
            }
        }
        #[cfg(feature = "runtime")]
        {
            let module = wasmtime::Module::new(&self.engine, bytes)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            Ok(LoadedPlugin { manifest, module })
        }
        #[cfg(not(feature = "runtime"))]
        {
            Ok(LoadedPlugin {
                manifest,
                _bytes: bytes.to_vec(),
            })
        }
    }

    /// Load and verify a plugin directory containing `plugin.ron` and its `.wasm` binary.
    ///
    /// # Errors
    /// Returns [`PluginError`] on I/O, manifest, checksum, or compilation failures.
    pub fn load_dir(&self, dir: &Path) -> Result<LoadedPlugin, PluginError> {
        let (manifest, bytes) = read_verified_plugin(dir)?;
        self.load_bytes(manifest, &bytes)
    }

    /// Invoke an exported `fn(f32) -> f32` inside an isolated store with fuel and memory limits.
    ///
    /// # Errors
    /// Returns [`PluginError::FuelExhausted`], [`PluginError::Runtime`], or
    /// [`PluginError::RuntimeDisabled`] when built without the `runtime` feature.
    #[allow(clippy::too_many_lines)]
    pub fn call_f32(
        &self,
        plugin: &LoadedPlugin,
        export_name: &str,
        arg: f32,
    ) -> Result<(f32, HostOutput), PluginError> {
        #[cfg(feature = "runtime")]
        {
            use wasmtime::{Caller, Linker, Store, StoreLimitsBuilder, Trap};

            let limits = StoreLimitsBuilder::new()
                .memory_size(plugin.manifest.limits.max_memory_bytes)
                .instances(4)
                .tables(4)
                .build();
            let data = StoreData {
                permissions: plugin.manifest.permissions.clone(),
                output: HostOutput::default(),
                limiter: limits,
            };
            let mut store = Store::new(&self.engine, data);
            store.limiter(|d| &mut d.limiter);
            store
                .set_fuel(plugin.manifest.limits.max_fuel)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;

            let mut linker = Linker::<StoreData>::new(&self.engine);
            linker
                .func_wrap(
                    "ferrix",
                    "emit_field",
                    |mut caller: Caller<'_, StoreData>, id: i32, val: f32, min: f32, max: f32| {
                        if caller
                            .data()
                            .permissions
                            .contains(&PluginPermission::EmitInspector)
                        {
                            caller.data_mut().output.fields.push(PluginInspectorField {
                                field_id: id,
                                value: val,
                                min,
                                max,
                            });
                        }
                    },
                )
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            linker
                .func_wrap(
                    "ferrix",
                    "emit_gizmo_line",
                    |mut caller: Caller<'_, StoreData>,
                     x0: f32,
                     y0: f32,
                     z0: f32,
                     x1: f32,
                     y1: f32,
                     z1: f32,
                     r: f32,
                     g: f32,
                     b: f32| {
                        if caller
                            .data()
                            .permissions
                            .contains(&PluginPermission::EmitGizmos)
                        {
                            caller.data_mut().output.gizmos.push(PluginGizmoSegment {
                                start: [x0, y0, z0],
                                end: [x1, y1, z1],
                                color: [r, g, b],
                            });
                        }
                    },
                )
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            linker
                .func_wrap(
                    "ferrix",
                    "log_code",
                    |mut caller: Caller<'_, StoreData>, code: i32| {
                        caller.data_mut().output.log_codes.push(code);
                    },
                )
                .map_err(|e| PluginError::Runtime(e.to_string()))?;

            let instance = linker
                .instantiate(&mut store, &plugin.module)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            let func = instance
                .get_typed_func::<f32, f32>(&mut store, export_name)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;

            let value = match func.call(&mut store, arg) {
                Ok(v) => v,
                Err(err) => {
                    if err.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
                        return Err(PluginError::FuelExhausted);
                    }
                    return Err(PluginError::Runtime(err.to_string()));
                }
            };
            let remaining = store.get_fuel().unwrap_or(0);
            let mut output = store.into_data().output;
            output.fuel_consumed = plugin.manifest.limits.max_fuel.saturating_sub(remaining);
            Ok((value, output))
        }
        #[cfg(not(feature = "runtime"))]
        {
            let _ = (plugin, export_name, arg);
            Err(PluginError::RuntimeDisabled)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(sha256: String) -> PluginManifest {
        let mut permissions = BTreeSet::new();
        permissions.insert(PluginPermission::EmitInspector);
        permissions.insert(PluginPermission::EmitGizmos);
        PluginManifest {
            id: "ferrix.sample-gizmo".into(),
            name: "Sample Gizmo".into(),
            version: "0.1.0".into(),
            author: "Ferrix".into(),
            entry_wasm: "plugin.wasm".into(),
            sha256,
            kind: PluginKind::Gizmo,
            permissions,
            limits: SandboxLimits::default(),
        }
    }

    #[test]
    fn manifest_validation_rejects_traversal_and_bad_checksum() {
        let mut bad = sample_manifest(String::new());
        bad.entry_wasm = "../escape.wasm".into();
        assert!(bad.validate().is_err());

        let host = PluginHost::new().unwrap();
        let mismatched = sample_manifest("0000".into());
        assert!(matches!(
            host.load_bytes(mismatched, b"fake"),
            Err(PluginError::ChecksumMismatch { .. })
        ));
    }

    #[cfg(feature = "runtime")]
    #[test]
    fn wasmtime_sandbox_executes_host_bindings_and_enforces_fuel() {
        let wat = br#"
        (module
          (import "ferrix" "emit_field" (func $emit_field (param i32 f32 f32 f32)))
          (import "ferrix" "emit_gizmo_line" (func $emit_gizmo (param f32 f32 f32 f32 f32 f32 f32 f32 f32)))
          (func (export "evaluate") (param $x f32) (result f32)
            (call $emit_field (i32.const 7) (local.get $x) (f32.const 0.0) (f32.const 10.0))
            (call $emit_gizmo
              (f32.const 0.0) (f32.const 0.0) (f32.const 0.0)
              (local.get $x) (f32.const 1.0) (f32.const 0.0)
              (f32.const 0.2) (f32.const 0.8) (f32.const 1.0))
            (f32.mul (local.get $x) (f32.const 2.0))
          )
          (func (export "spin_forever") (param f32) (result f32)
            (loop $l
              (br $l)
            )
            (f32.const 0.0)
          )
        )
        "#;
        let host = PluginHost::new().unwrap();
        let mut manifest = sample_manifest(sha256_hex(wat));
        manifest.limits.max_fuel = 10_000;
        let plugin = host.load_bytes(manifest, wat).unwrap();

        let (result, out) = host.call_f32(&plugin, "evaluate", 3.5).unwrap();
        assert!((result - 7.0).abs() < 1e-5);
        assert_eq!(out.fields.len(), 1);
        assert_eq!(out.fields[0].field_id, 7);
        assert_eq!(out.gizmos.len(), 1);
        assert!(out.fuel_consumed > 0);

        let err = host.call_f32(&plugin, "spin_forever", 0.0).unwrap_err();
        assert!(matches!(err, PluginError::FuelExhausted));
    }
}
