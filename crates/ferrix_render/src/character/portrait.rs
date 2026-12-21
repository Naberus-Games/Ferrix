use wgpu::{Device, TextureFormat, TextureView, util::DeviceExt};

pub(super) const FORMAT: TextureFormat = TextureFormat::Rgba16Float;

/// Portrait shading parameters. Pupil radius is relative to the iris.
#[derive(Clone, Copy)]
pub struct Materials {
    pub pupil: f32,
    pub diffusion: f32,
    pub sheen: f32,
}
impl Default for Materials {
    fn default() -> Self {
        Self {
            pupil: 0.42,
            diffusion: 1.,
            sheen: 1.,
        }
    }
}

pub(super) struct Portrait {
    pub attributes: wgpu::Buffer,
    pub scene: TextureView,
    pipeline: wgpu::RenderPipeline,
    group: wgpu::BindGroup,
}

impl Portrait {
    pub fn new(
        device: &Device,
        format: TextureFormat,
        w: u32,
        h: u32,
        params: &wgpu::Buffer,
        data: &[[f32; 3]],
    ) -> Self {
        let attributes = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Portrait UV and material"),
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Skin diffusion"),
            source: wgpu::ShaderSource::Wgsl(include_str!("diffuse.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Screen-space skin diffusion"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("fullscreen"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("diffuse"),
                targets: &[Some(format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let (scene, group) = Self::targets(device, w, h, &pipeline, params);
        Self {
            attributes,
            scene,
            pipeline,
            group,
        }
    }
    pub fn resize(&mut self, device: &Device, w: u32, h: u32, params: &wgpu::Buffer) {
        (self.scene, self.group) = Self::targets(device, w, h, &self.pipeline, params);
    }
    fn targets(
        device: &Device,
        w: u32,
        h: u32,
        pipeline: &wgpu::RenderPipeline,
        params: &wgpu::Buffer,
    ) -> (TextureView, wgpu::BindGroup) {
        let scene = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Portrait color and skin depth"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Skin diffusion"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&scene),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        (scene, group)
    }
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &TextureView,
        queries: Option<(&wgpu::QuerySet, u32)>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Skin diffusion"),
            timestamp_writes: queries.map(|(q, i)| crate::pass_timestamps(q, i)),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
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
    }
}
