//! GPU-driven meshlet DAG LOD + frustum culling integrated directly into `SceneRenderer`
//! via `RenderPass::draw_indexed_indirect`.

use crate::{cull::extract_frustum_planes, geometry};
use bytemuck::{Pod, Zeroable};
use ferrix_core::prelude::{Mat4, Vec3};
use std::collections::HashMap;
use wgpu::{Device, Queue, util::DeviceExt};

const MAX_INDIRECT_DRAWS: usize = 256;
const INITIAL_INDEX_CAPACITY: usize = 262_144; // 1 MB of u32 indices

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SceneCullUniform {
    model: [f32; 16],
    planes: [[f32; 4]; 6],
    camera_proj: [f32; 4],
    params: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SceneCluster {
    bounds: [f32; 4],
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
    clusters_buf: wgpu::Buffer,
    src_indices_buf: wgpu::Buffer,
    cluster_count: u32,
    /// Worst-case index count if every base triangle survives culling.
    max_indices: u32,
}

impl MeshletPart {
    /// Cook `positions` and `indices` into a GPU meshlet DAG on the asset worker thread.
    /// Returns `None` for tiny meshes (< 64 triangles) where a single static draw is cheaper.
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn cook(device: &Device, positions: &[[f32; 3]], indices: &[u32]) -> Option<Self> {
        if indices.len() < 192 {
            return None;
        }
        let cooked = geometry::cook(positions, indices).ok()?;
        if cooked.meshlets.is_empty() {
            return None;
        }
        let mut gpu_clusters = Vec::with_capacity(cooked.meshlets.len());
        let mut src_indices = Vec::new();
        let mut max_indices = 0u32;

        for m in &cooked.meshlets {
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
            let prod_err = m.producer.map_or(-1.0, |t| cooked.transitions[t].error);
            let cons_err = m.consumer.map_or(1e20, |t| cooked.transitions[t].error);
            gpu_clusters.push(SceneCluster {
                bounds: [m.center[0], m.center[1], m.center[2], m.radius.max(0.001)],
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
            clusters_buf,
            src_indices_buf,
            cluster_count: gpu_clusters.len() as u32,
            max_indices: max_indices.max(indices.len() as u32),
        })
    }
}

/// Shared GPU meshlet culling state owned by `SceneRenderer` (zero per-frame heap allocations).
pub(super) struct SceneMeshletCuller {
    pipeline: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    uniform_stride: u32,
    draw_args: wgpu::Buffer,
    visible_indices: wgpu::Buffer,
    index_capacity: usize,
    /// Map `(object_index, part_index) -> arg_slot` for the current frame's main pass.
    slots: HashMap<(usize, usize), u32>,
    reset_args: Vec<DrawIndexedIndirect>,
    uniform_staging: Vec<u8>,
}

impl SceneMeshletCuller {
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn new(device: &Device) -> Self {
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
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene meshlet cull pipeline layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Scene meshlet cull"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("cull_scene_meshlets"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene meshlet cull uniforms"),
            size: u64::from(uniform_stride) * MAX_INDIRECT_DRAWS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let draw_args = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Scene draw_indexed_indirect args"),
            size: (MAX_INDIRECT_DRAWS * std::mem::size_of::<DrawIndexedIndirect>()) as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let visible_indices = create_visible_index_buffer(device, INITIAL_INDEX_CAPACITY);

        Self {
            pipeline,
            bgl,
            uniforms,
            uniform_stride,
            draw_args,
            visible_indices,
            index_capacity: INITIAL_INDEX_CAPACITY,
            slots: HashMap::with_capacity(64),
            reset_args: Vec::with_capacity(64),
            uniform_staging: vec![0u8; uniform_stride as usize * MAX_INDIRECT_DRAWS],
        }
    }

    /// Dispatch GPU meshlet culling for all multi-meshlet GLB parts in `objects`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::too_many_arguments,
        clippy::too_many_lines
    )]
    pub(super) fn encode(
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
    ) {
        self.slots.clear();
        self.reset_args.clear();

        let mut total_needed = 0usize;
        for (obj_idx, obj) in objects.iter().enumerate() {
            let Some(parts) = obj.mesh.as_ref().and_then(|k| assets.get(k)) else {
                continue;
            };
            for (part_idx, part) in parts.iter().enumerate() {
                if let Some(mp) = &part.meshlets {
                    if self.reset_args.len() < MAX_INDIRECT_DRAWS {
                        let slot = self.reset_args.len() as u32;
                        let dst_base = total_needed as u32;
                        total_needed += mp.max_indices as usize;
                        self.slots.insert((obj_idx, part_idx), slot);
                        self.reset_args.push(DrawIndexedIndirect {
                            index_count: 0,
                            instance_count: 1,
                            first_index: dst_base,
                            base_vertex: 0,
                            first_instance: 0,
                        });
                    }
                }
            }
        }
        if self.reset_args.is_empty() {
            return;
        }
        if total_needed > self.index_capacity {
            self.index_capacity = total_needed.next_power_of_two();
            self.visible_indices = create_visible_index_buffer(device, self.index_capacity);
        }

        let planes = extract_frustum_planes(view_proj);
        let err_bits = pixel_error.max(0.0).to_bits();
        let stride = self.uniform_stride as usize;
        let u_bytes = std::mem::size_of::<SceneCullUniform>();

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
                let u = SceneCullUniform {
                    model: obj.model.to_cols_array(),
                    planes,
                    camera_proj: [camera_pos.x, camera_pos.y, camera_pos.z, proj_scale],
                    params: [mp.cluster_count, slot, dst_base, err_bits],
                };
                let off = slot as usize * stride;
                self.uniform_staging[off..off + u_bytes].copy_from_slice(bytemuck::bytes_of(&u));
            }
        }

        let draw_count = self.reset_args.len();
        queue.write_buffer(
            &self.uniforms,
            0,
            &self.uniform_staging[..draw_count * stride],
        );
        queue.write_buffer(&self.draw_args, 0, bytemuck::cast_slice(&self.reset_args));

        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Scene GPU meshlet cull"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);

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
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Scene meshlet cull bg"),
                    layout: &self.bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: &self.uniforms,
                                offset: 0,
                                size: wgpu::BufferSize::new(u_bytes as u64),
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
                            resource: self.visible_indices.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: self.draw_args.as_entire_binding(),
                        },
                    ],
                });
                pass.set_bind_group(0, &bg, &[slot * self.uniform_stride]);
                pass.dispatch_workgroups(mp.cluster_count.div_ceil(64), 1, 1);
            }
        }
    }

    pub(super) fn indirect_slot(&self, obj_idx: usize, part_idx: usize) -> Option<u64> {
        self.slots
            .get(&(obj_idx, part_idx))
            .map(|&s| u64::from(s) * std::mem::size_of::<DrawIndexedIndirect>() as u64)
    }

    pub(super) fn draw_args_buffer(&self) -> &wgpu::Buffer {
        &self.draw_args
    }

    pub(super) fn visible_indices_buffer(&self) -> &wgpu::Buffer {
        &self.visible_indices
    }

    /// Number of GPU-culled indirect meshlet draws scheduled in the last frame.
    #[must_use]
    pub(super) fn active_indirect_draws(&self) -> usize {
        self.reset_args.len()
    }
}

fn create_visible_index_buffer(device: &Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Scene meshlet visible indices"),
        size: (capacity * std::mem::size_of::<u32>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDEX,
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
