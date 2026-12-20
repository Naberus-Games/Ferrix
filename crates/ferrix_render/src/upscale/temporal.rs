use super::{Backend, UpscalerBackend, UpscalerConfig, UpscalerError, UpscalerInputs, validate};
use wgpu::{Device, TextureFormat, TextureView};

struct Bindings {
    depth: TextureView,
    motion: TextureView,
    groups: [wgpu::BindGroup; crate::FRAME_SLOTS * 2],
}

/// Portable temporal reconstruction with two display-sized history buffers,
/// ring-buffered per-frame uniforms and a shared-memory render-resolution
/// 3x3 neighborhood pre-pass.
/// Submit each frame before evaluating the next on the same instance.
pub struct Temporal {
    device: Device,
    queue: wgpu::Queue,
    config: UpscalerConfig,
    bounds_pipeline: wgpu::ComputePipeline,
    pipeline: wgpu::RenderPipeline,
    color: TextureView,
    bounds: TextureView,
    bounds_group: wgpu::BindGroup,
    history: [TextureView; 2],
    params: [wgpu::Buffer; crate::FRAME_SLOTS],
    sampler: wgpu::Sampler,
    bindings: Option<Bindings>,
    index: usize,
    slot: usize,
}

fn texture(
    device: &Device,
    [width, height]: [u32; 2],
    format: TextureFormat,
    usage: wgpu::TextureUsages,
) -> TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Temporal attachment"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            dimension: wgpu::TextureDimension::D2,
            format,
            mip_level_count: 1,
            sample_count: 1,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn bounds_bind_group(
    device: &Device,
    pipeline: &wgpu::ComputePipeline,
    color: &TextureView,
    bounds: &TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Temporal neighborhood bindings"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(color),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::TextureView(bounds),
            },
        ],
    })
}

impl Temporal {
    /// # Errors
    /// Returns an error for invalid dimensions, formats or missing MRT/storage support.
    pub fn new(
        device: &Device,
        queue: &wgpu::Queue,
        config: UpscalerConfig,
    ) -> Result<Self, UpscalerError> {
        validate(device, config)?;
        let limits = device.limits();
        if limits.max_color_attachments < 2
            || limits.max_color_attachment_bytes_per_sample < 16
            || limits.max_storage_textures_per_shader_stage < 1
        {
            return Err(UpscalerError::Unsupported);
        }
        let shader = device.create_shader_module(wgpu::include_wgsl!("temporal.wgsl"));
        let bounds_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Temporal neighborhood"),
            layout: None,
            module: &shader,
            entry_point: Some("neighborhood"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Temporal reconstruction"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("fullscreen"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("reconstruct"),
                targets: &[
                    Some(config.format.into()),
                    Some(TextureFormat::Rgba16Float.into()),
                ],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let rt_usage =
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT;
        let color = texture(device, config.input, config.format, rt_usage);
        let bounds = texture(
            device,
            config.input,
            TextureFormat::Rgba32Uint,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        );
        let bounds_group = bounds_bind_group(device, &bounds_pipeline, &color, &bounds);
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            config,
            bounds_pipeline,
            pipeline,
            color,
            bounds,
            bounds_group,
            history: std::array::from_fn(|_| {
                texture(device, config.output, TextureFormat::Rgba16Float, rt_usage)
            }),
            params: std::array::from_fn(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Temporal parameters"),
                    size: 16,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            }),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                min_filter: wgpu::FilterMode::Linear,
                mag_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            bindings: None,
            index: 0,
            slot: 0,
        })
    }

    fn bind(&self, depth: &TextureView, motion: &TextureView) -> Bindings {
        let layout = self.pipeline.get_bind_group_layout(0);
        let groups = std::array::from_fn(|i| {
            let slot = i / 2;
            let ping = i % 2;
            let resources = [
                wgpu::BindingResource::TextureView(&self.color),
                wgpu::BindingResource::Sampler(&self.sampler),
                wgpu::BindingResource::TextureView(depth),
                wgpu::BindingResource::TextureView(motion),
                wgpu::BindingResource::TextureView(&self.history[ping]),
                self.params[slot].as_entire_binding(),
                wgpu::BindingResource::TextureView(&self.bounds),
            ];
            let entries = std::array::from_fn::<_, 7, _>(|j| wgpu::BindGroupEntry {
                binding: u32::try_from(j).expect("seven bindings"),
                resource: resources[j].clone(),
            });
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Temporal bindings"),
                layout: &layout,
                entries: &entries,
            })
        });
        Bindings {
            depth: depth.clone(),
            motion: motion.clone(),
            groups,
        }
    }
}

impl UpscalerBackend for Temporal {
    fn backend(&self) -> Backend {
        Backend::Temporal
    }
    fn config(&self) -> UpscalerConfig {
        self.config
    }
    fn color(&self) -> &TextureView {
        &self.color
    }
    fn initialize(&mut self, device: &Device, config: UpscalerConfig) -> Result<(), UpscalerError> {
        if device != &self.device {
            return Err(UpscalerError::Unsupported);
        }
        validate(device, config)?;
        if self.config.format != config.format {
            *self = Self::new(device, &self.queue, config)?;
            return Ok(());
        }
        let rt_usage =
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT;
        if self.config.input != config.input {
            self.color = texture(device, config.input, config.format, rt_usage);
            self.bounds = texture(
                device,
                config.input,
                TextureFormat::Rgba32Uint,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            );
            self.bounds_group =
                bounds_bind_group(device, &self.bounds_pipeline, &self.color, &self.bounds);
        }
        if self.config.output != config.output {
            self.history = std::array::from_fn(|_| {
                texture(device, config.output, TextureFormat::Rgba16Float, rt_usage)
            });
        }
        self.config = config;
        self.bindings = None;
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
        let t = inputs.temporal.ok_or(UpscalerError::Unsupported)?;
        for (view, size, format, usage) in [
            (
                inputs.output,
                self.config.output,
                self.config.format,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
            (
                t.depth,
                self.config.input,
                TextureFormat::Depth32Float,
                wgpu::TextureUsages::TEXTURE_BINDING,
            ),
            (
                t.motion,
                self.config.input,
                TextureFormat::Rgba16Float,
                wgpu::TextureUsages::TEXTURE_BINDING,
            ),
        ] {
            let tex = view.texture();
            if [tex.width(), tex.height()] != size
                || tex.format() != format
                || tex.sample_count() != 1
                || !tex.usage().contains(usage)
                || tex == self.color.texture()
            {
                return Err(UpscalerError::TargetMismatch);
            }
        }
        let changed = self
            .bindings
            .as_ref()
            .is_none_or(|b| &b.depth != t.depth || &b.motion != t.motion);
        if changed {
            self.bindings = Some(self.bind(t.depth, t.motion));
        }
        let bindings = self.bindings.as_ref().ok_or(UpscalerError::Unsupported)?;
        let [x, y] = t.jitter;
        let reset = changed || t.reset;
        let slot = self.slot;
        self.slot = (slot + 1) % crate::FRAME_SLOTS;
        self.queue.write_buffer(
            &self.params[slot],
            0,
            bytemuck::cast_slice(&[x, y, if reset { 1. } else { 0. }, 0.]),
        );
        if !reset {
            let [width, height] = self.config.input;
            let mut compute = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Temporal neighborhood"),
                timestamp_writes: None,
            });
            compute.set_pipeline(&self.bounds_pipeline);
            compute.set_bind_group(0, &self.bounds_group, &[]);
            compute.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        let attachments = [inputs.output, &self.history[1 - self.index]].map(|view| {
            Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            timestamp_writes,
            label: Some("Temporal resolve"),
            color_attachments: &attachments,
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bindings.groups[slot * 2 + self.index], &[]);
        pass.draw(0..3, 0..1);
        self.index = 1 - self.index;
        Ok(())
    }
}

#[test]
fn validate_temporal_shader() {
    let source = include_str!("temporal.wgsl");
    let module = wgpu::naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
}
