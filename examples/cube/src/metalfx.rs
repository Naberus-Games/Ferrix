//! Host-provided macOS `MetalFX` spatial & temporal upscaler backend for `ferrix_render::upscale`.
//!
//! Isolated to the `cube` host binary behind `--features metalfx` so all runtime crates
//! preserve `#![forbid(unsafe_code)]`.
#![allow(unsafe_code)]

use ferrix_render::upscale::{
    Backend, UpscalerBackend, UpscalerConfig, UpscalerError, UpscalerInputs,
};
use objc2::{
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, ProtocolObject},
};
use objc2_metal::{MTLCommandBuffer, MTLCommandQueue, MTLDevice, MTLPixelFormat, MTLTexture};
use wgpu::{Device, Queue, TextureFormat, TextureView};

#[link(name = "MetalFX", kind = "framework")]
unsafe extern "C" {}

const BLIT_WGSL: &str = r"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

struct Out {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var out: Out;
    out.pos = vec4f(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2f(x, y);
    return out;
}

@fragment
fn fs(in: Out) -> @location(0) vec4f {
    return textureSample(src_tex, src_sampler, in.uv);
}
";

struct ScalerHandle(Retained<AnyObject>);

// SAFETY: MetalFX scaler objects are owned exclusively by `MetalFxUpscaler` and mutated only
// under `&mut self` during initialization and command buffer encoding.
unsafe impl Send for ScalerHandle {}
// SAFETY: No shared immutable methods access or mutate the underlying Objective-C object.
unsafe impl Sync for ScalerHandle {}

/// Native Apple Silicon `MetalFX` upscaler implementing [`UpscalerBackend`].
///
/// Supports both `MTLFXTemporalScaler` (when `temporal_mode` is enabled with depth + motion
/// vectors) and `MTLFXSpatialScaler` (for single-frame spatial upscaling).
pub struct MetalFxUpscaler {
    device: Device,
    queue: Queue,
    config: UpscalerConfig,
    temporal_mode: bool,
    scaler: ScalerHandle,
    color_tex: wgpu::Texture,
    color_view: TextureView,
    out_tex: wgpu::Texture,
    out_view: TextureView,
    blit_pipeline: wgpu::RenderPipeline,
    blit_sampler: wgpu::Sampler,
    blit_group: wgpu::BindGroup,
}

fn mtl_format(format: TextureFormat) -> Result<MTLPixelFormat, UpscalerError> {
    match format {
        TextureFormat::Bgra8UnormSrgb => Ok(MTLPixelFormat::BGRA8Unorm_sRGB),
        TextureFormat::Rgba8UnormSrgb => Ok(MTLPixelFormat::RGBA8Unorm_sRGB),
        TextureFormat::Rgba16Float => Ok(MTLPixelFormat::RGBA16Float),
        _ => Err(UpscalerError::Unsupported),
    }
}

fn validate_config(device: &Device, config: UpscalerConfig) -> Result<(), UpscalerError> {
    if config
        .input
        .into_iter()
        .zip(config.output)
        .any(|(a, b)| a == 0 || a > b || b > device.limits().max_texture_dimension_2d)
    {
        return Err(UpscalerError::InvalidSize);
    }
    let _ = mtl_format(config.format)?;
    Ok(())
}

fn build_scaler(
    device: &Device,
    config: UpscalerConfig,
    temporal_mode: bool,
) -> Result<ScalerHandle, UpscalerError> {
    let color_fmt = mtl_format(config.format)?;
    let out_fmt = MTLPixelFormat::RGBA16Float;

    // SAFETY: `as_hal::<Metal>` borrows the underlying `MTLDevice` for the lifetime of this guard.
    let hal_dev =
        unsafe { device.as_hal::<wgpu::hal::api::Metal>() }.ok_or(UpscalerError::Unsupported)?;
    let raw_dev: &ProtocolObject<dyn MTLDevice> = hal_dev.raw_device();

    if temporal_mode {
        let cls =
            AnyClass::get(c"MTLFXTemporalScalerDescriptor").ok_or(UpscalerError::Unsupported)?;
        // SAFETY: Class method signature matches `MTLFXTemporalScalerDescriptor.h`.
        let supported: Bool = unsafe { msg_send![cls, supportsDevice: raw_dev] };
        if !supported.as_bool() {
            return Err(UpscalerError::Unsupported);
        }
        // SAFETY: Alloc + init standard NSObject descriptor.
        let desc: Retained<AnyObject> = unsafe {
            let obj: *mut AnyObject = msg_send![cls, alloc];
            let obj: *mut AnyObject = msg_send![obj, init];
            Retained::from_raw(obj).ok_or(UpscalerError::Unsupported)?
        };
        let input_w = config.input[0] as usize;
        let input_h = config.input[1] as usize;
        let output_w = config.output[0] as usize;
        let output_h = config.output[1] as usize;
        // SAFETY: Property setters match `MTLFXTemporalScalerDescriptor` in `MTLFXTemporalScaler.h`.
        let scaler_ptr: *mut AnyObject = unsafe {
            let _: () = msg_send![&*desc, setColorTextureFormat: color_fmt];
            let _: () = msg_send![&*desc, setDepthTextureFormat: MTLPixelFormat::Depth32Float];
            let _: () = msg_send![&*desc, setMotionTextureFormat: MTLPixelFormat::RGBA16Float];
            let _: () = msg_send![&*desc, setOutputTextureFormat: out_fmt];
            let _: () = msg_send![&*desc, setInputWidth: input_w];
            let _: () = msg_send![&*desc, setInputHeight: input_h];
            let _: () = msg_send![&*desc, setOutputWidth: output_w];
            let _: () = msg_send![&*desc, setOutputHeight: output_h];
            let _: () = msg_send![&*desc, setAutoExposureEnabled: Bool::NO];
            let _: () = msg_send![&*desc, setRequiresSynchronousInitialization: Bool::YES];
            msg_send![&*desc, newTemporalScalerWithDevice: raw_dev]
        };
        // SAFETY: `newTemporalScalerWithDevice:` returns a +1 retained object or nil.
        let scaler = unsafe { Retained::from_raw(scaler_ptr) }.ok_or(UpscalerError::Unsupported)?;
        Ok(ScalerHandle(scaler))
    } else {
        let cls =
            AnyClass::get(c"MTLFXSpatialScalerDescriptor").ok_or(UpscalerError::Unsupported)?;
        // SAFETY: Class method signature matches `MTLFXSpatialScalerDescriptor.h`.
        let supported: Bool = unsafe { msg_send![cls, supportsDevice: raw_dev] };
        if !supported.as_bool() {
            return Err(UpscalerError::Unsupported);
        }
        // SAFETY: Alloc + init standard NSObject descriptor.
        let desc: Retained<AnyObject> = unsafe {
            let obj: *mut AnyObject = msg_send![cls, alloc];
            let obj: *mut AnyObject = msg_send![obj, init];
            Retained::from_raw(obj).ok_or(UpscalerError::Unsupported)?
        };
        let input_w = config.input[0] as usize;
        let input_h = config.input[1] as usize;
        let output_w = config.output[0] as usize;
        let output_h = config.output[1] as usize;
        let processing_mode: isize = if config.format == TextureFormat::Rgba16Float {
            2 // MTLFXSpatialScalerColorProcessingModeHDR
        } else {
            0 // MTLFXSpatialScalerColorProcessingModePerceptual (sRGB)
        };
        // SAFETY: Property setters match `MTLFXSpatialScalerDescriptor` in `MTLFXSpatialScaler.h`.
        let scaler_ptr: *mut AnyObject = unsafe {
            let _: () = msg_send![&*desc, setColorTextureFormat: color_fmt];
            let _: () = msg_send![&*desc, setOutputTextureFormat: color_fmt];
            let _: () = msg_send![&*desc, setInputWidth: input_w];
            let _: () = msg_send![&*desc, setInputHeight: input_h];
            let _: () = msg_send![&*desc, setOutputWidth: output_w];
            let _: () = msg_send![&*desc, setOutputHeight: output_h];
            let _: () = msg_send![&*desc, setColorProcessingMode: processing_mode];
            msg_send![&*desc, newSpatialScalerWithDevice: raw_dev]
        };
        // SAFETY: `newSpatialScalerWithDevice:` returns a +1 retained object or nil.
        let scaler = unsafe { Retained::from_raw(scaler_ptr) }.ok_or(UpscalerError::Unsupported)?;
        Ok(ScalerHandle(scaler))
    }
}

fn create_textures(
    device: &Device,
    queue: &Queue,
    config: UpscalerConfig,
    temporal_mode: bool,
    blit_pipeline: &wgpu::RenderPipeline,
    blit_sampler: &wgpu::Sampler,
) -> (
    wgpu::Texture,
    TextureView,
    wgpu::Texture,
    TextureView,
    wgpu::BindGroup,
) {
    let color_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("MetalFX input color"),
        size: wgpu::Extent3d {
            width: config.input[0],
            height: config.input[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: config.format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let (out_format, out_usage) = if temporal_mode {
        (
            TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        )
    } else {
        (
            config.format,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        )
    };
    let out_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("MetalFX output"),
        size: wgpu::Extent3d {
            width: config.output[0],
            height: config.output[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: out_format,
        usage: out_usage,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let out_view = out_tex.create_view(&wgpu::TextureViewDescriptor::default());

    // Touch `out_tex` once via wgpu so wgpu's TextureInitTracker marks it initialized and never
    // zero-clears MetalFX's output right before the fullscreen blit pass reads it.
    let mut init_enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("MetalFX init out_tex"),
    });
    {
        let _ = init_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("MetalFX out_tex init"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    queue.submit([init_enc.finish()]);

    let blit_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("MetalFX blit bindings"),
        layout: &blit_pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&out_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(blit_sampler),
            },
        ],
    });
    (color_tex, color_view, out_tex, out_view, blit_group)
}

fn build_blit_pipeline(device: &Device, format: TextureFormat) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("MetalFX blit"),
        source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("MetalFX output blit"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            targets: &[Some(format.into())],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

impl MetalFxUpscaler {
    /// Construct a `MetalFX` upscaler (`temporal_mode = true` for `MTLFXTemporalScaler`,
    /// `false` for `MTLFXSpatialScaler`).
    ///
    /// # Errors
    /// Returns [`UpscalerError::Unsupported`] if `MetalFX` is unavailable on this GPU.
    pub fn new(
        device: &Device,
        queue: &Queue,
        config: UpscalerConfig,
        temporal_mode: bool,
    ) -> Result<Self, UpscalerError> {
        validate_config(device, config)?;
        let scaler = build_scaler(device, config, temporal_mode)?;
        let blit_pipeline = build_blit_pipeline(device, config.format);
        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("MetalFX blit sampler"),
            min_filter: wgpu::FilterMode::Nearest,
            mag_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let (color_tex, color_view, out_tex, out_view, blit_group) = create_textures(
            device,
            queue,
            config,
            temporal_mode,
            &blit_pipeline,
            &blit_sampler,
        );
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            config,
            temporal_mode,
            scaler,
            color_tex,
            color_view,
            out_tex,
            out_view,
            blit_pipeline,
            blit_sampler,
            blit_group,
        })
    }
}

impl UpscalerBackend for MetalFxUpscaler {
    fn backend(&self) -> Backend {
        Backend::MetalFx
    }

    fn config(&self) -> UpscalerConfig {
        self.config
    }

    fn color(&self) -> &TextureView {
        &self.color_view
    }

    fn initialize(&mut self, device: &Device, config: UpscalerConfig) -> Result<(), UpscalerError> {
        validate_config(device, config)?;
        let scaler = build_scaler(device, config, self.temporal_mode)?;
        if self.config.format != config.format {
            self.blit_pipeline = build_blit_pipeline(device, config.format);
        }
        let (color_tex, color_view, out_tex, out_view, blit_group) = create_textures(
            device,
            &self.queue,
            config,
            self.temporal_mode,
            &self.blit_pipeline,
            &self.blit_sampler,
        );
        self.device = device.clone();
        self.config = config;
        self.scaler = scaler;
        self.color_tex = color_tex;
        self.color_view = color_view;
        self.out_tex = out_tex;
        self.out_view = out_view;
        self.blit_group = blit_group;
        Ok(())
    }

    fn evaluate(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        inputs: UpscalerInputs<'_>,
    ) -> Result<(), UpscalerError> {
        self.evaluate_profiled(encoder, inputs, None)
    }

    #[allow(clippy::too_many_lines)]
    fn evaluate_profiled(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        inputs: UpscalerInputs<'_>,
        writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> Result<(), UpscalerError> {
        let out_size = inputs.output.texture().size();
        if [out_size.width, out_size.height] != self.config.output
            || inputs.output.texture().format() != self.config.format
        {
            return Err(UpscalerError::TargetMismatch);
        }

        let input_w = self.config.input[0] as usize;
        let input_h = self.config.input[1] as usize;
        let scaler_obj: &AnyObject = &self.scaler.0;

        // Scope each `as_hal` guard separately so wgpu-core's snatch lock is never acquired
        // recursively across textures or while mutably borrowing the command encoder.
        {
            // SAFETY: Borrows the Metal color texture; MetalFX retains it until the next call.
            let color_hal = unsafe { self.color_tex.as_hal::<wgpu::hal::api::Metal>() }
                .ok_or(UpscalerError::Unsupported)?;
            let color_mtl: &ProtocolObject<dyn MTLTexture> = color_hal.raw_handle();
            // SAFETY: Matches `setColorTexture:` on both `MTLFXSpatialScaler` and `MTLFXTemporalScaler`.
            unsafe {
                let _: () = msg_send![scaler_obj, setColorTexture: color_mtl];
            }
        }
        {
            // SAFETY: Borrows the Metal output texture; MetalFX retains it until the next call.
            let out_hal = unsafe { self.out_tex.as_hal::<wgpu::hal::api::Metal>() }
                .ok_or(UpscalerError::Unsupported)?;
            let out_mtl: &ProtocolObject<dyn MTLTexture> = out_hal.raw_handle();
            // SAFETY: Matches `setOutputTexture:` on both `MTLFXSpatialScaler` and `MTLFXTemporalScaler`.
            unsafe {
                let _: () = msg_send![scaler_obj, setOutputTexture: out_mtl];
            }
        }

        if self.temporal_mode {
            let temporal = inputs.temporal.ok_or(UpscalerError::Unsupported)?;
            let depth_size = temporal.depth.texture().size();
            let motion_size = temporal.motion.texture().size();
            if [depth_size.width, depth_size.height] != self.config.input
                || [motion_size.width, motion_size.height] != self.config.input
            {
                return Err(UpscalerError::TargetMismatch);
            }
            {
                let depth_hal =
                    unsafe { temporal.depth.texture().as_hal::<wgpu::hal::api::Metal>() }
                        .ok_or(UpscalerError::Unsupported)?;
                let depth_mtl: &ProtocolObject<dyn MTLTexture> = depth_hal.raw_handle();
                // SAFETY: Matches `setDepthTexture:` on `MTLFXTemporalScalerBase`.
                unsafe {
                    let _: () = msg_send![scaler_obj, setDepthTexture: depth_mtl];
                }
            }
            {
                let motion_hal =
                    unsafe { temporal.motion.texture().as_hal::<wgpu::hal::api::Metal>() }
                        .ok_or(UpscalerError::Unsupported)?;
                let motion_mtl: &ProtocolObject<dyn MTLTexture> = motion_hal.raw_handle();
                // SAFETY: Matches `setMotionTexture:` on `MTLFXTemporalScalerBase`.
                unsafe {
                    let _: () = msg_send![scaler_obj, setMotionTexture: motion_mtl];
                }
            }
            // SAFETY: Selectors match `MTLFXTemporalScalerBase`.
            unsafe {
                let _: () = msg_send![scaler_obj, setInputContentWidth: input_w];
                let _: () = msg_send![scaler_obj, setInputContentHeight: input_h];
                let _: () = msg_send![scaler_obj, setJitterOffsetX: temporal.jitter[0]];
                let _: () = msg_send![scaler_obj, setJitterOffsetY: temporal.jitter[1]];
                let _: () = msg_send![scaler_obj, setMotionVectorScaleX: 1.0_f32];
                let _: () = msg_send![scaler_obj, setMotionVectorScaleY: 1.0_f32];
                let _: () = msg_send![scaler_obj, setDepthReversed: Bool::NO];
                let _: () = msg_send![scaler_obj, setReset: Bool::new(temporal.reset)];
            }
        } else {
            // SAFETY: Selectors match `MTLFXSpatialScalerBase`.
            unsafe {
                let _: () = msg_send![scaler_obj, setInputContentWidth: input_w];
                let _: () = msg_send![scaler_obj, setInputContentHeight: input_h];
            }
        }

        // Commit MetalFX work directly onto wgpu's underlying FIFO `MTLCommandQueue` so it runs
        // strictly after the submitted scene render pass and before the subsequent blit pass
        // without mixing wgpu and raw HAL encoding on the same `CommandEncoder`.
        // SAFETY: `as_hal::<Metal>` borrows the queue guard; `commandBuffer` returns a fresh
        // Metal command buffer on the same queue which we encode and commit before dropping.
        let dispatched = unsafe {
            self.queue
                .as_hal::<wgpu::hal::api::Metal>()
                .is_some_and(|hal_q| {
                    let raw_q: &ProtocolObject<dyn MTLCommandQueue> = hal_q.as_raw();
                    let Some(cmd_buf) = raw_q.commandBuffer() else {
                        return false;
                    };
                    let raw_cb: &ProtocolObject<dyn MTLCommandBuffer> = &cmd_buf;
                    let _: () = msg_send![scaler_obj, encodeToCommandBuffer: raw_cb];
                    raw_cb.commit();
                    true
                })
        };
        if !dispatched {
            return Err(UpscalerError::Unsupported);
        }

        // Copy linear RGBA16Float MetalFX output into the display target (hardware sRGB encode).
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("MetalFX blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: inputs.output,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.blit_pipeline);
        pass.set_bind_group(0, &self.blit_group, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_render::{camera, upscale, visibility::VisibilityRenderer};

    #[test]
    #[allow(clippy::too_many_lines)]
    #[ignore = "requires macOS Metal GPU with MetalFX support"]
    fn metalfx_spatial_and_temporal_upscale_produce_valid_pixels_and_resize() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
        let format = TextureFormat::Rgba8UnormSrgb;
        let config = UpscalerConfig::quality([512, 384], format);

        // 1. Spatial MetalFX via `upscale::select` host provider.
        let dev_ref = &device;
        let queue_ref = &queue;
        let mut spatial = upscale::select(&device, config, |backend| {
            (backend == Backend::MetalFx)
                .then(|| MetalFxUpscaler::new(dev_ref, queue_ref, config, false).ok())
                .flatten()
                .map(|s| Box::new(s) as Box<dyn UpscalerBackend>)
        })
        .unwrap();
        assert_eq!(spatial.backend(), Backend::MetalFx);

        let out_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("MetalFX test output"),
            size: wgpu::Extent3d {
                width: 512,
                height: 384,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let out_view = out_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let _clear = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("MetalFX input fill"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: spatial.color(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.85,
                            g: 0.25,
                            b: 0.15,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        queue.submit([enc.finish()]);
        let mut blit_enc =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        spatial
            .evaluate(
                &mut blit_enc,
                UpscalerInputs {
                    output: &out_view,
                    temporal: None,
                },
            )
            .unwrap();
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("MetalFX spatial readback"),
            size: 512 * 384 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        blit_enc.copy_texture_to_buffer(
            out_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(512 * 4),
                    rows_per_image: Some(384),
                },
            },
            wgpu::Extent3d {
                width: 512,
                height: 384,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([blit_enc.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let px = slice.get_mapped_range().unwrap();
        let center = (192 * 512 + 256) * 4;
        assert!(
            px[center] > 180 && px[center] > px[center + 1] && px[center] > px[center + 2],
            "expected warm red spatial MetalFX center pixel, got {:?}",
            &px[center..center + 4]
        );
        drop(px);
        readback.unmap();

        // 2. Temporal MetalFX with Visibility depth + motion + jitter + reset + resize.
        let mut temporal = MetalFxUpscaler::new(&device, &queue, config, true).unwrap();
        let [rw, rh] = temporal.config().input;
        let vis = VisibilityRenderer::new_temporal(&device, None, format, rw, rh)
            .expect("visibility temporal renderer");
        let vp = camera(512.0 / 384.0);

        let temp_readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("MetalFX temporal readback"),
            size: 512 * 384 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        for frame in 0..3 {
            let mut scene_enc =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            #[allow(clippy::cast_precision_loss)]
            let model = ferrix_core::prelude::Mat4::from_rotation_y(frame as f32 * 0.2);
            vis.encode_with_camera(&mut scene_enc, &queue, temporal.color(), model, vp);
            queue.submit([scene_enc.finish()]);
            let mut blit_enc =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            temporal
                .evaluate(
                    &mut blit_enc,
                    UpscalerInputs {
                        output: &out_view,
                        temporal: vis.temporal_inputs(),
                    },
                )
                .unwrap();
            if frame == 2 {
                blit_enc.copy_texture_to_buffer(
                    out_tex.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &temp_readback,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(512 * 4),
                            rows_per_image: Some(384),
                        },
                    },
                    wgpu::Extent3d {
                        width: 512,
                        height: 384,
                        depth_or_array_layers: 1,
                    },
                );
            }
            queue.submit([blit_enc.finish()]);
        }
        let tslice = temp_readback.slice(..);
        let (ttx, trx) = std::sync::mpsc::channel();
        tslice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = ttx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        trx.recv().unwrap().unwrap();
        let tpx = tslice.get_mapped_range().unwrap();
        let non_dark = tpx
            .chunks_exact(4)
            .filter(|c| c[0] > 40 || c[1] > 40 || c[2] > 40)
            .count();
        assert!(
            non_dark > 500,
            "expected lit cube pixels from temporal MetalFX, found only {non_dark} bright pixels"
        );
        drop(tpx);
        temp_readback.unmap();

        // Resize check.
        let resized = UpscalerConfig::quality([640, 480], format);
        temporal.initialize(&device, resized).unwrap();
        assert_eq!(temporal.config(), resized);
    }
}
