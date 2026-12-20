//! Hardware rasterization of cooked meshlets followed by a full-screen material resolve.
use crate::{DEPTH, camera, geometry};
use glam::Mat4;
use wgpu::{Device, TextureFormat, TextureView, util::DeviceExt};

// Centered eight-phase subpixel pattern in render pixels.
const JITTER: [[f32; 2]; 8] = [
    [0.0625, -0.1875],
    [-0.0625, 0.1875],
    [0.3125, 0.0625],
    [-0.1875, -0.3125],
    [-0.3125, 0.3125],
    [-0.4375, -0.0625],
    [0.1875, 0.4375],
    [0.4375, -0.4375],
];
const IDS: TextureFormat = TextureFormat::Rg32Uint;
const BACKGROUND: u32 = 255 << 16;

/// Decode a texel in low-word-first order. Triangle 255 is reserved for clear.
#[must_use]
pub fn decode([lo, hi]: [u32; 2]) -> Option<(u32, u32, u8, u8)> {
    let [_, _, triangle, material] = hi.to_le_bytes();
    (triangle != 255).then_some((
        lo & 0xff_ffff,
        (lo >> 24) | ((hi & 0xffff) << 8),
        triangle,
        material,
    ))
}

#[derive(Default)]
pub(crate) struct Batch {
    positions: Vec<[f32; 4]>,
    triangles: Vec<[u32; 2]>,
    clusters: Vec<[u32; 4]>,
}

fn offset(n: usize) -> u32 {
    u32::try_from(n).expect("preview geometry fits in 32 bits")
}

impl Batch {
    pub(crate) fn cube_triangles(&self) -> impl Iterator<Item = [f32; 3]> + '_ {
        self.triangles
            .iter()
            .filter(|t| self.clusters[t[1] as usize][2] == 0)
            .flat_map(|&[packed, slot]| {
                let [first, second, third, _] = packed.to_le_bytes();
                let base = self.clusters[slot as usize][0] as usize;
                [first, second, third].map(|i| {
                    let [x, y, z, _] = self.positions[base + usize::from(i)];
                    [x, y, z]
                })
            })
    }

    fn append(&mut self, points: &[[f32; 3]], indices: &[u32], instance: u32, material: u8) {
        let mesh = geometry::cook(points, indices).expect("valid built-in geometry");
        for id in mesh.select(0.0) {
            let cluster = &mesh.meshlets[id];
            let slot = offset(self.clusters.len());
            assert!(slot < 1 << 24 && instance < 1 << 24);
            self.clusters.push([
                offset(self.positions.len()),
                offset(self.triangles.len()),
                instance,
                u32::from(material),
            ]);
            self.positions
                .extend(mesh.vertices[cluster.vertices.clone()].iter().map(|&i| {
                    let [x, y, z] = points[i as usize];
                    [x, y, z, 1.]
                }));
            self.triangles.extend(
                mesh.triangles[cluster.triangles.clone()]
                    .iter()
                    .map(|&[a, b, c]| [u32::from_le_bytes([a, b, c, 0]), slot]),
            );
        }
    }

    fn preview() -> Self {
        let mut batch = Self::default();
        let points = std::array::from_fn::<_, 8, _>(|i| {
            [1, 2, 4].map(|bit| if i & bit == 0 { -0.5 } else { 0.5 })
        });
        batch.append(
            &points,
            &[
                0, 2, 3, 0, 3, 1, 4, 5, 7, 4, 7, 6, 0, 4, 6, 0, 6, 2, 1, 3, 7, 1, 7, 5, 0, 1, 5, 0,
                5, 4, 2, 6, 7, 2, 7, 3,
            ],
            0,
            0,
        );
        batch.append(
            &[
                [-32., 0., 32.],
                [32., 0., 32.],
                [32., 0., -32.],
                [-32., 0., -32.],
            ],
            &[0, 1, 2, 0, 2, 3],
            1,
            1,
        );
        batch
    }
}

fn pipeline(
    device: &Device,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
    fragment: &str,
) -> wgpu::RenderPipeline {
    let raster = format == IDS;
    let vertex = if raster { "raster" } else { "fullscreen" };
    let targets = [Some(format.into()), Some(TextureFormat::Rgba16Float.into())];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: None,
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vertex),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            targets: &targets[..if fragment == "velocity" { 2 } else { 1 }],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            cull_mode: Some(wgpu::Face::Back),
            ..Default::default()
        },
        depth_stencil: raster.then(|| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

struct Resources {
    temporal: bool,
    lighting: Option<Box<crate::gi::Lighting>>,
    uniforms: [wgpu::Buffer; crate::FRAME_SLOTS],
    storage: [wgpu::Buffer; 3],
    raster: wgpu::RenderPipeline,
    resolve: wgpu::RenderPipeline,
    count: u32,
}

impl Resources {
    fn groups(
        &self,
        device: &Device,
        ids: Option<&TextureView>,
    ) -> [wgpu::BindGroup; crate::FRAME_SLOTS] {
        let layout = if ids.is_some() {
            self.resolve.get_bind_group_layout(0)
        } else {
            self.raster.get_bind_group_layout(0)
        };
        std::array::from_fn(|slot| {
            let mut entries = Vec::with_capacity(5);
            entries.push(wgpu::BindGroupEntry {
                binding: 0,
                resource: self.uniforms[slot].as_entire_binding(),
            });
            for (i, b) in self.storage.iter().enumerate() {
                entries.push(wgpu::BindGroupEntry {
                    binding: offset(i + 1),
                    resource: b.as_entire_binding(),
                });
            }
            if let Some(view) = ids {
                entries.push(wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(view),
                });
            }
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Meshlet scene"),
                layout: &layout,
                entries: &entries,
            })
        })
    }
}

#[derive(Clone, Copy)]
struct Previous {
    vp: Mat4,
    model: Mat4,
    phase: usize,
    reset: bool,
}

struct Targets {
    motion: Option<TextureView>,
    previous: std::cell::Cell<Option<Previous>>,
    history: Option<Box<crate::gi::History>>,
    ids: TextureView,
    depth: TextureView,
    resolve: [wgpu::BindGroup; crate::FRAME_SLOTS],
    vp: Mat4,
}

impl Targets {
    #[allow(clippy::cast_precision_loss)]
    fn new(device: &Device, resources: &Resources, width: u32, height: u32) -> Self {
        let texture = |label, format, extra| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | extra,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let ids = texture(
            "Visibility IDs",
            IDS,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        Self {
            history: resources.lighting.as_ref().map(|l| {
                Box::new(crate::gi::History::new(
                    device,
                    l,
                    &resources.resolve,
                    width,
                    height,
                ))
            }),
            resolve: resources.groups(device, Some(&ids)),
            ids,
            previous: std::cell::Cell::new(None),
            motion: resources.temporal.then(|| {
                texture(
                    "Motion",
                    TextureFormat::Rgba16Float,
                    wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                )
            }),
            depth: texture(
                "Visibility depth",
                DEPTH,
                if resources.temporal {
                    wgpu::TextureUsages::TEXTURE_BINDING
                } else {
                    wgpu::TextureUsages::empty()
                },
            ),
            vp: camera(width as f32 / height as f32),
        }
    }
}

/// Single-sample preview. Requires vertex and fragment storage buffers.
pub struct VisibilityRenderer {
    resources: Resources,
    raster: [wgpu::BindGroup; crate::FRAME_SLOTS],
    slot: std::cell::Cell<usize>,
    targets: Targets,
}

impl VisibilityRenderer {
    /// Create the cooked preview, returning None on downlevel devices.
    #[must_use]
    pub fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Option<Self> {
        Self::create(device, None, format, width, height, false)
    }

    /// Opt into ground lighting. A host-enabled ray query device uses hardware
    /// traversal. Other devices use an analytic cube intersection shader.
    #[must_use]
    pub fn new_gi(
        device: &Device,
        queue: &wgpu::Queue,
        format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if device.limits().max_storage_textures_per_shader_stage == 0 {
            return None;
        }
        Self::create(device, Some(queue), format, width, height, false)
    }

    #[must_use]
    pub fn uses_ray_queries(&self) -> bool {
        self.resources
            .lighting
            .as_deref()
            .is_some_and(crate::gi::Lighting::hardware)
    }

    /// Enable motion output. Supply a queue to also enable ground lighting.
    #[must_use]
    pub fn new_temporal(
        device: &Device,
        gi: Option<&wgpu::Queue>,
        format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let limits = device.limits();
        if limits.max_color_attachments < 2
            || limits.max_color_attachment_bytes_per_sample < 16
            || (gi.is_some() && limits.max_storage_textures_per_shader_stage == 0)
        {
            return None;
        }
        Self::create(device, gi, format, width, height, true)
    }

    fn create(
        device: &Device,
        queue: Option<&wgpu::Queue>,
        format: TextureFormat,
        width: u32,
        height: u32,
        temporal: bool,
    ) -> Option<Self> {
        if device.limits().max_storage_buffers_per_shader_stage < 3 || width == 0 || height == 0 {
            return None;
        }
        let batch = Batch::preview();
        let lighting = queue.map(|q| Box::new(crate::gi::Lighting::new(device, q, &batch)));
        let shader = lighting.as_ref().map_or_else(
            || device.create_shader_module(crate::scene_shader!("visibility.wgsl")),
            |l| l.shader(device),
        );
        let upload = |label, contents| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let resources = Resources {
            uniforms: std::array::from_fn(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Visibility matrices"),
                    size: 272,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            }),
            storage: [
                upload("Positions", bytemuck::cast_slice(&batch.positions)),
                upload("Triangles", bytemuck::cast_slice(&batch.triangles)),
                upload("Meshlets", bytemuck::cast_slice(&batch.clusters)),
            ],
            temporal,
            raster: pipeline(
                device,
                &shader,
                IDS,
                if temporal { "velocity" } else { "visibility" },
            ),
            resolve: pipeline(
                device,
                &shader,
                format,
                if lighting.is_some() {
                    "lighting"
                } else {
                    "resolve"
                },
            ),
            lighting,
            count: offset(batch.triangles.len()) * 3,
        };
        Some(Self {
            raster: resources.groups(device, None),
            slot: std::cell::Cell::new(0),
            targets: Targets::new(device, &resources, width, height),
            resources,
        })
    }

    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.targets = Targets::new(device, &self.resources, width, height);
        }
    }

    /// Last frame's raw IDs for picking or diagnostics.
    #[must_use]
    pub fn ids(&self) -> &wgpu::Texture {
        self.targets.ids.texture()
    }

    pub fn draw(&self, device: &Device, queue: &wgpu::Queue, target: &TextureView, model: Mat4) {
        self.draw_with_camera(device, queue, target, model, self.targets.vp);
    }

    /// Render from a host camera with a zero-to-one depth range.
    pub fn draw_with_camera(
        &self,
        device: &Device,
        queue: &wgpu::Queue,
        target: &TextureView,
        model: Mat4,
        vp: Mat4,
    ) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.encode_with_camera(&mut encoder, queue, target, model, vp);
        queue.submit([encoder.finish()]);
    }

    /// Discard camera history on a cut or discontinuous object movement.
    pub fn reset_motion(&self) {
        self.targets.previous.set(None);
    }

    /// Read after encoding the current frame.
    #[must_use]
    pub fn temporal_inputs(&self) -> Option<crate::upscale::TemporalInputs<'_>> {
        let previous = self.targets.previous.get()?;
        Some(crate::upscale::TemporalInputs {
            depth: &self.targets.depth,
            motion: self.targets.motion.as_ref()?,
            jitter: JITTER[previous.phase],
            reset: previous.reset,
        })
    }

    fn update_scene(&self, queue: &wgpu::Queue, model: Mat4, vp: Mat4) -> usize {
        let mut data = [0.0_f32; 68];
        let mut projection = vp;
        if self.resources.temporal {
            let previous = self.targets.previous.get();
            let index = previous.map_or(0, |p| (p.phase + 1) % JITTER.len());
            let old_vp = previous.map_or(vp, |p| p.vp);
            let old_model = previous.map_or(model, |p| p.model);
            let [x, y] = JITTER[index];
            #[allow(clippy::cast_precision_loss)]
            let [w, h] = [self.ids().width() as f32, self.ids().height() as f32];
            projection = Mat4::from_translation(glam::Vec3::new(2. * x / w, -2. * y / h, 0.)) * vp;
            data[32..48].copy_from_slice(&old_vp.to_cols_array());
            data[48..64].copy_from_slice(&old_model.to_cols_array());
            data[64..].copy_from_slice(&[w, h, x, y]);
            self.targets.previous.set(Some(Previous {
                vp,
                model,
                phase: index,
                reset: previous.is_none(),
            }));
        }
        data[..16].copy_from_slice(&projection.to_cols_array());
        data[16..32].copy_from_slice(&model.to_cols_array());
        let slot = self.slot.get();
        self.slot.set((slot + 1) % crate::FRAME_SLOTS);
        queue.write_buffer(
            &self.resources.uniforms[slot],
            0,
            bytemuck::cast_slice(&data),
        );
        slot
    }

    /// Append the visibility and resolve passes before any reconstruction or UI.
    pub fn encode_with_camera(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &TextureView,
        model: Mat4,
        vp: Mat4,
    ) {
        self.encode_profiled(encoder, queue, target, model, vp, None);
    }

    /// Encode with optional pass boundary timestamps starting at the supplied index.
    /// Provide two slots for forward rendering or four for visibility.
    pub fn encode_profiled(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &TextureView,
        model: Mat4,
        vp: Mat4,
        queries: Option<(&wgpu::QuerySet, u32)>,
    ) {
        // Keep the unjittered camera for GI temporal reprojection so subpixel
        // temporal jitter never shifts ground reservoir lookups across pixels.
        let slot = self.update_scene(queue, model, vp);
        for (label, view, pipeline, group, count, depth) in [
            (
                "Visibility",
                &self.targets.ids,
                &self.resources.raster,
                &self.raster[slot],
                self.resources.count,
                Some(&self.targets.depth),
            ),
            (
                "Material resolve",
                target,
                &self.resources.resolve,
                &self.targets.resolve[slot],
                3,
                None,
            ),
        ] {
            let motion = depth.and(self.targets.motion.as_ref()).map(|view| {
                wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                }
            });
            let attachments = [
                Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(if depth.is_some() {
                            wgpu::Color {
                                g: f64::from(BACKGROUND),
                                ..wgpu::Color::TRANSPARENT
                            }
                        } else {
                            wgpu::Color::BLACK
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                }),
                motion,
            ];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                timestamp_writes: queries.map(|(q, i)| {
                    crate::pass_timestamps(q, i + if depth.is_some() { 0 } else { 2 })
                }),
                color_attachments: &attachments[..if attachments[1].is_some() { 2 } else { 1 }],
                depth_stencil_attachment: depth.map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: if self.resources.temporal {
                                wgpu::StoreOp::Store
                            } else {
                                wgpu::StoreOp::Discard
                            },
                        }),
                        stencil_ops: None,
                    }
                }),
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            if depth.is_none() {
                if let (Some(history), Some(lighting)) =
                    (&self.targets.history, &self.resources.lighting)
                {
                    pass.set_bind_group(1, history.advance(lighting, queue, model, vp), &[]);
                }
            }
            pass.draw(0..count, 0..1);
        }
    }
}

#[test]
fn split_meshlet_and_clear() {
    assert_eq!(decode([0, BACKGROUND]), None);
    assert_eq!(
        decode([0xef12_3456, 0xff7b_abcd]),
        Some((0x12_3456, 0xab_cdef, 123, 255))
    );
}
