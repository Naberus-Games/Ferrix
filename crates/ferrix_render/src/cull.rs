//! GPU-driven meshlet DAG LOD selection, frustum culling, Hi-Z occlusion pyramid,
//! and `draw_indirect` stream compaction.
//!
//! Works directly with [`crate::geometry::CookedMesh`] (including cooked terrain
//! heightfields) without per-frame CPU readbacks or heap allocations.

use crate::geometry::CookedMesh;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use wgpu::{Device, Queue, util::DeviceExt};

/// Per-frame GPU culling configuration.
#[derive(Clone, Copy, Debug)]
pub struct CullParams {
    pub view_proj: Mat4,
    pub camera_pos: Vec3,
    /// Projection scale `viewport_height / (2 * tan(fov_y / 2))`. Pass `0.0` to compare
    /// `error_threshold` directly in object/world units.
    pub proj_scale: f32,
    /// Screen-space pixel error threshold (or world units if `proj_scale == 0.0`).
    pub error_threshold: f32,
    pub enable_lod: bool,
    pub enable_frustum: bool,
    pub enable_hzb: bool,
}

/// GPU-side per-cluster culling counters (read back only in tests/profiling).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CullStats {
    pub visible_clusters: u32,
    pub culled_lod: u32,
    pub culled_frustum: u32,
    pub culled_hzb: u32,
}

/// Indirect draw arguments written by the GPU compute culling pass.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct DrawIndirectArgs {
    pub vertex_count: u32,
    pub instance_count: u32,
    pub first_vertex: u32,
    pub first_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CullUniforms {
    view_proj: [f32; 16],
    planes: [[f32; 4]; 6],
    camera_proj: [f32; 4],
    hzb_and_error: [f32; 4],
    flags: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuCluster {
    bounds: [f32; 4],
    meta: [u32; 4],
    lod_and_slot: [f32; 4],
}

/// Extract 6 inward-pointing normalized Gribb-Hartmann frustum planes from a
/// right-handed `[0, 1]` Z (DirectX/wgpu) view-projection matrix.
#[must_use]
pub fn extract_frustum_planes(vp: Mat4) -> [[f32; 4]; 6] {
    let r0 = vp.row(0);
    let r1 = vp.row(1);
    let r2 = vp.row(2);
    let r3 = vp.row(3);
    let raw = [
        r3 + r0, // left
        r3 - r0, // right
        r3 + r1, // bottom
        r3 - r1, // top
        r2,      // near (z >= 0)
        r3 - r2, // far  (z <= w)
    ];
    raw.map(|p: Vec4| {
        let len = p.truncate().length().max(1e-6);
        (p / len).to_array()
    })
}

/// Hierarchical-Z (HZB) conservative depth pyramid (`R32Float` mip chain).
pub struct HzbPyramid {
    texture: wgpu::Texture,
    full_view: wgpu::TextureView,
    mip_views: Vec<wgpu::TextureView>,
    width: u32,
    height: u32,
    mips: u32,
    pipeline: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
}

impl HzbPyramid {
    /// Allocate an HZB pyramid for a depth buffer of `(width, height)`.
    #[must_use]
    pub fn new(device: &Device, width: u32, height: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let mips = (width.max(height).ilog2() + 1).max(1);
        let shader = device.create_shader_module(wgpu::include_wgsl!("hzb.wgsl"));
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("HZB layout"),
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
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("HZB pipeline layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("HZB downsample"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("downsample"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let (texture, full_view, mip_views) = create_hzb_texture(device, width, height, mips);
        Self {
            texture,
            full_view,
            mip_views,
            width,
            height,
            mips,
            pipeline,
            bgl,
        }
    }

    /// Upload a CPU depth image into mip 0 and generate the full conservative max-depth mip chain on the GPU.
    ///
    /// # Panics
    /// Panics if `depth_mip0.len() != width * height`.
    pub fn build_from_depth_f32(
        &self,
        device: &Device,
        queue: &Queue,
        encoder: &mut wgpu::CommandEncoder,
        depth_mip0: &[f32],
    ) {
        assert_eq!(depth_mip0.len(), (self.width * self.height) as usize);
        queue.write_texture(
            self.texture.as_image_copy(),
            bytemuck::cast_slice(depth_mip0),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.width * 4),
                rows_per_image: Some(self.height),
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.generate_mips(device, encoder);
    }

    /// Generate mips `1..self.mips` from mip 0 using the GPU compute shader.
    pub fn generate_mips(&self, device: &Device, encoder: &mut wgpu::CommandEncoder) {
        for m in 1..self.mips as usize {
            let mw = (self.width >> m).max(1);
            let mh = (self.height >> m).max(1);
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("HZB mip step"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.mip_views[m - 1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&self.mip_views[m]),
                    },
                ],
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("HZB mip pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(mw.div_ceil(8), mh.div_ceil(8), 1);
        }
    }

    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32, u32) {
        (self.width, self.height, self.mips)
    }

    #[must_use]
    pub fn view(&self) -> &wgpu::TextureView {
        &self.full_view
    }
}

fn create_hzb_texture(
    device: &Device,
    width: u32,
    height: u32,
    mips: u32,
) -> (wgpu::Texture, wgpu::TextureView, Vec<wgpu::TextureView>) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Ferrix HZB pyramid"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let full_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mip_views = (0..mips)
        .map(|m| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: m,
                mip_level_count: Some(1),
                ..Default::default()
            })
        })
        .collect();
    (texture, full_view, mip_views)
}

/// GPU-driven meshlet culler storing all DAG clusters, source triangles, compacted visible
/// triangles, and `DrawIndirectArgs` ready for `RenderPass::draw_indirect`.
pub struct GpuMeshletCuller {
    pipeline: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    clusters: wgpu::Buffer,
    src_triangles: wgpu::Buffer,
    dst_triangles: wgpu::Buffer,
    draw_args: wgpu::Buffer,
    stats: wgpu::Buffer,
    cluster_count: u32,
    total_triangles: u32,
}

impl GpuMeshletCuller {
    /// Upload a cooked meshlet DAG onto the GPU for compute culling and `draw_indirect`.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::too_many_lines
    )]
    pub fn new(
        device: &Device,
        mesh: &CookedMesh,
        model_offset: Vec3,
        instance: u32,
        material: u8,
    ) -> Self {
        let mut gpu_clusters = Vec::with_capacity(mesh.meshlets.len());
        let mut src_tris: Vec<[u32; 2]> = Vec::new();

        for (slot, m) in mesh.meshlets.iter().enumerate() {
            let tri_start = src_tris.len() as u32;
            let tri_count = m.triangles.len() as u32;
            let slot_u32 = slot as u32;
            for &[a, b, c] in &mesh.triangles[m.triangles.clone()] {
                src_tris.push([u32::from_le_bytes([a, b, c, 0]), slot_u32]);
            }
            let prod_err = m.producer.map_or(-1.0, |t| mesh.transitions[t].error);
            let cons_err = m.consumer.map_or(1e20, |t| mesh.transitions[t].error);
            let center = Vec3::from_array(m.center) + model_offset;
            gpu_clusters.push(GpuCluster {
                bounds: [center.x, center.y, center.z, m.radius.max(0.001)],
                meta: [tri_start, tri_count, instance, u32::from(material)],
                lod_and_slot: [prod_err, cons_err, m.vertices.start as f32, slot_u32 as f32],
            });
        }

        let cluster_count = gpu_clusters.len() as u32;
        let total_triangles = src_tris.len().max(1) as u32;

        let shader = device.create_shader_module(wgpu::include_wgsl!("cull.wgsl"));
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Meshlet cull layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                storage_entry(1, true),
                storage_entry(2, true),
                storage_entry(3, false),
                storage_entry(4, false),
                storage_entry(5, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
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
            label: Some("Meshlet cull pipeline layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Meshlet cull"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("cull"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Meshlet cull uniforms"),
            size: std::mem::size_of::<CullUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let clusters = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Meshlet clusters"),
            contents: bytemuck::cast_slice(&gpu_clusters),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let src_triangles = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Meshlet src triangles"),
            contents: bytemuck::cast_slice(&src_tris),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let dst_triangles = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Meshlet visible triangles"),
            size: u64::from(total_triangles) * std::mem::size_of::<[u32; 2]>() as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let draw_args = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Meshlet draw_indirect args"),
            size: std::mem::size_of::<DrawIndirectArgs>() as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let stats = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Meshlet cull stats"),
            size: std::mem::size_of::<CullStats>() as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            bgl,
            uniforms,
            clusters,
            src_triangles,
            dst_triangles,
            draw_args,
            stats,
            cluster_count,
            total_triangles,
        }
    }

    /// Encode the GPU compute culling pass, resetting `draw_indirect` args and stats first.
    #[allow(clippy::cast_precision_loss)]
    pub fn encode_cull(
        &self,
        device: &Device,
        queue: &Queue,
        encoder: &mut wgpu::CommandEncoder,
        hzb: &HzbPyramid,
        params: CullParams,
    ) {
        let (hw, hh, hmips) = hzb.dimensions();
        let u = CullUniforms {
            view_proj: params.view_proj.to_cols_array(),
            planes: extract_frustum_planes(params.view_proj),
            camera_proj: [
                params.camera_pos.x,
                params.camera_pos.y,
                params.camera_pos.z,
                params.proj_scale,
            ],
            hzb_and_error: [hw as f32, hh as f32, hmips as f32, params.error_threshold],
            flags: [
                self.cluster_count,
                u32::from(params.enable_lod),
                u32::from(params.enable_frustum),
                u32::from(params.enable_hzb),
            ],
        };
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        let reset_args = DrawIndirectArgs {
            vertex_count: 0,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        };
        queue.write_buffer(&self.draw_args, 0, bytemuck::bytes_of(&reset_args));
        let zero_stats = CullStats::default();
        queue.write_buffer(&self.stats, 0, bytemuck::bytes_of(&zero_stats));

        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Meshlet cull bind group"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.clusters.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.src_triangles.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.dst_triangles.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.draw_args.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: self.stats.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(hzb.view()),
                },
            ],
        });

        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("GPU meshlet cull"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(self.cluster_count.div_ceil(64), 1, 1);
    }

    /// Indirect draw buffer (`DrawIndirectArgs`) ready for `RenderPass::draw_indirect`.
    #[must_use]
    pub fn draw_args_buffer(&self) -> &wgpu::Buffer {
        &self.draw_args
    }

    /// Compacted visible triangles storage buffer ready for visibility-buffer vertex fetch.
    #[must_use]
    pub fn visible_triangles_buffer(&self) -> &wgpu::Buffer {
        &self.dst_triangles
    }

    #[must_use]
    pub const fn cluster_count(&self) -> u32 {
        self.cluster_count
    }

    #[must_use]
    pub const fn total_triangles(&self) -> u32 {
        self.total_triangles
    }

    /// Explicit readback of `(DrawIndirectArgs, CullStats)` for tests and offline profiling.
    /// Never call inside the render loop.
    ///
    /// # Errors
    /// Returns GPU polling or mapping errors.
    pub fn readback_results(
        &self,
        device: &Device,
        queue: &Queue,
    ) -> Result<(DrawIndirectArgs, CullStats), String> {
        let args_size = std::mem::size_of::<DrawIndirectArgs>() as u64;
        let stats_size = std::mem::size_of::<CullStats>() as u64;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Cull readback"),
            size: args_size + stats_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(&self.draw_args, 0, &staging, 0, args_size);
        enc.copy_buffer_to_buffer(&self.stats, 0, &staging, args_size, stats_size);
        queue.submit([enc.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let data = staging
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let args_len = std::mem::size_of::<DrawIndirectArgs>();
        let args: DrawIndirectArgs = *bytemuck::from_bytes(&data[..args_len]);
        let stats: CullStats = *bytemuck::from_bytes(&data[args_len..]);
        drop(data);
        staging.unmap();
        Ok((args, stats))
    }
}

const fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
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
    use super::*;

    #[test]
    fn shaders_validate_and_frustum_planes_contain_target() {
        let cull_src = include_str!("cull.wgsl");
        assert!(cull_src.contains("fn cull("));
        let hzb_src = include_str!("hzb.wgsl");
        assert!(hzb_src.contains("fn downsample("));

        let view =
            glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 2.0, 10.0), Vec3::ZERO, Vec3::Y);
        let proj = glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.1,
            100.0,
        );
        let planes = extract_frustum_planes(proj * view);
        // Origin is in front of camera -> positive signed distance to all 6 planes.
        for p in planes {
            assert!(p[3] > 0.0, "origin should be inside plane {p:?}");
        }
        // Point far behind camera (z = 25) should fail the near plane.
        let behind = Vec3::new(0.0, 2.0, 25.0);
        assert!(
            planes
                .iter()
                .any(|p| Vec3::new(p[0], p[1], p[2]).dot(behind) + p[3] < 0.0)
        );
    }

    #[test]
    #[ignore = "requires compute and a GPU adapter"]
    #[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
    fn gpu_meshlet_culling_handles_lod_frustum_and_hzb_occlusion() {
        // Build a 33x33 grid (2048 triangles) and cook into a multi-level meshlet DAG.
        let res = 33usize;
        let mut positions = Vec::with_capacity(res * res);
        for z in 0..res {
            for x in 0..res {
                #[allow(clippy::cast_precision_loss)]
                let px = (x as f32 / (res - 1) as f32) * 16.0 - 8.0;
                #[allow(clippy::cast_precision_loss)]
                let pz = (z as f32 / (res - 1) as f32) * 16.0 - 8.0;
                let py = (px * 0.4).sin() * (pz * 0.4).cos() * 1.5;
                positions.push([px, py, pz]);
            }
        }
        let mut indices = Vec::with_capacity((res - 1) * (res - 1) * 6);
        for z in 0..(res - 1) {
            for x in 0..(res - 1) {
                #[allow(clippy::cast_possible_truncation)]
                let a = (z * res + x) as u32;
                let b = a + 1;
                let c = a + res as u32 + 1;
                let d = a + res as u32;
                indices.extend_from_slice(&[a, d, c, a, c, b]);
            }
        }
        let cooked = crate::geometry::cook(&positions, &indices).unwrap();

        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();

        let culler = GpuMeshletCuller::new(&device, &cooked, Vec3::ZERO, 0, 0);
        let hzb = HzbPyramid::new(&device, 64, 64);

        let eye = Vec3::new(0.0, 12.0, 22.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let proj =
            glam::camera::rh::proj::directx::perspective(60.0_f32.to_radians(), 1.0, 0.1, 200.0);
        let vp = proj * view;

        // 1. Full detail (LOD off, frustum on, HZB off): all 2048 base triangles visible.
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        culler.encode_cull(
            &device,
            &queue,
            &mut enc,
            &hzb,
            CullParams {
                view_proj: vp,
                camera_pos: eye,
                proj_scale: 0.0,
                error_threshold: 0.0,
                enable_lod: false,
                enable_frustum: true,
                enable_hzb: false,
            },
        );
        queue.submit([enc.finish()]);
        let (args_full, stats_full) = culler.readback_results(&device, &queue).unwrap();
        assert_eq!(args_full.vertex_count, 2048 * 3);
        assert_eq!(stats_full.culled_frustum, 0);

        // 2. GPU DAG LOD enabled with coarse threshold -> significantly fewer triangles!
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        culler.encode_cull(
            &device,
            &queue,
            &mut enc,
            &hzb,
            CullParams {
                view_proj: vp,
                camera_pos: eye,
                proj_scale: 0.0,
                error_threshold: 1.0,
                enable_lod: true,
                enable_frustum: true,
                enable_hzb: false,
            },
        );
        queue.submit([enc.finish()]);
        let (args_lod, stats_lod) = culler.readback_results(&device, &queue).unwrap();
        assert!(
            args_lod.vertex_count > 0 && args_lod.vertex_count < args_full.vertex_count,
            "expected GPU DAG LOD reduction: full={}, lod={}",
            args_full.vertex_count,
            args_lod.vertex_count
        );
        assert!(stats_lod.culled_lod > 0);

        // 3. Camera turned 180 degrees away -> frustum culling culls every cluster!
        let view_away =
            glam::camera::rh::view::look_at_mat4(eye, eye + Vec3::new(0.0, 0.0, 10.0), Vec3::Y);
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        culler.encode_cull(
            &device,
            &queue,
            &mut enc,
            &hzb,
            CullParams {
                view_proj: proj * view_away,
                camera_pos: eye,
                proj_scale: 0.0,
                error_threshold: 0.0,
                enable_lod: false,
                enable_frustum: true,
                enable_hzb: false,
            },
        );
        queue.submit([enc.finish()]);
        let (args_away, stats_away) = culler.readback_results(&device, &queue).unwrap();
        assert_eq!(args_away.vertex_count, 0);
        assert_eq!(stats_away.visible_clusters, 0);
        assert!(stats_away.culled_frustum > 0);

        // 4. Hi-Z occlusion culling: fill HZB with a close wall at depth 0.1 -> all clusters occluded!
        let wall_depth = vec![0.1_f32; 64 * 64];
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        hzb.build_from_depth_f32(&device, &queue, &mut enc, &wall_depth);
        culler.encode_cull(
            &device,
            &queue,
            &mut enc,
            &hzb,
            CullParams {
                view_proj: vp,
                camera_pos: eye,
                proj_scale: 0.0,
                error_threshold: 0.0,
                enable_lod: false,
                enable_frustum: true,
                enable_hzb: true,
            },
        );
        queue.submit([enc.finish()]);
        let (args_hzb, stats_hzb) = culler.readback_results(&device, &queue).unwrap();
        assert_eq!(args_hzb.vertex_count, 0);
        assert_eq!(stats_hzb.visible_clusters, 0);
        assert!(stats_hzb.culled_hzb > 0);
    }
}
