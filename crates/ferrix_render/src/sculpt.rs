//! GPU compute-accelerated digital sculpting pass for Ferrix M8.
//!
//! Executes Clay, Flatten, Pinch, Grab, Smooth, and Crease brushes in parallel
//! on vertex storage buffers with `@workgroup_size(64)` and optional CSR 1-ring
//! neighbor lists for GPU Laplacian smoothing.

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

/// WGSL source for the GPU sculpting compute shader.
pub const SCULPT_WGSL: &str = include_str!("sculpt.wgsl");

/// GPU-side sculpt vertex layout matching `sculpt.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct SculptVertex {
    pub position: [f32; 4],
    pub normal: [f32; 4],
}

/// GPU-side brush uniform block matching `sculpt.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct SculptUniforms {
    pub center_radius: [f32; 4],
    pub delta_strength: [f32; 4],
    pub area_pos_pad: [f32; 4],
    pub area_norm_pad: [f32; 4],
    pub counts: [u32; 4],
}

/// Brush ID constants synchronized with `sculpt.wgsl`.
pub mod brush_id {
    pub const CLAY: u32 = 0;
    pub const FLATTEN: u32 = 1;
    pub const PINCH: u32 = 2;
    pub const GRAB: u32 = 3;
    pub const SMOOTH: u32 = 4;
    pub const CREASE: u32 = 5;
}

/// GPU-resident buffers passed to [`GpuSculptPipeline::encode_stroke`].
pub struct SculptBuffers<'a> {
    pub uniforms: &'a wgpu::Buffer,
    pub src: &'a wgpu::Buffer,
    pub dst: &'a wgpu::Buffer,
    pub neighbor_offsets: &'a wgpu::Buffer,
    pub neighbor_indices: &'a wgpu::Buffer,
}

/// Reusable compute pipeline for GPU-resident sculpting strokes.
pub struct GpuSculptPipeline {
    pipeline: wgpu::ComputePipeline,
    bind_group_layout: wgpu::BindGroupLayout,
}

impl GpuSculptPipeline {
    /// Compile the sculpting compute shader and bind group layout.
    #[must_use]
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ferrix_render::sculpt"),
            source: wgpu::ShaderSource::Wgsl(SCULPT_WGSL.into()),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sculpt_bgl"),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sculpt_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("sculpt_compute_pipeline"),
            layout: Some(&layout),
            module: &shader,
            entry_point: Some("sculpt_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        Self {
            pipeline,
            bind_group_layout,
        }
    }

    /// Encode a zero-readback GPU sculpting dispatch directly between GPU-resident buffers.
    pub fn encode_stroke(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        buffers: &SculptBuffers<'_>,
        vertex_count: u32,
    ) {
        if vertex_count == 0 {
            return;
        }
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sculpt_bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffers.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: buffers.src.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: buffers.dst.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buffers.neighbor_offsets.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: buffers.neighbor_indices.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("sculpt_compute_pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(vertex_count.div_ceil(64), 1, 1);
    }

    /// Upload `vertices`, dispatch one GPU compute sculpt stroke, and read back updated vertices.
    ///
    /// Intended for offline/MCP sculpting sync and tests; interactive viewports should keep
    /// buffers GPU-resident and call [`Self::encode_stroke`].
    ///
    /// # Errors
    /// Returns an error if GPU buffer mapping fails.
    #[allow(clippy::cast_possible_truncation)]
    pub fn run_stroke_sync(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vertices: &mut [SculptVertex],
        neighbor_offsets: &[u32],
        neighbor_indices: &[u32],
        uniforms: &SculptUniforms,
    ) -> Result<(), String> {
        if vertices.is_empty() {
            return Ok(());
        }
        let byte_len = std::mem::size_of_val(vertices) as u64;
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sculpt_uniforms"),
            contents: bytemuck::bytes_of(uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let src_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sculpt_src"),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let dst_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sculpt_dst"),
            size: byte_len,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let offsets_data = if neighbor_offsets.len() == vertices.len() + 1 {
            neighbor_offsets
        } else {
            &[0u32, 0u32]
        };
        let indices_data = if neighbor_indices.is_empty() {
            &[0u32]
        } else {
            neighbor_indices
        };
        let neighbor_offsets_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sculpt_neighbor_offsets"),
            contents: bytemuck::cast_slice(offsets_data),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let neighbor_indices_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sculpt_neighbor_indices"),
            contents: bytemuck::cast_slice(indices_data),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sculpt_readback"),
            size: byte_len,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("sculpt_encoder"),
        });
        self.encode_stroke(
            device,
            &mut encoder,
            &SculptBuffers {
                uniforms: &uniform_buf,
                src: &src_buf,
                dst: &dst_buf,
                neighbor_offsets: &neighbor_offsets_buf,
                neighbor_indices: &neighbor_indices_buf,
            },
            vertices.len() as u32,
        );
        encoder.copy_buffer_to_buffer(&dst_buf, 0, &readback, 0, byte_len);
        queue.submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| format!("sculpt readback channel error: {e}"))?
            .map_err(|e| format!("sculpt readback map error: {e}"))?;
        let data = slice
            .get_mapped_range()
            .map_err(|e| format!("sculpt readback view error: {e}"))?;
        vertices.copy_from_slice(bytemuck::cast_slice(&data));
        drop(data);
        readback.unmap();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sculpt_uniform_and_vertex_alignment_match_wgsl() {
        assert_eq!(std::mem::size_of::<SculptVertex>(), 32);
        assert_eq!(std::mem::size_of::<SculptUniforms>(), 80);
        assert!(SCULPT_WGSL.contains("fn sculpt_main"));
    }

    #[test]
    #[ignore = "requires GPU adapter"]
    fn gpu_sculpt_grab_and_clay_displace_vertices() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .expect("GPU adapter required");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("device");
        let pipe = GpuSculptPipeline::new(&device);
        let mut verts = vec![
            SculptVertex {
                position: [0.0, 1.0, 0.0, 1.0],
                normal: [0.0, 1.0, 0.0, 0.0],
            },
            SculptVertex {
                position: [5.0, 0.0, 0.0, 1.0],
                normal: [1.0, 0.0, 0.0, 0.0],
            },
        ];
        let uniforms = SculptUniforms {
            center_radius: [0.0, 1.0, 0.0, 1.0],
            delta_strength: [0.0, 0.5, 0.0, 1.0],
            area_pos_pad: [0.0, 1.0, 0.0, 0.0],
            area_norm_pad: [0.0, 1.0, 0.0, 0.0],
            counts: [2, brush_id::GRAB, 0, 0],
        };
        pipe.run_stroke_sync(&device, &queue, &mut verts, &[0, 0, 0], &[], &uniforms)
            .unwrap();
        assert!((verts[0].position[1] - 1.5).abs() < 1e-4);
        assert!((verts[1].position[1] - 0.0).abs() < 1e-4);
    }
}
