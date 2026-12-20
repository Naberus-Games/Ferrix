//! Window-independent first-frame renderer for Ferrix.
pub mod adapter;
pub mod geometry;
mod gi;
pub mod upscale;
pub mod visibility;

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
    pipeline: wgpu::RenderPipeline,
    matrices: [wgpu::Buffer; FRAME_SLOTS],
    groups: [wgpu::BindGroup; FRAME_SLOTS],
    slot: std::cell::Cell<usize>,
    format: TextureFormat,
    targets: Targets,
    color_store: wgpu::StoreOp,
}

impl CubeRenderer {
    /// Create for a nonempty sRGB render target supporting four samples.
    #[must_use]
    pub fn new(device: &Device, format: TextureFormat, width: u32, height: u32) -> Self {
        let shader = device.create_shader_module(scene_shader!("cube.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix cube"),
            layout: None,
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
        let layout = pipeline.get_bind_group_layout(0);
        let matrices: [_; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("View projection and model"),
                size: 128,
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
                    resource: matrices[i].as_entire_binding(),
                }],
            })
        });
        Self {
            pipeline,
            matrices,
            groups,
            slot: std::cell::Cell::new(0),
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
        queue.write_buffer(&self.matrices[slot], 0, bytemuck::cast_slice(&data));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Cube and ground"),
            timestamp_writes: queries.map(|(q, i)| pass_timestamps(q, i)),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.targets.color,
                depth_slice: None,
                resolve_target: Some(target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.008,
                        g: 0.013,
                        b: 0.025,
                        a: 1.0,
                    }),
                    store: self.color_store,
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
        pass.set_bind_group(0, &self.groups[slot], &[]);
        pass.draw(0..42, 0..1);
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
