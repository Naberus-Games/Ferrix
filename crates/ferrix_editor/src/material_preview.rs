//! Headless state for live GPU preview of compiled custom material-graph WGSL shaders.
//!
//! Tracks compiled WGSL overrides keyed by material name, validates WGSL snippets headlessly,
//! retains the last working shader on error, handles debounced disk hot-reload for
//! `assets/materials/<name>.wgsl` and `.mat.ron`, and queues atomic updates for `Viewport`.

use ferrix_bmesh::material::MaterialGraph;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Scope of objects affected by the live custom material shader in the 3D viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PreviewTarget {
    /// Apply the custom material shader only to currently selected objects.
    #[default]
    SelectedOnly,
    /// Apply the custom material shader to all scene objects (excluding the reference grid).
    All,
}

impl PreviewTarget {
    /// Returns `true` when preview is scoped to selected objects only.
    #[must_use]
    pub const fn is_selected_only(self) -> bool {
        matches!(self, Self::SelectedOnly)
    }

    /// Human-readable label for UI controls and status text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SelectedOnly => "Selected",
            Self::All => "All",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiskSourceKind {
    Wgsl,
    MatRon,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiskStamp {
    path: PathBuf,
    kind: DiskSourceKind,
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Clone, Debug, Default)]
struct DiskWatch {
    material_name: String,
    observed: Option<DiskStamp>,
    delivered: Option<DiskStamp>,
}

/// Headless controller for live WGSL material preview and debounced disk hot-reload.
#[derive(Clone, Debug)]
pub struct MaterialPreviewState {
    /// Whether live custom material preview is active in the 3D viewport.
    /// Defaults to `false` so `--smoke-test` and `--bench-viewport` stay unaffected.
    pub enabled: bool,
    /// Whether the custom material applies to selected objects only or all objects.
    pub target: PreviewTarget,
    /// Name of the currently previewed material, if any.
    pub active_material: Option<String>,
    /// Most recent headless or GPU validation error, if any.
    pub last_error: Option<String>,
    cache: BTreeMap<String, String>,
    active_wgsl: Option<String>,
    pending_sync: Option<(Option<String>, bool)>,
    disk_watch: Option<DiskWatch>,
}

impl Default for MaterialPreviewState {
    fn default() -> Self {
        Self {
            enabled: false,
            target: PreviewTarget::SelectedOnly,
            active_material: None,
            last_error: None,
            cache: BTreeMap::new(),
            active_wgsl: None,
            pending_sync: None,
            disk_watch: None,
        }
    }
}

impl MaterialPreviewState {
    /// Toggle live material preview on or off. Returns `true` if the state changed.
    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.enabled == enabled {
            return false;
        }
        self.enabled = enabled;
        let selected_only = self.target.is_selected_only();
        if enabled {
            if let Some(wgsl) = self.active_wgsl.clone() {
                self.pending_sync = Some((Some(wgsl), selected_only));
            }
        } else {
            self.pending_sync = Some((None, selected_only));
        }
        true
    }

    /// Switch whether the preview applies to selected objects only or all objects.
    /// Returns `true` if the target changed.
    pub fn set_target(&mut self, target: PreviewTarget) -> bool {
        if self.target == target {
            return false;
        }
        self.target = target;
        if self.enabled {
            self.pending_sync = Some((self.active_wgsl.clone(), target.is_selected_only()));
        }
        true
    }

    /// Validate and stage a compiled WGSL material snippet under `name`.
    ///
    /// On validation error, retains the previous working shader in both `cache` and
    /// `active_wgsl`, records `last_error`, and returns `Err(message)`.
    /// Returns `Ok(true)` if the active shader changed, or `Ok(false)` if unchanged.
    ///
    /// # Errors
    /// Returns a diagnostic message if the WGSL snippet fails headless validation.
    pub fn update_from_wgsl(&mut self, name: &str, wgsl: &str) -> Result<bool, String> {
        if let Err(err) = validate_material_wgsl(wgsl) {
            self.last_error = Some(err.clone());
            return Err(err);
        }

        let name_owned = name.to_owned();
        let wgsl_owned = wgsl.to_owned();
        let changed = self.active_material.as_deref() != Some(name)
            || self.active_wgsl.as_deref() != Some(wgsl);

        self.cache.insert(name_owned.clone(), wgsl_owned.clone());
        self.active_material = Some(name_owned);
        self.active_wgsl = Some(wgsl_owned.clone());
        self.last_error = None;

        if changed && self.enabled {
            self.pending_sync = Some((Some(wgsl_owned), self.target.is_selected_only()));
        }
        Ok(changed)
    }

    /// Debounced poll of `assets/materials/<name>.wgsl` and `assets/materials/<name>.mat.ron`.
    ///
    /// Uses two-observation stamp stability (matching `workspace.rs`) so partial writes settle
    /// before reading/compiling. Returns `None` while unchanged or debouncing, and
    /// `Some(Result<changed, err>)` once a stable update is processed.
    pub fn poll_disk_material(
        &mut self,
        project_root: &Path,
        name: &str,
    ) -> Option<Result<bool, String>> {
        let stamp = probe_disk_material(project_root, name)?;
        let watch = self.disk_watch.get_or_insert_with(|| DiskWatch {
            material_name: name.to_owned(),
            observed: None,
            delivered: None,
        });
        if watch.material_name != name {
            name.clone_into(&mut watch.material_name);
            watch.observed = None;
            watch.delivered = None;
        }

        // Wait for two consecutive identical observations before loading (debounce).
        if watch.observed.as_ref() != Some(&stamp) {
            watch.observed = Some(stamp);
            return None;
        }
        if watch.delivered.as_ref() == Some(&stamp) {
            return None;
        }
        watch.delivered = Some(stamp.clone());

        let wgsl = match load_disk_wgsl(&stamp) {
            Ok(src) => src,
            Err(err) => {
                self.last_error = Some(err.clone());
                return Some(Err(err));
            }
        };
        Some(self.update_from_wgsl(name, &wgsl))
    }

    /// Take the next pending GPU hot-swap command `(wgsl_override, selected_only)` for `Viewport`.
    /// `None` inside the tuple instructs `SceneRenderer` to restore the default PBR pipeline.
    pub fn take_pending_shader(&mut self) -> Option<(Option<String>, bool)> {
        self.pending_sync.take()
    }

    /// Record the result of GPU shader compilation from the viewport worker thread.
    /// On error, stores the diagnostic in `last_error` without discarding the last working shader.
    pub fn record_gpu_result(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err);
            }
        }
    }

    /// Disable live preview, clear active selection/errors, and queue restoring default PBR.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clear(&mut self) {
        self.enabled = false;
        self.active_material = None;
        self.active_wgsl = None;
        self.last_error = None;
        self.disk_watch = None;
        self.pending_sync = Some((None, self.target.is_selected_only()));
    }

    /// Concise status line for the editor status bar and Materials workspace.
    #[must_use]
    pub fn status_text(&self) -> String {
        if let Some(err) = &self.last_error {
            return format!("Material Preview Error (kept last working): {err}");
        }
        if !self.enabled {
            return "Material Preview: Off".into();
        }
        match &self.active_material {
            Some(name) => format!("Material Preview: {name} ({})", self.target.label()),
            None => format!("Material Preview: On ({})", self.target.label()),
        }
    }

    /// Retrieve the last validated WGSL cached for `name`, if present.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn cached_wgsl(&self, name: &str) -> Option<&str> {
        self.cache.get(name).map(String::as_str)
    }

    /// Retrieve the currently active validated WGSL snippet, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn active_wgsl(&self) -> Option<&str> {
        self.active_wgsl.as_deref()
    }
}

/// Headless structural validation for a `MaterialGraph` WGSL evaluation snippet.
///
/// Full WGSL type-checking runs on the GPU worker via `SceneRenderer::set_material_graph_wgsl`;
/// this pre-check catches malformed, incomplete, or conflicting snippets immediately without
/// requiring a GPU device.
///
/// # Errors
/// Returns a human-readable diagnostic describing the first structural error found.
pub fn validate_material_wgsl(wgsl: &str) -> Result<(), String> {
    let stripped = strip_wgsl_comments(wgsl);
    if stripped.trim().is_empty() {
        return Err("material WGSL source is empty".into());
    }
    for forbidden in ["@vertex", "@fragment", "@compute"] {
        if stripped.contains(forbidden) {
            return Err(format!(
                "material snippet must not define a shader entry point ({forbidden})"
            ));
        }
    }
    if !stripped.contains("struct MaterialSample") {
        return Err("missing `struct MaterialSample` definition".into());
    }
    for field in ["base_color", "roughness", "metallic"] {
        if !stripped.contains(field) {
            return Err(format!("`MaterialSample` missing required field `{field}`"));
        }
    }
    let Some(fn_idx) = stripped.find("fn eval_material") else {
        return Err("missing `fn eval_material(uv: vec2<f32>) -> MaterialSample`".into());
    };
    let after_fn = &stripped[fn_idx..];
    if !after_fn.contains("-> MaterialSample") {
        return Err("`eval_material` must return `MaterialSample`".into());
    }
    if !after_fn.contains("return") {
        return Err("`eval_material` must contain a `return` statement".into());
    }
    check_balanced_delimiters(&stripped)?;
    Ok(())
}

fn strip_wgsl_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut block_depth = 0usize;
    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn check_balanced_delimiters(src: &str) -> Result<(), String> {
    let mut stack = Vec::new();
    for ch in src.chars() {
        match ch {
            '{' | '(' | '[' => stack.push(ch),
            '}' | ')' | ']' => {
                let expected = match ch {
                    '}' => '{',
                    ')' => '(',
                    _ => '[',
                };
                if stack.pop() != Some(expected) {
                    return Err(format!("unmatched closing `{ch}` in WGSL"));
                }
            }
            _ => {}
        }
    }
    if let Some(open) = stack.pop() {
        return Err(format!("unclosed delimiter `{open}` in WGSL"));
    }
    Ok(())
}

fn probe_disk_material(project_root: &Path, name: &str) -> Option<DiskStamp> {
    let dir = project_root.join("assets").join("materials");
    let wgsl_path = dir.join(format!("{name}.wgsl"));
    let ron_path = dir.join(format!("{name}.mat.ron"));

    let wgsl_meta = fs::metadata(&wgsl_path).ok();
    let ron_meta = fs::metadata(&ron_path).ok();

    match (wgsl_meta, ron_meta) {
        (Some(wm), Some(rm)) => {
            let w_mod = wm.modified().ok();
            let r_mod = rm.modified().ok();
            // Prefer `.mat.ron` if it was edited more recently than `.wgsl`.
            if r_mod > w_mod {
                Some(DiskStamp {
                    path: ron_path,
                    kind: DiskSourceKind::MatRon,
                    modified: r_mod,
                    len: rm.len(),
                })
            } else {
                Some(DiskStamp {
                    path: wgsl_path,
                    kind: DiskSourceKind::Wgsl,
                    modified: w_mod,
                    len: wm.len(),
                })
            }
        }
        (Some(wm), None) => Some(DiskStamp {
            path: wgsl_path,
            kind: DiskSourceKind::Wgsl,
            modified: wm.modified().ok(),
            len: wm.len(),
        }),
        (None, Some(rm)) => Some(DiskStamp {
            path: ron_path,
            kind: DiskSourceKind::MatRon,
            modified: rm.modified().ok(),
            len: rm.len(),
        }),
        (None, None) => None,
    }
}

fn load_disk_wgsl(stamp: &DiskStamp) -> Result<String, String> {
    let raw = fs::read_to_string(&stamp.path)
        .map_err(|e| format!("failed to read {}: {e}", stamp.path.display()))?;
    match stamp.kind {
        DiskSourceKind::Wgsl => Ok(raw),
        DiskSourceKind::MatRon => {
            let graph: MaterialGraph = ron::from_str(&raw)
                .map_err(|e| format!("failed to parse {}: {e}", stamp.path.display()))?;
            graph
                .compile_wgsl()
                .map_err(|e| format!("failed to compile {}: {e}", stamp.path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_bmesh::material::MaterialNode;

    fn sample_wgsl(r: f32, g: f32, b: f32) -> String {
        format!(
            "// sample\n\
             struct MaterialSample {{\n\
             \x20   base_color: vec3<f32>,\n\
             \x20   roughness: f32,\n\
             \x20   metallic: f32,\n\
             \x20   emissive: vec3<f32>,\n\
             }}\n\
             fn eval_material(uv: vec2<f32>) -> MaterialSample {{\n\
             \x20   var out: MaterialSample;\n\
             \x20   out.base_color = vec3<f32>({r:.3}, {g:.3}, {b:.3});\n\
             \x20   out.roughness = 0.4;\n\
             \x20   out.metallic = 0.1;\n\
             \x20   out.emissive = vec3<f32>(0.0);\n\
             \x20   return out;\n\
             }}\n"
        )
    }

    #[test]
    fn defaults_are_disabled_and_selected_only() {
        let mut state = MaterialPreviewState::default();
        assert!(!state.enabled);
        assert_eq!(state.target, PreviewTarget::SelectedOnly);
        assert!(state.active_material.is_none());
        assert!(state.last_error.is_none());
        assert!(state.take_pending_shader().is_none());
        assert_eq!(state.status_text(), "Material Preview: Off");
    }

    #[test]
    fn update_caches_wgsl_and_retains_last_working_on_invalid_input() {
        let mut state = MaterialPreviewState::default();
        assert!(state.set_enabled(true));
        let red = sample_wgsl(0.9, 0.1, 0.1);
        assert_eq!(state.update_from_wgsl("brick", &red), Ok(true));
        assert_eq!(state.cached_wgsl("brick"), Some(red.as_str()));
        assert_eq!(state.active_wgsl(), Some(red.as_str()));
        assert_eq!(state.take_pending_shader(), Some((Some(red.clone()), true)));

        // Re-submitting identical WGSL is a no-op.
        assert_eq!(state.update_from_wgsl("brick", &red), Ok(false));
        assert!(state.take_pending_shader().is_none());

        // Broken WGSL returns Err, sets last_error, and keeps last-working shader intact.
        let err = state.update_from_wgsl("brick", "broken {{{");
        assert!(err.is_err());
        assert!(state.last_error.is_some());
        assert_eq!(state.active_wgsl(), Some(red.as_str()));
        assert_eq!(state.cached_wgsl("brick"), Some(red.as_str()));
        assert!(state.take_pending_shader().is_none());
        assert!(state.status_text().contains("kept last working"));
    }

    #[test]
    fn toggling_enabled_and_target_queues_expected_syncs() {
        let mut state = MaterialPreviewState::default();
        let green = sample_wgsl(0.1, 0.8, 0.2);

        // Updating while disabled caches the shader without queuing GPU sync.
        assert_eq!(state.update_from_wgsl("moss", &green), Ok(true));
        assert!(state.take_pending_shader().is_none());

        // Enabling pushes the cached active shader with SelectedOnly.
        assert!(state.set_enabled(true));
        assert!(!state.set_enabled(true));
        assert_eq!(
            state.take_pending_shader(),
            Some((Some(green.clone()), true))
        );

        // Switching target to All pushes selected_only = false.
        assert!(state.set_target(PreviewTarget::All));
        assert!(!state.set_target(PreviewTarget::All));
        assert_eq!(
            state.take_pending_shader(),
            Some((Some(green.clone()), false))
        );
        assert_eq!(state.status_text(), "Material Preview: moss (All)");

        // Disabling restores default PBR (`None`).
        assert!(state.set_enabled(false));
        assert_eq!(state.take_pending_shader(), Some((None, false)));
    }

    #[test]
    fn gpu_error_is_recorded_without_clearing_last_working_shader() {
        let mut state = MaterialPreviewState::default();
        state.set_enabled(true);
        let wgsl = sample_wgsl(0.2, 0.4, 0.9);
        assert_eq!(state.update_from_wgsl("water", &wgsl), Ok(true));
        let _ = state.take_pending_shader();

        state.record_gpu_result(Err("naga type mismatch".into()));
        assert_eq!(state.last_error.as_deref(), Some("naga type mismatch"));
        assert_eq!(state.active_wgsl(), Some(wgsl.as_str()));

        state.record_gpu_result(Ok(()));
        assert!(state.last_error.is_none());
    }

    #[test]
    fn clear_disables_and_queues_default_pbr() {
        let mut state = MaterialPreviewState::default();
        state.set_enabled(true);
        let wgsl = sample_wgsl(0.5, 0.5, 0.5);
        assert_eq!(state.update_from_wgsl("stone", &wgsl), Ok(true));
        let _ = state.take_pending_shader();

        state.clear();
        assert!(!state.enabled);
        assert!(state.active_material.is_none());
        assert!(state.active_wgsl().is_none());
        assert_eq!(state.take_pending_shader(), Some((None, true)));
    }

    #[test]
    fn validate_rejects_missing_parts_and_entry_points() {
        assert!(validate_material_wgsl("   ").is_err());
        assert!(validate_material_wgsl("@fragment fn fs() {}").is_err());
        assert!(validate_material_wgsl("fn eval_material(uv: vec2<f32>) {}").is_err());
        assert!(
            validate_material_wgsl(
                "struct MaterialSample { base_color: vec3<f32>, roughness: f32, metallic: f32 }\n\
                 fn eval_material(uv: vec2<f32>) -> MaterialSample { return out; "
            )
            .is_err()
        );
        assert!(validate_material_wgsl(&sample_wgsl(1.0, 1.0, 1.0)).is_ok());
    }

    #[test]
    fn poll_disk_material_debounces_and_compiles_mat_ron_and_wgsl() {
        let unique = format!(
            "ferrix_mat_preview_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let root = std::env::temp_dir().join(unique);
        let mat_dir = root.join("assets").join("materials");
        fs::create_dir_all(&mat_dir).unwrap();

        let mut graph = MaterialGraph {
            name: "checker".into(),
            nodes: BTreeMap::new(),
            output: Some(4),
        };
        graph.nodes.insert(
            1,
            MaterialNode::CheckerPattern {
                scale: 4.0,
                color_a: [0.9, 0.9, 0.9],
                color_b: [0.1, 0.1, 0.1],
            },
        );
        graph.nodes.insert(2, MaterialNode::ConstantScalar(0.35));
        graph.nodes.insert(3, MaterialNode::ConstantScalar(0.05));
        graph.nodes.insert(
            4,
            MaterialNode::PbrOutput {
                base_color: 1,
                roughness: 2,
                metallic: 3,
                emissive: None,
            },
        );
        let ron_src = ron::ser::to_string_pretty(&graph, ron::ser::PrettyConfig::new()).unwrap();
        fs::write(mat_dir.join("checker.mat.ron"), ron_src).unwrap();

        let mut state = MaterialPreviewState::default();
        state.set_enabled(true);

        // First poll observes stamp (debounce).
        assert!(state.poll_disk_material(&root, "checker").is_none());
        // Second poll confirms stability, compiles `.mat.ron`, and queues GPU sync.
        let res = state.poll_disk_material(&root, "checker");
        assert_eq!(res, Some(Ok(true)));
        let pending = state.take_pending_shader().expect("pending shader queued");
        assert!(pending.0.as_deref().unwrap().contains("fn eval_material"));
        assert!(pending.1);

        // Third poll sees no change.
        assert!(state.poll_disk_material(&root, "checker").is_none());

        // Writing a direct `.wgsl` file triggers another debounced reload.
        let wgsl = sample_wgsl(0.2, 0.9, 0.3);
        fs::write(mat_dir.join("direct.wgsl"), &wgsl).unwrap();
        assert!(state.poll_disk_material(&root, "direct").is_none());
        assert_eq!(state.poll_disk_material(&root, "direct"), Some(Ok(true)));
        assert_eq!(state.active_wgsl(), Some(wgsl.as_str()));

        let _ = fs::remove_dir_all(&root);
    }
}
