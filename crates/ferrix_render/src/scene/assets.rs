use super::{Vertex, group, layout, texture_binding};
use ferrix_core::prelude::{Mat4, Vec3};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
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

pub(super) struct Part {
    pub vertices: wgpu::Buffer,
    pub indices: wgpu::Buffer,
    pub count: u32,
    pub material: wgpu::BindGroup,
    pub meshlets: Option<super::meshlet_cull::MeshletPart>,
}
type Key = Arc<PathBuf>;
type Completed = (Key, Result<Vec<Part>, String>);
pub(super) struct Assets {
    pub layout: wgpu::BindGroupLayout,
    pub default: wgpu::BindGroup,
    pub pending: usize,
    models: HashMap<Key, Option<Vec<Part>>>,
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
                ..Default::default()
            }),
        };
        let default = loader.material(&mut HashMap::new(), &[], [None; 4], [0.; 8]);
        let (requests, rx) = mpsc::channel::<Key>();
        let (tx, results) = mpsc::channel();
        std::thread::spawn(move || {
            for path in rx {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loader.load(&path)))
                        .unwrap_or_else(|_| Err("invalid GLB data".into()));
                if tx.send((path, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            layout,
            default,
            pending: 0,
            models: HashMap::new(),
            requests,
            results,
        }
    }
    pub fn update(&mut self, objects: &[super::SceneObject]) -> bool {
        let mut changed = false;
        for (path, result) in self.results.try_iter() {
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
                if self.requests.send(path.clone()).is_ok() {
                    self.pending += 1;
                }
            }
        }
        changed
    }
    pub fn invalidate(&mut self, path: &Path) -> bool {
        let mut removed = false;
        self.models.retain(|key, _| {
            if key.as_path() == path {
                removed = true;
                false
            } else {
                true
            }
        });
        removed
    }
    pub fn get(&self, path: &Key) -> Option<&[Part]> {
        self.models.get(path)?.as_deref()
    }
}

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
impl Loader {
    fn texture(&self, image: &image::RgbaImage, srgb: bool) -> wgpu::TextureView {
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
                image.as_raw(),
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
        let scene = gltf
            .default_scene()
            .or_else(|| gltf.scenes().next())
            .ok_or("missing scene")?;
        let mut stack: Vec<_> = scene.nodes().map(|n| (n, Mat4::IDENTITY)).collect();
        let mut visited = vec![false; gltf.nodes().len()];
        while let Some((node, parent)) = stack.pop() {
            if std::mem::replace(&mut visited[node.index()], true) {
                return Err("repeated GLB node".into());
            }
            let model = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
            stack.extend(node.children().map(|n| (n, model)));
            let Some(mesh) = node.mesh() else { continue };
            for p in mesh.primitives() {
                let (vertices, indices) = geometry(&p, bin, model)?;
                let mat = p.material();
                let material = materials.entry(mat.index()).or_insert_with(|| {
                    let pbr = mat.pbr_metallic_roughness();
                    let [r, g, b, _] = pbr.base_color_factor();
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
                            1.,
                            pbr.roughness_factor(),
                            pbr.metallic_factor(),
                            mat.normal_texture().map_or(0., |t| t.scale()),
                            mat.occlusion_texture().map_or(0., |t| t.strength()),
                        ],
                    )
                });
                let positions: Vec<[f32; 3]> = vertices.iter().map(|v| v.position).collect();
                let meshlets =
                    super::meshlet_cull::MeshletPart::cook(&self.device, &positions, &indices);
                parts.push(Part {
                    vertices: buffer(
                        &self.device,
                        wgpu::BufferUsages::VERTEX,
                        bytemuck::cast_slice(&vertices),
                    ),
                    indices: buffer(
                        &self.device,
                        wgpu::BufferUsages::INDEX,
                        bytemuck::cast_slice(&indices),
                    ),
                    count: u32::try_from(indices.len()).map_err(|e| e.to_string())?,
                    material: material.clone(),
                    meshlets,
                });
            }
        }
        if parts.is_empty() {
            return Err("empty scene".into());
        }
        Ok(parts)
    }
}

fn geometry(
    p: &gltf::Primitive<'_>,
    bin: &[u8],
    model: Mat4,
) -> Result<(Vec<Vertex>, Vec<u32>), String> {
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
    if model.determinant() < 0. {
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
    if let Some(uv) = reader.read_tex_coords(0) {
        for (v, t) in vertices.iter_mut().zip(uv.into_f32()) {
            v.uv = t;
        }
    }
    Ok((vertices, indices))
}
