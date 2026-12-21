//! Procedural horror corridor mesh and MSAA forward renderer with atmospheric fog
//! and a dynamic flashlight frustum.
use crate::sim::FrameSnapshot;
use bytemuck::{Pod, Zeroable};
use wgpu::{Device, Queue, TextureFormat, TextureView};

const DEPTH: TextureFormat = TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const FRAME_SLOTS: usize = 3;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
    material: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SceneUniform {
    view_proj: [[f32; 4]; 4],
    eye: [f32; 4],
    flash_dir: [f32; 4],
    beacon: [f32; 4],
}

struct Targets {
    color: TextureView,
    depth: TextureView,
    aspect: f32,
}

impl Targets {
    #[allow(clippy::cast_precision_loss)]
    fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Self {
        let make = |label, fmt| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: width.max(1),
                        height: height.max(1),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: SAMPLES,
                    dimension: wgpu::TextureDimension::D2,
                    format: fmt,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        Self {
            color: make("Horror MSAA color", format),
            depth: make("Horror depth", DEPTH),
            aspect: width.max(1) as f32 / height.max(1) as f32,
        }
    }
}

/// Forward MSAA corridor renderer with triple-buffered uniform ring.
pub struct CorridorRenderer {
    pipeline: wgpu::RenderPipeline,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    index_count: u32,
    uniforms: [wgpu::Buffer; FRAME_SLOTS],
    groups: [wgpu::BindGroup; FRAME_SLOTS],
    slot: usize,
    format: TextureFormat,
    targets: Targets,
}

const VERTEX_ATTRS: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x3,
    2 => Uint32,
];

fn upload_buffer(
    device: &Device,
    label: &str,
    usage: wgpu::BufferUsages,
    data: &[u8],
) -> wgpu::Buffer {
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: data.len() as u64,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: true,
    });
    buf.slice(..)
        .get_mapped_range_mut()
        .expect("mapped staging buffer")
        .copy_from_slice(data);
    buf.unmap();
    buf
}

fn create_pipeline(
    device: &Device,
    layout: &wgpu::BindGroupLayout,
    format: TextureFormat,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::include_wgsl!("corridor.wgsl"));
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("Corridor pipeline layout"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    let vlayout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &VERTEX_ATTRS,
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Horror corridor"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vertex"),
            buffers: &[Some(vlayout)],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fragment"),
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
    })
}

impl CorridorRenderer {
    /// Build the corridor mesh and `wgpu 31` render pipeline once outside the frame loop.
    ///
    /// # Panics
    /// Panics if freshly mapped staging buffers cannot be accessed.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Self {
        let (verts, idx) = build_corridor_mesh();
        let vertices = upload_buffer(
            device,
            "Corridor vertices",
            wgpu::BufferUsages::VERTEX,
            bytemuck::cast_slice(&verts),
        );
        let indices = upload_buffer(
            device,
            "Corridor indices",
            wgpu::BufferUsages::INDEX,
            bytemuck::cast_slice(&idx),
        );
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Corridor uniform layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<SceneUniform>() as u64
                    ),
                },
                count: None,
            }],
        });
        let pipeline = create_pipeline(device, &layout, format);

        let uniforms: [_; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Corridor scene uniform"),
                size: std::mem::size_of::<SceneUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Corridor bind group"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms[i].as_entire_binding(),
                }],
            })
        });

        Self {
            pipeline,
            vertices,
            indices,
            index_count: idx.len() as u32,
            uniforms,
            groups,
            slot: 0,
            format,
            targets: Targets::new(device, format, width, height),
        }
    }

    /// Resize MSAA color and depth targets.
    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.targets = Targets::new(device, self.format, width, height);
        }
    }

    /// Encode the corridor pass into `encoder`, resolving into `target`.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &Queue,
        target: &TextureView,
        snap: FrameSnapshot,
    ) {
        self.slot = (self.slot + 1) % FRAME_SLOTS;
        let pulse = if snap.beacon_active {
            0.35 + 0.65 * (snap.elapsed * 3.2).sin().mul_add(0.5, 0.5)
        } else {
            0.05
        };
        let uniform = SceneUniform {
            view_proj: snap.view_projection(self.targets.aspect).to_cols_array_2d(),
            eye: [snap.eye.x, snap.eye.y, snap.eye.z, snap.elapsed],
            flash_dir: [
                snap.forward.x,
                snap.forward.y,
                snap.forward.z,
                snap.flashlight_intensity,
            ],
            beacon: [0.0, 2.8, -16.0, pulse],
        };
        queue.write_buffer(&self.uniforms[self.slot], 0, bytemuck::bytes_of(&uniform));

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Horror corridor pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.targets.color,
                depth_slice: None,
                resolve_target: Some(target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.005,
                        g: 0.008,
                        b: 0.014,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Discard,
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
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.groups[self.slot], &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.index_count, 0, 0..1);
    }
}

fn push_quad(
    verts: &mut Vec<Vertex>,
    idx: &mut Vec<u32>,
    corners: [[f32; 3]; 4],
    normal: [f32; 3],
    material: u32,
) {
    #[allow(clippy::cast_possible_truncation)]
    let base = verts.len() as u32;
    for pos in corners {
        verts.push(Vertex {
            pos,
            normal,
            material,
        });
    }
    idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

fn push_box(verts: &mut Vec<Vertex>, idx: &mut Vec<u32>, min: [f32; 3], max: [f32; 3], mat: u32) {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    // +Z front
    push_quad(
        verts,
        idx,
        [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
        [0.0, 0.0, 1.0],
        mat,
    );
    // -Z back
    push_quad(
        verts,
        idx,
        [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
        [0.0, 0.0, -1.0],
        mat,
    );
    // -X left
    push_quad(
        verts,
        idx,
        [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
        [-1.0, 0.0, 0.0],
        mat,
    );
    // +X right
    push_quad(
        verts,
        idx,
        [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
        [1.0, 0.0, 0.0],
        mat,
    );
    // +Y top
    push_quad(
        verts,
        idx,
        [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]],
        [0.0, 1.0, 0.0],
        mat,
    );
    // -Y bottom
    push_quad(
        verts,
        idx,
        [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
        [0.0, -1.0, 0.0],
        mat,
    );
}

fn push_corridor_shell(
    v: &mut Vec<Vertex>,
    idx: &mut Vec<u32>,
    w: f32,
    h: f32,
    z_near: f32,
    z_far: f32,
) {
    let planes: [([[f32; 3]; 4], [f32; 3], u32); 6] = [
        (
            [
                [-w, 0.0, z_near],
                [w, 0.0, z_near],
                [w, 0.0, z_far],
                [-w, 0.0, z_far],
            ],
            [0.0, 1.0, 0.0],
            0,
        ),
        (
            [
                [-w, h, z_far],
                [w, h, z_far],
                [w, h, z_near],
                [-w, h, z_near],
            ],
            [0.0, -1.0, 0.0],
            2,
        ),
        (
            [
                [-w, 0.0, z_far],
                [-w, 0.0, z_near],
                [-w, h, z_near],
                [-w, h, z_far],
            ],
            [1.0, 0.0, 0.0],
            1,
        ),
        (
            [
                [w, 0.0, z_near],
                [w, 0.0, z_far],
                [w, h, z_far],
                [w, h, z_near],
            ],
            [-1.0, 0.0, 0.0],
            1,
        ),
        (
            [
                [-w, 0.0, z_far],
                [w, 0.0, z_far],
                [w, h, z_far],
                [-w, h, z_far],
            ],
            [0.0, 0.0, 1.0],
            1,
        ),
        (
            [
                [w, 0.0, z_near],
                [-w, 0.0, z_near],
                [-w, h, z_near],
                [w, h, z_near],
            ],
            [0.0, 0.0, -1.0],
            1,
        ),
    ];
    for (quad, normal, mat) in planes {
        push_quad(v, idx, quad, normal, mat);
    }
}

fn build_corridor_mesh() -> (Vec<Vertex>, Vec<u32>) {
    let mut v = Vec::new();
    let mut idx = Vec::new();
    let (w, h, z_near, z_far) = (2.6, 3.2, 3.2, -24.0);
    push_corridor_shell(&mut v, &mut idx, w, h, z_near, z_far);

    for i in 0..6 {
        #[allow(clippy::cast_precision_loss)]
        let z = -2.0 - i as f32 * 4.0;
        push_box(
            &mut v,
            &mut idx,
            [-w, 0.0, z - 0.25],
            [-w + 0.35, h, z + 0.25],
            1,
        );
        push_box(
            &mut v,
            &mut idx,
            [w - 0.35, 0.0, z - 0.25],
            [w, h, z + 0.25],
            1,
        );
        push_box(
            &mut v,
            &mut idx,
            [-w, h - 0.28, z - 0.2],
            [w, h, z + 0.2],
            2,
        );
    }

    push_box(
        &mut v,
        &mut idx,
        [-1.65, 0.0, -6.85],
        [-0.95, 0.72, -6.15],
        1,
    );
    push_box(
        &mut v,
        &mut idx,
        [-1.42, 0.72, -6.62],
        [-1.18, 0.96, -6.38],
        3,
    );
    push_box(
        &mut v,
        &mut idx,
        [2.25, 1.05, -16.35],
        [2.58, 1.65, -15.65],
        4,
    );
    push_box(
        &mut v,
        &mut idx,
        [-0.22, 2.86, -16.22],
        [0.22, 3.16, -15.78],
        4,
    );
    (v, idx)
}
