//! Window-independent first-frame renderer for Ferrix.
pub mod adapter;
pub mod character;
pub mod cull;
pub mod geometry;
mod gi;
pub mod scene;
pub mod sculpt;
pub mod terrain_paging;
pub mod upscale;
pub mod visibility;
pub mod vtex;

pub use scene::{DebugLine, SceneCullStats};

macro_rules! scene_shader {
    ($file:literal) => {
        wgpu::ShaderModuleDescriptor {
            label: Some($file),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("shade.wgsl"), include_str!($file)).into(),
            ),
        }
    };
}
use scene_shader;

use ferrix_core::prelude::{Mat4, Vec3};
use wgpu::{Device, TextureFormat, TextureView};

const DEPTH: TextureFormat = TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
pub(crate) const FRAME_SLOTS: usize = 3;

/// Preview camera for a positive display aspect ratio.
#[must_use]
pub fn camera(aspect: f32) -> Mat4 {
    let center = Vec3::Y;
    let view =
        glam::camera::rh::view::look_at_mat4(center + Vec3::new(2.4, 1.65, 3.5), center, Vec3::Y);
    // Keep the entire cube in frame in portrait as well as landscape.
    let fov = 2.0 * (0.36 / aspect.min(1.0)).atan();
    glam::camera::rh::proj::directx::perspective(fov, aspect, 0.05, 80.0) * view
}

struct Targets {
    color: TextureView,
    depth: TextureView,
    aspect: f32,
}

impl Targets {
    fn begin<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &TextureView,
        store: wgpu::StoreOp,
        queries: Option<(&wgpu::QuerySet, u32)>,
    ) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Forward MSAA"),
            timestamp_writes: queries.map(|(q, i)| pass_timestamps(q, i)),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                depth_slice: None,
                resolve_target: Some(target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.008,
                        g: 0.013,
                        b: 0.025,
                        a: 1.0,
                    }),
                    store,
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
        })
    }

    #[allow(clippy::cast_precision_loss)] // GPU texture dimensions fit in f32.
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
            color: attachment("MSAA color", format),
            depth: attachment("Depth", DEPTH),
            aspect: width as f32 / height as f32,
        }
    }
}

/// One cube and a reference grid. The host owns the device and presentation.
pub struct CubeRenderer {
    program: CubeProgram,
    slot: std::cell::Cell<usize>,
    staging: std::cell::RefCell<Vec<u8>>,
    format: TextureFormat,
    targets: Targets,
    color_store: wgpu::StoreOp,
}

const CUBE_SOURCE: &str = concat!(include_str!("shade.wgsl"), include_str!("cube.wgsl"));

/// Maximum number of distinct entity transforms rendered in a single [`scene::SceneRenderer`] pass.
pub const MAX_SCENE_ENTITIES: usize = 16_384;

/// Maximum number of entity transforms rendered in a single [`CubeRenderer`] uniform pass.
const MAX_CUBE_ENTITIES: usize = 256;

/// A validated, size-independent cube pipeline and its uniform ring.
pub struct CubeProgram {
    pipeline: wgpu::RenderPipeline,
    matrices: [wgpu::Buffer; FRAME_SLOTS],
    groups: [wgpu::BindGroup; FRAME_SLOTS],
    stride: u32,
    format: TextureFormat,
}

impl CubeProgram {
    /// Compile a complete viewport shader against the fixed matrix binding.
    /// Passing None restores the built-in shader.
    /// # Errors
    /// Returns the wgpu diagnostic for invalid WGSL or incompatible bindings.
    pub async fn compile(
        device: &Device,
        format: TextureFormat,
        source: Option<&str>,
    ) -> Result<Self, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let program = Self::build(device, format, source.unwrap_or(CUBE_SOURCE));
        match scope.pop().await {
            Some(error) => Err(error.to_string()),
            None => Ok(program),
        }
    }

    fn build(device: &Device, format: TextureFormat, source: &str) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cube.wgsl"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(128);
        let stride = 128u32.div_ceil(align) * align;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Cube matrices"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(128),
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Cube pipeline"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix cube"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[],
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
        });
        let buf_size = u64::from(stride) * MAX_CUBE_ENTITIES as u64;
        let matrices: [_; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("View projection and model"),
                size: buf_size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Cube matrices"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &matrices[i],
                        offset: 0,
                        size: wgpu::BufferSize::new(128),
                    }),
                }],
            })
        });
        Self {
            pipeline,
            matrices,
            groups,
            stride,
            format,
        }
    }
}

impl CubeRenderer {
    /// Install a program compiled on this device for this target format.
    /// # Panics
    /// Panics on an incompatible output format.
    pub fn install(&mut self, program: CubeProgram) {
        assert_eq!(program.format, self.format);
        self.program = program;
    }

    /// Create for a nonempty sRGB render target supporting four samples.
    #[must_use]
    pub fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Self {
        Self {
            program: CubeProgram::build(device, format, CUBE_SOURCE),
            slot: std::cell::Cell::new(0),
            staging: std::cell::RefCell::new(Vec::new()),
            format,
            targets: Targets::new(device, format, width, height),
            // ANGLE on Parallels resolves discarded MSAA color to all-zero pixels.
            color_store: if device.adapter_info().name.starts_with("ANGLE (") {
                wgpu::StoreOp::Store
            } else {
                wgpu::StoreOp::Discard
            },
        }
    }

    /// Rebuild only size-dependent resources. Skip drawing while minimized.
    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.targets = Targets::new(device, self.format, width, height);
        }
    }

    /// Submit a frame to a matching single-sample target.
    pub fn draw(&self, device: &Device, queue: &wgpu::Queue, target: &TextureView, model: Mat4) {
        self.draw_with_camera(device, queue, target, model, camera(self.targets.aspect));
    }

    /// Encode a frame into an existing command encoder using a host-controlled camera.
    pub fn encode_with_camera(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &TextureView,
        model: Mat4,
        view_projection: Mat4,
    ) {
        self.encode_profiled(encoder, queue, target, model, view_projection, None);
    }

    /// Encode with optional pass boundary timestamps starting at the supplied index.
    /// Provide two slots for forward rendering or four for visibility.
    pub fn encode_profiled(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &TextureView,
        model: Mat4,
        view_projection: Mat4,
        queries: Option<(&wgpu::QuerySet, u32)>,
    ) {
        let slot = self.slot.get();
        self.slot.set((slot + 1) % FRAME_SLOTS);
        let data = [view_projection.to_cols_array(), model.to_cols_array()];
        queue.write_buffer(&self.program.matrices[slot], 0, bytemuck::cast_slice(&data));
        let mut pass = self
            .targets
            .begin(encoder, target, self.color_store, queries);
        pass.set_pipeline(&self.program.pipeline);
        pass.set_bind_group(0, &self.program.groups[slot], &[0]);
        pass.draw(0..42, 0..1);
    }

    /// Encode a ground grid plus up to `256` transforms in one render pass.
    pub fn encode_scene_with_camera(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &TextureView,
        models: &[Mat4],
        view_projection: Mat4,
    ) {
        let slot = self.slot.get();
        self.slot.set((slot + 1) % FRAME_SLOTS);
        let stride = self.program.stride as usize;
        let count = models.len().min(MAX_CUBE_ENTITIES);
        let vp_cols = view_projection.to_cols_array();
        if count == 0 {
            let data = [vp_cols, Mat4::ZERO.to_cols_array()];
            queue.write_buffer(&self.program.matrices[slot], 0, bytemuck::cast_slice(&data));
            let mut pass = self.targets.begin(encoder, target, self.color_store, None);
            pass.set_pipeline(&self.program.pipeline);
            pass.set_bind_group(0, &self.program.groups[slot], &[0]);
            pass.draw(36..42, 0..1);
            return;
        }
        let mut staging = self.staging.borrow_mut();
        staging.resize(count * stride, 0);
        for (i, model) in models.iter().take(count).enumerate() {
            let data = [vp_cols, model.to_cols_array()];
            let bytes = bytemuck::cast_slice(&data);
            let offset = i * stride;
            staging[offset..offset + 128].copy_from_slice(bytes);
        }
        queue.write_buffer(&self.program.matrices[slot], 0, &staging[..count * stride]);
        let mut pass = self.targets.begin(encoder, target, self.color_store, None);
        pass.set_pipeline(&self.program.pipeline);
        pass.set_bind_group(0, &self.program.groups[slot], &[0]);
        pass.draw(0..42, 0..1);
        for i in 1..count {
            #[allow(clippy::cast_possible_truncation)]
            let dyn_offset = (i * stride) as u32;
            pass.set_bind_group(0, &self.program.groups[slot], &[dyn_offset]);
            pass.draw(0..36, 0..1);
        }
    }

    /// Render a multi-entity scene from a host-controlled camera.
    pub fn draw_scene_with_camera(
        &self,
        device: &Device,
        queue: &wgpu::Queue,
        target: &TextureView,
        models: &[Mat4],
        view_projection: Mat4,
    ) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.encode_scene_with_camera(&mut encoder, queue, target, models, view_projection);
        queue.submit([encoder.finish()]);
    }

    /// Render from a host-controlled camera with a zero-to-one depth range.
    pub fn draw_with_camera(
        &self,
        device: &Device,
        queue: &wgpu::Queue,
        target: &TextureView,
        model: Mat4,
        view_projection: Mat4,
    ) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.encode_with_camera(&mut encoder, queue, target, model, view_projection);
        queue.submit([encoder.finish()]);
    }
}

fn pass_timestamps(query_set: &wgpu::QuerySet, start: u32) -> wgpu::RenderPassTimestampWrites<'_> {
    wgpu::RenderPassTimestampWrites {
        query_set,
        beginning_of_pass_write_index: Some(start),
        end_of_pass_write_index: Some(start + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_frames_cube_in_both_orientations() {
        for aspect in [0.5, 1.0, 16.0 / 9.0] {
            let vp = camera(aspect);
            for x in [-0.5, 0.5] {
                for y in [0.5, 1.5] {
                    for z in [-0.5, 0.5] {
                        let p = vp.project_point3(Vec3::new(x, y, z));
                        assert!(p.x.abs() < 1.0 && p.y.abs() < 1.0 && (0.0..1.0).contains(&p.z));
                    }
                }
            }
        }
    }
}
