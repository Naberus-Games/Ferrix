//! Multi-primitive PBR-lit scene renderer with dynamic point lights and fog.
mod assets;
mod meshlet_cull;
mod shadows;
use crate::{DEPTH, FRAME_SLOTS, MAX_SCENE_ENTITIES, SAMPLES};
pub use assets::{GlbAssetSummary, GlbPartInfo, MeshAsset, inspect_glb_bytes};
use bytemuck::{Pod, Zeroable};
use ferrix_core::prelude::{Mat4, Vec3};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::SystemTime,
};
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
        let attachment = |label, format| {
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
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        Self {
            color: attachment("Scene MSAA color", format),
            depth: attachment("Scene depth", DEPTH),
        }
    }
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
    debug_line_pipeline: wgpu::RenderPipeline,
    debug_line_buffers: [Option<wgpu::Buffer>; FRAME_SLOTS],
    debug_line_capacities: [usize; FRAME_SLOTS],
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
            multisample: wgpu::MultisampleState {
                count: SAMPLES,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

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

        let meshlet_cull = meshlet_cull::SceneMeshletCuller::new(device);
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
            debug_line_pipeline,
            debug_line_buffers: [None, None, None],
            debug_line_capacities: [0; FRAME_SLOTS],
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
            targets: Targets::new(device, format, width, height),
            viewport_height: height.max(1),
            meshlet_pixel_error: 1.0,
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

    /// Resize MSAA color and depth targets when the viewport dimensions change.
    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.targets = Targets::new(device, self.format, width, height);
            self.viewport_height = height;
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
        let changed = self.assets.update(objects)
            || self.shadows.casters.len() != objects.len()
            || self.shadows.casters.iter().zip(objects).any(|(old, new)| {
                old.model != new.model
                    || old.shape != new.shape
                    || old.mesh != new.mesh
                    || (old.emissive > 0.) != (new.emissive > 0.)
            });
        if changed {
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
            if *matrix == Mat4::ZERO || (!changed && *matrix == self.shadows.previous[i]) {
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
                Some(i),
            );
        }
        self.shadows.previous = matrices;

        // GPU-driven meshlet DAG LOD + frustum culling for multi-meshlet GLB / terrain parts.
        #[allow(clippy::cast_precision_loss)]
        let proj_scale = self.viewport_height as f32 / (2.0 * (30.0_f32.to_radians()).tan());
        self.meshlet_cull.encode(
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
            }
            if let Some(buf) = &self.debug_line_buffers[slot] {
                queue.write_buffer(buf, 0, bytemuck::cast_slice(&self.debug_line_vertices));
            }
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Ferrix lit scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.targets.color,
                depth_slice: None,
                resolve_target: Some(target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: self.color_store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.targets.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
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

        let mut draw_idx = 0usize;
        if env.show_grid {
            let range = self.meshes[4];
            pass.set_bind_group(1, &self.object_groups[slot], &[0]);
            pass.draw_indexed(
                range.index_start..range.index_start + range.index_count,
                0,
                0..1,
            );
            draw_idx += 1;
        }
        self.draw(&mut pass, objects, slot, draw_idx, None);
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

    #[allow(clippy::cast_possible_truncation)]
    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        objects: &[SceneObject],
        slot: usize,
        start: usize,
        shadow: Option<usize>,
    ) {
        let instance = shadow.unwrap_or(0) as u32;
        let mut primitive = false;
        let mut active_pipeline: *const wgpu::RenderPipeline = &raw const self.pipeline;
        for (idx, obj) in objects.iter().enumerate() {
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
            if let Some(parts) = obj.mesh.as_ref().and_then(|key| self.assets.get(key)) {
                primitive = false;
                for (part_idx, part) in parts.iter().enumerate() {
                    if shadow.is_none() {
                        let mat_group = if has_custom_mat {
                            override_group.unwrap_or(&self.assets.default)
                        } else {
                            &part.material
                        };
                        pass.set_bind_group(2, mat_group, &[]);
                    }
                    pass.set_vertex_buffer(0, part.vertices.slice(..));
                    let indirect_arg = if shadow.is_none() {
                        self.meshlet_cull.indirect_slot(idx, part_idx)
                    } else {
                        None
                    };
                    if let Some(arg_offset) = indirect_arg {
                        pass.set_index_buffer(
                            self.meshlet_cull.visible_indices_buffer().slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        pass.draw_indexed_indirect(
                            self.meshlet_cull.draw_args_buffer(),
                            arg_offset,
                        );
                    } else {
                        pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..part.count, 0, instance..instance + 1);
                    }
                }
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
}
