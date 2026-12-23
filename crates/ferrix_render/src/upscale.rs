//! Scene reconstruction before native-resolution overlays.
pub mod backends;
mod temporal;
pub use backends::{
    GpuVendor, HaltonJitter, QualityPreset, SdkProbeEnv, SdkRuntimeStatus, TargetArch, TargetOs,
    UpscalerCapability, UpscalerKind, UpscalerProbeReport, UpscalerResolution, halton,
    halton_jitter, halton_jitter_ndc, halton_jitter_phase_count, probe_upscalers,
    probe_upscalers_with_env, select_upscaler,
};
pub use temporal::Temporal;
use wgpu::{Device, TextureFormat, TextureView};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    MetalFx,
    Dlss,
    Fsr,
    Cubic,
    Linear,
    Temporal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpscalerConfig {
    pub input: [u32; 2],
    pub output: [u32; 2],
    pub format: TextureFormat,
}

impl UpscalerConfig {
    /// Two-thirds linear resolution, rounding up for odd or tiny surfaces.
    #[must_use]
    pub fn quality(output: [u32; 2], format: TextureFormat) -> Self {
        Self::for_preset(output, format, QualityPreset::Quality)
    }

    /// Compute render and output dimensions for an explicit [`QualityPreset`].
    #[must_use]
    pub fn for_preset(output: [u32; 2], format: TextureFormat, preset: QualityPreset) -> Self {
        preset.config(output, format)
    }
}

/// Temporal inputs use render-pixel units, current-to-previous motion and
/// zero-to-one device depth. Spatial backends need only scene color.
pub struct TemporalInputs<'a> {
    pub depth: &'a TextureView,
    pub motion: &'a TextureView,
    pub jitter: [f32; 2],
    pub reset: bool,
}

pub struct UpscalerInputs<'a> {
    pub output: &'a TextureView,
    pub temporal: Option<TemporalInputs<'a>>,
}

#[derive(Debug, thiserror::Error)]
pub enum UpscalerError {
    #[error("upscaling requires nonempty dimensions and input no larger than output")]
    InvalidSize,
    #[error("upscaler target dimensions or format mismatch")]
    TargetMismatch,
    #[error("backend unavailable for this device or input set")]
    Unsupported,
    #[error("frame generation is unavailable")]
    NoFrameGeneration,
}

/// The backend owns its reusable input attachment. Reinitialize after resize.
pub trait UpscalerBackend: Send + Sync {
    fn backend(&self) -> Backend;
    fn config(&self) -> UpscalerConfig;
    fn color(&self) -> &TextureView;
    /// # Errors
    /// Return an error without replacing the active resources on failure.
    fn initialize(&mut self, device: &Device, config: UpscalerConfig) -> Result<(), UpscalerError>;
    /// # Errors
    /// Returns an error for incompatible input or output resources.
    fn evaluate(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        inputs: UpscalerInputs<'_>,
    ) -> Result<(), UpscalerError>;
    /// Optional render-pass profiling. External backends may skip timestamps.
    /// # Errors
    /// Propagates evaluation failures.
    fn evaluate_profiled(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        inputs: UpscalerInputs<'_>,
        _writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> Result<(), UpscalerError> {
        self.evaluate(encoder, inputs)
    }

    /// # Errors
    /// Backends without frame interpolation return an explicit capability error.
    fn generate_frames(
        &mut self,
        _encoder: &mut wgpu::CommandEncoder,
        _previous: &TextureView,
        _current: &TextureView,
        _output: &TextureView,
    ) -> Result<(), UpscalerError> {
        Err(UpscalerError::NoFrameGeneration)
    }
}

fn candidates(api: wgpu::Backend, vendor: u32) -> &'static [Backend] {
    match api {
        wgpu::Backend::Metal => &[Backend::MetalFx],
        wgpu::Backend::Dx12 | wgpu::Backend::Vulkan
            if vendor == 0x10de && cfg!(target_arch = "x86_64") =>
        {
            &[Backend::Dlss, Backend::Fsr]
        }
        wgpu::Backend::Dx12 | wgpu::Backend::Vulkan => &[Backend::Fsr],
        _ => &[],
    }
}

/// Ask the host for compatible native implementations in preference order.
/// The host can capture SDK contexts and decline unsupported input sets.
/// # Errors
/// Returns configuration or initialization errors. Unsupported providers fall through.
pub fn select(
    device: &Device,
    config: UpscalerConfig,
    mut provider: impl FnMut(Backend) -> Option<Box<dyn UpscalerBackend>>,
) -> Result<Box<dyn UpscalerBackend>, UpscalerError> {
    validate(device, config)?;
    let info = device.adapter_info();
    for &kind in candidates(info.backend, info.vendor) {
        if let Some(mut backend) = provider(kind) {
            if backend.backend() != kind {
                continue;
            }
            match backend.initialize(device, config) {
                Ok(()) => return Ok(backend),
                Err(UpscalerError::Unsupported) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(Box::new(Spatial::new(device, config, Backend::Cubic)?))
}

fn validate(device: &Device, config: UpscalerConfig) -> Result<(), UpscalerError> {
    if config
        .input
        .into_iter()
        .zip(config.output)
        .any(|(a, b)| a == 0 || a > b || b > device.limits().max_texture_dimension_2d)
    {
        return Err(UpscalerError::InvalidSize);
    }
    if !matches!(
        config.format,
        TextureFormat::Bgra8UnormSrgb | TextureFormat::Rgba8UnormSrgb | TextureFormat::Rgba16Float
    ) {
        return Err(UpscalerError::Unsupported);
    }
    Ok(())
}

pub struct Spatial {
    kind: Backend,
    config: UpscalerConfig,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    color: TextureView,
    group: wgpu::BindGroup,
}

fn attachment(
    device: &Device,
    config: UpscalerConfig,
    pipeline: &wgpu::RenderPipeline,
    sampler: &wgpu::Sampler,
) -> (TextureView, wgpu::BindGroup) {
    let [width, height] = config.input;
    let color = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Upscaler input"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default());
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Upscaler bindings"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&color),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (color, group)
}

impl Spatial {
    /// # Errors
    /// Requires a portable filter and valid sizes and format.
    pub fn new(
        device: &Device,
        config: UpscalerConfig,
        kind: Backend,
    ) -> Result<Self, UpscalerError> {
        validate(device, config)?;
        let filter = match kind {
            Backend::Cubic => "cubic_filter",
            Backend::Linear => "linear_filter",
            _ => return Err(UpscalerError::Unsupported),
        };
        let shader = device.create_shader_module(wgpu::include_wgsl!("upscale.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(filter),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("fullscreen"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(filter),
                targets: &[Some(config.format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            min_filter: wgpu::FilterMode::Linear,
            mag_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (color, group) = attachment(device, config, &pipeline, &sampler);
        Ok(Self {
            kind,
            config,
            pipeline,
            sampler,
            color,
            group,
        })
    }
}

impl UpscalerBackend for Spatial {
    fn backend(&self) -> Backend {
        self.kind
    }
    fn config(&self) -> UpscalerConfig {
        self.config
    }
    fn color(&self) -> &TextureView {
        &self.color
    }
    fn initialize(&mut self, device: &Device, config: UpscalerConfig) -> Result<(), UpscalerError> {
        validate(device, config)?;
        if self.config.format == config.format {
            if self.config.input != config.input {
                (self.color, self.group) =
                    attachment(device, config, &self.pipeline, &self.sampler);
            }
            self.config = config;
        } else {
            *self = Self::new(device, config, self.kind)?;
        }
        Ok(())
    }
    fn evaluate(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        inputs: UpscalerInputs<'_>,
    ) -> Result<(), UpscalerError> {
        self.evaluate_profiled(encoder, inputs, None)
    }
    fn evaluate_profiled(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        inputs: UpscalerInputs<'_>,
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> Result<(), UpscalerError> {
        let target = inputs.output.texture();
        if [target.width(), target.height()] != self.config.output
            || target.format() != self.config.format
            || target.sample_count() != 1
            || target == self.color.texture()
            || !target
                .usage()
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(UpscalerError::TargetMismatch);
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            timestamp_writes,
            label: Some("Spatial reconstruction"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: inputs.output,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

#[test]
fn quality_rounds_up_and_routing_respects_api() {
    assert_eq!(
        UpscalerConfig::quality([1, 721], TextureFormat::Rgba8UnormSrgb).input,
        [1, 481]
    );
    assert_eq!(candidates(wgpu::Backend::Metal, 0), [Backend::MetalFx]);
    assert_eq!(candidates(wgpu::Backend::Vulkan, 0x1002), [Backend::Fsr]);
    assert_eq!(candidates(wgpu::Backend::Gl, 0x10de), []);
}
