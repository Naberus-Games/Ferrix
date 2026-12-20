//! M2.1 Meshlet DAG LOD + instanced ECS swarm showcase renderer.
//!
//! Cooks a procedural wave sculpture via `ferrix_render::geometry::cook`
//! outside the frame loop, lets the user step `CookedMesh::select(tolerance)`
//! live with optional Nanite-style meshlet cluster colors, and draws all live
//! ECS orbiters in a single hardware-instanced draw call.
use crate::sim::MAX_GPU_INSTANCES;
use ferrix_core::prelude::Mat4;
use ferrix_render::geometry::{self, CookedMesh};
use wgpu::{Device, Queue, TextureFormat, TextureView, util::DeviceExt};

const DEPTH: TextureFormat = TextureFormat::Depth32Float;
const SLOTS: usize = 3;
const GRID_N: u16 = 40;

pub struct ArenaRenderer {
    cooked: CookedMesh,
    lod_tolerances: Vec<f32>,
    lod_index: usize,
    cluster_colors: bool,
    active_meshlets: usize,
    active_triangles: u32,
    max_triangles: usize,
    meshlet_pipeline: wgpu::RenderPipeline,
    cube_pipeline: wgpu::RenderPipeline,
    ground_pipeline: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; SLOTS],
    triangles: wgpu::Buffer,
    instances: [wgpu::Buffer; SLOTS],
    groups: [wgpu::BindGroup; SLOTS],
    slot: usize,
    depth: TextureView,
    scratch_tris: Vec<[u32; 4]>,
}

fn arena_bind_group_layout(device: &Device) -> wgpu::BindGroupLayout {
    let storage = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Arena layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            storage(1),
            storage(2),
            storage(3),
        ],
    })
}

fn make_arena_pipeline(
    device: &Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
    stages: [&str; 3],
    cull: Option<wgpu::Face>,
) -> wgpu::RenderPipeline {
    let [label, vs, fs] = stages;
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs),
            targets: &[Some(format.into())],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            cull_mode: cull,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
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

fn build_arena_pipelines(
    device: &Device,
    bgl: &wgpu::BindGroupLayout,
    format: TextureFormat,
) -> (
    wgpu::RenderPipeline,
    wgpu::RenderPipeline,
    wgpu::RenderPipeline,
) {
    let shader = device.create_shader_module(wgpu::include_wgsl!("arena.wgsl"));
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("Arena pipeline layout"),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    let meshlet = make_arena_pipeline(
        device,
        &layout,
        &shader,
        format,
        ["Meshlet island", "meshlet_vs", "meshlet_fs"],
        None,
    );
    let cube = make_arena_pipeline(
        device,
        &layout,
        &shader,
        format,
        ["ECS instanced cubes", "cube_vs", "cube_fs"],
        Some(wgpu::Face::Back),
    );
    let ground = make_arena_pipeline(
        device,
        &layout,
        &shader,
        format,
        ["Arena ground", "ground_vs", "ground_fs"],
        Some(wgpu::Face::Back),
    );
    (meshlet, cube, ground)
}

impl ArenaRenderer {
    #[must_use]
    pub fn new(
        device: &Device,
        queue: &Queue,
        format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let (points, indices) = build_wave_island();
        let cooked = geometry::cook(&points, &indices).expect("valid procedural wave island");
        let max_triangles = indices.len() / 3;

        let bgl = arena_bind_group_layout(device);
        let (meshlet_pipeline, cube_pipeline, ground_pipeline) =
            build_arena_pipelines(device, &bgl, format);

        let pos_data: Vec<[f32; 4]> = points.iter().map(|&[x, y, z]| [x, y, z, 1.0]).collect();
        let positions = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Cooked positions"),
            contents: bytemuck::cast_slice(&pos_data),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let triangles = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Active LOD triangles"),
            size: (max_triangles.max(1) * 16) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniforms: [_; SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Arena uniform"),
                size: 80,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let instances: [_; SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ECS instances"),
                size: (MAX_GPU_INSTANCES * 64) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Arena bindings"),
                layout: &bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniforms[i].as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: positions.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: triangles.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: instances[i].as_entire_binding(),
                    },
                ],
            })
        });

        let lod_tolerances = build_lod_cuts(&cooked);
        let mut renderer = Self {
            cooked,
            lod_tolerances,
            lod_index: 0,
            cluster_colors: true,
            active_meshlets: 0,
            active_triangles: 0,
            max_triangles,
            meshlet_pipeline,
            cube_pipeline,
            ground_pipeline,
            uniforms,
            triangles,
            instances,
            groups,
            slot: 0,
            depth: make_depth(device, width, height),
            scratch_tris: Vec::with_capacity(max_triangles),
        };
        renderer.upload_lod_cut(queue);
        renderer
    }

    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.depth = make_depth(device, width, height);
        }
    }

    pub fn step_lod(&mut self, queue: &Queue, delta: isize) -> String {
        let max = self.lod_tolerances.len().saturating_sub(1);
        self.lod_index = if delta > 0 {
            self.lod_index.saturating_add(delta.unsigned_abs()).min(max)
        } else {
            self.lod_index.saturating_sub(delta.unsigned_abs())
        };
        self.upload_lod_cut(queue);
        format!(
            "LOD {}/{} > {} MSH {} TRI",
            self.lod_index, max, self.active_meshlets, self.active_triangles
        )
    }

    pub fn toggle_cluster_colors(&mut self) -> bool {
        self.cluster_colors = !self.cluster_colors;
        self.cluster_colors
    }

    #[must_use]
    pub fn active_meshlets(&self) -> usize {
        self.active_meshlets
    }

    #[must_use]
    pub fn active_triangles(&self) -> u32 {
        self.active_triangles
    }

    #[must_use]
    pub fn lod_index(&self) -> usize {
        self.lod_index
    }

    fn upload_lod_cut(&mut self, queue: &Queue) {
        let tol = self.lod_tolerances[self.lod_index];
        self.scratch_tris.clear();
        let mut meshlet_count = 0_usize;
        for id in self.cooked.select(tol) {
            meshlet_count += 1;
            let m = &self.cooked.meshlets[id];
            let verts = &self.cooked.vertices[m.vertices.clone()];
            let id_u32 = u32::try_from(id).expect("meshlet id fits u32");
            for &[a, b, c] in &self.cooked.triangles[m.triangles.clone()] {
                if self.scratch_tris.len() < self.max_triangles {
                    self.scratch_tris.push([
                        verts[usize::from(a)],
                        verts[usize::from(b)],
                        verts[usize::from(c)],
                        id_u32,
                    ]);
                }
            }
        }
        self.active_meshlets = meshlet_count;
        self.active_triangles =
            u32::try_from(self.scratch_tris.len()).expect("active triangle count fits u32");
        if !self.scratch_tris.is_empty() {
            queue.write_buffer(&self.triangles, 0, bytemuck::cast_slice(&self.scratch_tris));
        }
    }

    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &Queue,
        target: &TextureView,
        vp: Mat4,
        orbiters: &[[f32; 16]],
    ) {
        let slot = self.slot;
        self.slot = (slot + 1) % SLOTS;

        let mut udata = [0.0_f32; 20];
        udata[..16].copy_from_slice(&vp.to_cols_array());
        udata[16] = if self.cluster_colors { 1.0 } else { 0.0 };
        queue.write_buffer(&self.uniforms[slot], 0, bytemuck::cast_slice(&udata));

        let instance_count = orbiters.len().min(MAX_GPU_INSTANCES);
        if instance_count > 0 {
            queue.write_buffer(
                &self.instances[slot],
                0,
                bytemuck::cast_slice(&orbiters[..instance_count]),
            );
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Meshlet LOD & ECS Arena"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.008,
                        g: 0.013,
                        b: 0.025,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });

        pass.set_bind_group(0, &self.groups[slot], &[]);
        pass.set_pipeline(&self.ground_pipeline);
        pass.draw(0..6, 0..1);

        if self.active_triangles > 0 {
            pass.set_pipeline(&self.meshlet_pipeline);
            pass.draw(0..self.active_triangles * 3, 0..1);
        }

        if instance_count > 0 {
            pass.set_pipeline(&self.cube_pipeline);
            let count = u32::try_from(instance_count).expect("instance count fits u32");
            pass.draw(0..36, 0..count);
        }
    }
}

fn make_depth(device: &Device, width: u32, height: u32) -> TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Arena depth"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn build_wave_island() -> (Vec<[f32; 3]>, Vec<u32>) {
    let steps = GRID_N;
    let side = usize::from(steps) + 1;
    let mut points = Vec::with_capacity(side * side);
    let mut indices = Vec::with_capacity(usize::from(steps) * usize::from(steps) * 6);
    for gz in 0..=steps {
        for gx in 0..=steps {
            let norm_x = f32::from(gx) / f32::from(steps) * 2.0 - 1.0;
            let norm_z = f32::from(gz) / f32::from(steps) * 2.0 - 1.0;
            let pos_x = norm_x * 2.15;
            let pos_z = norm_z * 2.15;
            let radius = (norm_x * norm_x + norm_z * norm_z).sqrt();
            let envelope = (1.0 - radius * radius * 0.72).max(0.0);
            let ripple =
                (radius * 9.5).cos() * 0.28 + (norm_x * 5.0).sin() * (norm_z * 5.0).cos() * 0.22;
            let height = 0.08 + envelope * (0.85 + ripple).max(0.05);
            points.push([pos_x, height, pos_z]);
            if gx < steps && gz < steps {
                let row = u32::from(steps) + 1;
                let idx = u32::from(gz) * row + u32::from(gx);
                indices.extend([idx, idx + row, idx + 1, idx + 1, idx + row, idx + row + 1]);
            }
        }
    }
    (points, indices)
}

fn build_lod_cuts(cooked: &CookedMesh) -> Vec<f32> {
    let mut errors: Vec<f32> = cooked.transitions.iter().map(|t| t.error).collect();
    errors.sort_unstable_by(f32::total_cmp);
    let mut candidates = vec![0.0_f32];
    if !errors.is_empty() {
        for num in 1..=6 {
            let idx = (errors.len() * num / 6).saturating_sub(1);
            candidates.push(errors[idx]);
        }
    }
    let mut cuts = Vec::with_capacity(candidates.len());
    let mut last_tris = usize::MAX;
    for tol in candidates {
        let tris: usize = cooked
            .select(tol)
            .map(|id| cooked.meshlets[id].triangles.len())
            .sum();
        if tris < last_tris {
            cuts.push(tol);
            last_tris = tris;
        }
    }
    if cuts.is_empty() {
        cuts.push(0.0);
    }
    cuts
}

#[test]
fn procedural_wave_island_cooks_with_dag_lod_transitions() {
    let (points, indices) = build_wave_island();
    let mesh = geometry::cook(&points, &indices).unwrap();
    assert_ne!(mesh.transitions.len(), 0);
    let cuts = build_lod_cuts(&mesh);
    assert!(cuts.len() >= 4);
    let mut prev_tris = usize::MAX;
    for tol in cuts {
        let tris: usize = mesh
            .select(tol)
            .map(|id| mesh.meshlets[id].triangles.len())
            .sum();
        assert!(tris < prev_tris);
        prev_tris = tris;
    }
}

#[test]
fn validate_arena_shader() {
    let source = include_str!("arena.wgsl");
    let module = wgpu::naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
}
