//! Multi-primitive PBR-lit scene renderer with dynamic point lights and fog.
mod assets;
mod meshlet_cull;
mod shadows;
mod visbuffer;
use crate::{DEPTH, FRAME_SLOTS, MAX_SCENE_ENTITIES, SAMPLES};
pub use assets::{GlbAssetSummary, GlbPartInfo, MeshAsset, inspect_glb_bytes};
use bytemuck::{Pod, Zeroable};
use ferrix_core::prelude::{Mat4, Vec3};
pub use meshlet_cull::SceneCullStats;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::SystemTime,
};
pub use visbuffer::VisBufferStats;
use wgpu::{Device, TextureFormat, TextureView, util::DeviceExt as _};

/// Decode an image file (`.png`, `.jpg`, etc.) into tightly packed RGBA8 pixels for
/// `SceneRenderer::set_material_slot` / `set_material_graph_wgsl_with_texture`.
///
/// # Errors
/// Returns an error if the file cannot be read or decoded.
pub fn load_rgba8_texture(path: &std::path::Path) -> Result<(Vec<u8>, u32, u32), String> {
    let img = image::open(path)
        .map_err(|e| format!("failed to load texture {}: {e}", path.display()))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Ok((img.into_raw(), w, h))
}

/// Encode tightly packed RGBA8 pixels to a PNG file on disk (creating parent directories).
///
/// # Errors
/// Returns an error if the buffer dimensions do not match or writing the PNG fails.
pub fn save_rgba8_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create output directory {}: {e}",
                    parent.display()
                )
            })?;
        }
    }
    let buffer = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| {
        format!(
            "invalid RGBA8 buffer size {} for {}x{}",
            rgba.len(),
            width,
            height
        )
    })?;
    buffer
        .save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("failed to save PNG {}: {e}", path.display()))
}

/// Extract an optional `// Texture: <path>` directive emitted by `MaterialGraph::compile_wgsl`.
#[must_use]
pub fn extract_material_texture_path(wgsl: &str) -> Option<&str> {
    wgsl.lines()
        .take(6)
        .find_map(|line| line.trim().strip_prefix("// Texture:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Parsed multi-channel texture directive from `MaterialGraph::compile_wgsl()` header comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterialTextureRef {
    /// 1-based `@group(2) @binding(<binding>)` slot index (`1..=5`).
    pub binding: u32,
    /// Semantic channel tag (`"albedo"`, `"normal"`, `"roughness"`, `"metallic"`, `"emissive"`).
    pub channel: String,
    /// Project-relative texture asset path.
    pub path: String,
    /// Upload as sRGB when `true`, or linear when `false`.
    pub srgb: bool,
}

/// Extract all `// Texture[<channel>@<binding>(:srgb|:linear)]: <path>` directives
/// emitted by `MaterialGraph::compile_wgsl()`, falling back to legacy `// Texture: <path>`.
#[must_use]
pub fn extract_material_textures(wgsl: &str) -> Vec<MaterialTextureRef> {
    let mut out = Vec::new();
    for line in wgsl
        .lines()
        .take_while(|l| l.trim().is_empty() || l.trim_start().starts_with("//"))
    {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("// Texture[") else {
            continue;
        };
        let Some((spec, path_part)) = rest.split_once("]:") else {
            continue;
        };
        let path = path_part.trim();
        if path.is_empty() {
            continue;
        }
        let Some((channel, bind_spec)) = spec.split_once('@') else {
            continue;
        };
        let (bind_str, space) = match bind_spec.split_once(':') {
            Some((b, s)) => (b, Some(s)),
            None => (bind_spec, None),
        };
        let Ok(binding) = bind_str.parse::<u32>() else {
            continue;
        };
        if !(1..=5).contains(&binding) {
            continue;
        }
        let srgb = match space {
            Some("srgb") => true,
            Some("linear") => false,
            _ => channel == "albedo" || channel == "emissive",
        };
        if !out
            .iter()
            .any(|r: &MaterialTextureRef| r.binding == binding)
        {
            out.push(MaterialTextureRef {
                binding,
                channel: channel.to_owned(),
                path: path.to_owned(),
                srgb,
            });
        }
    }
    if out.is_empty() {
        if let Some(path) = extract_material_texture_path(wgsl) {
            out.push(MaterialTextureRef {
                binding: 1,
                channel: "albedo".to_owned(),
                path: path.to_owned(),
                srgb: true,
            });
        }
    }
    out.sort_by_key(|r| r.binding);
    out
}

/// One tightly packed RGBA8 texture slice to upload into a custom material binding slot.
#[derive(Clone, Copy, Debug)]
pub struct MaterialTextureSlice<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Upload as `Rgba8UnormSrgb` when `true` (albedo), or `Rgba8Unorm` when `false` (normal/roughness/metallic).
    pub srgb: bool,
}

impl<'a> MaterialTextureSlice<'a> {
    /// Create an sRGB RGBA8 texture slice (for albedo / base color maps).
    #[must_use]
    pub const fn srgb(data: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data,
            width,
            height,
            srgb: true,
        }
    }

    /// Create a linear RGBA8 texture slice (for normal, roughness, or metallic maps).
    #[must_use]
    pub const fn linear(data: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data,
            width,
            height,
            srgb: false,
        }
    }
}

/// Multi-channel PBR textures for custom `MaterialGraph` pipelines (`@group(2)` bindings `1..=4`).
///
/// Any `None` slot falls back cleanly to a pre-allocated 1×1 default texture:
/// - `albedo` (`@binding(1)`): white `[255, 255, 255, 255]` (sRGB)
/// - `normal` (`@binding(2)`): flat tangent-space normal `[128, 128, 255, 255]` (`[0.5, 0.5, 1.0]`, linear)
/// - `roughness` (`@binding(3)`): white `[255, 255, 255, 255]` (linear)
/// - `metallic` (`@binding(4)`): white `[255, 255, 255, 255]` (linear)
#[derive(Clone, Copy, Debug, Default)]
pub struct MaterialTextures<'a> {
    pub albedo: Option<MaterialTextureSlice<'a>>,
    pub normal: Option<MaterialTextureSlice<'a>>,
    pub roughness: Option<MaterialTextureSlice<'a>>,
    pub metallic: Option<MaterialTextureSlice<'a>>,
}

impl<'a> MaterialTextures<'a> {
    /// Returns `true` when all four texture slots are unbound.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.albedo.is_none()
            && self.normal.is_none()
            && self.roughness.is_none()
            && self.metallic.is_none()
    }

    /// Assign a texture slice by its deterministic 1-based `@group(2)` binding index (`1..=4`).
    pub fn set_binding(&mut self, binding: u32, slice: MaterialTextureSlice<'a>) {
        match binding {
            1 => self.albedo = Some(slice),
            2 => self.normal = Some(slice),
            3 => self.roughness = Some(slice),
            4 => self.metallic = Some(slice),
            _ => {}
        }
    }
}

fn material_sample_has_normal(eval_src: &str) -> bool {
    let Some(idx) = eval_src.find("struct MaterialSample") else {
        return false;
    };
    let rest = &eval_src[idx..];
    let Some(open) = rest.find('{') else {
        return false;
    };
    let after_open = &rest[open + 1..];
    let Some(close) = after_open.find('}') else {
        return false;
    };
    after_open[..close].lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("normal:") || trimmed.starts_with("normal ")
    })
}

/// Compose a complete scene WGSL shader by splicing a `MaterialGraph` `eval_material(uv)`
/// snippet into `scene.wgsl`, wiring tangent-space normal perturbation when `MaterialSample`
/// exposes a `normal: vec3<f32>` field.
#[must_use]
pub fn compose_material_shader(eval_src: &str) -> String {
    compose_material_shader_with_base(include_str!("scene.wgsl"), eval_src)
}

fn compose_material_shader_with_base(base_wgsl: &str, eval_src: &str) -> String {
    let base_wgsl = base_wgsl.replace("\r\n", "\n");
    let eval_src = eval_src.replace("\r\n", "\n");
    let mat_needle = "    var albedo = obj.color_roughness.xyz;\n    var roughness = clamp(obj.color_roughness.w, 0.08, 0.98);\n    var metallic = 0.05;\n    var n = base_n;";
    let mat_hook = if material_sample_has_normal(&eval_src) {
        "    let mg = eval_material(v.uv);\n    var albedo = mg.base_color;\n    var roughness = clamp(mg.roughness, 0.04, 1.0);\n    var metallic = clamp(mg.metallic, 0.0, 1.0);\n    var n = base_n;\n    let dx_mg = dpdx(v.world_pos);\n    let dy_mg = dpdy(v.world_pos);\n    let du_mg = dpdx(v.uv);\n    let dv_mg = dpdy(v.uv);\n    let det_mg = du_mg.x * dv_mg.y - du_mg.y * dv_mg.x;\n    if abs(det_mg) > 1e-12 {\n        let raw_t_mg = (dx_mg * dv_mg.y - dy_mg * du_mg.y) * sign(det_mg);\n        let raw_b_mg = (dy_mg * du_mg.x - dx_mg * dv_mg.x) * sign(det_mg);\n        let t_len_mg = length(raw_t_mg);\n        let b_len_mg = length(raw_b_mg);\n        if t_len_mg > 1e-6 && b_len_mg > 1e-6 {\n            let t_mg = raw_t_mg / t_len_mg;\n            let b_mg = raw_b_mg / b_len_mg;\n            n = normalize(base_n * mg.normal.z + t_mg * mg.normal.x + b_mg * mg.normal.y);\n        }\n    }"
    } else {
        "    let mg = eval_material(v.uv);\n    var albedo = mg.base_color;\n    var roughness = clamp(mg.roughness, 0.04, 1.0);\n    var metallic = clamp(mg.metallic, 0.0, 1.0);\n    var n = base_n;"
    };
    let glb_mat_needle = "    if material.base_enabled.w > 0.5 {";
    let glb_mat_hook = "    if false && material.base_enabled.w > 0.5 {";
    let concrete_needle = "    } else if emissive < 0.1 {";
    let concrete_hook = "    } else if false && emissive < 0.1 {";
    let emissive_needle = "    lit = lit + albedo * emissive;";
    let emissive_hook = "    lit = lit + albedo * emissive + mg.emissive;";
    let patched = base_wgsl
        .replacen(mat_needle, mat_hook, 1)
        .replacen(glb_mat_needle, glb_mat_hook, 1)
        .replacen(concrete_needle, concrete_hook, 1)
        .replacen(emissive_needle, emissive_hook, 1);
    format!("{eval_src}\n{patched}")
}

/// Maximum dynamic point lights evaluated per frame.
pub const MAX_SCENE_LIGHTS: usize = 8;

/// Default linear exposure multiplier applied before ACES tone-mapping.
pub const DEFAULT_EXPOSURE: f32 = 1.0;

/// Default volumetric flashlight / fog in-scattering strength (`0.0` in studio mode).
pub const DEFAULT_VOLUMETRIC_SCATTERING: f32 = 0.0;

/// Initial per-frame storage slot capacity before geometric growth on demand.
const INITIAL_OBJECT_CAPACITY: usize = 256;

/// Unified rendering path selected for [`SceneRenderer`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum SceneRenderMode {
    /// Default forward 4x MSAA GGX PBR pass with shadow maps and meshlet culling.
    #[default]
    Forward,
    /// Meshlet visibility + hardware/analytic `ReSTIR` GI path for RT-capable GPUs.
    /// Falls back cleanly to analytic GI / forward shading on non-RT adapters.
    RtOnly,
    /// Baked irradiance probe grid + shadow lighting for Steam Deck, non-RT PCs,
    /// mobile devices, and handheld consoles.
    FallbackBaked,
}

impl SceneRenderMode {
    #[must_use]
    const fn as_u32(self) -> u32 {
        match self {
            Self::Forward => 0,
            Self::RtOnly => 1,
            Self::FallbackBaked => 2,
        }
    }
}

/// Uniform 3D world-space irradiance probe grid used by [`SceneRenderMode::FallbackBaked`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct IrradianceProbeGrid {
    /// Minimum world-space corner of the probe volume.
    pub bounds_min: [f32; 3],
    /// Maximum world-space corner of the probe volume.
    pub bounds_max: [f32; 3],
    /// Probe counts along `(X, Y, Z)` (`probes.len() == dims[0] * dims[1] * dims[2]`).
    pub dims: [u32; 3],
    /// Linear RGB irradiance values in `x + dims[0] * (y + dims[1] * z)` order.
    pub probes: Vec<[f32; 3]>,
}

impl IrradianceProbeGrid {
    /// Create a probe grid filled uniformly with `color` across `dims`.
    #[must_use]
    pub fn uniform(
        bounds_min: [f32; 3],
        bounds_max: [f32; 3],
        dims: [u32; 3],
        color: [f32; 3],
    ) -> Self {
        let count = (dims[0] as usize)
            .saturating_mul(dims[1] as usize)
            .saturating_mul(dims[2] as usize);
        Self {
            bounds_min,
            bounds_max,
            dims,
            probes: vec![color; count],
        }
    }

    /// Returns `true` when all three dimensions are non-zero and `probes` holds every cell.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let expected = (self.dims[0] as usize)
            .saturating_mul(self.dims[1] as usize)
            .saturating_mul(self.dims[2] as usize);
        expected > 0 && self.probes.len() >= expected
    }

    fn probe_at(&self, x: usize, y: usize, z: usize) -> [f32; 3] {
        let nx = self.dims[0] as usize;
        let ny = self.dims[1] as usize;
        let idx = x + nx * (y + ny * z);
        self.probes.get(idx).copied().unwrap_or([0.0; 3])
    }

    /// Sample linear RGB irradiance at world position `pos` via trilinear interpolation,
    /// clamping smoothly at the volume bounds.
    #[must_use]
    pub fn sample(&self, pos: Vec3) -> [f32; 3] {
        if !self.is_valid() {
            return [0.0; 3];
        }
        let p = [pos.x, pos.y, pos.z];
        let mut lo = [0usize; 3];
        let mut hi = [0usize; 3];
        let mut frac = [0.0f32; 3];
        for axis in 0..3 {
            let dim = self.dims[axis] as usize;
            let span = self.bounds_max[axis] - self.bounds_min[axis];
            if dim <= 1 || !span.is_finite() || span.abs() <= 1e-6 {
                lo[axis] = 0;
                hi[axis] = 0;
                frac[axis] = 0.0;
            } else {
                let norm = ((p[axis] - self.bounds_min[axis]) / span).clamp(0.0, 1.0);
                #[allow(clippy::cast_precision_loss)]
                let scaled = norm * (dim - 1) as f32;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let i0 = (scaled.floor() as usize).min(dim - 1);
                let i1 = (i0 + 1).min(dim - 1);
                #[allow(clippy::cast_precision_loss)]
                let t = (scaled - i0 as f32).clamp(0.0, 1.0);
                lo[axis] = i0;
                hi[axis] = i1;
                frac[axis] = t;
            }
        }
        let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ]
        };
        let p_000 = self.probe_at(lo[0], lo[1], lo[2]);
        let p_100 = self.probe_at(hi[0], lo[1], lo[2]);
        let p_010 = self.probe_at(lo[0], hi[1], lo[2]);
        let p_110 = self.probe_at(hi[0], hi[1], lo[2]);
        let p_001 = self.probe_at(lo[0], lo[1], hi[2]);
        let p_101 = self.probe_at(hi[0], lo[1], hi[2]);
        let p_011 = self.probe_at(lo[0], hi[1], hi[2]);
        let p_111 = self.probe_at(hi[0], hi[1], hi[2]);

        let y0_z0 = lerp3(p_000, p_100, frac[0]);
        let y1_z0 = lerp3(p_010, p_110, frac[0]);
        let y0_z1 = lerp3(p_001, p_101, frac[0]);
        let y1_z1 = lerp3(p_011, p_111, frac[0]);

        let front = lerp3(y0_z0, y1_z0, frac[1]);
        let back = lerp3(y0_z1, y1_z1, frac[1]);
        lerp3(front, back, frac[2])
    }
}

fn clamp_volumetric_scattering(scattering: f32) -> f32 {
    if scattering.is_finite() {
        scattering.clamp(0.0, 2.0)
    } else {
        DEFAULT_VOLUMETRIC_SCATTERING
    }
}

fn next_object_capacity(current: usize, required: usize) -> usize {
    let max_slots = MAX_SCENE_ENTITIES + 1;
    let needed = required.min(max_slots);
    if needed <= current {
        return current;
    }
    let mut cap = current.max(INITIAL_OBJECT_CAPACITY);
    while cap < needed {
        cap = cap.saturating_mul(2).min(max_slots);
        if cap == max_slots {
            break;
        }
    }
    cap
}

fn device_supports_hardware_ray_query(device: &Device) -> bool {
    let limits = device.limits();
    device
        .features()
        .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
        && limits.max_acceleration_structures_per_shader_stage > 0
        && limits.max_buffers_and_acceleration_structures_per_shader_stage >= 6
        && limits.max_blas_geometry_count > 0
        && limits.max_blas_primitive_count >= 12
        && limits.max_tlas_instance_count > 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn resolve_material_wgsl_path(project_root: &Path, key: &str) -> PathBuf {
    let rel = Path::new(key);
    if rel
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("wgsl"))
    {
        project_root.join(rel)
    } else {
        let stem = key.strip_suffix(".mat.ron").unwrap_or(key);
        project_root.join(format!("{stem}.wgsl"))
    }
}

fn material_slot_watch_paths(project_root: &Path, key: &str, wgsl_source: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let direct = project_root.join(key);
    paths.push(direct);
    let wgsl_path = resolve_material_wgsl_path(project_root, key);
    if !paths.contains(&wgsl_path) {
        paths.push(wgsl_path.clone());
    }
    if let Some(stem) = key.strip_suffix(".wgsl") {
        let ron_sibling = project_root.join(format!("{stem}.mat.ron"));
        if !paths.contains(&ron_sibling) {
            paths.push(ron_sibling);
        }
    }
    let effective_wgsl = std::fs::read_to_string(&wgsl_path)
        .ok()
        .unwrap_or_else(|| wgsl_source.to_owned());
    for tex_ref in extract_material_textures(&effective_wgsl) {
        let tex_path = project_root.join(&tex_ref.path);
        if !paths.contains(&tex_path) {
            paths.push(tex_path);
        }
    }
    for tex_ref in extract_material_textures(wgsl_source) {
        let tex_path = project_root.join(&tex_ref.path);
        if !paths.contains(&tex_path) {
            paths.push(tex_path);
        }
    }
    paths
}

struct MaterialSlotWatch {
    wgsl_source: String,
    registered_at: SystemTime,
    stamps: BTreeMap<PathBuf, Option<FileStamp>>,
    seeded: bool,
}

#[derive(Default)]
struct MaterialHotReloadTracker {
    known_root: Option<PathBuf>,
    slots: BTreeMap<String, MaterialSlotWatch>,
}

impl MaterialHotReloadTracker {
    fn register(&mut self, key: &str, wgsl_source: &str) {
        let mut watch = MaterialSlotWatch {
            wgsl_source: wgsl_source.to_owned(),
            registered_at: SystemTime::now(),
            stamps: BTreeMap::new(),
            seeded: false,
        };
        if let Some(root) = &self.known_root {
            for path in material_slot_watch_paths(root, key, wgsl_source) {
                watch.stamps.insert(path.clone(), file_stamp(&path));
            }
            watch.seeded = true;
        }
        self.slots.insert(key.to_owned(), watch);
    }

    fn unregister(&mut self, key: &str) {
        self.slots.remove(key);
    }

    fn clear(&mut self) {
        self.slots.clear();
    }

    fn collect_dirty_slots(&mut self, project_root: &Path) -> Vec<String> {
        let root_changed = self
            .known_root
            .as_deref()
            .is_some_and(|prev| prev != project_root);
        if root_changed {
            for watch in self.slots.values_mut() {
                watch.seeded = false;
                watch.stamps.clear();
            }
        }
        self.known_root = Some(project_root.to_path_buf());

        let mut dirty = Vec::new();
        for (key, watch) in &mut self.slots {
            let paths = material_slot_watch_paths(project_root, key, &watch.wgsl_source);
            if !watch.seeded {
                let mut changed = false;
                let wgsl_path = resolve_material_wgsl_path(project_root, key);
                if let Ok(disk_wgsl) = std::fs::read_to_string(&wgsl_path) {
                    if disk_wgsl != watch.wgsl_source {
                        changed = true;
                    }
                }
                for path in paths {
                    let current = file_stamp(&path);
                    if let Some(stamp) = current {
                        if let Some(modified) = stamp.modified {
                            if modified > watch.registered_at {
                                changed = true;
                            }
                        }
                    }
                    watch.stamps.insert(path, current);
                }
                watch.seeded = true;
                if changed {
                    dirty.push(key.clone());
                }
                continue;
            }

            let mut changed = false;
            for path in &paths {
                let current = file_stamp(path);
                match watch.stamps.get(path) {
                    Some(prev) => {
                        if *prev != current {
                            changed = true;
                        }
                    }
                    None => {
                        if current.is_some() {
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                dirty.push(key.clone());
            }
        }
        dirty
    }

    fn refresh_stamps(&mut self, key: &str, wgsl_source: &str, project_root: &Path) {
        if let Some(watch) = self.slots.get_mut(key) {
            wgsl_source.clone_into(&mut watch.wgsl_source);
            watch.stamps.clear();
            for path in material_slot_watch_paths(project_root, key, wgsl_source) {
                watch.stamps.insert(path.clone(), file_stamp(&path));
            }
            watch.seeded = true;
        }
    }
}

/// One world-space colored line segment rendered in the scene debug wireframe pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebugLine {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub color: [f32; 4],
}

const DEBUG_LINE_WGSL: &str = r"
struct DebugFrameUniforms {
    view_projection: mat4x4f,
}

@group(0) @binding(0) var<uniform> frame: DebugFrameUniforms;

struct DebugLineIn {
    @location(0) position: vec3f,
    @location(1) color: vec4f,
}

struct DebugLineOut {
    @builtin(position) clip: vec4f,
    @location(0) color: vec4f,
}

@vertex
fn vs_debug_line(v: DebugLineIn) -> DebugLineOut {
    var clip = frame.view_projection * vec4f(v.position, 1.0);
    if clip.w > 0.0 && clip.z > 0.0 {
        clip.z = clip.z * 0.9995;
    }
    return DebugLineOut(clip, v.color);
}

@fragment
fn fs_debug_line(v: DebugLineOut) -> @location(0) vec4f {
    return v.color;
}
";

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DebugLineVertex {
    position: [f32; 3],
    color: [f32; 4],
}

fn clamp_exposure(exposure: f32) -> f32 {
    if exposure.is_finite() {
        exposure.clamp(0.05, 8.0)
    } else {
        DEFAULT_EXPOSURE
    }
}

/// Built-in procedural primitive shapes for editor and runtime scenes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PrimitiveShape {
    #[default]
    Box,
    Plane,
    Cylinder,
    Sphere,
}

/// One renderable object in a multi-entity scene.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneObject {
    pub mesh: Option<std::sync::Arc<std::path::PathBuf>>,
    /// Optional registered material slot key (e.g. project-relative `.mat.ron` path).
    pub material: Option<std::sync::Arc<String>>,
    pub model: Mat4,
    pub color: [f32; 3],
    pub roughness: f32,
    pub emissive: f32,
    pub shape: PrimitiveShape,
    pub selected: bool,
}

/// One dynamic point light in a multi-entity scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneLight {
    pub position: [f32; 3],
    pub range: f32,
    pub color: [f32; 3],
    pub intensity: f32,
}

/// Focused spotlight (e.g., player flashlight) with inner hotspot and soft outer cone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneSpotlight {
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
    pub inner_cos: f32,
    pub outer_cos: f32,
}

impl SceneSpotlight {
    /// Shared handheld light for the horror viewport and player.
    #[must_use]
    pub fn flashlight(eye: Vec3, direction: Vec3, battery: f32) -> Self {
        let right = direction.cross(Vec3::Y).normalize_or_zero();
        Self {
            position: (eye + right * 0.14 - Vec3::Y * 0.12 + direction * 0.08).to_array(),
            direction: direction.to_array(),
            color: [1., 0.95, 0.86],
            intensity: 10.5 * (0.35 + 0.65 * battery),
            range: 24.,
            inner_cos: 11.5_f32.to_radians().cos(),
            outer_cos: 23.0_f32.to_radians().cos(),
        }
    }
}

/// Per-frame environment and atmospheric fog settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneEnvironment {
    pub fog_color: [f32; 3],
    pub fog_density: f32,
    pub ambient_color: [f32; 3],
    pub sun_intensity: f32,
    pub show_grid: bool,
    pub spotlight: Option<SceneSpotlight>,
}

impl Default for SceneEnvironment {
    fn default() -> Self {
        Self {
            fog_color: [0.008, 0.013, 0.025],
            fog_density: 0.018,
            ambient_color: [0.24, 0.27, 0.34],
            sun_intensity: 1.0,
            show_grid: true,
            spotlight: None,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuLight {
    pos_range: [f32; 4],
    color_intensity: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FrameUniforms {
    view_projection: [f32; 16],
    camera_pos: [f32; 4],
    fog_color_density: [f32; 4],
    ambient_color: [f32; 4],
    spot_pos_range: [f32; 4],
    spot_dir_inner: [f32; 4],
    spot_color_intensity: [f32; 4],
    spot_outer_pad: [f32; 4],
    light_count: [u32; 4],
    probe_sky: [f32; 4],
    probe_ground: [f32; 4],
    lights: [GpuLight; MAX_SCENE_LIGHTS],
    shadows: [[f32; 16]; shadows::LAYERS],
    inv_view_projection: [f32; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ObjectUniforms {
    model: [f32; 16],
    normal_matrix: [f32; 16],
    color_roughness: [f32; 4],
    emissive_flags: [f32; 4],
    probe_irradiance: [f32; 4],
}

fn pack_object_storage_bytes(
    staging: &mut Vec<u8>,
    objects: &[SceneObject],
    show_grid: bool,
    stride: usize,
    irradiance_grid: Option<&IrradianceProbeGrid>,
) -> usize {
    let total_draws = objects.len() + usize::from(show_grid);
    let obj_struct_size = std::mem::size_of::<ObjectUniforms>();
    staging.resize(total_draws * stride, 0);
    let mut draw_idx = 0usize;
    if show_grid {
        let grid_model = Mat4::from_translation(Vec3::new(0.0, -0.005, 0.0));
        let u = ObjectUniforms {
            model: grid_model.to_cols_array(),
            normal_matrix: Mat4::IDENTITY.to_cols_array(),
            color_roughness: [0.0, 0.0, 0.0, 1.0],
            emissive_flags: [0.0, 1.0, 0.0, 0.0],
            probe_irradiance: [0.0; 4],
        };
        let off = draw_idx * stride;
        staging[off..off + obj_struct_size].copy_from_slice(bytemuck::bytes_of(&u));
        draw_idx += 1;
    }
    for obj in objects {
        let normal_mat = obj.model.inverse().transpose();
        let probe_irradiance = if let Some(grid) = irradiance_grid {
            let sampled = grid.sample(obj.model.w_axis.truncate());
            [sampled[0], sampled[1], sampled[2], 1.0]
        } else {
            [0.0; 4]
        };
        let u = ObjectUniforms {
            model: obj.model.to_cols_array(),
            normal_matrix: normal_mat.to_cols_array(),
            color_roughness: [obj.color[0], obj.color[1], obj.color[2], obj.roughness],
            emissive_flags: [obj.emissive, 0.0, if obj.selected { 1.0 } else { 0.0 }, 0.0],
            probe_irradiance,
        };
        let off = draw_idx * stride;
        staging[off..off + obj_struct_size].copy_from_slice(bytemuck::bytes_of(&u));
        draw_idx += 1;
    }
    total_draws
}

#[derive(Clone, Copy)]
struct MeshRange {
    index_start: u32,
    index_count: u32,
}

struct Targets {
    color: TextureView,
    depth: TextureView,
}

impl Targets {
    fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Self {
        let attachment = |label, format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: SAMPLES,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        Self {
            color: attachment(
                "Scene MSAA color",
                format,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
            depth: attachment(
                "Scene depth",
                DEPTH,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrawPass {
    Shadow(usize),
    MainPass1,
    MainPass2,
}

struct CompiledMaterial {
    pipeline: wgpu::RenderPipeline,
    bind_group: Option<wgpu::BindGroup>,
}

/// Multi-primitive lit scene renderer with reusable GPU buffers and zero per-frame allocations.
pub struct SceneRenderer {
    device: Device,
    queue: wgpu::Queue,
    point_origins: [Vec3; MAX_SCENE_LIGHTS],
    assets: assets::Assets,
    material_sampler: wgpu::Sampler,
    default_white_srgb: wgpu::TextureView,
    default_white_linear: wgpu::TextureView,
    default_flat_normal: wgpu::TextureView,
    default_material_uniform: wgpu::Buffer,
    meshlet_cull: meshlet_cull::SceneMeshletCuller,
    shadows: shadows::Shadows,
    pipeline_layout: wgpu::PipelineLayout,
    pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    debug_line_pipeline: wgpu::RenderPipeline,
    visbuffer_debug_line_pipeline: wgpu::RenderPipeline,
    visbuffer: Option<visbuffer::SceneVisBuffer>,
    was_visbuffer_last_frame: bool,
    debug_line_buffers: [Option<wgpu::Buffer>; FRAME_SLOTS],
    debug_line_capacities: [usize; FRAME_SLOTS],
    debug_line_slot_revisions: [u64; FRAME_SLOTS],
    debug_lines_revision: u64,
    debug_line_vertices: Vec<DebugLineVertex>,
    exposure: f32,
    render_mode: SceneRenderMode,
    hardware_ray_query: bool,
    irradiance_grid: Option<IrradianceProbeGrid>,
    volumetric_scattering: f32,
    custom_pipeline: Option<CompiledMaterial>,
    material_slots: HashMap<String, CompiledMaterial>,
    material_hot_reload: MaterialHotReloadTracker,
    material_preview_selected_only: bool,
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    meshes: [MeshRange; 5], // Box, Plane, Cylinder, Sphere, Grid
    frame_buffers: [wgpu::Buffer; FRAME_SLOTS],
    frame_groups: [wgpu::BindGroup; FRAME_SLOTS],
    object_layout: wgpu::BindGroupLayout,
    object_buffers: [wgpu::Buffer; FRAME_SLOTS],
    object_groups: [wgpu::BindGroup; FRAME_SLOTS],
    object_capacities: [usize; FRAME_SLOTS],
    stride: u32,
    slot: usize,
    staging: Vec<u8>,
    format: TextureFormat,
    targets: Targets,
    viewport_height: u32,
    meshlet_pixel_error: f32,
    color_store: wgpu::StoreOp,
}

impl SceneRenderer {
    /// Create a lit multi-primitive scene renderer for the given sRGB render target.
    /// # Panics
    /// Panics if the freshly created mapped primitive buffers cannot be mapped.
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn new(
        device: &Device,
        queue: &wgpu::Queue,
        format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let (vertices, indices, meshes) = build_primitives();
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene primitive vertices"),
            size: std::mem::size_of_val(vertices.as_slice()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        vertex_buffer
            .slice(..)
            .get_mapped_range_mut()
            .expect("mapped vertex buffer")
            .copy_from_slice(bytemuck::cast_slice(&vertices));
        vertex_buffer.unmap();

        let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene primitive indices"),
            size: std::mem::size_of_val(indices.as_slice()) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        index_buffer
            .slice(..)
            .get_mapped_range_mut()
            .expect("mapped index buffer")
            .copy_from_slice(bytemuck::cast_slice(&indices));
        index_buffer.unmap();

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scene.wgsl").into()),
        });

        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene frame layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<FrameUniforms>() as u64
                    ),
                },
                count: None,
            }],
        });

        let obj_size = std::mem::size_of::<ObjectUniforms>();
        #[allow(clippy::cast_possible_truncation)]
        let obj_size_u32 = obj_size as u32;
        let align = device.limits().min_storage_buffer_offset_alignment.max(1);
        let stride = obj_size_u32.div_ceil(align) * align;

        let object_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene object storage layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(obj_size as u64),
                },
                count: None,
            }],
        });

        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2],
        };

        let assets = assets::Assets::new(device, queue);
        let shadows = shadows::Shadows::new(
            device,
            &frame_layout,
            &object_layout,
            &shader,
            &vertex_layout,
        );
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene pipeline layout"),
            bind_group_layouts: &[
                Some(&frame_layout),
                Some(&object_layout),
                Some(&assets.layout),
                Some(&shadows.layout),
            ],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix lit scene"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(vertex_layout)],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        let sky_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene sky layout"),
            bind_group_layouts: &[Some(&frame_layout)],
            immediate_size: 0,
        });
        let sky_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix atmospheric sky"),
            layout: Some(&sky_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_sky"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_sky"),
                targets: &[Some(format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        let debug_line_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene_debug_lines.wgsl"),
            source: wgpu::ShaderSource::Wgsl(DEBUG_LINE_WGSL.into()),
        });
        let debug_line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene debug line layout"),
            bind_group_layouts: &[Some(&frame_layout)],
            immediate_size: 0,
        });
        let debug_line_vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<DebugLineVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4],
        };
        let debug_line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix scene debug lines"),
            layout: Some(&debug_line_layout),
            vertex: wgpu::VertexState {
                module: &debug_line_shader,
                entry_point: Some("vs_debug_line"),
                buffers: &[Some(debug_line_vertex_layout.clone())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &debug_line_shader,
                entry_point: Some("fs_debug_line"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        let visbuffer_debug_line_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Ferrix scene visbuffer debug lines"),
                layout: Some(&debug_line_layout),
                vertex: wgpu::VertexState {
                    module: &debug_line_shader,
                    entry_point: Some("vs_debug_line"),
                    buffers: &[Some(debug_line_vertex_layout)],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &debug_line_shader,
                    entry_point: Some("fs_debug_line"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::LineList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
        let visbuffer = visbuffer::SceneVisBuffer::new(
            device, queue, format, width, height, &vertices, &indices, &meshes,
        );

        let frame_buffers: [_; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Scene frame uniforms"),
                size: std::mem::size_of::<FrameUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let frame_groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Scene frame group"),
                layout: &frame_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_buffers[i].as_entire_binding(),
                }],
            })
        });

        let initial_cap = INITIAL_OBJECT_CAPACITY;
        let obj_buf_size = u64::from(stride) * initial_cap as u64;
        let object_buffers: [_; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Scene object storage"),
                size: obj_buf_size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let object_groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Scene object storage group"),
                layout: &object_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &object_buffers[i],
                        offset: 0,
                        size: wgpu::BufferSize::new(obj_size as u64),
                    }),
                }],
            })
        });
        let hardware_ray_query = device_supports_hardware_ray_query(device);

        let targets = Targets::new(device, format, width, height);
        let meshlet_cull =
            meshlet_cull::SceneMeshletCuller::new(device, &targets.depth, width, height);
        let material_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Material graph sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let upload_1x1 = |label: &'static str, rgba: [u8; 4], srgb: bool| {
            device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width: 1,
                            height: 1,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: if srgb {
                            TextureFormat::Rgba8UnormSrgb
                        } else {
                            TextureFormat::Rgba8Unorm
                        },
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                        texture_binding_view_dimension: None,
                    },
                    wgpu::util::TextureDataOrder::default(),
                    &rgba,
                )
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let default_white_srgb =
            upload_1x1("Material default white sRGB", [255, 255, 255, 255], true);
        let default_white_linear =
            upload_1x1("Material default white linear", [255, 255, 255, 255], false);
        let default_flat_normal =
            upload_1x1("Material default flat normal", [128, 128, 255, 255], false);
        let default_params: [f32; 8] = [1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0];
        let default_material_uniform =
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Material graph default uniform"),
                contents: bytemuck::bytes_of(&default_params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        Self {
            device: device.clone(),
            queue: queue.clone(),
            point_origins: [Vec3::ZERO; MAX_SCENE_LIGHTS],
            assets,
            material_sampler,
            default_white_srgb,
            default_white_linear,
            default_flat_normal,
            default_material_uniform,
            meshlet_cull,
            shadows,
            pipeline_layout,
            pipeline,
            sky_pipeline,
            debug_line_pipeline,
            visbuffer_debug_line_pipeline,
            visbuffer,
            was_visbuffer_last_frame: false,
            debug_line_buffers: [None, None, None],
            debug_line_capacities: [0; FRAME_SLOTS],
            debug_line_slot_revisions: [0; FRAME_SLOTS],
            debug_lines_revision: 1,
            debug_line_vertices: Vec::new(),
            exposure: DEFAULT_EXPOSURE,
            render_mode: SceneRenderMode::default(),
            hardware_ray_query,
            irradiance_grid: None,
            volumetric_scattering: DEFAULT_VOLUMETRIC_SCATTERING,
            custom_pipeline: None,
            material_slots: HashMap::new(),
            material_hot_reload: MaterialHotReloadTracker::default(),
            material_preview_selected_only: false,
            vertex_buffer,
            index_buffer,
            meshes,
            frame_buffers,
            frame_groups,
            object_layout,
            object_buffers,
            object_groups,
            object_capacities: [initial_cap; FRAME_SLOTS],
            stride,
            slot: 0,
            staging: Vec::new(),
            format,
            targets,
            viewport_height: height.max(1),
            meshlet_pixel_error: 0.25,
            color_store: if device.adapter_info().name.starts_with("ANGLE (") {
                wgpu::StoreOp::Store
            } else {
                wgpu::StoreOp::Discard
            },
        }
    }

    /// Configure the linear exposure multiplier applied before ACES tone-mapping (default `1.0`).
    pub fn set_exposure(&mut self, exposure: f32) {
        self.exposure = clamp_exposure(exposure);
    }

    /// Active linear exposure multiplier (defaults to [`DEFAULT_EXPOSURE`], i.e. `1.0`).
    #[must_use]
    pub const fn exposure(&self) -> f32 {
        self.exposure
    }

    /// Select the unified [`SceneRenderMode`] (`Forward`, `RtOnly`, or `FallbackBaked`).
    pub fn set_render_mode(&mut self, mode: SceneRenderMode) {
        self.render_mode = mode;
    }

    /// Active unified [`SceneRenderMode`] (defaults to [`SceneRenderMode::Forward`]).
    #[must_use]
    pub const fn render_mode(&self) -> SceneRenderMode {
        self.render_mode
    }

    /// Reports whether the active `wgpu::Device` exposes hardware ray-query limits required
    /// for native `ReSTIR` GI acceleration structures (`RtOnly` falls back cleanly to analytic GI
    /// when `false`).
    #[must_use]
    pub const fn supports_hardware_ray_query(&self) -> bool {
        self.hardware_ray_query
    }

    /// Returns `true` when [`SceneRenderMode::RtOnly`] is active and the multi-instance
    /// 64-bit `Rg32Uint` Visibility Buffer + `ReSTIR` GI pipeline is supported on this device.
    #[must_use]
    pub const fn visbuffer_active(&self) -> bool {
        matches!(self.render_mode, SceneRenderMode::RtOnly) && self.visbuffer.is_some()
    }

    /// Returns last-frame multi-instance Visibility Buffer statistics (active instances,
    /// cooked meshlets, triangles, and whether hardware `wgpu_ray_query` is active).
    #[must_use]
    pub fn visbuffer_stats(&self) -> VisBufferStats {
        self.visbuffer
            .as_ref()
            .map_or_else(VisBufferStats::default, visbuffer::SceneVisBuffer::stats)
    }

    /// Install or clear the baked [`IrradianceProbeGrid`] sampled in
    /// [`SceneRenderMode::FallbackBaked`].
    pub fn set_irradiance_grid(&mut self, grid: Option<IrradianceProbeGrid>) {
        self.irradiance_grid = grid;
    }

    /// Currently installed baked [`IrradianceProbeGrid`], if any.
    #[must_use]
    pub const fn irradiance_grid(&self) -> Option<&IrradianceProbeGrid> {
        self.irradiance_grid.as_ref()
    }

    /// Configure subtle volumetric flashlight cone / fog in-scattering intensity (`0.0` in studio
    /// mode, `> 0.0` in horror / flashlight mode).
    pub fn set_volumetric_scattering(&mut self, scattering: f32) {
        self.volumetric_scattering = clamp_volumetric_scattering(scattering);
    }

    /// Active volumetric flashlight / fog in-scattering intensity (defaults to `0.0`).
    #[must_use]
    pub const fn volumetric_scattering(&self) -> f32 {
        self.volumetric_scattering
    }

    /// Current highest allocated dynamic object-storage slot capacity across frame buffers.
    #[must_use]
    pub fn object_buffer_capacity(&self) -> usize {
        self.object_capacities.into_iter().max().unwrap_or(0)
    }

    fn ensure_object_capacity(&mut self, slot: usize, required: usize) {
        let new_cap = next_object_capacity(self.object_capacities[slot], required);
        if new_cap <= self.object_capacities[slot] {
            return;
        }
        let obj_size = std::mem::size_of::<ObjectUniforms>() as u64;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene object storage"),
            size: u64::from(self.stride) * new_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Scene object storage group"),
            layout: &self.object_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(obj_size),
                }),
            }],
        });
        self.object_buffers[slot] = buf;
        self.object_groups[slot] = bg;
        self.object_capacities[slot] = new_cap;
    }

    /// Replace the world-space debug wireframe line segments rendered at the end of the scene pass.
    ///
    /// Passing an empty slice skips the debug line draw completely. Reuses internal CPU and GPU
    /// buffers to avoid per-frame allocations in steady state.
    pub fn set_debug_lines(&mut self, lines: &[DebugLine]) {
        self.debug_line_vertices.clear();
        self.debug_line_vertices
            .reserve(lines.len().saturating_mul(2));
        for line in lines {
            self.debug_line_vertices.push(DebugLineVertex {
                position: line.start,
                color: line.color,
            });
            self.debug_line_vertices.push(DebugLineVertex {
                position: line.end,
                color: line.color,
            });
        }
        self.debug_lines_revision = self.debug_lines_revision.wrapping_add(1).max(1);
    }

    /// Invalidate a cached `.glb` mesh asset so it reloads asynchronously from disk on the next frame.
    pub fn invalidate_mesh(&mut self, path: &std::path::Path) -> bool {
        self.assets.invalidate(path)
    }

    /// Number of GPU-culled `draw_indexed_indirect` meshlet draws scheduled in the last frame.
    #[must_use]
    pub fn active_meshlet_draws(&self) -> usize {
        self.meshlet_cull.active_indirect_draws()
    }

    /// Configure the screen-space pixel error threshold for GPU meshlet DAG LOD (`0.0` = full detail).
    pub fn set_meshlet_pixel_error(&mut self, pixel_error: f32) {
        if pixel_error.is_finite() {
            self.meshlet_pixel_error = pixel_error.max(0.0);
        }
    }

    /// Enable or disable 2-pass conservative Hi-Z (HZB) GPU occlusion culling (enabled by default).
    pub fn set_occlusion_culling(&mut self, enabled: bool) {
        self.meshlet_cull.set_occlusion_enabled(enabled);
    }

    /// Returns `true` when 2-pass conservative Hi-Z GPU occlusion culling is active.
    #[must_use]
    pub const fn occlusion_culling_enabled(&self) -> bool {
        self.meshlet_cull.occlusion_enabled()
    }

    /// Read back GPU meshlet culling counters from the last submitted frame (diagnostics / tests only).
    #[must_use]
    pub fn read_cull_stats(&self) -> SceneCullStats {
        self.meshlet_cull.read_stats(&self.device, &self.queue)
    }

    /// Control whether the active custom material-graph shader applies only to selected
    /// objects (`true`) or all scene objects (`false`, default). The reference grid always
    /// uses the default pipeline.
    pub fn set_material_preview_selected_only(&mut self, selected_only: bool) {
        self.material_preview_selected_only = selected_only;
    }

    /// Returns whether custom material preview is scoped to selected objects only.
    #[must_use]
    pub const fn material_preview_selected_only(&self) -> bool {
        self.material_preview_selected_only
    }

    /// Returns true if a custom material-graph pipeline is currently installed.
    #[must_use]
    pub const fn has_custom_material(&self) -> bool {
        self.custom_pipeline.is_some()
    }

    /// Returns true if a per-object material slot is registered under `key`.
    #[must_use]
    pub fn has_material_slot(&self, key: &str) -> bool {
        self.material_slots.contains_key(key)
    }

    fn compile_material_pipeline(&self, eval_src: &str) -> Result<wgpu::RenderPipeline, String> {
        self.compile_material_pipeline_on(&self.device, eval_src)
    }

    fn compile_material_pipeline_on(
        &self,
        device: &Device,
        eval_src: &str,
    ) -> Result<wgpu::RenderPipeline, String> {
        let merged = compose_material_shader(eval_src);

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene_material_graph.wgsl"),
            source: wgpu::ShaderSource::Wgsl(merged.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix scene custom material"),
            layout: Some(&self.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x3,
                        1 => Float32x3,
                        2 => Float32x2
                    ],
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(self.format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        });
        if let Some(err) = pollster::block_on(scope.pop()) {
            return Err(err.to_string());
        }
        Ok(pipeline)
    }

    fn upload_material_slice_on(
        device: &Device,
        queue: &wgpu::Queue,
        label: &'static str,
        slice: MaterialTextureSlice<'_>,
    ) -> Result<wgpu::TextureView, String> {
        let expected = (slice.width as usize)
            .saturating_mul(slice.height as usize)
            .saturating_mul(4);
        if slice.width == 0 || slice.height == 0 || slice.data.len() != expected {
            return Err(format!(
                "{label}: invalid RGBA8 dimensions {}x{} for {} bytes",
                slice.width,
                slice.height,
                slice.data.len()
            ));
        }
        Ok(device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: slice.width,
                        height: slice.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: if slice.srgb {
                        TextureFormat::Rgba8UnormSrgb
                    } else {
                        TextureFormat::Rgba8Unorm
                    },
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                },
                wgpu::util::TextureDataOrder::default(),
                slice.data,
            )
            .create_view(&wgpu::TextureViewDescriptor::default()))
    }

    fn create_material_bind_group(
        &self,
        textures: MaterialTextures<'_>,
    ) -> Result<Option<wgpu::BindGroup>, String> {
        self.create_material_bind_group_on(&self.device, &self.queue, textures)
    }

    fn create_material_bind_group_on(
        &self,
        device: &Device,
        queue: &wgpu::Queue,
        textures: MaterialTextures<'_>,
    ) -> Result<Option<wgpu::BindGroup>, String> {
        if textures.is_empty() {
            return Ok(None);
        }
        let albedo_owned = match textures.albedo {
            Some(s) => Some(Self::upload_material_slice_on(
                device,
                queue,
                "Material graph albedo",
                s,
            )?),
            None => None,
        };
        let normal_owned = match textures.normal {
            Some(s) => Some(Self::upload_material_slice_on(
                device,
                queue,
                "Material graph normal",
                s,
            )?),
            None => None,
        };
        let roughness_owned = match textures.roughness {
            Some(s) => Some(Self::upload_material_slice_on(
                device,
                queue,
                "Material graph roughness",
                s,
            )?),
            None => None,
        };
        let metallic_owned = match textures.metallic {
            Some(s) => Some(Self::upload_material_slice_on(
                device,
                queue,
                "Material graph metallic",
                s,
            )?),
            None => None,
        };
        let base_view = albedo_owned.as_ref().unwrap_or(&self.default_white_srgb);
        let normal_view = normal_owned.as_ref().unwrap_or(&self.default_flat_normal);
        let mr_view = roughness_owned
            .as_ref()
            .unwrap_or(&self.default_white_linear);
        let ao_view = metallic_owned
            .as_ref()
            .unwrap_or(&self.default_white_linear);
        Ok(Some(group(
            device,
            &self.assets.layout,
            &[
                wgpu::BindingResource::Sampler(&self.material_sampler),
                wgpu::BindingResource::TextureView(base_view),
                wgpu::BindingResource::TextureView(normal_view),
                wgpu::BindingResource::TextureView(mr_view),
                wgpu::BindingResource::TextureView(ao_view),
                self.default_material_uniform.as_entire_binding(),
            ],
        )))
    }

    /// Hot-bind a compiled `MaterialGraph` WGSL snippet (`eval_material(uv)`) onto the scene
    /// renderer atomically. Retains the previous working pipeline on validation error.
    /// Pass `None` to restore the default PBR pipeline.
    ///
    /// # Errors
    /// Returns a validation error if the WGSL snippet does not compile cleanly.
    pub fn set_material_graph_wgsl(&mut self, wgsl_eval: Option<&str>) -> Result<(), String> {
        self.set_material_graph_wgsl_with_textures(wgsl_eval, MaterialTextures::default())
    }

    /// Hot-bind a compiled `MaterialGraph` WGSL snippet with an optional custom RGBA8 albedo
    /// texture bound to `base_map` (`@group(2) @binding(1)`).
    ///
    /// # Errors
    /// Returns a validation error if the WGSL snippet does not compile cleanly.
    pub fn set_material_graph_wgsl_with_texture(
        &mut self,
        wgsl_eval: Option<&str>,
        albedo_rgba: Option<(&[u8], u32, u32)>,
    ) -> Result<(), String> {
        let textures = MaterialTextures {
            albedo: albedo_rgba.map(|(data, w, h)| MaterialTextureSlice::srgb(data, w, h)),
            ..MaterialTextures::default()
        };
        self.set_material_graph_wgsl_with_textures(wgsl_eval, textures)
    }

    /// Hot-bind a compiled `MaterialGraph` WGSL snippet with multi-channel PBR textures
    /// (albedo, normal, roughness, metallic). Unbound channels fall back cleanly to default
    /// flat normal `[0.5, 0.5, 1.0]` / white textures with zero extra GPU allocations.
    ///
    /// # Errors
    /// Returns a validation error if the WGSL snippet or texture dimensions are invalid.
    pub fn set_material_graph_wgsl_with_textures(
        &mut self,
        wgsl_eval: Option<&str>,
        textures: MaterialTextures<'_>,
    ) -> Result<(), String> {
        let Some(eval_src) = wgsl_eval else {
            self.custom_pipeline = None;
            return Ok(());
        };
        let pipeline = self.compile_material_pipeline(eval_src)?;
        let bind_group = self.create_material_bind_group(textures)?;
        self.custom_pipeline = Some(CompiledMaterial {
            pipeline,
            bind_group,
        });
        Ok(())
    }

    /// Compile and bind a named per-object material slot (referenced by [`SceneObject::material`]).
    ///
    /// # Errors
    /// Returns a validation error if the WGSL snippet does not compile cleanly.
    pub fn set_material_slot(
        &mut self,
        key: &str,
        wgsl_eval: &str,
        albedo_rgba: Option<(&[u8], u32, u32)>,
    ) -> Result<(), String> {
        let textures = MaterialTextures {
            albedo: albedo_rgba.map(|(data, w, h)| MaterialTextureSlice::srgb(data, w, h)),
            ..MaterialTextures::default()
        };
        self.set_material_slot_with_textures(key, wgsl_eval, textures)
    }

    /// Compile and bind a named per-object material slot with multi-channel PBR textures
    /// (albedo, normal, roughness, metallic). Unbound channels fall back cleanly to default
    /// flat normal `[0.5, 0.5, 1.0]` / white textures.
    ///
    /// # Errors
    /// Returns a validation error if the WGSL snippet or texture dimensions are invalid.
    pub fn set_material_slot_with_textures(
        &mut self,
        key: &str,
        wgsl_eval: &str,
        textures: MaterialTextures<'_>,
    ) -> Result<(), String> {
        let pipeline = self.compile_material_pipeline(wgsl_eval)?;
        let bind_group = self.create_material_bind_group(textures)?;
        self.material_slots.insert(
            key.to_owned(),
            CompiledMaterial {
                pipeline,
                bind_group,
            },
        );
        self.material_hot_reload.register(key, wgsl_eval);
        Ok(())
    }

    /// Poll `.mat.ron` / `.wgsl` files and all referenced multi-channel textures (`albedo`,
    /// `normal`, `roughness`, `metallic`, `emissive`) on disk for registered material slots,
    /// atomically recompiling and re-uploading any slot whose mtime or size changed.
    ///
    /// Returns the number of material slots successfully hot-reloaded.
    pub fn poll_material_hot_reload(
        &mut self,
        device: &Device,
        queue: &wgpu::Queue,
        project_root: &Path,
    ) -> usize {
        let dirty_keys = self.material_hot_reload.collect_dirty_slots(project_root);
        let mut reloaded = 0usize;
        for key in dirty_keys {
            let wgsl_path = resolve_material_wgsl_path(project_root, &key);
            let wgsl = if let Ok(src) = std::fs::read_to_string(&wgsl_path) {
                src
            } else {
                let Some(prev) = self.material_hot_reload.slots.get(&key) else {
                    continue;
                };
                prev.wgsl_source.clone()
            };
            let tex_refs = extract_material_textures(&wgsl);
            let mut loaded_tex: Vec<(u32, bool, Vec<u8>, u32, u32)> = Vec::new();
            for tex_ref in tex_refs {
                let full = project_root.join(&tex_ref.path);
                if let Ok((data, tw, th)) = load_rgba8_texture(&full) {
                    loaded_tex.push((tex_ref.binding, tex_ref.srgb, data, tw, th));
                }
            }
            let mut textures = MaterialTextures::default();
            for (binding, srgb, data, tw, th) in &loaded_tex {
                let slice = if *srgb {
                    MaterialTextureSlice::srgb(data, *tw, *th)
                } else {
                    MaterialTextureSlice::linear(data, *tw, *th)
                };
                textures.set_binding(*binding, slice);
            }
            let compiled = self
                .compile_material_pipeline_on(device, &wgsl)
                .and_then(|pipeline| {
                    let bind_group = self.create_material_bind_group_on(device, queue, textures)?;
                    Ok(CompiledMaterial {
                        pipeline,
                        bind_group,
                    })
                });
            match compiled {
                Ok(mat) => {
                    self.material_slots.insert(key.clone(), mat);
                    self.material_hot_reload
                        .refresh_stamps(&key, &wgsl, project_root);
                    reloaded += 1;
                }
                Err(err) => {
                    eprintln!("Material hot-reload rejected for {key}: {err}");
                    let fallback_wgsl = self
                        .material_hot_reload
                        .slots
                        .get(&key)
                        .map_or_else(|| wgsl.clone(), |w| w.wgsl_source.clone());
                    self.material_hot_reload
                        .refresh_stamps(&key, &fallback_wgsl, project_root);
                }
            }
        }
        reloaded
    }

    /// Remove a previously registered per-object material slot.
    pub fn remove_material_slot(&mut self, key: &str) {
        self.material_slots.remove(key);
        self.material_hot_reload.unregister(key);
    }

    /// Remove all registered per-object material slots.
    pub fn clear_material_slots(&mut self) {
        self.material_slots.clear();
        self.material_hot_reload.clear();
    }

    /// Request another frame while background GLB uploads are outstanding.
    #[must_use]
    pub fn assets_pending(&self) -> bool {
        self.assets.pending != 0
    }

    /// Enqueue all unique `.glb` meshes referenced by `objects` on the background worker pool
    /// and poll any completed uploads, returning `(loaded, total)`.
    pub fn preload_assets(&mut self, objects: &[SceneObject]) -> (usize, usize) {
        let _ = self.assets.update(objects);
        self.assets.progress()
    }

    /// Progress `(loaded, total)` across all tracked `.glb` assets in this renderer.
    #[must_use]
    pub fn asset_load_progress(&self) -> (usize, usize) {
        self.assets.progress()
    }

    /// Resize MSAA color, depth, Hi-Z pyramid, and VisBuffer/GI targets when viewport dimensions change.
    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.targets = Targets::new(device, self.format, width, height);
            self.meshlet_cull
                .resize(device, &self.targets.depth, width, height);
            self.viewport_height = height;
            if let Some(vb) = &mut self.visbuffer {
                vb.resize(device, width, height);
            }
        }
    }

    /// Encode a lit multi-primitive scene pass into `encoder`.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &TextureView,
        objects: &[SceneObject],
        lights: &[SceneLight],
        env: SceneEnvironment,
        camera_pos: Vec3,
        view_projection: Mat4,
    ) {
        let slot = self.slot;
        self.slot = (slot + 1) % FRAME_SLOTS;

        let objects = &objects[..objects.len().min(MAX_SCENE_ENTITIES)];
        let assets_changed = self.assets.update(objects);

        if self.render_mode == SceneRenderMode::RtOnly {
            if let Some(vb) = &mut self.visbuffer {
                self.meshlet_cull.invalidate_hzb();
                if !self.was_visbuffer_last_frame {
                    vb.reset_history();
                }
                self.was_visbuffer_last_frame = true;

                vb.encode(
                    &self.device,
                    queue,
                    encoder,
                    target,
                    &self.assets,
                    objects,
                    lights,
                    env,
                    camera_pos,
                    view_projection,
                    self.exposure,
                    self.volumetric_scattering,
                );

                if !self.debug_line_vertices.is_empty() {
                    queue.write_buffer(
                        &self.frame_buffers[slot],
                        0,
                        bytemuck::cast_slice(&view_projection.to_cols_array()),
                    );
                    let needed = self.debug_line_vertices.len();
                    if self.debug_line_capacities[slot] < needed
                        || self.debug_line_buffers[slot].is_none()
                    {
                        let cap = needed.next_power_of_two().max(64);
                        let byte_size = (cap * std::mem::size_of::<DebugLineVertex>()) as u64;
                        self.debug_line_buffers[slot] =
                            Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                                label: Some("Scene debug lines"),
                                size: byte_size,
                                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                                mapped_at_creation: false,
                            }));
                        self.debug_line_capacities[slot] = cap;
                        self.debug_line_slot_revisions[slot] = 0;
                    }
                    if let Some(buf) = &self.debug_line_buffers[slot] {
                        if self.debug_line_slot_revisions[slot] != self.debug_lines_revision {
                            queue.write_buffer(
                                buf,
                                0,
                                bytemuck::cast_slice(&self.debug_line_vertices),
                            );
                            self.debug_line_slot_revisions[slot] = self.debug_lines_revision;
                        }
                        let mut debug_pass =
                            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                                label: Some("Scene VisBuffer debug lines"),
                                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                    view: target,
                                    depth_slice: None,
                                    resolve_target: None,
                                    ops: wgpu::Operations {
                                        load: wgpu::LoadOp::Load,
                                        store: wgpu::StoreOp::Store,
                                    },
                                })],
                                depth_stencil_attachment: Some(
                                    wgpu::RenderPassDepthStencilAttachment {
                                        view: vb.depth_view(),
                                        depth_ops: Some(wgpu::Operations {
                                            load: wgpu::LoadOp::Load,
                                            store: wgpu::StoreOp::Discard,
                                        }),
                                        stencil_ops: None,
                                    },
                                ),
                                timestamp_writes: None,
                                occlusion_query_set: None,
                                multiview_mask: None,
                            });
                        debug_pass.set_pipeline(&self.visbuffer_debug_line_pipeline);
                        debug_pass.set_bind_group(0, &self.frame_groups[slot], &[]);
                        debug_pass.set_vertex_buffer(0, buf.slice(..));
                        #[allow(clippy::cast_possible_truncation)]
                        let vert_count = self.debug_line_vertices.len() as u32;
                        debug_pass.draw(0..vert_count, 0..1);
                    }
                }
                return;
            }
        }
        self.was_visbuffer_last_frame = false;

        let mut structural_changed = assets_changed || self.shadows.casters.len() != objects.len();
        let mut moved_casters: Vec<(Vec3, Vec3, f32, bool)> = Vec::new();
        if !structural_changed {
            for (old, new) in self.shadows.casters.iter().zip(objects) {
                if old.shape != new.shape
                    || old.mesh != new.mesh
                    || (old.emissive > 0.) != (new.emissive > 0.)
                {
                    structural_changed = true;
                    break;
                }
                if old.model != new.model {
                    if new.mesh.is_some() {
                        // Baked GLB meshes can span beyond unit scale; conservatively dirty all shadow maps.
                        structural_changed = true;
                        break;
                    }
                    let old_pos = old.model.w_axis.truncate();
                    let new_pos = new.model.w_axis.truncate();
                    let radius = primitive_bounding_radius(old.model)
                        .max(primitive_bounding_radius(new.model));
                    moved_casters.push((old_pos, new_pos, radius, new.emissive > 0.0));
                }
            }
        }
        if structural_changed || !moved_casters.is_empty() {
            self.shadows.casters.clear();
            self.shadows.casters.extend_from_slice(objects);
        }
        let matrices = shadows::matrices(env, lights, camera_pos);
        for (origin, light) in self.point_origins.iter_mut().zip(lights) {
            *origin = light.position.into();
        }
        let mut gpu_lights = [GpuLight::zeroed(); MAX_SCENE_LIGHTS];
        let light_count = lights.len().min(MAX_SCENE_LIGHTS);
        for (dst, src) in gpu_lights.iter_mut().zip(lights.iter().take(light_count)) {
            dst.pos_range = [src.position[0], src.position[1], src.position[2], src.range];
            dst.color_intensity = [src.color[0], src.color[1], src.color[2], src.intensity];
        }
        let (spot_pos_range, spot_dir_inner, spot_color_intensity, spot_outer_pad) =
            if let Some(sp) = env.spotlight {
                (
                    [sp.position[0], sp.position[1], sp.position[2], sp.range],
                    [
                        sp.direction[0],
                        sp.direction[1],
                        sp.direction[2],
                        sp.inner_cos,
                    ],
                    [sp.color[0], sp.color[1], sp.color[2], sp.intensity],
                    [sp.outer_cos, self.exposure, self.volumetric_scattering, 0.0],
                )
            } else {
                (
                    [0.0; 4],
                    [0.0, 0.0, -1.0, 1.0],
                    [0.0; 4],
                    [1.0, self.exposure, self.volumetric_scattering, 0.0],
                )
            };
        let (probe_sky, probe_ground, has_probe_grid) =
            if self.render_mode == SceneRenderMode::FallbackBaked {
                if let Some(grid) = self.irradiance_grid.as_ref().filter(|g| g.is_valid()) {
                    let sky = grid.sample(camera_pos + Vec3::Y * 1.5);
                    let ground = grid.sample(camera_pos - Vec3::Y * 0.5);
                    (
                        [sky[0], sky[1], sky[2], 1.0],
                        [ground[0], ground[1], ground[2], 1.0],
                        true,
                    )
                } else {
                    ([0.0; 4], [0.0; 4], false)
                }
            } else {
                ([0.0; 4], [0.0; 4], false)
            };
        #[allow(clippy::cast_possible_truncation)]
        let frame_uniforms = FrameUniforms {
            view_projection: view_projection.to_cols_array(),
            camera_pos: [camera_pos.x, camera_pos.y, camera_pos.z, 1.0],
            fog_color_density: [
                env.fog_color[0],
                env.fog_color[1],
                env.fog_color[2],
                env.fog_density,
            ],
            ambient_color: [
                env.ambient_color[0],
                env.ambient_color[1],
                env.ambient_color[2],
                env.sun_intensity,
            ],
            spot_pos_range,
            spot_dir_inner,
            spot_color_intensity,
            spot_outer_pad,
            light_count: [
                light_count as u32,
                self.render_mode.as_u32(),
                u32::from(self.hardware_ray_query),
                u32::from(has_probe_grid),
            ],
            probe_sky,
            probe_ground,
            lights: gpu_lights,
            shadows: matrices.map(|m| m.to_cols_array()),
            inv_view_projection: view_projection.inverse().to_cols_array(),
        };
        queue.write_buffer(
            &self.frame_buffers[slot],
            0,
            bytemuck::bytes_of(&frame_uniforms),
        );

        let stride = self.stride as usize;
        let obj_count = objects.len();
        let total_draws = obj_count + usize::from(env.show_grid);

        if total_draws > 0 {
            self.ensure_object_capacity(slot, total_draws);
            let grid_ref = has_probe_grid
                .then_some(self.irradiance_grid.as_ref())
                .flatten();
            pack_object_storage_bytes(&mut self.staging, objects, env.show_grid, stride, grid_ref);
            queue.write_buffer(
                &self.object_buffers[slot],
                0,
                &self.staging[..total_draws * stride],
            );
        }

        for (i, matrix) in matrices.iter().enumerate() {
            if *matrix == Mat4::ZERO {
                continue;
            }
            let matrix_changed = *matrix != self.shadows.previous[i];
            let layer_dirty = structural_changed
                || matrix_changed
                || shadow_layer_dirty(i, env, lights, &moved_casters);
            if !layer_dirty {
                continue;
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Scene shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadows.layers[i],
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.shadows.pipeline);
            pass.set_bind_group(0, &self.frame_groups[slot], &[]);
            self.draw(
                &mut pass,
                objects,
                slot,
                usize::from(env.show_grid),
                DrawPass::Shadow(i),
            );
        }
        self.shadows.previous = matrices;

        // Pass 1 GPU-driven meshlet DAG LOD, 6-plane frustum, and prev-frame Hi-Z occlusion culling.
        #[allow(clippy::cast_precision_loss)]
        let proj_scale = self.viewport_height as f32 / (2.0 * (30.0_f32.to_radians()).tan());
        let (has_meshlets, run_pass2) = self.meshlet_cull.encode_pass1(
            &self.device,
            queue,
            encoder,
            &self.assets,
            objects,
            view_projection,
            camera_pos,
            proj_scale,
            self.meshlet_pixel_error,
        );
        let build_hzb_this_frame = has_meshlets && self.meshlet_cull.occlusion_enabled();

        let clear = wgpu::Color {
            r: f64::from(env.fog_color[0]),
            g: f64::from(env.fog_color[1]),
            b: f64::from(env.fog_color[2]),
            a: 1.0,
        };
        if !self.debug_line_vertices.is_empty() {
            let needed = self.debug_line_vertices.len();
            if self.debug_line_capacities[slot] < needed || self.debug_line_buffers[slot].is_none()
            {
                let cap = needed.next_power_of_two().max(64);
                let byte_size = (cap * std::mem::size_of::<DebugLineVertex>()) as u64;
                self.debug_line_buffers[slot] =
                    Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("Scene debug lines"),
                        size: byte_size,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }));
                self.debug_line_capacities[slot] = cap;
                self.debug_line_slot_revisions[slot] = 0;
            }
            if let Some(buf) = &self.debug_line_buffers[slot] {
                if self.debug_line_slot_revisions[slot] != self.debug_lines_revision {
                    queue.write_buffer(buf, 0, bytemuck::cast_slice(&self.debug_line_vertices));
                    self.debug_line_slot_revisions[slot] = self.debug_lines_revision;
                }
            }
        }

        let draw_idx = usize::from(env.show_grid);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(if run_pass2 {
                    "Ferrix lit scene (Pass 1)"
                } else {
                    "Ferrix lit scene"
                }),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.color,
                    depth_slice: None,
                    resolve_target: if run_pass2 { None } else { Some(target) },
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: if run_pass2 {
                            wgpu::StoreOp::Store
                        } else {
                            self.color_store
                        },
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: if build_hzb_this_frame {
                            wgpu::StoreOp::Store
                        } else {
                            wgpu::StoreOp::Discard
                        },
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.frame_groups[slot], &[]);
            pass.set_bind_group(2, &self.assets.default, &[]);
            pass.set_bind_group(3, &self.shadows.group, &[]);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint16);

            if env.show_grid {
                let range = self.meshes[4];
                pass.set_bind_group(1, &self.object_groups[slot], &[0]);
                pass.draw_indexed(
                    range.index_start..range.index_start + range.index_count,
                    0,
                    0..1,
                );
            }
            self.draw(&mut pass, objects, slot, draw_idx, DrawPass::MainPass1);
            if !run_pass2 {
                self.draw_sky_and_debug(&mut pass, slot, env.sun_intensity);
            }
        }

        if run_pass2 {
            // Resolve Pass 1 MSAA depth -> current HZB, re-test occluded candidates, and draw any
            // newly disoccluded meshlets on the exact same frame (zero pop-in).
            self.meshlet_cull.build_hzb(encoder);
            self.meshlet_cull.encode_pass2(encoder);
            {
                let mut pass2 = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Ferrix lit scene (Pass 2 disoccluded)"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.color,
                        depth_slice: None,
                        resolve_target: Some(target),
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: self.color_store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.targets.depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass2.set_pipeline(&self.pipeline);
                pass2.set_bind_group(0, &self.frame_groups[slot], &[]);
                pass2.set_bind_group(2, &self.assets.default, &[]);
                pass2.set_bind_group(3, &self.shadows.group, &[]);
                self.draw(&mut pass2, objects, slot, draw_idx, DrawPass::MainPass2);
                self.draw_sky_and_debug(&mut pass2, slot, env.sun_intensity);
            }
            // Pass 1's freshly resolved HZB already covers all Pass 1 occluders and is strictly
            // conservative for any newly disoccluded Pass 2 clusters (which automatically promote
            // back to Pass 1 on the next frame), avoiding a redundant MSAA depth store + HZB pass.
            self.meshlet_cull.commit_frame(view_projection);
        } else if build_hzb_this_frame {
            self.meshlet_cull.build_hzb(encoder);
            self.meshlet_cull.commit_frame(view_projection);
        } else {
            self.meshlet_cull.invalidate_hzb();
        }
    }

    fn draw_sky_and_debug(&self, pass: &mut wgpu::RenderPass<'_>, slot: usize, sun_intensity: f32) {
        if sun_intensity > 0.001 {
            pass.set_pipeline(&self.sky_pipeline);
            pass.set_bind_group(0, &self.frame_groups[slot], &[]);
            pass.draw(0..3, 0..1);
        }
        if !self.debug_line_vertices.is_empty() {
            if let Some(buf) = &self.debug_line_buffers[slot] {
                pass.set_pipeline(&self.debug_line_pipeline);
                pass.set_bind_group(0, &self.frame_groups[slot], &[]);
                pass.set_vertex_buffer(0, buf.slice(..));
                #[allow(clippy::cast_possible_truncation)]
                let vert_count = self.debug_line_vertices.len() as u32;
                pass.draw(0..vert_count, 0..1);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_mesh_parts(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        parts: &[assets::Part],
        idx: usize,
        shadow: Option<usize>,
        is_pass2: bool,
        instance: u32,
        has_custom_mat: bool,
        override_group: Option<&wgpu::BindGroup>,
    ) {
        for (part_idx, part) in parts.iter().enumerate() {
            let indirect_arg = if shadow.is_none() {
                self.meshlet_cull.indirect_slot(idx, part_idx)
            } else {
                None
            };
            if is_pass2 && indirect_arg.is_none() {
                continue;
            }
            if shadow.is_none() {
                let mat_group = if has_custom_mat {
                    override_group.unwrap_or(&self.assets.default)
                } else {
                    &part.material
                };
                pass.set_bind_group(2, mat_group, &[]);
            }
            pass.set_vertex_buffer(0, part.vertices.slice(..));
            if let Some(arg_offset) = indirect_arg {
                let (vis_indices, draw_args) = if is_pass2 {
                    (
                        self.meshlet_cull.pass2_visible_indices_buffer(),
                        self.meshlet_cull.pass2_draw_args_buffer(),
                    )
                } else {
                    (
                        self.meshlet_cull.pass1_visible_indices_buffer(),
                        self.meshlet_cull.pass1_draw_args_buffer(),
                    )
                };
                pass.set_index_buffer(vis_indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed_indirect(draw_args, arg_offset);
            } else {
                pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..part.count, 0, instance..instance + 1);
            }
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        objects: &[SceneObject],
        slot: usize,
        start: usize,
        pass_kind: DrawPass,
    ) {
        let shadow = match pass_kind {
            DrawPass::Shadow(i) => Some(i),
            DrawPass::MainPass1 | DrawPass::MainPass2 => None,
        };
        let is_pass2 = pass_kind == DrawPass::MainPass2;
        let instance = shadow.unwrap_or(0) as u32;
        let mut primitive = false;
        let mut active_pipeline: *const wgpu::RenderPipeline = &raw const self.pipeline;
        for (idx, obj) in objects.iter().enumerate() {
            let mesh_parts = obj.mesh.as_ref().and_then(|key| self.assets.get(key));
            if is_pass2 {
                let has_indirect = mesh_parts.is_some_and(|parts| {
                    (0..parts.len())
                        .any(|part_idx| self.meshlet_cull.indirect_slot(idx, part_idx).is_some())
                });
                if !has_indirect {
                    continue;
                }
            }
            // A light's own visible bulb must not block all six faces.
            if shadow.is_some_and(|i| i >= 2)
                && obj.emissive > 0.0
                && obj.model.w_axis.truncate() == self.point_origins[(instance as usize - 2) / 6]
            {
                continue;
            }
            let mut override_group: Option<&wgpu::BindGroup> = None;
            let mut has_custom_mat = false;
            if shadow.is_none() {
                let want_preview = self.custom_pipeline.is_some()
                    && (!self.material_preview_selected_only || obj.selected);
                let target_mat = if want_preview {
                    self.custom_pipeline.as_ref()
                } else {
                    obj.material
                        .as_deref()
                        .and_then(|key| self.material_slots.get(key))
                };
                has_custom_mat = target_mat.is_some();
                let target_pipeline = target_mat.map_or(&self.pipeline, |m| &m.pipeline);
                override_group = target_mat.and_then(|m| m.bind_group.as_ref());
                let target_ptr: *const wgpu::RenderPipeline = target_pipeline;
                if target_ptr != active_pipeline {
                    pass.set_pipeline(target_pipeline);
                    active_pipeline = target_ptr;
                }
            }
            pass.set_bind_group(
                1,
                &self.object_groups[slot],
                &[(start + idx) as u32 * self.stride],
            );
            if let Some(parts) = mesh_parts {
                primitive = false;
                self.draw_mesh_parts(
                    pass,
                    parts,
                    idx,
                    shadow,
                    is_pass2,
                    instance,
                    has_custom_mat,
                    override_group,
                );
                continue;
            }
            // Never draw a placeholder primitive box for a GLB mesh that is still streaming in.
            if obj.mesh.is_some() {
                continue;
            }
            if !primitive {
                pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                primitive = true;
            }
            if shadow.is_none() {
                pass.set_bind_group(2, override_group.unwrap_or(&self.assets.default), &[]);
            }
            let mesh_idx = match obj.shape {
                PrimitiveShape::Box => 0,
                PrimitiveShape::Plane => 1,
                PrimitiveShape::Cylinder => 2,
                PrimitiveShape::Sphere => 3,
            };
            let range = self.meshes[mesh_idx];
            pass.draw_indexed(
                range.index_start..range.index_start + range.index_count,
                0,
                instance..instance + 1,
            );
        }
    }
}

fn primitive_bounding_radius(model: Mat4) -> f32 {
    let sx = model.x_axis.truncate().length();
    let sy = model.y_axis.truncate().length();
    let sz = model.z_axis.truncate().length();
    0.5 * (sx * sx + sy * sy + sz * sz).sqrt()
}

fn point_face_contains_sphere(
    light_pos: Vec3,
    range: f32,
    face: usize,
    center: Vec3,
    radius: f32,
) -> bool {
    let d = center - light_pos;
    let max_dist = range.max(0.1) + radius;
    if d.length_squared() > max_dist * max_dist {
        return false;
    }
    let (main, u, v) = match face {
        0 => (d.x, d.y.abs(), d.z.abs()),
        1 => (-d.x, d.y.abs(), d.z.abs()),
        2 => (d.y, d.x.abs(), d.z.abs()),
        3 => (-d.y, d.x.abs(), d.z.abs()),
        4 => (d.z, d.x.abs(), d.y.abs()),
        _ => (-d.z, d.x.abs(), d.y.abs()),
    };
    let diag_pad = radius * std::f32::consts::SQRT_2;
    main + radius >= 0.0 && main + diag_pad >= u && main + diag_pad >= v
}

fn shadow_layer_dirty(
    layer: usize,
    env: SceneEnvironment,
    lights: &[SceneLight],
    moved_casters: &[(Vec3, Vec3, f32, bool)],
) -> bool {
    if moved_casters.is_empty() {
        return false;
    }
    if layer == 0 {
        return true;
    }
    if layer == 1 {
        let Some(sp) = env.spotlight else {
            return false;
        };
        let pos = Vec3::from(sp.position);
        let range = sp.range.max(0.1);
        return moved_casters.iter().any(|&(old_p, new_p, r, _)| {
            let max_d = range + r;
            let max_d2 = max_d * max_d;
            (old_p - pos).length_squared() <= max_d2 || (new_p - pos).length_squared() <= max_d2
        });
    }
    let light_idx = (layer - 2) / 6;
    let face = (layer - 2) % 6;
    let Some(light) = lights.get(light_idx) else {
        return false;
    };
    let light_pos = Vec3::from(light.position);
    moved_casters.iter().any(|&(old_p, new_p, r, is_emissive)| {
        // A light's own visible bulb is skipped during its own shadow pass.
        if is_emissive && new_p == light_pos {
            return false;
        }
        point_face_contains_sphere(light_pos, light.range, face, old_p, r)
            || point_face_contains_sphere(light_pos, light.range, face, new_p, r)
    })
}

fn push_quad(verts: &mut Vec<Vertex>, indices: &mut Vec<u16>, p: [[f32; 3]; 4], normal: [f32; 3]) {
    #[allow(clippy::cast_possible_truncation)]
    let base = verts.len() as u16;
    let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    for (pos, uv) in p.into_iter().zip(uvs) {
        verts.push(Vertex {
            uv,
            position: pos,
            normal,
        });
    }
    indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::many_single_char_names,
    clippy::too_many_lines
)]
fn build_primitives() -> (Vec<Vertex>, Vec<u16>, [MeshRange; 5]) {
    let mut verts = Vec::new();
    let mut indices = Vec::new();

    // 0: Unit Box (-0.5..0.5)
    let box_start = indices.len() as u32;
    let h = 0.5;
    push_quad(
        &mut verts,
        &mut indices,
        [[-h, -h, h], [h, -h, h], [h, h, h], [-h, h, h]],
        [0.0, 0.0, 1.0],
    );
    push_quad(
        &mut verts,
        &mut indices,
        [[h, -h, -h], [-h, -h, -h], [-h, h, -h], [h, h, -h]],
        [0.0, 0.0, -1.0],
    );
    push_quad(
        &mut verts,
        &mut indices,
        [[h, -h, h], [h, -h, -h], [h, h, -h], [h, h, h]],
        [1.0, 0.0, 0.0],
    );
    push_quad(
        &mut verts,
        &mut indices,
        [[-h, -h, -h], [-h, -h, h], [-h, h, h], [-h, h, -h]],
        [-1.0, 0.0, 0.0],
    );
    push_quad(
        &mut verts,
        &mut indices,
        [[-h, h, h], [h, h, h], [h, h, -h], [-h, h, -h]],
        [0.0, 1.0, 0.0],
    );
    push_quad(
        &mut verts,
        &mut indices,
        [[-h, -h, -h], [h, -h, -h], [h, -h, h], [-h, -h, h]],
        [0.0, -1.0, 0.0],
    );
    let box_range = MeshRange {
        index_start: box_start,
        index_count: indices.len() as u32 - box_start,
    };

    // 1: Unit Plane (1x1 on XZ facing +Y)
    let plane_start = indices.len() as u32;
    push_quad(
        &mut verts,
        &mut indices,
        [[-h, 0.0, h], [h, 0.0, h], [h, 0.0, -h], [-h, 0.0, -h]],
        [0.0, 1.0, 0.0],
    );
    let plane_range = MeshRange {
        index_start: plane_start,
        index_count: indices.len() as u32 - plane_start,
    };

    // 2: Cylinder (radius 0.5, height 1.0, 16 segments)
    let cyl_start = indices.len() as u32;
    let segs = 16usize;
    let side_base = verts.len() as u16;
    for i in 0..=segs {
        let u = i as f32 / segs as f32;
        let angle = u * std::f32::consts::TAU;
        let (s, c) = angle.sin_cos();
        verts.push(Vertex {
            uv: [u, 1.0],
            position: [c * h, -h, s * h],
            normal: [c, 0.0, s],
        });
        verts.push(Vertex {
            uv: [u, 0.0],
            position: [c * h, h, s * h],
            normal: [c, 0.0, s],
        });
    }
    for i in 0..segs as u16 {
        let a = side_base + i * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        indices.extend_from_slice(&[a, b, d, a, d, c]);
    }
    let top_center = verts.len() as u16;
    verts.push(Vertex {
        uv: [0.; 2],
        position: [0.0, h, 0.0],
        normal: [0.0, 1.0, 0.0],
    });
    for i in 0..=segs {
        let angle = (i as f32 / segs as f32) * std::f32::consts::TAU;
        let (s, c) = angle.sin_cos();
        verts.push(Vertex {
            uv: [0.; 2],
            position: [c * h, h, s * h],
            normal: [0.0, 1.0, 0.0],
        });
    }
    for i in 0..segs as u16 {
        indices.extend_from_slice(&[top_center, top_center + 2 + i, top_center + 1 + i]);
    }
    let bot_center = verts.len() as u16;
    verts.push(Vertex {
        uv: [0.; 2],
        position: [0.0, -h, 0.0],
        normal: [0.0, -1.0, 0.0],
    });
    for i in 0..=segs {
        let angle = (i as f32 / segs as f32) * std::f32::consts::TAU;
        let (s, c) = angle.sin_cos();
        verts.push(Vertex {
            uv: [0.; 2],
            position: [c * h, -h, s * h],
            normal: [0.0, -1.0, 0.0],
        });
    }
    for i in 0..segs as u16 {
        indices.extend_from_slice(&[bot_center, bot_center + 1 + i, bot_center + 2 + i]);
    }
    let cyl_range = MeshRange {
        index_start: cyl_start,
        index_count: indices.len() as u32 - cyl_start,
    };

    // 3: UV Sphere (radius 0.5, 16x10)
    let sph_start = indices.len() as u32;
    let rings = 10usize;
    let sectors = 16usize;
    let sph_base = verts.len() as u16;
    for r in 0..=rings {
        let v = r as f32 / rings as f32;
        let phi = v * std::f32::consts::PI;
        let (sp, cp) = phi.sin_cos();
        for s in 0..=sectors {
            let u = s as f32 / sectors as f32;
            let theta = u * std::f32::consts::TAU;
            let (st, ct) = theta.sin_cos();
            let nx = sp * ct;
            let ny = cp;
            let nz = sp * st;
            verts.push(Vertex {
                uv: [u, v],
                position: [nx * h, ny * h, nz * h],
                normal: [nx, ny, nz],
            });
        }
    }
    let row_len = (sectors + 1) as u16;
    for r in 0..rings as u16 {
        for s in 0..sectors as u16 {
            let a = sph_base + r * row_len + s;
            let b = a + row_len;
            indices.extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
        }
    }
    let sph_range = MeshRange {
        index_start: sph_start,
        index_count: indices.len() as u32 - sph_start,
    };

    // 4: Reference Grid (64x64m on XZ)
    let grid_start = indices.len() as u32;
    let g = 32.0;
    push_quad(
        &mut verts,
        &mut indices,
        [[-g, 0.0, g], [g, 0.0, g], [g, 0.0, -g], [-g, 0.0, -g]],
        [0.0, 1.0, 0.0],
    );
    let grid_range = MeshRange {
        index_start: grid_start,
        index_count: indices.len() as u32 - grid_start,
    };

    (
        verts,
        indices,
        [box_range, plane_range, cyl_range, sph_range, grid_range],
    )
}

fn texture_binding(depth: bool) -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type: if depth {
            wgpu::TextureSampleType::Depth
        } else {
            wgpu::TextureSampleType::Float { filterable: true }
        },
        view_dimension: if depth {
            wgpu::TextureViewDimension::D2Array
        } else {
            wgpu::TextureViewDimension::D2
        },
        multisampled: false,
    }
}
fn layout(device: &Device, types: &[wgpu::BindingType]) -> wgpu::BindGroupLayout {
    let entries: Vec<_> = (0..)
        .zip(types)
        .map(|(binding, &ty)| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::FRAGMENT,
            count: None,
        })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &entries,
    })
}
fn group(
    device: &Device,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, r)| wgpu::BindGroupEntry {
            binding,
            resource: r.clone(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_wgsl_naga(source: &str) {
        let module = wgpu::naga::front::wgsl::parse_str(source).unwrap_or_else(|e| {
            panic!("WGSL parse failed:\n{}", e.emit_to_string(source));
        });
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator.validate(&module).unwrap_or_else(|e| {
            panic!("WGSL validation failed:\n{}", e.emit_to_string(source));
        });
    }

    #[test]
    fn debug_line_shader_and_scene_exposure_validate_with_naga() {
        validate_wgsl_naga(DEBUG_LINE_WGSL);
        validate_wgsl_naga(include_str!("scene.wgsl"));
        assert!((DEFAULT_EXPOSURE - 1.0).abs() < f32::EPSILON);
        assert!((clamp_exposure(1.0) - 1.0).abs() < f32::EPSILON);
        assert!((clamp_exposure(f32::NAN) - 1.0).abs() < f32::EPSILON);
        assert!((clamp_exposure(0.0) - 0.05).abs() < f32::EPSILON);
        assert!((clamp_exposure(12.0) - 8.0).abs() < f32::EPSILON);
        let line = DebugLine {
            start: [0.0, 0.0, 0.0],
            end: [1.0, 2.0, 3.0],
            color: [0.15, 0.88, 1.0, 1.0],
        };
        assert_eq!(line.start, [0.0, 0.0, 0.0]);
        assert_eq!(line.end, [1.0, 2.0, 3.0]);
        assert_eq!(std::mem::size_of::<DebugLineVertex>(), 28);
    }

    #[test]
    fn composed_multi_texture_and_normal_material_shader_passes_naga_validation() {
        let multi_eval = "\
// Generated by Ferrix MaterialGraph: MultiPbr
// Texture: assets/tex/albedo.png
// Texture[albedo@1:srgb]: assets/tex/albedo.png
// Texture[normal@2:linear]: assets/tex/normal.png
// Texture[roughness@3:linear]: assets/tex/rough.png
// Texture[metallic@4:linear]: assets/tex/metal.png
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
    normal: vec3<f32>,
}

fn unpack_normal_ts(encoded: vec3<f32>, strength: f32) -> vec3<f32> {
    let ts = encoded * 2.0 - vec3<f32>(1.0, 1.0, 1.0);
    return normalize(vec3<f32>(ts.x * strength, ts.y * strength, max(ts.z, 0.0001)));
}

fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = textureSample(base_map, linear_sampler, uv * vec2<f32>(2.0, 2.0)).rgb;
    out.roughness = clamp(textureSample(mr_map, linear_sampler, uv * vec2<f32>(2.0, 2.0)).g, 0.04, 1.0);
    out.metallic = clamp(textureSample(ao_map, linear_sampler, uv * vec2<f32>(2.0, 2.0)).b, 0.0, 1.0);
    out.emissive = vec3<f32>(0.0, 0.0, 0.0);
    out.normal = unpack_normal_ts(textureSample(normal_map, linear_sampler, uv * vec2<f32>(2.0, 2.0)).rgb, 1.25);
    return out;
}";
        let composed = compose_material_shader(multi_eval);
        assert!(composed.contains("mg.normal.z"));
        validate_wgsl_naga(&composed);

        // Windows CRLF checkouts of scene.wgsl and eval snippets must compose identically.
        let crlf_base = include_str!("scene.wgsl")
            .replace("\r\n", "\n")
            .replace('\n', "\r\n");
        let crlf_eval = multi_eval.replace("\r\n", "\n").replace('\n', "\r\n");
        let composed_crlf = compose_material_shader_with_base(&crlf_base, &crlf_eval);
        assert_eq!(composed_crlf, composed);
        validate_wgsl_naga(&composed_crlf);

        // Legacy 4-field MaterialSample without `normal` also validates cleanly.
        let legacy_eval = "\
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
}
fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = vec3<f32>(0.5, 0.6, 0.7);
    out.roughness = 0.4;
    out.metallic = 0.1;
    out.emissive = vec3<f32>(0.0);
    return out;
}";
        let legacy_composed = compose_material_shader(legacy_eval);
        assert!(!legacy_composed.contains("mg.normal"));
        validate_wgsl_naga(&legacy_composed);
    }

    #[test]
    fn extract_material_textures_parses_multi_channel_headers_and_legacy_fallback() {
        let multi = "\
// Generated by Ferrix MaterialGraph: Brick
// Texture: assets/tex/brick_albedo.png
// Texture[albedo@1:srgb]: assets/tex/brick_albedo.png
// Texture[normal@2:linear]: assets/tex/brick_normal.png
// Texture[roughness@3:linear]: assets/tex/brick_rough.png
// Texture[metallic@4:linear]: assets/tex/brick_metal.png
struct MaterialSample {}";
        assert_eq!(
            extract_material_texture_path(multi),
            Some("assets/tex/brick_albedo.png")
        );
        let refs = extract_material_textures(multi);
        assert_eq!(refs.len(), 4);
        assert_eq!(refs[0].binding, 1);
        assert_eq!(refs[0].channel, "albedo");
        assert!(refs[0].srgb);
        assert_eq!(refs[1].binding, 2);
        assert_eq!(refs[1].channel, "normal");
        assert!(!refs[1].srgb);
        assert_eq!(refs[2].binding, 3);
        assert_eq!(refs[2].channel, "roughness");
        assert_eq!(refs[3].binding, 4);
        assert_eq!(refs[3].channel, "metallic");

        // Legacy single-texture header falls back to binding 1 sRGB.
        let legacy = "// Generated by Ferrix\n// Texture: assets/tex/old.png\n";
        let legacy_refs = extract_material_textures(legacy);
        assert_eq!(legacy_refs.len(), 1);
        assert_eq!(legacy_refs[0].binding, 1);
        assert_eq!(legacy_refs[0].path, "assets/tex/old.png");
        assert!(legacy_refs[0].srgb);

        // MaterialTextures binding helper assigns all 4 slots cleanly.
        let px = [255_u8; 4];
        let mut tex = MaterialTextures::default();
        assert!(tex.is_empty());
        tex.set_binding(1, MaterialTextureSlice::srgb(&px, 1, 1));
        tex.set_binding(2, MaterialTextureSlice::linear(&px, 1, 1));
        tex.set_binding(3, MaterialTextureSlice::linear(&px, 1, 1));
        tex.set_binding(4, MaterialTextureSlice::linear(&px, 1, 1));
        assert!(!tex.is_empty());
        assert!(tex.albedo.is_some());
        assert!(tex.normal.is_some());
        assert!(tex.roughness.is_some());
        assert!(tex.metallic.is_some());
    }

    #[test]
    #[ignore = "requires compute and a GPU adapter"]
    #[allow(clippy::too_many_lines)]
    fn scene_renderer_hot_binds_material_graph_wgsl_and_recovers_on_error() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&device, &queue, format, 128, 128);

        let valid_wgsl = "\
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
}
fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = vec3<f32>(0.9, 0.2, 0.1);
    out.roughness = 0.35;
    out.metallic = 0.1;
    out.emissive = vec3<f32>(0.0);
    return out;
}";
        renderer.set_material_graph_wgsl(Some(valid_wgsl)).unwrap();
        assert!(renderer.has_custom_material());
        assert!(!renderer.material_preview_selected_only());

        // Broken WGSL is rejected without losing the previous working custom pipeline.
        assert!(
            renderer
                .set_material_graph_wgsl(Some("broken {{{"))
                .is_err()
        );
        assert!(renderer.has_custom_material());

        // Selected-only mode renders selected objects with the custom shader and leaves
        // unselected objects on the default PBR pipeline.
        renderer.set_material_preview_selected_only(true);
        assert!(renderer.material_preview_selected_only());

        let target_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("material preview test target"),
            size: wgpu::Extent3d {
                width: 128,
                height: 128,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let objects = [
            SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_translation(Vec3::new(-1.1, 0.5, 0.0)),
                color: [0.1, 0.2, 0.9],
                roughness: 0.5,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: true,
            },
            SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_translation(Vec3::new(1.1, 0.5, 0.0)),
                color: [0.1, 0.2, 0.9],
                roughness: 0.5,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            },
        ];
        let eye = Vec3::new(0.0, 1.0, 4.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.5, 0.0), Vec3::Y);
        let proj =
            glam::camera::rh::proj::directx::perspective(45.0_f32.to_radians(), 1.0, 0.1, 40.0);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.encode(
            &mut encoder,
            &queue,
            &target_view,
            &objects,
            &[],
            SceneEnvironment::default(),
            eye,
            proj * view,
        );
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("material preview readback"),
            size: 128 * 128 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(128 * 4),
                    rows_per_image: None,
                },
            },
            target_tex.size(),
        );
        let submission = queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: submission,
                timeout: None,
            })
            .unwrap();
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let pixels = slice.get_mapped_range().unwrap();
        // Left box (selected) should be predominantly red (from custom WGSL),
        // right box (unselected) should be predominantly blue (from default PBR).
        let px = |x: usize, y: usize| -> [u8; 4] {
            let off = (y * 128 + x) * 4;
            [
                pixels[off],
                pixels[off + 1],
                pixels[off + 2],
                pixels[off + 3],
            ]
        };
        let left = px(32, 64);
        let right = px(96, 64);
        assert!(
            left[0] > left[2],
            "expected selected left box to use red custom WGSL, got {left:?}"
        );
        assert!(
            right[2] > right[0],
            "expected unselected right box to keep blue default PBR, got {right:?}"
        );
        drop(pixels);
        readback.unmap();

        // Passing None restores the default PBR pipeline.
        renderer.set_material_graph_wgsl(None).unwrap();
        assert!(!renderer.has_custom_material());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    #[ignore = "requires a GPU adapter"]
    fn multi_object_material_slots_and_texture_sample_render_distinctly() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&device, &queue, format, 128, 128);

        let red_wgsl = "\
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
}
fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = vec3<f32>(0.92, 0.12, 0.12);
    out.roughness = 0.4;
    out.metallic = 0.0;
    out.emissive = vec3<f32>(0.0);
    return out;
}";
        let tex_green_wgsl = "\
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
}
fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = textureSample(base_map, linear_sampler, (uv) * vec2<f32>(2.000000, 2.000000)).rgb;
    out.roughness = 0.45;
    out.metallic = 0.0;
    out.emissive = vec3<f32>(0.0);
    return out;
}";
        let green_2x2: [u8; 16] = [
            20, 235, 30, 255, 20, 235, 30, 255, 20, 235, 30, 255, 20, 235, 30, 255,
        ];
        renderer
            .set_material_slot("assets/materials/red.mat.ron", red_wgsl, None)
            .unwrap();
        renderer
            .set_material_slot(
                "assets/materials/green_tex.mat.ron",
                tex_green_wgsl,
                Some((&green_2x2, 2, 2)),
            )
            .unwrap();
        assert!(renderer.has_material_slot("assets/materials/red.mat.ron"));
        assert!(renderer.has_material_slot("assets/materials/green_tex.mat.ron"));

        let target_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("material slots test target"),
            size: wgpu::Extent3d {
                width: 128,
                height: 128,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let objects = [
            SceneObject {
                mesh: None,
                material: Some(std::sync::Arc::new("assets/materials/red.mat.ron".into())),
                model: Mat4::from_translation(Vec3::new(-1.1, 0.5, 0.0)),
                color: [0.2, 0.2, 0.8],
                roughness: 0.5,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            },
            SceneObject {
                mesh: None,
                material: Some(std::sync::Arc::new(
                    "assets/materials/green_tex.mat.ron".into(),
                )),
                model: Mat4::from_translation(Vec3::new(1.1, 0.5, 0.0)),
                color: [0.2, 0.2, 0.8],
                roughness: 0.5,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            },
        ];
        let eye = Vec3::new(0.0, 1.0, 4.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.5, 0.0), Vec3::Y);
        let proj =
            glam::camera::rh::proj::directx::perspective(45.0_f32.to_radians(), 1.0, 0.1, 40.0);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.encode(
            &mut encoder,
            &queue,
            &target_view,
            &objects,
            &[],
            SceneEnvironment::default(),
            eye,
            proj * view,
        );
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("material slots readback"),
            size: 128 * 128 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(128 * 4),
                    rows_per_image: Some(128),
                },
            },
            wgpu::Extent3d {
                width: 128,
                height: 128,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let pixels = slice.get_mapped_range().unwrap();
        let px = |x: usize, y: usize| -> [u8; 4] {
            let off = (y * 128 + x) * 4;
            [
                pixels[off],
                pixels[off + 1],
                pixels[off + 2],
                pixels[off + 3],
            ]
        };
        let left = px(32, 64);
        let right = px(96, 64);
        assert!(
            left[0] > left[1] && left[0] > left[2],
            "expected left box to use red material slot, got {left:?}"
        );
        assert!(
            right[1] > right[0] && right[1] > right[2],
            "expected right box to sample green TextureSample slot, got {right:?}"
        );
        drop(pixels);
        readback.unmap();
        renderer.clear_material_slots();
        assert!(!renderer.has_material_slot("assets/materials/red.mat.ron"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    #[ignore = "requires a GPU adapter"]
    fn multi_texture_normal_map_perturbs_shading_and_falls_back_when_unbound() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&device, &queue, format, 128, 128);

        let multi_wgsl = "\
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
    normal: vec3<f32>,
}
fn unpack_normal_ts(encoded: vec3<f32>, strength: f32) -> vec3<f32> {
    let ts = encoded * 2.0 - vec3<f32>(1.0, 1.0, 1.0);
    return normalize(vec3<f32>(ts.x * strength, ts.y * strength, max(ts.z, 0.0001)));
}
fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = textureSample(base_map, linear_sampler, uv).rgb;
    out.roughness = clamp(textureSample(mr_map, linear_sampler, uv).g, 0.04, 1.0);
    out.metallic = clamp(textureSample(ao_map, linear_sampler, uv).b, 0.0, 1.0);
    out.emissive = vec3<f32>(0.0);
    out.normal = unpack_normal_ts(textureSample(normal_map, linear_sampler, uv).rgb, 1.0);
    return out;
}";
        // Left box: unbound multi-texture slot (falls back to white albedo + flat [0.5, 0.5, 1.0] normal).
        renderer
            .set_material_slot_with_textures("mat/flat", multi_wgsl, MaterialTextures::default())
            .unwrap();
        // Right box: tilted normal pointing away from sun key light (-X, +Y, +Z) -> darker shading.
        let white_1x1 = [220_u8, 220, 220, 255];
        let tilted_normal_1x1 = [250_u8, 10, 130, 255];
        let rough_1x1 = [180_u8, 180, 180, 255];
        let metal_1x1 = [0_u8, 0, 0, 255];
        renderer
            .set_material_slot_with_textures(
                "mat/bumped",
                multi_wgsl,
                MaterialTextures {
                    albedo: Some(MaterialTextureSlice::srgb(&white_1x1, 1, 1)),
                    normal: Some(MaterialTextureSlice::linear(&tilted_normal_1x1, 1, 1)),
                    roughness: Some(MaterialTextureSlice::linear(&rough_1x1, 1, 1)),
                    metallic: Some(MaterialTextureSlice::linear(&metal_1x1, 1, 1)),
                },
            )
            .unwrap();

        let target_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("multi texture normal test target"),
            size: wgpu::Extent3d {
                width: 128,
                height: 128,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let objects = [
            SceneObject {
                mesh: None,
                material: Some(std::sync::Arc::new("mat/flat".into())),
                model: Mat4::from_translation(Vec3::new(-1.1, 0.5, 0.0)),
                color: [1.0, 1.0, 1.0],
                roughness: 0.5,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            },
            SceneObject {
                mesh: None,
                material: Some(std::sync::Arc::new("mat/bumped".into())),
                model: Mat4::from_translation(Vec3::new(1.1, 0.5, 0.0)),
                color: [1.0, 1.0, 1.0],
                roughness: 0.5,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            },
        ];
        let eye = Vec3::new(0.0, 1.0, 4.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::new(0.0, 0.5, 0.0), Vec3::Y);
        let proj =
            glam::camera::rh::proj::directx::perspective(45.0_f32.to_radians(), 1.0, 0.1, 40.0);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.encode(
            &mut encoder,
            &queue,
            &target_view,
            &objects,
            &[],
            SceneEnvironment::default(),
            eye,
            proj * view,
        );
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("multi texture normal readback"),
            size: 128 * 128 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(128 * 4),
                    rows_per_image: Some(128),
                },
            },
            target_tex.size(),
        );
        queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let pixels = slice.get_mapped_range().unwrap();
        let px = |x: usize, y: usize| -> [u8; 4] {
            let off = (y * 128 + x) * 4;
            [
                pixels[off],
                pixels[off + 1],
                pixels[off + 2],
                pixels[off + 3],
            ]
        };
        let left = px(32, 64);
        let right = px(96, 64);
        assert!(
            left[0] > 40 && left[1] > 40 && left[2] > 40,
            "expected unbound fallback left box to render lit white, got {left:?}"
        );
        assert_ne!(
            left, right,
            "expected tilted normal map on right box to perturb shading vs flat left box"
        );
        drop(pixels);
        readback.unmap();
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn dynamic_object_storage_scales_past_ten_thousand_instances_without_steady_state_growth() {
        assert_eq!(MAX_SCENE_ENTITIES, 16_384);
        let obj_size = std::mem::size_of::<ObjectUniforms>();
        assert_eq!(obj_size, 176);

        // Geometric growth from initial 256 up to 10,501 slots -> 16,384, then steady state.
        let mut cap = INITIAL_OBJECT_CAPACITY;
        assert_eq!(next_object_capacity(cap, 128), 256);
        cap = next_object_capacity(cap, 10_501);
        assert!(cap >= 10_501);
        assert!(cap <= MAX_SCENE_ENTITIES + 1);
        // Steady state: requesting the same or smaller count performs zero growth.
        assert_eq!(next_object_capacity(cap, 10_501), cap);
        assert_eq!(next_object_capacity(cap, 8_000), cap);
        // Saturates cleanly at MAX_SCENE_ENTITIES + 1 (grid + 16,384 entities).
        let max_cap = next_object_capacity(cap, 50_000);
        assert_eq!(max_cap, MAX_SCENE_ENTITIES + 1);

        // Pack 10,500 dynamic instances + grid with 256-byte alignment and verify last slot.
        let count = 10_500usize;
        let objects: Vec<SceneObject> = (0..count)
            .map(|i| SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_translation(Vec3::new(i as f32 * 0.1, 1.0, -2.0)),
                color: [0.5, 0.6, 0.7],
                roughness: 0.4,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            })
            .collect();
        let grid = IrradianceProbeGrid::uniform(
            [-10.0, -10.0, -10.0],
            [2000.0, 10.0, 10.0],
            [2, 2, 2],
            [0.2, 0.4, 0.6],
        );
        let stride = 256usize;
        let mut staging = Vec::new();
        let total = pack_object_storage_bytes(&mut staging, &objects, true, stride, Some(&grid));
        assert_eq!(total, count + 1);
        assert_eq!(staging.len(), total * stride);

        let last_off = count * stride;
        let last: ObjectUniforms = *bytemuck::from_bytes(&staging[last_off..last_off + obj_size]);
        assert!((last.model[12] - 1049.9).abs() < 1e-2);
        assert!((last.probe_irradiance[0] - 0.2).abs() < 1e-5);
        assert!((last.probe_irradiance[1] - 0.4).abs() < 1e-5);
        assert!((last.probe_irradiance[2] - 0.6).abs() < 1e-5);
        assert!((last.probe_irradiance[3] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn irradiance_probe_grid_trilinear_sampling_and_render_modes() {
        assert_eq!(SceneRenderMode::default(), SceneRenderMode::Forward);
        assert_eq!(SceneRenderMode::Forward.as_u32(), 0);
        assert_eq!(SceneRenderMode::RtOnly.as_u32(), 1);
        assert_eq!(SceneRenderMode::FallbackBaked.as_u32(), 2);

        // 2x2x2 cube on [0, 10]^3 where each corner encodes (x/10, y/10, z/10).
        let mut probes = Vec::with_capacity(8);
        for z in 0u8..2 {
            for y in 0u8..2 {
                for x in 0u8..2 {
                    probes.push([f32::from(x), f32::from(y), f32::from(z)]);
                }
            }
        }
        let grid = IrradianceProbeGrid {
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [10.0, 10.0, 10.0],
            dims: [2, 2, 2],
            probes,
        };
        assert!(grid.is_valid());

        let center = grid.sample(Vec3::new(5.0, 5.0, 5.0));
        assert!((center[0] - 0.5).abs() < 1e-5);
        assert!((center[1] - 0.5).abs() < 1e-5);
        assert!((center[2] - 0.5).abs() < 1e-5);

        let quarter = grid.sample(Vec3::new(2.5, 7.5, 10.0));
        assert!((quarter[0] - 0.25).abs() < 1e-5);
        assert!((quarter[1] - 0.75).abs() < 1e-5);
        assert!((quarter[2] - 1.0).abs() < 1e-5);

        // Out-of-bounds positions clamp smoothly to the boundary probes.
        let clamped = grid.sample(Vec3::new(-50.0, 99.0, 0.0));
        assert!(clamped[0].abs() < 1e-5);
        assert!((clamped[1] - 1.0).abs() < 1e-5);
        assert!(clamped[2].abs() < 1e-5);

        // Empty / degenerate grid never panics.
        let empty = IrradianceProbeGrid {
            bounds_min: [0.0; 3],
            bounds_max: [1.0; 3],
            dims: [0, 0, 0],
            probes: Vec::new(),
        };
        assert!(!empty.is_valid());
        assert_eq!(empty.sample(Vec3::ZERO), [0.0; 3]);

        // Volumetric scattering defaults to 0.0 and clamps safely.
        assert!(DEFAULT_VOLUMETRIC_SCATTERING.abs() < f32::EPSILON);
        assert!(clamp_volumetric_scattering(f32::NAN).abs() < f32::EPSILON);
        assert!(clamp_volumetric_scattering(-1.0).abs() < f32::EPSILON);
        assert!((clamp_volumetric_scattering(0.65) - 0.65).abs() < f32::EPSILON);
        assert!((clamp_volumetric_scattering(9.0) - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn material_hot_reload_tracker_detects_mat_ron_wgsl_and_all_five_texture_channels() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "ferrix_mat_hot_reload_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(root.join("assets/materials")).unwrap();
        std::fs::create_dir_all(root.join("assets/tex")).unwrap();

        let mat_key = "assets/materials/barn_wall.mat.ron";
        let mat_ron = root.join(mat_key);
        let mat_wgsl = root.join("assets/materials/barn_wall.wgsl");
        let tex_files = [
            "assets/tex/albedo.png",
            "assets/tex/normal.png",
            "assets/tex/rough.png",
            "assets/tex/metal.png",
            "assets/tex/emissive.png",
        ];
        for rel in &tex_files {
            std::fs::write(root.join(rel), b"png_v1").unwrap();
        }
        let initial_wgsl = "\
// Generated by Ferrix MaterialGraph: BarnWall
// Texture[albedo@1:srgb]: assets/tex/albedo.png
// Texture[normal@2:linear]: assets/tex/normal.png
// Texture[roughness@3:linear]: assets/tex/rough.png
// Texture[metallic@4:linear]: assets/tex/metal.png
// Texture[emissive@5:srgb]: assets/tex/emissive.png
struct MaterialSample {}";
        std::fs::write(&mat_ron, "(name: \"BarnWall\")\n").unwrap();
        std::fs::write(&mat_wgsl, initial_wgsl).unwrap();

        let refs = extract_material_textures(initial_wgsl);
        assert_eq!(refs.len(), 5);
        assert_eq!(refs[4].channel, "emissive");
        assert_eq!(refs[4].binding, 5);
        assert!(refs[4].srgb);

        let mut tracker = MaterialHotReloadTracker::default();
        tracker.register(mat_key, initial_wgsl);
        // First poll seeds stamps cleanly with zero false positives.
        assert_eq!(tracker.collect_dirty_slots(&root).len(), 0);
        assert_eq!(tracker.collect_dirty_slots(&root).len(), 0);

        // Editing each of the 5 texture channels triggers hot-reload detection.
        for (idx, rel) in tex_files.iter().enumerate() {
            std::fs::write(root.join(rel), format!("png_updated_{idx}_payload")).unwrap();
            let dirty = tracker.collect_dirty_slots(&root);
            assert_eq!(dirty, vec![mat_key.to_owned()], "missed edit on {rel}");
            tracker.refresh_stamps(mat_key, initial_wgsl, &root);
            assert_eq!(tracker.collect_dirty_slots(&root).len(), 0);
        }

        // Editing .mat.ron triggers hot-reload detection.
        std::fs::write(&mat_ron, "(name: \"BarnWallUpdated\")\n").unwrap();
        assert_eq!(tracker.collect_dirty_slots(&root), vec![mat_key.to_owned()]);
        tracker.refresh_stamps(mat_key, initial_wgsl, &root);
        assert_eq!(tracker.collect_dirty_slots(&root).len(), 0);

        // Editing .wgsl triggers hot-reload detection.
        let updated_wgsl = format!("{initial_wgsl}\n// edited");
        std::fs::write(&mat_wgsl, &updated_wgsl).unwrap();
        assert_eq!(tracker.collect_dirty_slots(&root), vec![mat_key.to_owned()]);
        tracker.refresh_stamps(mat_key, &updated_wgsl, &root);
        assert_eq!(tracker.collect_dirty_slots(&root).len(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    #[ignore = "requires a GPU adapter"]
    fn scene_renderer_modes_volumetric_scattering_and_hot_reload_gpu() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&device, &queue, format, 64, 64);

        assert_eq!(renderer.render_mode(), SceneRenderMode::Forward);
        assert!(renderer.volumetric_scattering().abs() < f32::EPSILON);
        let _hw_rt = renderer.supports_hardware_ray_query();

        let grid = IrradianceProbeGrid::uniform(
            [-10.0, -2.0, -10.0],
            [10.0, 10.0, 10.0],
            [2, 2, 2],
            [0.3, 0.5, 0.8],
        );
        renderer.set_irradiance_grid(Some(grid));
        renderer.set_volumetric_scattering(0.6);
        assert!((renderer.volumetric_scattering() - 0.6).abs() < 1e-5);

        let target_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mode test target"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let eye = Vec3::new(0.0, 1.5, 4.0);
        let vp =
            glam::camera::rh::proj::directx::perspective(45.0_f32.to_radians(), 1.0, 0.1, 40.0)
                * glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let objs = [SceneObject {
            mesh: None,
            material: None,
            model: Mat4::IDENTITY,
            color: [0.8, 0.8, 0.8],
            roughness: 0.5,
            emissive: 0.0,
            shape: PrimitiveShape::Box,
            selected: false,
        }];

        for mode in [
            SceneRenderMode::Forward,
            SceneRenderMode::RtOnly,
            SceneRenderMode::FallbackBaked,
        ] {
            renderer.set_render_mode(mode);
            assert_eq!(renderer.render_mode(), mode);
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            renderer.encode(
                &mut encoder,
                &queue,
                &view,
                &objs,
                &[],
                SceneEnvironment::default(),
                eye,
                vp,
            );
            queue.submit([encoder.finish()]);
        }

        // Verify live poll_material_hot_reload against a temp project directory.
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "ferrix_gpu_hot_reload_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(root.join("assets/materials")).unwrap();
        let mat_key = "assets/materials/glow.mat.ron";
        let wgsl_path = root.join("assets/materials/glow.wgsl");
        let wgsl_v1 = "\
struct MaterialSample {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    emissive: vec3<f32>,
}
fn eval_material(uv: vec2<f32>) -> MaterialSample {
    var out: MaterialSample;
    out.base_color = vec3<f32>(0.2, 0.7, 0.3);
    out.roughness = 0.5;
    out.metallic = 0.0;
    out.emissive = vec3<f32>(0.0);
    return out;
}";
        std::fs::write(&wgsl_path, wgsl_v1).unwrap();
        renderer.set_material_slot(mat_key, wgsl_v1, None).unwrap();
        assert_eq!(renderer.poll_material_hot_reload(&device, &queue, &root), 0);

        let wgsl_v2 = wgsl_v1.replace("0.2, 0.7, 0.3", "0.9, 0.2, 0.1");
        std::fs::write(&wgsl_path, &wgsl_v2).unwrap();
        assert_eq!(renderer.poll_material_hot_reload(&device, &queue, &root), 1);
        assert_eq!(renderer.poll_material_hot_reload(&device, &queue, &root), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    #[ignore = "requires a GPU adapter"]
    fn multi_object_visbuffer_restir_gi_modes_shadows_and_resize_gpu() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&device, &queue, format, 128, 128);

        assert_eq!(renderer.render_mode(), SceneRenderMode::Forward);
        assert!(!renderer.visbuffer_active());

        let grid = IrradianceProbeGrid::uniform(
            [-12.0, -2.0, -12.0],
            [12.0, 12.0, 12.0],
            [2, 2, 2],
            [0.25, 0.35, 0.50],
        );
        renderer.set_irradiance_grid(Some(grid));

        // Sun direction is normalize(-0.4, 0.85, 0.55), so a tall box at (0, 0.9, 0) casts a
        // crisp shadow toward (+X, -Z) across the sunlit gray floor plane.
        let objects = [
            SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_scale_rotation_translation(
                    Vec3::new(14.0, 1.0, 14.0),
                    glam::Quat::IDENTITY,
                    Vec3::new(0.0, 0.0, 0.0),
                ),
                color: [0.78, 0.78, 0.78],
                roughness: 0.75,
                emissive: 0.0,
                shape: PrimitiveShape::Plane,
                selected: false,
            },
            SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_scale_rotation_translation(
                    Vec3::new(1.4, 1.8, 1.4),
                    glam::Quat::IDENTITY,
                    Vec3::new(0.0, 0.9, 0.0),
                ),
                color: [0.85, 0.25, 0.20],
                roughness: 0.45,
                emissive: 0.0,
                shape: PrimitiveShape::Box,
                selected: false,
            },
            SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_translation(Vec3::new(-2.4, 0.6, 0.2)),
                color: [0.20, 0.55, 0.85],
                roughness: 0.35,
                emissive: 0.0,
                shape: PrimitiveShape::Sphere,
                selected: false,
            },
            SceneObject {
                mesh: None,
                material: None,
                model: Mat4::from_translation(Vec3::new(2.6, 0.5, 1.2)),
                color: [0.25, 0.78, 0.35],
                roughness: 0.50,
                emissive: 0.0,
                shape: PrimitiveShape::Cylinder,
                selected: false,
            },
        ];
        let lights = [SceneLight {
            position: [-1.5, 2.2, 2.0],
            range: 10.0,
            color: [1.0, 0.92, 0.80],
            intensity: 2.2,
        }];
        let env = SceneEnvironment {
            fog_color: [0.01, 0.015, 0.03],
            fog_density: 0.012,
            ambient_color: [0.16, 0.19, 0.24],
            sun_intensity: 1.4,
            show_grid: false,
            spotlight: None,
        };

        let render_and_read =
            |renderer: &mut SceneRenderer, width: u32, height: u32, frames: usize| -> Vec<u8> {
                let target_tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("visbuffer mode test target"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                });
                let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
                let eye = Vec3::new(3.2, 4.6, 4.2);
                let aspect = width as f32 / height as f32;
                let view =
                    glam::camera::rh::view::look_at_mat4(eye, Vec3::new(0.4, 0.4, -0.4), Vec3::Y);
                let proj = glam::camera::rh::proj::directx::perspective(
                    50.0_f32.to_radians(),
                    aspect,
                    0.1,
                    60.0,
                );
                let vp = proj * view;

                let mut last_sub = None;
                for _ in 0..frames {
                    let mut encoder =
                        device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                    renderer.encode(
                        &mut encoder,
                        &queue,
                        &target_view,
                        &objects,
                        &lights,
                        env,
                        eye,
                        vp,
                    );
                    last_sub = queue.submit([encoder.finish()]);
                }
                if last_sub.is_some() {
                    device
                        .poll(wgpu::PollType::Wait {
                            submission_index: last_sub,
                            timeout: None,
                        })
                        .unwrap();
                }

                let bytes_per_row = (width * 4).div_ceil(256) * 256;
                let readback = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("visbuffer mode readback"),
                    size: u64::from(bytes_per_row) * u64::from(height),
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                let mut copy_enc =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                copy_enc.copy_texture_to_buffer(
                    target_tex.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &readback,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(bytes_per_row),
                            rows_per_image: Some(height),
                        },
                    },
                    target_tex.size(),
                );
                let sub = queue.submit([copy_enc.finish()]);
                device
                    .poll(wgpu::PollType::Wait {
                        submission_index: sub,
                        timeout: None,
                    })
                    .unwrap();

                let slice = readback.slice(..);
                let (tx, rx) = std::sync::mpsc::channel();
                slice.map_async(wgpu::MapMode::Read, move |res| {
                    let _ = tx.send(res);
                });
                device
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    })
                    .unwrap();
                rx.recv().unwrap().unwrap();
                let mapped = slice.get_mapped_range().unwrap();
                let mut out = Vec::with_capacity((width * height * 4) as usize);
                for y in 0..height as usize {
                    let row = y * bytes_per_row as usize;
                    out.extend_from_slice(&mapped[row..row + (width * 4) as usize]);
                }
                drop(mapped);
                readback.unmap();
                out
            };

        let luma_stats = |rgba: &[u8]| -> (usize, u8, u8) {
            let mut lit_pixels = 0usize;
            let mut min_lit = 255u8;
            let mut max_lit = 0u8;
            for px in rgba.chunks_exact(4) {
                let luma =
                    ((u16::from(px[0]) * 54 + u16::from(px[1]) * 183 + u16::from(px[2]) * 19) >> 8)
                        as u8;
                if luma > 25 {
                    lit_pixels += 1;
                    min_lit = min_lit.min(luma);
                    max_lit = max_lit.max(luma);
                }
            }
            (lit_pixels, min_lit, max_lit)
        };

        // 1. Forward mode baseline.
        renderer.set_render_mode(SceneRenderMode::Forward);
        assert!(!renderer.visbuffer_active());
        let fwd_px = render_and_read(&mut renderer, 128, 128, 1);
        let (fwd_lit, _, fwd_max) = luma_stats(&fwd_px);
        assert!(
            fwd_lit > 2000 && fwd_max > 80,
            "Forward mode produced insufficient lit pixels: count={fwd_lit}, max={fwd_max}"
        );

        // 2. FallbackBaked mode baseline.
        renderer.set_render_mode(SceneRenderMode::FallbackBaked);
        assert!(!renderer.visbuffer_active());
        let baked_px = render_and_read(&mut renderer, 128, 128, 1);
        let (baked_lit, _, baked_max) = luma_stats(&baked_px);
        assert!(
            baked_lit > 2000 && baked_max > 80,
            "FallbackBaked mode produced insufficient lit pixels: count={baked_lit}, max={baked_max}"
        );

        // 3. RtOnly multi-instance VisBuffer + ReSTIR GI mode (multi-frame + debug lines).
        renderer.set_render_mode(SceneRenderMode::RtOnly);
        assert!(renderer.visbuffer_active());
        renderer.set_debug_lines(&[DebugLine {
            start: [-3.0, 0.1, 0.0],
            end: [3.0, 0.1, 0.0],
            color: [0.1, 0.9, 1.0, 1.0],
        }]);
        let rt_px = render_and_read(&mut renderer, 128, 128, 3);
        let stats = renderer.visbuffer_stats();
        assert_eq!(stats.instances, 4);
        assert!(stats.meshlets >= 4);
        assert!(stats.triangles > 50);
        assert_eq!(
            stats.hardware_ray_query,
            renderer.supports_hardware_ray_query()
        );

        let (rt_lit, _, rt_max) = luma_stats(&rt_px);
        assert!(
            rt_lit > 2000 && rt_max > 80,
            "RtOnly VisBuffer+ReSTIR mode produced insufficient lit pixels: count={rt_lit}, max={rt_max}"
        );

        // Verify distinct lit vs shadowed regions on the floor plane behind the center occluder.
        let eye_ref = Vec3::new(3.2, 4.6, 4.2);
        let vp_ref =
            glam::camera::rh::proj::directx::perspective(50.0_f32.to_radians(), 1.0, 0.1, 60.0)
                * glam::camera::rh::view::look_at_mat4(eye_ref, Vec3::new(0.4, 0.4, -0.4), Vec3::Y);
        let sample_world_luma = |world: Vec3| -> u8 {
            let clip = vp_ref * world.extend(1.0);
            let ndc = clip.truncate() / clip.w;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let px_x = (((ndc.x * 0.5 + 0.5) * 128.0).clamp(0.0, 127.0)) as usize;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let px_y = (((-ndc.y * 0.5 + 0.5) * 128.0).clamp(0.0, 127.0)) as usize;
            let off = (px_y * 128 + px_x) * 4;
            #[allow(clippy::cast_possible_truncation)]
            {
                ((u16::from(rt_px[off]) * 54
                    + u16::from(rt_px[off + 1]) * 183
                    + u16::from(rt_px[off + 2]) * 19)
                    >> 8) as u8
            }
        };
        let sunlit_luma = sample_world_luma(Vec3::new(-0.8, 0.0, 2.2));
        let shadow_luma = sample_world_luma(Vec3::new(0.85, 0.0, -1.05));
        assert!(
            sunlit_luma > shadow_luma.saturating_add(30),
            "expected sunlit floor ({sunlit_luma}) to be substantially brighter than ray-shadowed floor ({shadow_luma}) in RtOnly mode"
        );

        let mut bright_floor = 0usize;
        let mut shaded_floor = 0usize;
        for y in 16..118usize {
            for x in 10..118usize {
                let off = (y * 128 + x) * 4;
                let r = rt_px[off];
                let g = rt_px[off + 1];
                let b = rt_px[off + 2];
                let spread = r.max(g).max(b) - r.min(g).min(b);
                if spread <= 28 {
                    let avg = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
                    if avg >= 135 {
                        bright_floor += 1;
                    } else if (20..115).contains(&avg) {
                        shaded_floor += 1;
                    }
                }
            }
        }
        assert!(
            bright_floor > 250 && shaded_floor > 40,
            "expected distinct sunlit ({bright_floor}) and ray-shadowed ({shaded_floor}) floor pixels in RtOnly mode"
        );

        // Read back the raw 64-bit Rg32Uint visibility ID texture and confirm multi-instance
        // crate::visibility::decode round-trip directly on GPU-rasterized texels.
        {
            let ids_tex = renderer.visbuffer.as_ref().unwrap().ids_texture();
            let row_bytes = (128 * 8u32).div_ceil(256) * 256;
            let id_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("visbuffer ids readback"),
                size: u64::from(row_bytes) * 128,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                ids_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &id_buf,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(row_bytes),
                        rows_per_image: Some(128),
                    },
                },
                ids_tex.size(),
            );
            let sub = queue.submit([enc.finish()]);
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: sub,
                    timeout: None,
                })
                .unwrap();
            let slice = id_buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                })
                .unwrap();
            rx.recv().unwrap().unwrap();
            let raw = slice.get_mapped_range().unwrap();
            let mut seen_instances = std::collections::BTreeSet::new();
            let mut bg_count = 0usize;
            for y in 0..128usize {
                let row = y * row_bytes as usize;
                for x in 0..128usize {
                    let off = row + x * 8;
                    let lo = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
                    let hi = u32::from_le_bytes(raw[off + 4..off + 8].try_into().unwrap());
                    match crate::visibility::decode([lo, hi]) {
                        Some((inst_id, _, local_tri, _)) => {
                            assert!(local_tri < 255);
                            seen_instances.insert(inst_id);
                        }
                        None => bg_count += 1,
                    }
                }
            }
            drop(raw);
            id_buf.unmap();
            assert!(
                seen_instances.len() >= 4,
                "expected all 4 scene instances decoded from Rg32Uint visbuffer, got {seen_instances:?}"
            );
            assert!(
                bg_count > 100,
                "expected background clear sentinel pixels, got {bg_count}"
            );
        }

        // 4. Clean resize recovery (128x128 -> 192x96 -> 128x128) with zero panics.
        renderer.set_debug_lines(&[]);
        renderer.resize(&device, 192, 96);
        let resized_px = render_and_read(&mut renderer, 192, 96, 2);
        let (resized_lit, _, resized_max) = luma_stats(&resized_px);
        assert!(
            resized_lit > 2000 && resized_max > 80,
            "RtOnly resize 192x96 produced insufficient lit pixels: count={resized_lit}, max={resized_max}"
        );
        renderer.resize(&device, 128, 128);
        let recovered_px = render_and_read(&mut renderer, 128, 128, 2);
        let (rec_lit, _, rec_max) = luma_stats(&recovered_px);
        assert!(
            rec_lit > 2000 && rec_max > 80,
            "RtOnly resize recovery 128x128 produced insufficient lit pixels: count={rec_lit}, max={rec_max}"
        );
    }

    #[test]
    fn shadow_layer_dirty_culls_unaffected_point_faces_and_distant_lights() {
        let env = SceneEnvironment::default();
        let lights = [
            SceneLight {
                position: [0.0, 3.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 2.0,
                range: 8.0,
            },
            SceneLight {
                position: [0.0, 3.0, -25.0],
                color: [1.0, 1.0, 1.0],
                intensity: 2.0,
                range: 8.0,
            },
        ];
        // A small primitive moving along +X from light 0 at (3, 3, 0) -> (3.1, 3, 0)
        let moved = [(
            Vec3::new(3.0, 3.0, 0.0),
            Vec3::new(3.1, 3.0, 0.0),
            0.3,
            false,
        )];
        // Light 0 face 0 (+X) must be dirty; opposite face 1 (-X) and vertical faces (2, 3) are clean.
        assert!(shadow_layer_dirty(2, env, &lights, &moved));
        assert!(!shadow_layer_dirty(3, env, &lights, &moved));
        assert!(!shadow_layer_dirty(4, env, &lights, &moved));
        assert!(!shadow_layer_dirty(5, env, &lights, &moved));
        // Distant light 1 (at z=-25, range 8) has all 6 faces clean.
        for face in 0..6 {
            assert!(!shadow_layer_dirty(8 + face, env, &lights, &moved));
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn write_test_uv_sphere_glb(path: &Path, rings: usize, sectors: usize, radius: f32) {
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut normals: Vec<[f32; 3]> = Vec::new();
        for r in 0..=rings {
            let v = r as f32 / rings as f32;
            let phi = v * std::f32::consts::PI;
            let (sp, cp) = phi.sin_cos();
            for s in 0..=sectors {
                let u = s as f32 / sectors as f32;
                let theta = u * std::f32::consts::TAU;
                let (st, ct) = theta.sin_cos();
                let n = [sp * ct, cp, sp * st];
                positions.push([n[0] * radius, n[1] * radius, n[2] * radius]);
                normals.push(n);
            }
        }
        let mut indices: Vec<u32> = Vec::new();
        let row = (sectors + 1) as u32;
        for r in 0..rings as u32 {
            for s in 0..sectors as u32 {
                let a = r * row + s;
                let b = a + row;
                indices.extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
            }
        }

        let pos_bytes = bytemuck::cast_slice(&positions);
        let norm_bytes = bytemuck::cast_slice(&normals);
        let idx_bytes = bytemuck::cast_slice(&indices);

        let pos_off = 0usize;
        let norm_off = pos_bytes.len();
        let idx_off = norm_off + norm_bytes.len();
        let mut bin = Vec::with_capacity(idx_off + idx_bytes.len() + 4);
        bin.extend_from_slice(pos_bytes);
        bin.extend_from_slice(norm_bytes);
        bin.extend_from_slice(idx_bytes);
        while (bin.len() & 3) != 0 {
            bin.push(0);
        }

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "TestSphere", "mesh": 0 }],
            "materials": [{
                "name": "RedSphere",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.95, 0.08, 0.08, 1.0],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.4
                }
            }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0, "NORMAL": 1 },
                    "indices": 2,
                    "material": 0
                }]
            }],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_bytes.len(), "target": 34962 },
                { "buffer": 0, "byteOffset": norm_off, "byteLength": norm_bytes.len(), "target": 34962 },
                { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_bytes.len(), "target": 34963 }
            ],
            "accessors": [
                {
                    "bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3",
                    "min": [-radius, -radius, -radius], "max": [radius, radius, radius]
                },
                { "bufferView": 1, "componentType": 5126, "count": normals.len(), "type": "VEC3" },
                { "bufferView": 2, "componentType": 5125, "count": indices.len(), "type": "SCALAR" }
            ]
        })
        .to_string();
        let mut json_bytes = json.into_bytes();
        while (json_bytes.len() & 3) != 0 {
            json_bytes.push(b' ');
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        std::fs::write(path, glb).unwrap();
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    #[ignore = "requires compute and a GPU adapter"]
    fn scene_two_pass_hiz_occlusion_disocclusion_and_resize_gpu() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&device, &queue, format, 128, 128);
        assert!(renderer.occlusion_culling_enabled());

        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let glb_path = std::env::temp_dir().join(format!(
            "ferrix_hiz_sphere_{}_{}.glb",
            std::process::id(),
            nanos
        ));
        write_test_uv_sphere_glb(&glb_path, 16, 24, 0.8);
        let mesh_arc = std::sync::Arc::new(glb_path.clone());

        let sphere_obj = SceneObject {
            mesh: Some(mesh_arc),
            material: None,
            model: Mat4::from_translation(Vec3::new(0.0, 1.0, -3.0)),
            color: [0.95, 0.08, 0.08],
            roughness: 0.4,
            emissive: 0.85,
            shape: PrimitiveShape::Sphere,
            selected: false,
        };
        let wall_obj = SceneObject {
            mesh: None,
            material: None,
            model: Mat4::from_scale_rotation_translation(
                Vec3::new(5.0, 5.0, 0.2),
                glam::Quat::IDENTITY,
                Vec3::new(0.0, 1.0, 1.0),
            ),
            color: [0.1, 0.25, 0.9],
            roughness: 0.5,
            emissive: 0.45,
            shape: PrimitiveShape::Box,
            selected: false,
        };
        let occluded_scene = [wall_obj.clone(), sphere_obj.clone()];
        let open_scene = [sphere_obj];

        let env = SceneEnvironment {
            fog_color: [0.01, 0.01, 0.02],
            fog_density: 0.0,
            ambient_color: [0.25, 0.25, 0.25],
            sun_intensity: 0.0,
            show_grid: false,
            spotlight: None,
        };
        let eye = Vec3::new(0.0, 1.0, 5.0);

        let render_frame = |renderer: &mut SceneRenderer,
                            objs: &[SceneObject],
                            width: u32,
                            height: u32|
         -> ([u8; 4], SceneCullStats) {
            let target_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("hiz test target"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let aspect = width as f32 / height as f32;
            let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::new(0.0, 1.0, 0.0), Vec3::Y);
            let proj = glam::camera::rh::proj::directx::perspective(
                45.0_f32.to_radians(),
                aspect,
                0.5,
                40.0,
            );
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            renderer.encode(
                &mut encoder,
                &queue,
                &target_view,
                objs,
                &[],
                env,
                eye,
                proj * view,
            );
            let bytes_per_row = (width * 4).div_ceil(256) * 256;
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hiz test readback"),
                size: u64::from(bytes_per_row) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                target_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bytes_per_row),
                        rows_per_image: Some(height),
                    },
                },
                target_tex.size(),
            );
            queue.submit([encoder.finish()]);
            let slice = readback.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            rx.recv().unwrap().unwrap();
            let mapped = slice.get_mapped_range().unwrap();
            let cx = (width / 2) as usize;
            let cy = (height / 2) as usize;
            let off = cy * bytes_per_row as usize + cx * 4;
            let center = [
                mapped[off],
                mapped[off + 1],
                mapped[off + 2],
                mapped[off + 3],
            ];
            drop(mapped);
            readback.unmap();
            let stats = renderer.read_cull_stats();
            (center, stats)
        };

        // Wait for background GLB decode & meshlet DAG cook to complete.
        renderer.set_occlusion_culling(false);
        for _ in 0..200 {
            let _ = render_frame(&mut renderer, &occluded_scene, 128, 128);
            if !renderer.assets_pending() && renderer.active_meshlet_draws() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            renderer.active_meshlet_draws(),
            1,
            "expected multi-meshlet sphere GLB to schedule 1 indirect meshlet draw"
        );
        renderer.set_occlusion_culling(true);

        // Frame 0 (warmup): builds initial HZB from the opaque blue wall.
        let (px0, stats0) = render_frame(&mut renderer, &occluded_scene, 128, 128);
        assert!(
            px0[2] > px0[0] + 40,
            "Frame 0 center pixel should show blue occluder wall, got {px0:?}"
        );
        assert!(stats0.visible_pass1 > 0 && stats0.visible_pass2 == 0 && stats0.culled_hzb == 0);

        // Frame 1 (occluded): sphere behind wall must be 100% Hi-Z culled across both passes.
        let (px1, stats1) = render_frame(&mut renderer, &occluded_scene, 128, 128);
        assert!(
            px1[2] > px1[0] + 40,
            "Frame 1 center pixel should remain blue occluder wall, got {px1:?}"
        );
        assert_eq!(
            stats1.visible_pass1, 0,
            "occluded sphere should emit 0 Pass 1 clusters, got {stats1:?}"
        );
        assert_eq!(
            stats1.visible_pass2, 0,
            "occluded sphere should emit 0 Pass 2 clusters, got {stats1:?}"
        );
        assert!(
            stats1.culled_hzb > 0,
            "occluded sphere should record culled_hzb > 0, got {stats1:?}"
        );

        // Frame 2 (instant 1-frame disocclusion): remove wall in one single frame!
        // Pass 1 defers against Frame 1's HZB; Pass 2 re-tests against Frame 2's HZB and
        // renders the bright red sphere ON THE EXACT SAME FRAME (zero pop-in).
        let (px2, stats2) = render_frame(&mut renderer, &open_scene, 128, 128);
        assert!(
            stats2.visible_pass2 > 0,
            "newly disoccluded sphere must be recovered in Pass 2 on the same frame, got {stats2:?}"
        );
        assert_eq!(
            stats2.culled_hzb, 0,
            "disoccluded sphere should have 0 culled_hzb, got {stats2:?}"
        );
        assert!(
            px2[0] > 120 && px2[0] > px2[2] + 60,
            "Frame 2 center pixel must immediately render the red sphere (zero 1-frame pop-in), got {px2:?}"
        );

        // Frame 3 (steady-state visible): post-Pass-2 HZB refresh brings clusters back to Pass 1.
        let (px3, stats3) = render_frame(&mut renderer, &open_scene, 128, 128);
        assert!(
            stats3.visible_pass1 > 0 && stats3.visible_pass2 == 0 && stats3.culled_hzb == 0,
            "Frame 3 steady-state visible sphere should pass cleanly in Pass 1, got {stats3:?}"
        );
        assert!(
            px3[0] > 120 && px3[0] > px3[2] + 60,
            "Frame 3 center pixel should stay red, got {px3:?}"
        );

        // Odd-dimension resize (127x73) must rebuild power-of-two HZB cleanly and preserve occlusion.
        renderer.resize(&device, 127, 73);
        let _ = render_frame(&mut renderer, &occluded_scene, 127, 73);
        let (_, stats_odd) = render_frame(&mut renderer, &occluded_scene, 127, 73);
        assert!(
            stats_odd.culled_hzb > 0
                && stats_odd.visible_pass1 == 0
                && stats_odd.visible_pass2 == 0,
            "odd-dimension 127x73 resize must preserve Hi-Z occlusion culling, got {stats_odd:?}"
        );

        let _ = std::fs::remove_file(&glb_path);
    }
}
