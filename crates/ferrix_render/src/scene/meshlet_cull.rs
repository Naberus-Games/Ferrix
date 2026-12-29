//! 2-pass GPU-driven meshlet DAG LOD, 6-plane frustum culling, and conservative
//! Hi-Z (HZB) occlusion culling integrated directly into `SceneRenderer` via
//! `RenderPass::draw_indexed_indirect`.

use crate::{cull::extract_frustum_planes, geometry};
use bytemuck::{Pod, Zeroable};
use ferrix_core::prelude::{Mat4, Vec3};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};
use wgpu::{Device, Queue, util::DeviceExt};

static NEXT_MESHLET_PART_ID: AtomicU64 = AtomicU64::new(1);

const MAX_INDIRECT_DRAWS: usize = 256;
const INITIAL_INDEX_CAPACITY: usize = 262_144; // 1 MB of u32 indices
const INITIAL_CLUSTER_CAPACITY: usize = 16_384; // 64 KB of u32 retest flags

/// GPU-side per-frame culling counters for `SceneRenderer`'s 2-pass meshlet culler.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct SceneCullStats {
    pub visible_pass1: u32,
    pub visible_pass2: u32,
    pub culled_frustum: u32,
    pub culled_hzb: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SceneCullUniform {
    model: [f32; 16],
    hzb_view_proj: [f32; 16],
    planes: [[f32; 4]; 6],
    camera_proj: [f32; 4],
    hzb_info: [f32; 4],
    params: [u32; 4],
    flags: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SceneCluster {
    bounds: [f32; 4],
    prod_bounds: [f32; 4],
    cons_bounds: [f32; 4],
    range: [u32; 4],
    lod: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct DrawIndexedIndirect {
    index_count: u32,
    instance_count: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
}

/// Pre-cooked GPU meshlet DAG attached to a GLB `Part` on the background asset worker.
pub(super) struct MeshletPart {
    id: u64,
    clusters_buf: wgpu::Buffer,
    src_indices_buf: wgpu::Buffer,
    cluster_count: u32,
    /// Worst-case index count if every base triangle survives culling.
    max_indices: u32,
}

impl MeshletPart {
    /// Build from a pre-cooked [`geometry::CookedMesh`] (sharing cooking work with `VisBuffer`).
    /// Returns `None` for tiny meshes (< 64 triangles) where a single static draw is cheaper.
    /// When `allow_lod` is `false` (e.g. alpha-masked or double-sided foliage), only base
    /// LOD-0 meshlets are emitted so GPU frustum & Hi-Z culling run with zero LOD pop-in.
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn from_cooked(
        device: &Device,
        cooked: &geometry::CookedMesh,
        fallback_index_count: usize,
        allow_lod: bool,
    ) -> Option<Self> {
        if fallback_index_count < 192 || cooked.meshlets.is_empty() {
            return None;
        }
        let mut gpu_clusters = Vec::with_capacity(cooked.meshlets.len());
        let mut src_indices = Vec::new();
        let mut max_indices = 0u32;

        // Compute one shared bounding sphere per DAG transition so parent `prod_active`
        // and child `cons_active` always evaluate identically (zero LOD holes or overlaps).
        let transition_bounds: Vec<[f32; 4]> = if allow_lod {
            cooked
                .transitions
                .iter()
                .map(|tr| {
                    let mut sum = Vec3::ZERO;
                    let mut count = 0usize;
                    for &idx in tr.fine.iter().chain(&tr.coarse.clone().collect::<Vec<_>>()) {
                        sum += Vec3::from(cooked.meshlets[idx].center);
                        count += 1;
                    }
                    let center = if count > 0 {
                        #[allow(clippy::cast_precision_loss)]
                        {
                            sum / count as f32
                        }
                    } else {
                        Vec3::ZERO
                    };
                    let mut radius = 0.001_f32;
                    for &idx in tr.fine.iter().chain(&tr.coarse.clone().collect::<Vec<_>>()) {
                        let m = &cooked.meshlets[idx];
                        let d = (Vec3::from(m.center) - center).length() + m.radius.max(0.001);
                        radius = radius.max(d);
                    }
                    [center.x, center.y, center.z, radius]
                })
                .collect()
        } else {
            Vec::new()
        };

        for m in &cooked.meshlets {
            if !allow_lod && m.producer.is_some() {
                continue;
            }
            let start = src_indices.len() as u32;
            let verts = &cooked.vertices[m.vertices.clone()];
            for &[a, b, c] in &cooked.triangles[m.triangles.clone()] {
                src_indices.push(verts[a as usize]);
                src_indices.push(verts[b as usize]);
                src_indices.push(verts[c as usize]);
            }
            let count = src_indices.len() as u32 - start;
            if m.producer.is_none() {
                max_indices = max_indices.saturating_add(count);
            }
            let own_bounds = [m.center[0], m.center[1], m.center[2], m.radius.max(0.001)];
            let (prod_err, prod_bounds) = if allow_lod {
                m.producer.map_or((-1.0, own_bounds), |t| {
                    (cooked.transitions[t].error, transition_bounds[t])
                })
            } else {
                (-1.0, own_bounds)
            };
            let (cons_err, cons_bounds) = if allow_lod {
                m.consumer.map_or((1e20, own_bounds), |t| {
                    (cooked.transitions[t].error, transition_bounds[t])
                })
            } else {
                (1e20, own_bounds)
            };
            gpu_clusters.push(SceneCluster {
                bounds: own_bounds,
                prod_bounds,
                cons_bounds,
                range: [start, count, 0, 0],
                lod: [prod_err, cons_err, 0.0, 0.0],
            });
        }

        let clusters_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Scene meshlet clusters"),
            contents: bytemuck::cast_slice(&gpu_clusters),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let src_indices_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Scene meshlet src indices"),
            contents: bytemuck::cast_slice(&src_indices),
            usage: wgpu::BufferUsages::STORAGE,
        });
        Some(Self {
            id: NEXT_MESHLET_PART_ID.fetch_add(1, Ordering::Relaxed),
            clusters_buf,
            src_indices_buf,
            cluster_count: gpu_clusters.len() as u32,
            max_indices: max_indices.max(fallback_index_count as u32),
        })
    }
}

struct HzbResources {
    width: u32,
    height: u32,
    mips: u32,
    full_view: wgpu::TextureView,
    resolve_bg: wgpu::BindGroup,
    mip_bgs: Vec<(u32, u32, wgpu::BindGroup)>,
}

const fn hzb_dim(depth_dim: u32) -> u32 {
    if depth_dim < 2 {
        1
    } else {
        1u32 << (depth_dim / 2).ilog2()
    }
}

/// Half-resolution conservative Hierarchical-Z pyramid with pre-cached bind groups
/// (zero per-frame allocations in steady state).
struct SceneHzbPyramid {
    resolve_pipeline: wgpu::ComputePipeline,
    resolve_bgl: wgpu::BindGroupLayout,
    downsample_pipeline: wgpu::ComputePipeline,
    downsample_bgl: wgpu::BindGroupLayout,
    width: u32,
    height: u32,
    mips: u32,
    full_view: wgpu::TextureView,
    resolve_bg: wgpu::BindGroup,
    mip_bgs: Vec<(u32, u32, wgpu::BindGroup)>,
}

impl SceneHzbPyramid {
    fn new(
        device: &Device,
        depth_msaa_view: &wgpu::TextureView,
        depth_width: u32,
        depth_height: u32,
    ) -> Self {
        let resolve_shader = device.create_shader_module(wgpu::include_wgsl!("hzb_resolve.wgsl"));
        let downsample_shader = device.create_shader_module(wgpu::include_wgsl!("../hzb.wgsl"));

        let resolve_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene HZB MSAA resolve layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: true,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let resolve_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene HZB MSAA resolve pl"),
            bind_group_layouts: &[Some(&resolve_bgl)],
            immediate_size: 0,
        });
        let resolve_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Scene HZB MSAA resolve"),
            layout: Some(&resolve_pl),
            module: &resolve_shader,
            entry_point: Some("resolve_msaa_depth"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let downsample_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene HZB downsample layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let downsample_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene HZB downsample pl"),
            bind_group_layouts: &[Some(&downsample_bgl)],
            immediate_size: 0,
        });
        let downsample_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("Scene HZB downsample"),
                layout: Some(&downsample_pl),
                module: &downsample_shader,
                entry_point: Some("downsample"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });

        let res = build_hzb_resources(
            device,
            &resolve_bgl,
            &downsample_bgl,
            depth_msaa_view,
            depth_width,
            depth_height,
        );

        Self {
            resolve_pipeline,
            resolve_bgl,
            downsample_pipeline,
            downsample_bgl,
            width: res.width,
            height: res.height,
            mips: res.mips,
            full_view: res.full_view,
            resolve_bg: res.resolve_bg,
            mip_bgs: res.mip_bgs,
        }
    }

    fn resize(
        &mut self,
        device: &Device,
        depth_msaa_view: &wgpu::TextureView,
        depth_width: u32,
        depth_height: u32,
    ) {
        let res = build_hzb_resources(
            device,
            &self.resolve_bgl,
            &self.downsample_bgl,
            depth_msaa_view,
            depth_width,
            depth_height,
        );
        self.width = res.width;
        self.height = res.height;
        self.mips = res.mips;
        self.full_view = res.full_view;
        self.resolve_bg = res.resolve_bg;
        self.mip_bgs = res.mip_bgs;
    }

    /// Resolve the 4× MSAA scene depth buffer into mip 0 and generate all HZB mip levels.
    fn build(&self, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Scene HZB resolve + downsample"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.resolve_pipeline);
        pass.set_bind_group(0, &self.resolve_bg, &[]);
        pass.dispatch_workgroups(self.width.div_ceil(8), self.height.div_ceil(8), 1);

        if !self.mip_bgs.is_empty() {
            pass.set_pipeline(&self.downsample_pipeline);
            for &(mw, mh, ref bg) in &self.mip_bgs {
                pass.set_bind_group(0, bg, &[]);
                pass.dispatch_workgroups(mw.div_ceil(8), mh.div_ceil(8), 1);
            }
        }
    }
}

fn build_hzb_resources(
    device: &Device,
    resolve_bgl: &wgpu::BindGroupLayout,
    downsample_bgl: &wgpu::BindGroupLayout,
    depth_msaa_view: &wgpu::TextureView,
    depth_width: u32,
    depth_height: u32,
) -> HzbResources {
    // Exact power-of-two mip 0 in `[depth_dim/4, depth_dim/2]` eliminates odd-dimension UV drift
    // across the downsample chain while keeping HZB mip-0 memory compact (e.g. 512x512 at 1920x1280).
    let width = hzb_dim(depth_width);
    let height = hzb_dim(depth_height);
    let mips = (width.max(height).ilog2() + 1).max(1);

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Scene HZB pyramid"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let full_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mip_views: Vec<wgpu::TextureView> = (0..mips)
        .map(|m| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: m,
                mip_level_count: Some(1),
                ..Default::default()
            })
        })
        .collect();

    let resolve_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Scene HZB resolve bg"),
        layout: resolve_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(depth_msaa_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&mip_views[0]),
            },
        ],
    });

    let mut mip_bgs = Vec::with_capacity((mips as usize).saturating_sub(1));
    for m in 1..mips as usize {
        let mw = (width >> m).max(1);
        let mh = (height >> m).max(1);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Scene HZB downsample bg"),
            layout: downsample_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&mip_views[m - 1]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&mip_views[m]),
                },
            ],
        });
        mip_bgs.push((mw, mh, bg));
    }

    HzbResources {
        width,
        height,
        mips,
        full_view,
        resolve_bg,
        mip_bgs,
    }
}

/// Shared 2-pass GPU meshlet culling + Hi-Z occlusion state owned by `SceneRenderer`
/// (zero per-frame heap or GPU descriptor allocations in steady state).
pub(super) struct SceneMeshletCuller {
    pass1_pipeline: wgpu::ComputePipeline,
    pass2_pipeline: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
    pass1_uniforms: wgpu::Buffer,
    pass2_uniforms: wgpu::Buffer,
    uniform_stride: u32,
    pass1_draw_args: wgpu::Buffer,
    pass2_draw_args: wgpu::Buffer,
    pass1_visible_indices: wgpu::Buffer,
    pass2_visible_indices: wgpu::Buffer,
    index_capacity: usize,
    retest_mask: wgpu::Buffer,
    cluster_capacity: usize,
    stats_buf: wgpu::Buffer,
    hzb: SceneHzbPyramid,
    occlusion_enabled: bool,
    has_prev_hzb: bool,
    prev_view_proj: Mat4,
    /// Map `(object_index, part_index) -> arg_slot` for the current frame's main pass.
    slots: HashMap<(usize, usize), u32>,
    /// Cached Pass 1 compute bind groups keyed by [`MeshletPart::id`].
    pass1_bind_groups: HashMap<u64, wgpu::BindGroup>,
    /// Cached Pass 2 compute bind groups keyed by [`MeshletPart::id`].
    pass2_bind_groups: HashMap<u64, wgpu::BindGroup>,
    reset_args: Vec<DrawIndexedIndirect>,
    pass1_uniform_staging: Vec<u8>,
    pass2_uniform_staging: Vec<u8>,
    /// Scheduled `(meshlet_part_id, slot, cluster_count)` list for Pass 2 dispatch.
    dispatches: Vec<(u64, u32, u32)>,
}

impl SceneMeshletCuller {
    #[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
    pub(super) fn new(
        device: &Device,
        depth_msaa_view: &wgpu::TextureView,
        depth_width: u32,
        depth_height: u32,
    ) -> Self {
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let u_size = std::mem::size_of::<SceneCullUniform>() as u32;
        let uniform_stride = u_size.div_ceil(align) * align;

        let shader = device.create_shader_module(wgpu::include_wgsl!("meshlet_cull.wgsl"));
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene meshlet cull layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(u64::from(u_size)),
                    },
                    count: None,
                },
                storage(1, true),
                storage(2, true),
                storage(3, false),
                storage(4, false),
                storage(5, false),
                storage(6, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene meshlet cull pipeline layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pass1_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Scene meshlet cull pass 1"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("cull_pass1"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let pass2_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Scene meshlet cull pass 2"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("cull_pass2"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let uniform_buf_size = u64::from(uniform_stride) * MAX_INDIRECT_DRAWS as u64;
        let pass1_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene meshlet cull pass1 uniforms"),
            size: uniform_buf_size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pass2_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene meshlet cull pass2 uniforms"),
            size: uniform_buf_size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let draw_args_size =
            (MAX_INDIRECT_DRAWS * std::mem::size_of::<DrawIndexedIndirect>()) as u64;
        let make_args_buf = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: draw_args_size,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::INDIRECT
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let pass1_draw_args = make_args_buf("Scene pass1 draw_indexed_indirect args");
        let pass2_draw_args = make_args_buf("Scene pass2 draw_indexed_indirect args");

        let pass1_visible_indices =
            create_visible_index_buffer(device, INITIAL_INDEX_CAPACITY, "pass1");
        let pass2_visible_indices =
            create_visible_index_buffer(device, INITIAL_INDEX_CAPACITY, "pass2");
        let retest_mask = create_retest_mask_buffer(device, INITIAL_CLUSTER_CAPACITY);
        let stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene meshlet cull stats"),
            size: std::mem::size_of::<SceneCullStats>() as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let hzb = SceneHzbPyramid::new(device, depth_msaa_view, depth_width, depth_height);

        Self {
            pass1_pipeline,
            pass2_pipeline,
            bgl,
            pass1_uniforms,
            pass2_uniforms,
            uniform_stride,
            pass1_draw_args,
            pass2_draw_args,
            pass1_visible_indices,
            pass2_visible_indices,
            index_capacity: INITIAL_INDEX_CAPACITY,
            retest_mask,
            cluster_capacity: INITIAL_CLUSTER_CAPACITY,
            stats_buf,
            hzb,
            occlusion_enabled: true,
            has_prev_hzb: false,
            prev_view_proj: Mat4::IDENTITY,
            slots: HashMap::with_capacity(64),
            pass1_bind_groups: HashMap::with_capacity(64),
            pass2_bind_groups: HashMap::with_capacity(64),
            reset_args: Vec::with_capacity(64),
            pass1_uniform_staging: vec![0u8; uniform_stride as usize * MAX_INDIRECT_DRAWS],
            pass2_uniform_staging: vec![0u8; uniform_stride as usize * MAX_INDIRECT_DRAWS],
            dispatches: Vec::with_capacity(64),
        }
    }

    pub(super) fn resize(
        &mut self,
        device: &Device,
        depth_msaa_view: &wgpu::TextureView,
        depth_width: u32,
        depth_height: u32,
    ) {
        self.hzb
            .resize(device, depth_msaa_view, depth_width, depth_height);
        self.pass1_bind_groups.clear();
        self.pass2_bind_groups.clear();
        self.has_prev_hzb = false;
    }

    pub(super) const fn set_occlusion_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.has_prev_hzb = false;
        }
        self.occlusion_enabled = enabled;
    }

    #[must_use]
    pub(super) const fn occlusion_enabled(&self) -> bool {
        self.occlusion_enabled
    }

    pub(super) const fn invalidate_hzb(&mut self) {
        self.has_prev_hzb = false;
    }

    /// Prepare Pass 1 & Pass 2 indirect buffers and dispatch Pass 1 compute culling.
    ///
    /// Returns `(has_meshlet_draws, run_pass2)`:
    /// - `has_meshlet_draws`: true if at least one meshlet part was scheduled this frame.
    /// - `run_pass2`: true when Hi-Z occlusion culling ran in Pass 1 (against previous HZB)
    ///   so Pass 2 must re-test occluded candidates against the freshly resolved current HZB.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::too_many_arguments,
        clippy::too_many_lines
    )]
    pub(super) fn encode_pass1(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut wgpu::CommandEncoder,
        assets: &super::assets::Assets,
        objects: &[super::SceneObject],
        view_proj: Mat4,
        camera_pos: Vec3,
        proj_scale: f32,
        pixel_error: f32,
    ) -> (bool, bool) {
        self.slots.clear();
        self.reset_args.clear();
        self.dispatches.clear();

        let mut total_indices = 0usize;
        let mut total_clusters = 0usize;
        for (obj_idx, obj) in objects.iter().enumerate() {
            let Some(parts) = obj.mesh.as_ref().and_then(|k| assets.get(k)) else {
                continue;
            };
            for (part_idx, part) in parts.iter().enumerate() {
                if let Some(mp) = &part.meshlets {
                    if self.reset_args.len() < MAX_INDIRECT_DRAWS {
                        let slot = self.reset_args.len() as u32;
                        let dst_base = total_indices as u32;
                        total_indices += mp.max_indices as usize;
                        total_clusters += mp.cluster_count as usize;
                        self.slots.insert((obj_idx, part_idx), slot);
                        self.reset_args.push(DrawIndexedIndirect {
                            index_count: 0,
                            instance_count: 1,
                            first_index: dst_base,
                            base_vertex: 0,
                            first_instance: 0,
                        });
                        self.dispatches.push((mp.id, slot, mp.cluster_count));
                    }
                }
            }
        }
        if self.reset_args.is_empty() {
            return (false, false);
        }

        let mut buffers_grown = false;
        if total_indices > self.index_capacity {
            self.index_capacity = total_indices.next_power_of_two();
            self.pass1_visible_indices =
                create_visible_index_buffer(device, self.index_capacity, "pass1");
            self.pass2_visible_indices =
                create_visible_index_buffer(device, self.index_capacity, "pass2");
            buffers_grown = true;
        }
        if total_clusters > self.cluster_capacity {
            self.cluster_capacity = total_clusters.next_power_of_two();
            self.retest_mask = create_retest_mask_buffer(device, self.cluster_capacity);
            buffers_grown = true;
        }
        if buffers_grown {
            self.pass1_bind_groups.clear();
            self.pass2_bind_groups.clear();
        }

        let use_prev_hzb = self.occlusion_enabled && self.has_prev_hzb;
        let planes = extract_frustum_planes(view_proj);
        let hzb_info = [
            self.hzb.width as f32,
            self.hzb.height as f32,
            self.hzb.mips as f32,
            pixel_error.max(0.0),
        ];
        let stride = self.uniform_stride as usize;
        let u_bytes = std::mem::size_of::<SceneCullUniform>();

        let mut cluster_offset = 0u32;
        for (obj_idx, obj) in objects.iter().enumerate() {
            let Some(parts) = obj.mesh.as_ref().and_then(|k| assets.get(k)) else {
                continue;
            };
            for (part_idx, part) in parts.iter().enumerate() {
                let Some(&slot) = self.slots.get(&(obj_idx, part_idx)) else {
                    continue;
                };
                let Some(mp) = &part.meshlets else {
                    continue;
                };
                let dst_base = self.reset_args[slot as usize].first_index;
                let off = slot as usize * stride;

                let u1 = SceneCullUniform {
                    model: obj.model.to_cols_array(),
                    hzb_view_proj: self.prev_view_proj.to_cols_array(),
                    planes,
                    camera_proj: [camera_pos.x, camera_pos.y, camera_pos.z, proj_scale],
                    hzb_info,
                    params: [mp.cluster_count, slot, dst_base, cluster_offset],
                    flags: [u32::from(use_prev_hzb), 0, 0, 0],
                };
                self.pass1_uniform_staging[off..off + u_bytes]
                    .copy_from_slice(bytemuck::bytes_of(&u1));

                let u2 = SceneCullUniform {
                    model: obj.model.to_cols_array(),
                    hzb_view_proj: view_proj.to_cols_array(),
                    planes,
                    camera_proj: [camera_pos.x, camera_pos.y, camera_pos.z, proj_scale],
                    hzb_info,
                    params: [mp.cluster_count, slot, dst_base, cluster_offset],
                    flags: [1, 1, 0, 0],
                };
                self.pass2_uniform_staging[off..off + u_bytes]
                    .copy_from_slice(bytemuck::bytes_of(&u2));

                cluster_offset = cluster_offset.saturating_add(mp.cluster_count);
            }
        }

        let draw_count = self.reset_args.len();
        queue.write_buffer(
            &self.pass1_uniforms,
            0,
            &self.pass1_uniform_staging[..draw_count * stride],
        );
        queue.write_buffer(
            &self.pass1_draw_args,
            0,
            bytemuck::cast_slice(&self.reset_args),
        );
        queue.write_buffer(
            &self.stats_buf,
            0,
            bytemuck::bytes_of(&SceneCullStats::default()),
        );
        if use_prev_hzb {
            queue.write_buffer(
                &self.pass2_uniforms,
                0,
                &self.pass2_uniform_staging[..draw_count * stride],
            );
            queue.write_buffer(
                &self.pass2_draw_args,
                0,
                bytemuck::cast_slice(&self.reset_args),
            );
        }

        // Ensure cached Pass 1 & Pass 2 bind groups exist for every meshlet part before encoding.
        for obj in objects {
            let Some(parts) = obj.mesh.as_ref().and_then(|k| assets.get(k)) else {
                continue;
            };
            for part in parts {
                let Some(mp) = &part.meshlets else {
                    continue;
                };
                self.pass1_bind_groups.entry(mp.id).or_insert_with(|| {
                    create_cull_bind_group(
                        device,
                        &self.bgl,
                        "Scene meshlet cull pass1 bg",
                        &self.pass1_uniforms,
                        u_bytes as u64,
                        mp,
                        &self.pass1_visible_indices,
                        &self.pass1_draw_args,
                        &self.retest_mask,
                        &self.stats_buf,
                        &self.hzb.full_view,
                    )
                });
                self.pass2_bind_groups.entry(mp.id).or_insert_with(|| {
                    create_cull_bind_group(
                        device,
                        &self.bgl,
                        "Scene meshlet cull pass2 bg",
                        &self.pass2_uniforms,
                        u_bytes as u64,
                        mp,
                        &self.pass2_visible_indices,
                        &self.pass2_draw_args,
                        &self.retest_mask,
                        &self.stats_buf,
                        &self.hzb.full_view,
                    )
                });
            }
        }

        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Scene GPU meshlet cull pass 1"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pass1_pipeline);
        for &(mp_id, slot, cluster_count) in &self.dispatches {
            if let Some(bg) = self.pass1_bind_groups.get(&mp_id) {
                pass.set_bind_group(0, bg, &[slot * self.uniform_stride]);
                pass.dispatch_workgroups(cluster_count.div_ceil(64), 1, 1);
            }
        }

        (true, use_prev_hzb)
    }

    /// Resolve the current 4× MSAA depth buffer and generate the conservative HZB mip chain.
    pub(super) fn build_hzb(&self, encoder: &mut wgpu::CommandEncoder) {
        self.hzb.build(encoder);
    }

    /// Re-test clusters that were occluded in Pass 1 against the freshly built current-frame HZB.
    pub(super) fn encode_pass2(&self, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Scene GPU meshlet cull pass 2"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pass2_pipeline);
        for &(mp_id, slot, cluster_count) in &self.dispatches {
            if let Some(bg) = self.pass2_bind_groups.get(&mp_id) {
                pass.set_bind_group(0, bg, &[slot * self.uniform_stride]);
                pass.dispatch_workgroups(cluster_count.div_ceil(64), 1, 1);
            }
        }
    }

    /// Record the current frame's `view_proj` and mark HZB valid for the next frame's Pass 1.
    pub(super) fn commit_frame(&mut self, view_proj: Mat4) {
        self.prev_view_proj = view_proj;
        self.has_prev_hzb = self.occlusion_enabled;
    }

    pub(super) fn indirect_slot(&self, obj_idx: usize, part_idx: usize) -> Option<u64> {
        self.slots
            .get(&(obj_idx, part_idx))
            .map(|&s| u64::from(s) * std::mem::size_of::<DrawIndexedIndirect>() as u64)
    }

    pub(super) fn pass1_draw_args_buffer(&self) -> &wgpu::Buffer {
        &self.pass1_draw_args
    }

    pub(super) fn pass2_draw_args_buffer(&self) -> &wgpu::Buffer {
        &self.pass2_draw_args
    }

    pub(super) fn pass1_visible_indices_buffer(&self) -> &wgpu::Buffer {
        &self.pass1_visible_indices
    }

    pub(super) fn pass2_visible_indices_buffer(&self) -> &wgpu::Buffer {
        &self.pass2_visible_indices
    }

    /// Number of GPU-culled indirect meshlet draws scheduled in the last frame.
    #[must_use]
    pub(super) fn active_indirect_draws(&self) -> usize {
        self.reset_args.len()
    }

    /// Synchronous readback of GPU culling counters (for diagnostics and GPU tests only).
    #[must_use]
    pub(super) fn read_stats(&self, device: &Device, queue: &Queue) -> SceneCullStats {
        let size = std::mem::size_of::<SceneCullStats>() as u64;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene meshlet cull stats readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Scene meshlet stats copy"),
        });
        encoder.copy_buffer_to_buffer(&self.stats_buf, 0, &staging, 0, size);
        queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        if rx.recv().ok().and_then(Result::ok).is_none() {
            return SceneCullStats::default();
        }
        let Ok(data) = slice.get_mapped_range() else {
            return SceneCullStats::default();
        };
        let stats = *bytemuck::from_bytes::<SceneCullStats>(&data);
        drop(data);
        staging.unmap();
        stats
    }
}

#[allow(clippy::too_many_arguments)]
fn create_cull_bind_group(
    device: &Device,
    layout: &wgpu::BindGroupLayout,
    label: &str,
    uniforms: &wgpu::Buffer,
    uniform_size: u64,
    mp: &MeshletPart,
    visible_indices: &wgpu::Buffer,
    draw_args: &wgpu::Buffer,
    retest_mask: &wgpu::Buffer,
    stats_buf: &wgpu::Buffer,
    hzb_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniforms,
                    offset: 0,
                    size: wgpu::BufferSize::new(uniform_size),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: mp.clusters_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: mp.src_indices_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: visible_indices.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: draw_args.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: retest_mask.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: stats_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::TextureView(hzb_view),
            },
        ],
    })
}

fn create_visible_index_buffer(device: &Device, index_cap: usize, tag: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(&format!("Scene culled meshlet indices ({tag})")),
        size: (index_cap * std::mem::size_of::<u32>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDEX,
        mapped_at_creation: false,
    })
}

fn create_retest_mask_buffer(device: &Device, cluster_cap: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Scene meshlet Hi-Z retest mask"),
        size: (cluster_cap * std::mem::size_of::<u32>()) as u64,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    })
}

const fn storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{SceneCullStats, SceneCullUniform, hzb_dim};

    #[test]
    fn scene_cull_and_hzb_resolve_shaders_validate_with_naga() {
        assert_eq!(std::mem::size_of::<SceneCullUniform>(), 288);
        assert_eq!(std::mem::size_of::<SceneCullStats>(), 16);
        for d in [1, 2, 3, 5, 73, 127, 128, 192, 720, 1080, 1280, 1920, 2560] {
            let h = hzb_dim(d);
            assert!(h.is_power_of_two(), "hzb_dim({d}) = {h} not power of two");
            assert!(h <= (d / 2).max(1), "hzb_dim({d}) = {h} exceeded half dim");
            assert!(h * 4 >= d, "hzb_dim({d}) = {h} tap footprint exceeded 4x");
        }
        for (name, src) in [
            ("meshlet_cull.wgsl", include_str!("meshlet_cull.wgsl")),
            ("hzb_resolve.wgsl", include_str!("hzb_resolve.wgsl")),
            ("hzb.wgsl", include_str!("../hzb.wgsl")),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("{name} WGSL parse failed: {}", e.emit_to_string(src)));
            let mut validator = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            );
            validator
                .validate(&module)
                .unwrap_or_else(|e| panic!("{name} WGSL validation failed: {e}"));
        }
    }
}
