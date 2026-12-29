use super::{Vertex, group, layout, texture_binding};
use ferrix_core::prelude::{Mat4, Vec3};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
};
use wgpu::{BindingResource, BindingType, Device, Queue, TextureFormat, util::DeviceExt};

/// Project-relative GLB persisted as ferrix.mesh. Only the resolved path reaches the renderer.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MeshAsset {
    pub file: PathBuf,
    #[serde(skip)]
    pub path: Arc<PathBuf>,
}
impl MeshAsset {
    #[must_use]
    pub fn new(root: &Path, file: PathBuf) -> Self {
        Self {
            path: Arc::new(root.join(&file)),
            file,
        }
    }
    pub fn resolve_world(world: &mut ferrix_core::World, scene: &Path) {
        let root = scene
            .parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new("."));
        for (_, asset) in world.query_mut::<Self>() {
            if asset.file.components().all(|c| {
                matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            }) {
                asset.path = Arc::new(root.join(&asset.file));
            }
        }
    }
}

/// Decoded per-primitive metadata extracted from a multi-node, multi-material `.glb` asset.
#[derive(Clone, Debug, PartialEq)]
pub struct GlbPartInfo {
    /// Node name from the glTF hierarchy (or `"node_<index>"` when unnamed).
    pub node_name: String,
    /// Zero-based glTF node index.
    pub node_index: usize,
    /// World-space accumulated transform from the glTF scene root to this node.
    pub world_transform: Mat4,
    /// Zero-based glTF material index (`None` for glTF default material).
    pub material_index: Option<usize>,
    /// Optional glTF material name.
    pub material_name: Option<String>,
    /// Vertex count of the decoded primitive.
    pub vertex_count: usize,
    /// Triangle index count of the decoded primitive.
    pub index_count: usize,
    /// `true` if glTF `TANGENT` attributes were authored; `false` when orthonormal tangents were synthesized.
    pub has_authored_tangents: bool,
    /// World-space orthonormal tangent frames (`[tx, ty, tz, handedness]`) per vertex.
    pub tangents: Vec<[f32; 4]>,
    /// `true` when `TEXCOORD_0` was authored on this primitive.
    pub has_uv0: bool,
    /// `true` when `TEXCOORD_1` was authored on this primitive.
    pub has_uv1: bool,
    /// Preserved secondary UV coordinates (`TEXCOORD_1`), empty if absent.
    pub uv1: Vec<[f32; 2]>,
    /// Skinned armature joint count on the owning node (`0` if unskinned).
    pub skin_joint_count: usize,
    /// Morph target names (preserves all 52+ ARKit/FACS channels).
    pub morph_target_names: Vec<String>,
}

/// Aggregated hierarchy, material, skin, UV, tangent, and morph summary for a `.glb` asset.
#[derive(Clone, Debug, PartialEq)]
pub struct GlbAssetSummary {
    /// Total nodes traversed across the glTF scene graph.
    pub node_count: usize,
    /// Number of distinct glTF materials referenced across all primitives.
    pub material_count: usize,
    /// Maximum armature joint count among all skinned nodes (`0` if static).
    pub max_skin_joint_count: usize,
    /// Ordered deduplicated list of all morph target names across all primitives.
    pub morph_target_names: Vec<String>,
    /// Per-primitive decoded hierarchy, tangent, UV0/UV1, skin, and morph metadata.
    pub parts: Vec<GlbPartInfo>,
}

struct DecodedPrimitive {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    has_authored_tangents: bool,
    tangents: Vec<[f32; 4]>,
    has_uv0: bool,
    has_uv1: bool,
    uv1: Vec<[f32; 2]>,
}

fn extract_target_names(extras: &gltf::json::Extras) -> Option<Vec<String>> {
    let raw = extras.as_deref()?;
    let mut value = serde_json::from_str::<serde_json::Value>(raw.get()).ok()?;
    let target_names = value.get_mut("targetNames")?.take();
    serde_json::from_value::<Vec<String>>(target_names).ok()
}

fn parse_glb_names(bytes: &[u8]) -> (Vec<Option<String>>, Vec<Option<String>>) {
    let json_slice = if bytes.len() >= 20 && &bytes[0..4] == b"glTF" {
        let chunk_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let chunk_type = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        if chunk_type == 0x4E4F_534A {
            bytes.get(20..20usize.saturating_add(chunk_len))
        } else {
            None
        }
    } else {
        Some(bytes)
    };
    let Some(slice) = json_slice else {
        return (Vec::new(), Vec::new());
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(slice) else {
        return (Vec::new(), Vec::new());
    };
    let extract = |key: &str| -> Vec<Option<String>> {
        val.get(key)
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        item.get("name")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    (extract("nodes"), extract("materials"))
}

fn primitive_morph_names(mesh: &gltf::Mesh<'_>, p: &gltf::Primitive<'_>) -> Vec<String> {
    let target_count = p.morph_targets().len();
    let mut names = extract_target_names(mesh.extras())
        .or_else(|| extract_target_names(p.extras()))
        .unwrap_or_default();
    if names.len() < target_count {
        for idx in names.len()..target_count {
            names.push(format!("morph_{idx}"));
        }
    } else if target_count > 0 && names.len() > target_count {
        names.truncate(target_count);
    }
    names
}

fn traverse_scene_nodes<'a>(gltf: &'a gltf::Gltf) -> Result<Vec<(gltf::Node<'a>, Mat4)>, String> {
    let scene = gltf
        .default_scene()
        .or_else(|| gltf.scenes().next())
        .ok_or("missing scene")?;
    let mut out = Vec::new();
    let mut visited = vec![false; gltf.nodes().len()];
    let roots: Vec<_> = scene.nodes().collect();
    let mut stack: Vec<(gltf::Node<'a>, Mat4)> = roots
        .into_iter()
        .rev()
        .map(|n| (n, Mat4::IDENTITY))
        .collect();
    while let Some((node, parent)) = stack.pop() {
        if std::mem::replace(&mut visited[node.index()], true) {
            return Err("repeated GLB node".into());
        }
        let model = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
        let children: Vec<_> = node.children().collect();
        for child in children.into_iter().rev() {
            stack.push((child, model));
        }
        out.push((node, model));
    }
    Ok(out)
}

/// Inspect a self-contained `.glb` byte buffer without allocating GPU resources.
///
/// Preserves full node hierarchy transforms, authored or synthesized orthonormal tangent frames,
/// `UV0`/`UV1` channels, skinned armature joint counts, and all 52+ ARKit/FACS morph target names.
///
/// # Errors
/// Returns an error if the GLB header, embedded binary buffer, scene graph, or primitive geometry
/// is invalid or empty.
pub fn inspect_glb_bytes(bytes: &[u8]) -> Result<GlbAssetSummary, String> {
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| e.to_string())?;
    let bin = gltf.blob.as_deref().ok_or("missing binary chunk")?;
    if gltf.buffers().any(|b| {
        b.length() > bin.len() || b.index() != 0 || !matches!(b.source(), gltf::buffer::Source::Bin)
    }) {
        return Err("expected embedded buffer".into());
    }

    let (node_names, material_names) = parse_glb_names(bytes);
    let nodes = traverse_scene_nodes(&gltf)?;
    let node_count = nodes.len();
    let mut parts = Vec::new();
    let mut distinct_materials: HashSet<Option<usize>> = HashSet::new();
    let mut max_skin_joint_count = 0usize;
    let mut morph_seen: HashSet<String> = HashSet::new();
    let mut all_morph_names = Vec::new();

    for (node, model) in nodes {
        let skin_joint_count = node.skin().map_or(0, |s| s.joints().count());
        max_skin_joint_count = max_skin_joint_count.max(skin_joint_count);
        let Some(mesh) = node.mesh() else { continue };
        let node_name = node_names
            .get(node.index())
            .and_then(Option::as_deref)
            .filter(|name| !name.trim().is_empty())
            .map_or_else(|| format!("node_{}", node.index()), str::to_owned);
        for p in mesh.primitives() {
            let decoded = decode_primitive(&p, bin, model)?;
            let mat = p.material();
            distinct_materials.insert(mat.index());
            let material_name = mat
                .index()
                .and_then(|idx| material_names.get(idx))
                .and_then(Option::clone);
            let morph_target_names = primitive_morph_names(&mesh, &p);
            for name in &morph_target_names {
                if morph_seen.insert(name.clone()) {
                    all_morph_names.push(name.clone());
                }
            }
            parts.push(GlbPartInfo {
                node_name: node_name.clone(),
                node_index: node.index(),
                world_transform: model,
                material_index: mat.index(),
                material_name,
                vertex_count: decoded.vertices.len(),
                index_count: decoded.indices.len(),
                has_authored_tangents: decoded.has_authored_tangents,
                tangents: decoded.tangents,
                has_uv0: decoded.has_uv0,
                has_uv1: decoded.has_uv1,
                uv1: decoded.uv1,
                skin_joint_count,
                morph_target_names,
            });
        }
    }
    if parts.is_empty() {
        return Err("empty scene".into());
    }
    Ok(GlbAssetSummary {
        node_count,
        material_count: distinct_materials.len(),
        max_skin_joint_count,
        morph_target_names: all_morph_names,
        parts,
    })
}

pub(super) struct Part {
    pub vertices: wgpu::Buffer,
    pub indices: wgpu::Buffer,
    pub count: u32,
    pub material: wgpu::BindGroup,
    pub meshlets: Option<super::meshlet_cull::MeshletPart>,
    pub vis_mesh: Option<super::visbuffer::CookedVisMesh>,
    #[allow(dead_code)]
    pub info: GlbPartInfo,
}
type Key = Arc<PathBuf>;
type Completed = (Key, Result<Vec<Part>, String>);
pub(super) struct Assets {
    pub layout: wgpu::BindGroupLayout,
    pub default: wgpu::BindGroup,
    pub pending: usize,
    models: HashMap<Key, Option<Vec<Part>>>,
    in_flight: HashSet<Key>,
    requests: mpsc::Sender<Key>,
    results: mpsc::Receiver<Completed>,
}
impl Assets {
    pub fn new(device: &Device, queue: &Queue) -> Self {
        let texture = texture_binding(false);
        let layout = layout(
            device,
            &[
                BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                texture,
                texture,
                texture,
                texture,
                BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            ],
        );
        let loader = Loader {
            device: device.clone(),
            queue: queue.clone(),
            layout: layout.clone(),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::Repeat,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: 8,
                ..Default::default()
            }),
        };
        let default = loader.material(&mut HashMap::new(), &[], [None; 4], [0.; 8]);
        let (requests, rx) = mpsc::channel::<Key>();
        let (tx, results) = mpsc::channel();
        let shared_rx = Arc::new(Mutex::new(rx));
        let workers = std::thread::available_parallelism()
            .map_or(4, std::num::NonZeroUsize::get)
            .clamp(2, 8);
        for _ in 0..workers {
            let worker_rx = Arc::clone(&shared_rx);
            let worker_tx = tx.clone();
            let worker_loader = loader.clone();
            std::thread::spawn(move || {
                loop {
                    let path = {
                        let Ok(guard) = worker_rx.lock() else {
                            break;
                        };
                        match guard.recv() {
                            Ok(path) => path,
                            Err(_) => break,
                        }
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker_loader.load(&path)
                    }))
                    .unwrap_or_else(|_| Err("invalid GLB data".into()));
                    if worker_tx.send((path, result)).is_err() {
                        break;
                    }
                }
            });
        }
        Self {
            layout,
            default,
            pending: 0,
            models: HashMap::new(),
            in_flight: HashSet::new(),
            requests,
            results,
        }
    }
    pub fn update(&mut self, objects: &[super::SceneObject]) -> bool {
        let mut changed = false;
        for (path, result) in self.results.try_iter() {
            self.in_flight.remove(&path);
            self.pending = self.pending.saturating_sub(1);
            match result {
                Ok(parts) => {
                    self.models.insert(path, Some(parts));
                    changed = true;
                }
                Err(e) => eprintln!("GLB {}: {e}", path.display()),
            }
        }
        for path in objects.iter().filter_map(|o| o.mesh.as_ref()) {
            if !self.models.contains_key(path) {
                self.models.insert(path.clone(), None);
                if self.in_flight.insert(path.clone()) && self.requests.send(path.clone()).is_ok() {
                    self.pending += 1;
                }
            }
        }
        changed
    }
    pub fn invalidate(&mut self, path: &Path) -> bool {
        let matching: Vec<Key> = self
            .models
            .keys()
            .filter(|key| key.as_path() == path)
            .cloned()
            .collect();
        if matching.is_empty() {
            return false;
        }
        // Keep the existing GPU parts visible until the background worker finishes reloading
        // so live edits swap cleanly in a single frame with zero pop-out flash.
        for key in matching {
            if self.in_flight.insert(key.clone()) && self.requests.send(key).is_ok() {
                self.pending += 1;
            }
        }
        true
    }
    pub fn progress(&self) -> (usize, usize) {
        let total = self.models.len();
        let loaded = total.saturating_sub(self.pending);
        (loaded, total)
    }
    pub fn get(&self, path: &Key) -> Option<&[Part]> {
        self.models.get(path)?.as_deref()
    }
}

#[derive(Clone)]
struct Loader {
    device: Device,
    queue: Queue,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}
fn buffer(device: &Device, usage: wgpu::BufferUsages, contents: &[u8]) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("GLB"),
        usage,
        contents,
    })
}
fn build_mip_chain_rgba8(image: &image::RgbaImage) -> (u32, Vec<u8>) {
    let mut w = image.width().max(1) as usize;
    let mut h = image.height().max(1) as usize;
    #[allow(clippy::cast_possible_truncation)]
    let mip_count = if w <= 1 && h <= 1 {
        1u32
    } else {
        w.max(h).ilog2() + 1
    };
    let mut data = Vec::with_capacity((w * h * 16) / 3 + 16);
    data.extend_from_slice(image.as_raw());
    let mut prev_start = 0usize;
    let mut prev_len = w * h * 4;
    for _ in 1..mip_count {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let next_start = data.len();
        data.resize(next_start + nw * nh * 4, 0);
        let (prev_all, next_slice) = data.split_at_mut(next_start);
        let cur = &prev_all[prev_start..prev_start + prev_len];
        let row_bytes = w * 4;
        for (y, dst_row) in next_slice.chunks_exact_mut(nw * 4).enumerate() {
            let sy0 = (y * 2).min(h - 1);
            let sy1 = (y * 2 + 1).min(h - 1);
            let r0 = &cur[sy0 * row_bytes..(sy0 + 1) * row_bytes];
            let r1 = &cur[sy1 * row_bytes..(sy1 + 1) * row_bytes];
            if nw * 2 == w {
                for (x, dst_px) in dst_row.chunks_exact_mut(4).enumerate() {
                    let s0 = x * 8;
                    let a0 = &r0[s0..s0 + 8];
                    let a1 = &r1[s0..s0 + 8];
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        dst_px[0] = ((u16::from(a0[0])
                            + u16::from(a0[4])
                            + u16::from(a1[0])
                            + u16::from(a1[4])
                            + 2)
                            >> 2) as u8;
                        dst_px[1] = ((u16::from(a0[1])
                            + u16::from(a0[5])
                            + u16::from(a1[1])
                            + u16::from(a1[5])
                            + 2)
                            >> 2) as u8;
                        dst_px[2] = ((u16::from(a0[2])
                            + u16::from(a0[6])
                            + u16::from(a1[2])
                            + u16::from(a1[6])
                            + 2)
                            >> 2) as u8;
                        dst_px[3] = ((u16::from(a0[3])
                            + u16::from(a0[7])
                            + u16::from(a1[3])
                            + u16::from(a1[7])
                            + 2)
                            >> 2) as u8;
                    }
                }
            } else {
                for (x, dst_px) in dst_row.chunks_exact_mut(4).enumerate() {
                    let sx0 = (x * 2).min(w - 1) * 4;
                    let sx1 = (x * 2 + 1).min(w - 1) * 4;
                    for c in 0..4 {
                        let sum = u16::from(r0[sx0 + c])
                            + u16::from(r0[sx1 + c])
                            + u16::from(r1[sx0 + c])
                            + u16::from(r1[sx1 + c]);
                        #[allow(clippy::cast_possible_truncation)]
                        {
                            dst_px[c] = ((sum + 2) >> 2) as u8;
                        }
                    }
                }
            }
        }
        prev_start = next_start;
        prev_len = nw * nh * 4;
        w = nw;
        h = nh;
    }
    (mip_count, data)
}

impl Loader {
    fn texture(&self, image: &image::RgbaImage, srgb: bool) -> wgpu::TextureView {
        let (mip_level_count, mip_bytes) = build_mip_chain_rgba8(image);
        self.device
            .create_texture_with_data(
                &self.queue,
                &wgpu::TextureDescriptor {
                    label: Some("GLB texture"),
                    size: wgpu::Extent3d {
                        width: image.width(),
                        height: image.height(),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count,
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
                wgpu::util::TextureDataOrder::LayerMajor,
                &mip_bytes,
            )
            .create_view(&wgpu::TextureViewDescriptor::default())
    }
    fn material(
        &self,
        cache: &mut HashMap<(Option<usize>, bool, bool), wgpu::TextureView>,
        images: &[image::RgbaImage],
        maps: [Option<usize>; 4],
        params: [f32; 8],
    ) -> wgpu::BindGroup {
        let white = image::RgbaImage::from_pixel(1, 1, image::Rgba([255; 4]));
        let flat = image::RgbaImage::from_pixel(1, 1, image::Rgba([128, 128, 255, 255]));
        let views: [_; 4] = std::array::from_fn(|i| {
            // Packed ORM commonly references a single image twice.
            cache
                .entry((maps[i], i == 0, i == 1 && maps[i].is_none()))
                .or_insert_with(|| {
                    self.texture(
                        maps[i].map_or(if i == 1 { &flat } else { &white }, |j| &images[j]),
                        i == 0,
                    )
                })
                .clone()
        });
        let factors = buffer(
            &self.device,
            wgpu::BufferUsages::UNIFORM,
            bytemuck::bytes_of(&params),
        );
        group(
            &self.device,
            &self.layout,
            &[
                BindingResource::Sampler(&self.sampler),
                BindingResource::TextureView(&views[0]),
                BindingResource::TextureView(&views[1]),
                BindingResource::TextureView(&views[2]),
                BindingResource::TextureView(&views[3]),
                factors.as_entire_binding(),
            ],
        )
    }
    #[allow(clippy::too_many_lines)]
    fn load(&self, path: &Path) -> Result<Vec<Part>, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let gltf = gltf::Gltf::from_slice(&bytes).map_err(|e| e.to_string())?;
        let bin = gltf.blob.as_deref().ok_or("missing binary chunk")?;
        if gltf.buffers().any(|b| {
            b.length() > bin.len()
                || b.index() != 0
                || !matches!(b.source(), gltf::buffer::Source::Bin)
        }) {
            return Err("expected embedded buffer".into());
        }
        let mut images = Vec::new();
        for image in gltf.images() {
            let gltf::image::Source::View { view, .. } = image.source() else {
                return Err("embed textures in GLB".into());
            };
            let data = bin
                .get(view.offset()..view.offset().saturating_add(view.length()))
                .ok_or("invalid image range")?;
            let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
                .with_guessed_format()
                .map_err(|e| e.to_string())?;
            let mut limits = image::Limits::default();
            let max = self.device.limits().max_texture_dimension_2d;
            limits.max_image_width = Some(max);
            limits.max_image_height = Some(max);
            reader.limits(limits);
            images.push(reader.decode().map_err(|e| e.to_string())?.into_rgba8());
        }
        let mut materials = HashMap::new();
        let mut textures = HashMap::new();
        let mut parts = Vec::new();
        let (node_names, material_names) = parse_glb_names(&bytes);
        let nodes = traverse_scene_nodes(&gltf)?;
        for (node, model) in nodes {
            let skin_joint_count = node.skin().map_or(0, |s| s.joints().count());
            let Some(mesh) = node.mesh() else { continue };
            let node_name = node_names
                .get(node.index())
                .and_then(Option::as_deref)
                .filter(|name| !name.trim().is_empty())
                .map_or_else(|| format!("node_{}", node.index()), str::to_owned);
            for p in mesh.primitives() {
                let decoded = decode_primitive(&p, bin, model)?;
                let mat = p.material();
                let material_name = mat
                    .index()
                    .and_then(|idx| material_names.get(idx))
                    .and_then(Option::clone);
                let material = materials.entry(mat.index()).or_insert_with(|| {
                    let pbr = mat.pbr_metallic_roughness();
                    let [r, g, b, _] = pbr.base_color_factor();
                    let enabled_w = if mat.alpha_mode() == gltf::material::AlphaMode::Mask {
                        1.0 + mat.alpha_cutoff().unwrap_or(0.5).clamp(0.05, 0.98)
                    } else {
                        1.0
                    };
                    self.material(
                        &mut textures,
                        &images,
                        [
                            pbr.base_color_texture()
                                .map(|t| t.texture().source().index()),
                            mat.normal_texture().map(|t| t.texture().source().index()),
                            pbr.metallic_roughness_texture()
                                .map(|t| t.texture().source().index()),
                            mat.occlusion_texture()
                                .map(|t| t.texture().source().index()),
                        ],
                        [
                            r,
                            g,
                            b,
                            enabled_w,
                            pbr.roughness_factor(),
                            pbr.metallic_factor(),
                            mat.normal_texture().map_or(0., |t| t.scale()),
                            mat.occlusion_texture().map_or(0., |t| t.strength()),
                        ],
                    )
                });
                let pbr_vis = mat.pbr_metallic_roughness();
                let [vis_r, vis_g, vis_b, _] = pbr_vis.base_color_factor();
                let positions: Vec<[f32; 3]> =
                    decoded.vertices.iter().map(|v| v.position).collect();
                // Disconnected thin foliage (double-sided grass blades & alpha-masked boughs/ferns)
                // pops visually when simplified across LOD levels; skip METIS/DAG simplification
                // completely with `full_detail` and share one cooked result across both render paths.
                let allow_lod =
                    !mat.double_sided() && mat.alpha_mode() != gltf::material::AlphaMode::Mask;
                let cooked = if allow_lod && decoded.indices.len() >= 192 {
                    crate::geometry::cook(&positions, &decoded.indices).ok()
                } else {
                    crate::geometry::full_detail(&positions, &decoded.indices).ok()
                };
                let vis_mesh = cooked.as_ref().and_then(|c| {
                    super::visbuffer::CookedVisMesh::from_cooked(
                        &decoded.vertices,
                        c,
                        [vis_r, vis_g, vis_b],
                        pbr_vis.roughness_factor(),
                        pbr_vis.metallic_factor(),
                    )
                });
                let meshlets = cooked.as_ref().and_then(|c| {
                    super::meshlet_cull::MeshletPart::from_cooked(
                        &self.device,
                        c,
                        decoded.indices.len(),
                        allow_lod,
                    )
                });
                let count = u32::try_from(decoded.indices.len()).map_err(|e| e.to_string())?;
                let morph_target_names = primitive_morph_names(&mesh, &p);
                let info = GlbPartInfo {
                    node_name: node_name.clone(),
                    node_index: node.index(),
                    world_transform: model,
                    material_index: mat.index(),
                    material_name,
                    vertex_count: decoded.vertices.len(),
                    index_count: decoded.indices.len(),
                    has_authored_tangents: decoded.has_authored_tangents,
                    tangents: decoded.tangents,
                    has_uv0: decoded.has_uv0,
                    has_uv1: decoded.has_uv1,
                    uv1: decoded.uv1,
                    skin_joint_count,
                    morph_target_names,
                };
                parts.push(Part {
                    vertices: buffer(
                        &self.device,
                        wgpu::BufferUsages::VERTEX,
                        bytemuck::cast_slice(&decoded.vertices),
                    ),
                    indices: buffer(
                        &self.device,
                        wgpu::BufferUsages::INDEX,
                        bytemuck::cast_slice(&decoded.indices),
                    ),
                    count,
                    material: material.clone(),
                    meshlets,
                    vis_mesh,
                    info,
                });
            }
        }
        if parts.is_empty() {
            return Err("empty scene".into());
        }
        Ok(parts)
    }
}

fn fallback_tangent_for_normal(normal: Vec3) -> [f32; 4] {
    let n = if normal.length_squared() > 1e-8 {
        normal.normalize()
    } else {
        Vec3::Y
    };
    let axis = if n.y.abs() < 0.99 { Vec3::Y } else { Vec3::X };
    let t = axis.cross(n).normalize();
    [t.x, t.y, t.z, 1.0]
}

fn synthesize_tangents(vertices: &[Vertex], indices: &[u32]) -> Vec<[f32; 4]> {
    let mut tan1 = vec![Vec3::ZERO; vertices.len()];
    let mut tan2 = vec![Vec3::ZERO; vertices.len()];
    for tri in indices.chunks_exact(3) {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        let p0 = Vec3::from(vertices[i0].position);
        let p1 = Vec3::from(vertices[i1].position);
        let p2 = Vec3::from(vertices[i2].position);
        let uv0 = vertices[i0].uv;
        let uv1 = vertices[i1].uv;
        let uv2 = vertices[i2].uv;
        let e1 = p1 - p0;
        let e2 = p2 - p0;
        let du1 = uv1[0] - uv0[0];
        let dv1 = uv1[1] - uv0[1];
        let du2 = uv2[0] - uv0[0];
        let dv2 = uv2[1] - uv0[1];
        let det = du1 * dv2 - du2 * dv1;
        if det.abs() > 1e-8 {
            let inv = 1.0 / det;
            let sdir = (e1 * dv2 - e2 * dv1) * inv;
            let tdir = (e2 * du1 - e1 * du2) * inv;
            for idx in [i0, i1, i2] {
                tan1[idx] += sdir;
                tan2[idx] += tdir;
            }
        }
    }
    vertices
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let n = Vec3::from(v.normal).normalize_or_zero();
            if n.length_squared() <= 1e-8 {
                return [1.0, 0.0, 0.0, 1.0];
            }
            let t = tan1[i];
            let ortho = t - n * n.dot(t);
            if ortho.length_squared() > 1e-8 {
                let ortho_n = ortho.normalize();
                let handedness = if n.cross(ortho_n).dot(tan2[i]) < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                [ortho_n.x, ortho_n.y, ortho_n.z, handedness]
            } else {
                fallback_tangent_for_normal(n)
            }
        })
        .collect()
}

#[allow(clippy::too_many_lines)]
fn decode_primitive(
    p: &gltf::Primitive<'_>,
    bin: &[u8],
    model: Mat4,
) -> Result<DecodedPrimitive, String> {
    let reader = p.reader(|_| Some(bin));
    let mut vertices: Vec<_> = reader
        .read_positions()
        .ok_or("missing positions")?
        .map(|pos| Vertex {
            position: model.transform_point3(Vec3::from(pos)).to_array(),
            normal: [0.; 3],
            uv: [0.; 2],
        })
        .collect();
    let count = u32::try_from(vertices.len()).map_err(|e| e.to_string())?;
    let raw: Vec<u32> = reader
        .read_indices()
        .map_or_else(|| (0..count).collect(), |it| it.into_u32().collect());
    if raw.len() < 3 || raw.iter().any(|&i| i >= count) {
        return Err("invalid triangle indices".into());
    }
    let mut indices = match p.mode() {
        gltf::mesh::Mode::Triangles if raw.len().is_multiple_of(3) => raw,
        gltf::mesh::Mode::TriangleStrip => raw
            .windows(3)
            .enumerate()
            .flat_map(|(i, t)| [t[i % 2], t[1 - i % 2], t[2]])
            .collect(),
        gltf::mesh::Mode::TriangleFan => raw[1..]
            .windows(2)
            .flat_map(|t| [raw[0], t[0], t[1]])
            .collect(),
        _ => return Err("expected triangles".into()),
    };
    let flipped = model.determinant() < 0.;
    if flipped {
        for tri in indices.chunks_exact_mut(3) {
            tri.swap(1, 2);
        }
    }
    if let Some(normals) = reader.read_normals() {
        let matrix = model.inverse().transpose();
        for (v, n) in vertices.iter_mut().zip(normals) {
            v.normal = matrix
                .transform_vector3(n.into())
                .normalize_or_zero()
                .to_array();
        }
    } else {
        for tri in indices.chunks_exact(3) {
            let pos = |i: u32| Vec3::from(vertices[i as usize].position);
            let normal = (pos(tri[1]) - pos(tri[0])).cross(pos(tri[2]) - pos(tri[0]));
            for &i in tri {
                let v = &mut vertices[i as usize];
                v.normal = (Vec3::from(v.normal) + normal).to_array();
            }
        }
        for v in &mut vertices {
            v.normal = Vec3::from(v.normal).normalize_or_zero().to_array();
        }
    }
    let mut has_uv0 = false;
    if let Some(uv) = reader.read_tex_coords(0) {
        has_uv0 = true;
        for (v, t) in vertices.iter_mut().zip(uv.into_f32()) {
            v.uv = t;
        }
    }
    let (has_uv1, uv1) = if let Some(tc1) = reader.read_tex_coords(1) {
        (true, tc1.into_f32().collect())
    } else {
        (false, Vec::new())
    };
    let (has_authored_tangents, tangents) = if let Some(authored) = reader.read_tangents() {
        let sign = if flipped { -1.0 } else { 1.0 };
        let parsed: Vec<[f32; 4]> = vertices
            .iter()
            .zip(authored)
            .map(|(v, [tx, ty, tz, w])| {
                let n = Vec3::from(v.normal).normalize_or_zero();
                let world_t = model.transform_vector3(Vec3::new(tx, ty, tz));
                let ortho = world_t - n * n.dot(world_t);
                if ortho.length_squared() > 1e-8 {
                    let t = ortho.normalize();
                    let hand = if w < 0.0 { -sign } else { sign };
                    [t.x, t.y, t.z, hand]
                } else {
                    fallback_tangent_for_normal(n)
                }
            })
            .collect();
        if parsed.len() == vertices.len() {
            (true, parsed)
        } else {
            (false, synthesize_tangents(&vertices, &indices))
        }
    } else {
        (false, synthesize_tangents(&vertices, &indices))
    };

    Ok(DecodedPrimitive {
        vertices,
        indices,
        has_authored_tangents,
        tangents,
        has_uv0,
        has_uv1,
        uv1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_glb(json_str: &str, bin_data: &[u8]) -> Vec<u8> {
        let mut json_bytes = json_str.as_bytes().to_vec();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let mut bin_bytes = bin_data.to_vec();
        while !bin_bytes.len().is_multiple_of(4) {
            bin_bytes.push(0);
        }
        #[allow(clippy::cast_possible_truncation)]
        let total_len = (12 + 8 + json_bytes.len() + 8 + bin_bytes.len()) as u32;
        #[allow(clippy::cast_possible_truncation)]
        let json_len = json_bytes.len() as u32;
        #[allow(clippy::cast_possible_truncation)]
        let bin_len = bin_bytes.len() as u32;

        let mut out = Vec::with_capacity(total_len as usize);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&json_len.to_le_bytes());
        out.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes()); // JSON
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&bin_len.to_le_bytes());
        out.extend_from_slice(&0x004E_4942_u32.to_le_bytes()); // BIN\0
        out.extend_from_slice(&bin_bytes);
        out
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn inspect_glb_bytes_preserves_hierarchy_tangents_uv1_skin_and_52_facs_morphs() {
        // Build a valid binary chunk:
        // 0: 3 positions (3 * 12 = 36 bytes)
        // 1: 3 normals (3 * 12 = 36 bytes)
        // 2: 3 uv0 (3 * 8 = 24 bytes)
        // 3: 3 uv1 (3 * 8 = 24 bytes)
        // 4: 3 tangents (3 * 16 = 48 bytes)
        // 5: 3 u16 indices (6 bytes, padded to 8)
        // 6: 3 morph position deltas (3 * 12 = 36 bytes)
        let mut bin = Vec::new();
        let push_f32s = |buf: &mut Vec<u8>, vals: &[f32]| -> (usize, usize) {
            let off = buf.len();
            for v in vals {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            (off, buf.len() - off)
        };
        let (pos_off, pos_len) =
            push_f32s(&mut bin, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let (nrm_off, nrm_len) =
            push_f32s(&mut bin, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        let (uv0_off, uv0_len) = push_f32s(&mut bin, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        let (uv1_off, uv1_len) = push_f32s(&mut bin, &[0.25, 0.25, 0.75, 0.25, 0.25, 0.75]);
        let (tan_off, tan_len) = push_f32s(
            &mut bin,
            &[1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0],
        );
        let idx_off = bin.len();
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let (morph_off, morph_len) =
            push_f32s(&mut bin, &[0.0, 0.01, 0.0, 0.0, 0.01, 0.0, 0.0, 0.01, 0.0]);

        let facs_names: Vec<String> = (0..52).map(|i| format!("arkit_channel_{i:02}")).collect();
        let targets: Vec<serde_json::Value> = (0..52)
            .map(|_| serde_json::json!({ "POSITION": 6 }))
            .collect();

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [
                {
                    "name": "RigRoot",
                    "translation": [2.0, 3.0, -4.0],
                    "children": [1, 2, 3, 4]
                },
                {
                    "name": "HeadMesh",
                    "translation": [0.0, 1.5, 0.0],
                    "mesh": 0,
                    "skin": 0
                },
                {
                    "name": "PropSynthesizedTangent",
                    "translation": [-1.0, 0.0, 2.0],
                    "mesh": 1
                },
                { "name": "Joint_Root" },
                { "name": "Joint_Head" }
            ],
            "skins": [
                { "joints": [3, 4] }
            ],
            "materials": [
                { "name": "SkinMat" },
                { "name": "PropMat" }
            ],
            "meshes": [
                {
                    "name": "Head",
                    "extras": { "targetNames": facs_names },
                    "primitives": [{
                        "attributes": {
                            "POSITION": 0,
                            "NORMAL": 1,
                            "TEXCOORD_0": 2,
                            "TEXCOORD_1": 3,
                            "TANGENT": 4
                        },
                        "indices": 5,
                        "material": 0,
                        "targets": targets
                    }]
                },
                {
                    "name": "Prop",
                    "primitives": [{
                        "attributes": {
                            "POSITION": 0,
                            "NORMAL": 1,
                            "TEXCOORD_0": 2
                        },
                        "indices": 5,
                        "material": 1
                    }]
                }
            ],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len },
                { "buffer": 0, "byteOffset": nrm_off, "byteLength": nrm_len },
                { "buffer": 0, "byteOffset": uv0_off, "byteLength": uv0_len },
                { "buffer": 0, "byteOffset": uv1_off, "byteLength": uv1_len },
                { "buffer": 0, "byteOffset": tan_off, "byteLength": tan_len },
                { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_len },
                { "buffer": 0, "byteOffset": morph_off, "byteLength": morph_len }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0] },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2" },
                { "bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC2" },
                { "bufferView": 4, "componentType": 5126, "count": 3, "type": "VEC4" },
                { "bufferView": 5, "componentType": 5123, "count": 3, "type": "SCALAR" },
                { "bufferView": 6, "componentType": 5126, "count": 3, "type": "VEC3" }
            ]
        });

        let glb = pack_glb(&json.to_string(), &bin);
        let summary = inspect_glb_bytes(&glb).expect("valid multi-node GLB");
        assert_eq!(summary.node_count, 5);
        assert_eq!(summary.material_count, 2);
        assert_eq!(summary.max_skin_joint_count, 2);
        assert_eq!(summary.morph_target_names.len(), 52);
        assert_eq!(summary.morph_target_names[0], "arkit_channel_00");
        assert_eq!(summary.morph_target_names[51], "arkit_channel_51");
        assert_eq!(summary.parts.len(), 2);

        let head = &summary.parts[0];
        assert_eq!(head.node_name, "HeadMesh");
        assert_eq!(head.material_index, Some(0));
        assert_eq!(head.material_name.as_deref(), Some("SkinMat"));
        assert!(
            (head.world_transform.w_axis.truncate() - Vec3::new(2.0, 4.5, -4.0)).length() < 1e-5
        );
        assert!(head.has_authored_tangents);
        assert_eq!(head.tangents.len(), 3);
        assert!((head.tangents[0][0] - 1.0).abs() < 1e-5);
        assert!(head.has_uv0);
        assert!(head.has_uv1);
        assert_eq!(head.uv1, vec![[0.25, 0.25], [0.75, 0.25], [0.25, 0.75]]);
        assert_eq!(head.skin_joint_count, 2);
        assert_eq!(head.morph_target_names.len(), 52);

        let prop = &summary.parts[1];
        assert_eq!(prop.node_name, "PropSynthesizedTangent");
        assert_eq!(prop.material_index, Some(1));
        assert_eq!(prop.material_name.as_deref(), Some("PropMat"));
        assert!(
            (prop.world_transform.w_axis.truncate() - Vec3::new(1.0, 3.0, -2.0)).length() < 1e-5
        );
        assert!(!prop.has_authored_tangents);
        assert_eq!(prop.tangents.len(), 3);
        // Synthesized tangent must be unit-length and perpendicular to normal (0, 0, 1).
        for t in &prop.tangents {
            let v = Vec3::new(t[0], t[1], t[2]);
            assert!((v.length() - 1.0).abs() < 1e-4, "tangent={t:?}");
            assert!(v.dot(Vec3::Z).abs() < 1e-4, "tangent={t:?}");
            assert!((t[3].abs() - 1.0).abs() < 1e-5);
        }
        assert!(prop.has_uv0);
        assert!(!prop.has_uv1);
        assert_eq!(prop.uv1.len(), 0);
        assert_eq!(prop.skin_joint_count, 0);
        assert_eq!(prop.morph_target_names.len(), 0);
    }

    #[test]
    fn inspect_glb_bytes_reads_real_character_asset() {
        let courier = include_bytes!("../../../../examples/cube/assets/courier.glb");
        let summary = inspect_glb_bytes(courier).expect("courier.glb inspects cleanly");
        assert!(summary.node_count >= 1);
        assert_ne!(summary.parts.len(), 0);
        assert!(summary.max_skin_joint_count > 0);
        assert_ne!(summary.morph_target_names.len(), 0);
    }
}
