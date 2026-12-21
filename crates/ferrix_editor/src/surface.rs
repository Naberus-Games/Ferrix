//! Platform viewport frame transport: zero-copy OS surface bridges with portable fallback.
#[cfg(target_os = "macos")]
pub mod macos;

use ferrix_render::{
    CubeRenderer,
    scene::{SceneEnvironment, SceneLight, SceneObject, SceneRenderer},
};
use image::{Frame, RgbaImage};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportMode {
    #[cfg(target_os = "macos")]
    ZeroCopy,
    Portable,
}

impl TransportMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::ZeroCopy => "IOSurface zero-copy",
            Self::Portable => "CPU transfer",
        }
    }
}

pub enum FramePayload {
    #[cfg(target_os = "macos")]
    Surface(macos::SharedSurface),
    Image(Frame),
}

impl FramePayload {
    /// Inspects the center pixel brightness for `--smoke-test` verification only.
    pub fn center_brightness(&self) -> Result<u8, String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Surface(surface) => surface.center_luma(),
            Self::Image(frame) => {
                let pixels = frame.buffer();
                Ok(pixels.get_pixel(pixels.width() / 2, pixels.height() / 2)[0])
            }
        }
    }
}

pub struct DeliveredFrame {
    pub payload: FramePayload,
    /// Per-frame CPU surface exchange latency (zero-copy handle handoff vs. CPU copy).
    pub exchange: Duration,
    /// Total worker GPU render + synchronization duration.
    pub render_total: Duration,
}

pub enum TargetBackend {
    #[cfg(target_os = "macos")]
    MacZeroCopy {
        converter: macos::Converter,
        ring: Box<macos::SurfaceRing>,
    },
    Portable {
        buffer: wgpu::Buffer,
    },
}

pub struct RenderTarget {
    color_texture: wgpu::Texture,
    render_view: wgpu::TextureView,
    pub(crate) renderer: CubeRenderer,
    pub(crate) scene_renderer: SceneRenderer,
    pub(crate) custom_shader: bool,
    backend: TargetBackend,
}

impl RenderTarget {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mode: TransportMode,
        width: u32,
        height: u32,
        previous: Option<Self>,
    ) -> Result<Self, String> {
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let (usage, view_formats): (wgpu::TextureUsages, &[wgpu::TextureFormat]) = match mode {
            #[cfg(target_os = "macos")]
            TransportMode::ZeroCopy => (
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                &[wgpu::TextureFormat::Bgra8Unorm],
            ),
            TransportMode::Portable => (
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                &[],
            ),
        };
        let color_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Viewport"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats,
            texture_binding_view_dimension: None,
        });
        let render_view = color_texture.create_view(&wgpu::TextureViewDescriptor::default());

        let (renderer, scene_renderer, custom_shader, prev_backend) =
            if let Some(mut old) = previous {
                old.renderer.resize(device, width, height);
                old.scene_renderer.resize(device, width, height);
                (
                    old.renderer,
                    old.scene_renderer,
                    old.custom_shader,
                    Some(old.backend),
                )
            } else {
                (
                    CubeRenderer::new(device, format, width, height),
                    SceneRenderer::new(device, queue, format, width, height),
                    false,
                    None,
                )
            };

        let backend = match mode {
            #[cfg(target_os = "macos")]
            TransportMode::ZeroCopy => {
                let converter = match prev_backend {
                    Some(TargetBackend::MacZeroCopy { converter, .. }) => converter,
                    _ => macos::Converter::new(device),
                };
                let sample_view = color_texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("Viewport sRGB-raw view"),
                    format: Some(wgpu::TextureFormat::Bgra8Unorm),
                    ..Default::default()
                });
                let ring = Box::new(macos::SurfaceRing::new(
                    device,
                    &converter,
                    &sample_view,
                    width,
                    height,
                )?);
                TargetBackend::MacZeroCopy { converter, ring }
            }
            TransportMode::Portable => {
                let _ = prev_backend;
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Viewport transfer"),
                    size: u64::from(width) * u64::from(height) * 4,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                TargetBackend::Portable { buffer }
            }
        };

        Ok(Self {
            color_texture,
            render_view,
            renderer,
            scene_renderer,
            custom_shader,
            backend,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.color_texture.width(), self.color_texture.height())
    }

    #[allow(clippy::cast_precision_loss, clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        objects: &[SceneObject],
        lights: &[SceneLight],
        env: SceneEnvironment,
        camera_pos: ferrix_core::prelude::Vec3,
        view_projection: ferrix_core::prelude::Mat4,
    ) -> Result<DeliveredFrame, String> {
        let total_start = Instant::now();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        if self.custom_shader {
            let models: Vec<_> = objects.iter().map(|o| o.model).collect();
            self.renderer.encode_scene_with_camera(
                &mut encoder,
                queue,
                &self.render_view,
                &models,
                view_projection,
            );
        } else {
            self.scene_renderer.encode(
                &mut encoder,
                queue,
                &self.render_view,
                objects,
                lights,
                env,
                camera_pos,
                view_projection,
            );
        }

        match &mut self.backend {
            #[cfg(target_os = "macos")]
            TargetBackend::MacZeroCopy { converter, ring } => {
                let (surface, exchange) = ring.encode_and_advance(&mut encoder, converter);
                let submission = queue.submit([encoder.finish()]);
                device
                    .poll(wgpu::PollType::Wait {
                        submission_index: submission,
                        timeout: None,
                    })
                    .map_err(|e| e.to_string())?;
                Ok(DeliveredFrame {
                    payload: FramePayload::Surface(surface),
                    exchange,
                    render_total: total_start.elapsed(),
                })
            }
            TargetBackend::Portable { buffer } => {
                let width = self.color_texture.width();
                let height = self.color_texture.height();
                encoder.copy_texture_to_buffer(
                    self.color_texture.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(width * 4),
                            rows_per_image: None,
                        },
                    },
                    self.color_texture.size(),
                );
                let submission = queue.submit([encoder.finish()]);
                let transfer_start = Instant::now();
                buffer.map_async(wgpu::MapMode::Read, .., |_| {});
                device
                    .poll(wgpu::PollType::Wait {
                        submission_index: submission,
                        timeout: None,
                    })
                    .map_err(|e| e.to_string())?;
                let data = buffer
                    .slice(..)
                    .get_mapped_range()
                    .map_err(|e| e.to_string())?
                    .to_vec();
                buffer.unmap();
                let frame = RgbaImage::from_raw(width, height, data)
                    .map(Frame::new)
                    .ok_or("Invalid frame")?;
                let exchange = transfer_start.elapsed();
                Ok(DeliveredFrame {
                    payload: FramePayload::Image(frame),
                    exchange,
                    render_total: total_start.elapsed(),
                })
            }
        }
    }
}

/// Selects the fastest supported viewport transport for the active adapter and device.
#[must_use]
pub fn select_mode(
    backend: wgpu::Backend,
    features: wgpu::Features,
    force_portable: bool,
) -> TransportMode {
    if force_portable {
        return TransportMode::Portable;
    }
    #[cfg(target_os = "macos")]
    {
        if backend == wgpu::Backend::Metal
            && features.contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
        {
            return TransportMode::ZeroCopy;
        }
    }
    let _ = (backend, features);
    TransportMode::Portable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_override_forces_cpu_transfer() {
        let storage_feat = wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        assert_eq!(
            select_mode(wgpu::Backend::Metal, storage_feat, true),
            TransportMode::Portable
        );
        assert_eq!(
            select_mode(wgpu::Backend::Vulkan, storage_feat, false),
            TransportMode::Portable
        );
        assert_eq!(
            select_mode(wgpu::Backend::Metal, wgpu::Features::empty(), false),
            TransportMode::Portable
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_metal_selects_zero_copy_iosurface() {
        assert_eq!(
            select_mode(
                wgpu::Backend::Metal,
                wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
                false,
            ),
            TransportMode::ZeroCopy
        );
    }
}
