//! Single-pass instanced SDF 2D vector HUD renderer composited post-upscale.
use crate::layout::{LayoutEngine, QuadInstance};
use wgpu::{Device, Queue, TextureFormat, TextureView};

const FRAME_SLOTS: usize = 3;
const INITIAL_CAPACITY: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ViewportUniform {
    size: [f32; 2],
    pad: [f32; 2],
}

/// GPU renderer for `ferrix_ui` instanced vector quads.
///
/// Renders directly onto the native-resolution display target with `LoadOp::Load`
/// after spatial or temporal upscaling so HUD borders and shapes remain crisp.
pub struct UiRenderer {
    atlas: Option<(wgpu::Texture, image::RgbaImage)>,
    pipeline: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; FRAME_SLOTS],
    groups: [wgpu::BindGroup; FRAME_SLOTS],
    instances: [wgpu::Buffer; FRAME_SLOTS],
    capacities: [usize; FRAME_SLOTS],
    slot: usize,
    count: u32,
}

const INSTANCE_ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Float32x4,
    2 => Float32x4,
    3 => Float32x4,
    4 => Float32x4,
];

fn instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<QuadInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &INSTANCE_ATTRIBUTES,
    }
}

impl UiRenderer {
    /// Create a renderer targeting `format` (typically `Bgra8UnormSrgb` or `Rgba8UnormSrgb`).
    /// # Panics
    /// If the bundled font atlas is corrupt.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        let atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Ferrix MSDF"),
            size: wgpu::Extent3d {
                width: 1024,
                height: 1024,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = atlas.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("ui.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Ferrix UI viewport layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Ferrix UI pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Ferrix UI"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[Some(instance_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let uniforms: [_; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Ferrix UI viewport uniform"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Ferrix UI bind group"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniforms[i].as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                ],
            })
        });
        let instances = std::array::from_fn(|_| create_instance_buffer(device, INITIAL_CAPACITY));

        Self {
            atlas: Some((
                atlas,
                image::load_from_memory(include_bytes!("../fonts/font.png"))
                    .expect("embedded MSDF atlas")
                    .into_rgba8(),
            )),
            pipeline,
            uniforms,
            groups,
            instances,
            capacities: [INITIAL_CAPACITY; FRAME_SLOTS],
            slot: 0,
            count: 0,
        }
    }

    /// Upload the viewport dimensions and solved `QuadInstance` slice into the next ring slot.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn prepare(
        &mut self,
        device: &Device,
        queue: &Queue,
        width: u32,
        height: u32,
        instances: &[QuadInstance],
    ) {
        if width == 0 || height == 0 || instances.is_empty() {
            self.count = 0;
            return;
        }
        if let Some((atlas, pixels)) = self.atlas.take() {
            queue.write_texture(
                atlas.as_image_copy(),
                &pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4096),
                    rows_per_image: None,
                },
                atlas.size(),
            );
        }
        self.slot = (self.slot + 1) % FRAME_SLOTS;
        let slot = self.slot;

        if instances.len() > self.capacities[slot] {
            let next_cap = instances.len().next_power_of_two().max(INITIAL_CAPACITY);
            self.instances[slot] = create_instance_buffer(device, next_cap);
            self.capacities[slot] = next_cap;
        }

        let uniform = ViewportUniform {
            size: [width as f32, height as f32],
            pad: [0.0, 0.0],
        };
        queue.write_buffer(&self.uniforms[slot], 0, bytemuck::bytes_of(&uniform));
        queue.write_buffer(&self.instances[slot], 0, bytemuck::cast_slice(instances));
        self.count = instances.len().min(u32::MAX as usize) as u32;
    }

    /// Convenience helper to upload all solved instances (including any SDF focus-ring quad)
    /// from `layout` for native post-upscale compositing.
    pub fn prepare_layout(
        &mut self,
        device: &Device,
        queue: &Queue,
        width: u32,
        height: u32,
        layout: &LayoutEngine,
    ) {
        self.prepare(device, queue, width, height, layout.instances());
    }

    /// Composite the prepared UI instances onto `target` without clearing existing pixels.
    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, target: &TextureView) {
        if self.count == 0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Ferrix UI overlay"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.groups[self.slot], &[]);
        pass.set_vertex_buffer(0, self.instances[self.slot].slice(..));
        pass.draw(0..6, 0..self.count);
    }
}

fn create_instance_buffer(device: &Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Ferrix UI instances"),
        size: (capacity * std::mem::size_of::<QuadInstance>()) as wgpu::BufferAddress,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

#[cfg(test)]
mod tests {
    use crate::{
        A11ySettings, Dim, FocusManager, LayoutEngine, LayoutStyle, UiNode, UiState, UiTree, Widget,
    };

    #[test]
    fn shader_source_is_nonempty_and_has_entry_points() {
        let src = include_str!("ui.wgsl");
        assert!(src.contains("fn vertex("));
        assert!(src.contains("fn fragment("));
    }

    #[test]
    fn focus_ring_emits_border_only_sdf_quad_in_native_pass() {
        let tree = UiTree::new(
            UiNode::new("root")
                .with_layout(LayoutStyle {
                    width: Dim::Percent(100.0),
                    height: Dim::Percent(100.0),
                    ..LayoutStyle::default()
                })
                .with_children(vec![
                    UiNode::new("play")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(120.0),
                            height: Dim::Px(32.0),
                            ..LayoutStyle::default()
                        })
                        .with_widget(Widget::Button("Play".into())),
                ]),
        );
        let mut engine = LayoutEngine::new();
        let state = UiState::default();
        let a11y = A11ySettings::new();
        let mut focus = FocusManager::new();
        engine
            .solve_with_a11y(&tree, 800, 600, 2.0, &state, &a11y, Some(&focus))
            .unwrap();
        let base_count = engine.instances().len();
        assert_eq!(engine.solve_count(), 1);

        assert_eq!(focus.tab_next(engine.nodes()), Some("play"));
        engine.repaint_with_focus(&state, &focus, &a11y);
        assert_eq!(engine.solve_count(), 1);
        assert_eq!(engine.instances().len(), base_count + 1);

        let ring = engine.instances().last().unwrap();
        // Border-only SDF quad: zero fill alpha, positive border alpha & width, non-glyph.
        assert!((ring.fill[3]).abs() < f32::EPSILON);
        assert!(ring.border_color[3] > 0.0);
        assert!(ring.metrics[1] >= 1.0);
        assert!((ring.metrics[2]).abs() < f32::EPSILON);
    }
}
