//! Native-resolution GPU-rendered cursor used while OS cursor capture is active.
//!
//! Keeps the OS system cursor hidden and locked so macOS `WindowServer` stays in
//! Direct-to-Display while still giving the user a responsive pointer.

const SLOTS: usize = 3;

pub struct SoftwareCursor {
    pipeline: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; SLOTS],
    groups: [wgpu::BindGroup; SLOTS],
    slot: usize,
    position: Option<[f64; 2]>,
    captured: bool,
}

impl SoftwareCursor {
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("cursor.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("In-game cursor"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("quad"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("pointer"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let uniforms: [_; SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("In-game cursor uniform"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("In-game cursor bindings"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms[i].as_entire_binding(),
                }],
            })
        });
        Self {
            pipeline,
            uniforms,
            groups,
            slot: 0,
            position: None,
            captured: false,
        }
    }

    #[must_use]
    pub fn is_captured(&self) -> bool {
        self.captured
    }

    #[must_use]
    pub fn position(&self) -> Option<[f64; 2]> {
        self.position
    }

    pub fn set_captured(&mut self, captured: bool, width: u32, height: u32) {
        self.captured = captured;
        if captured {
            let pos = self.position.unwrap_or_else(|| center(width, height));
            self.position = Some(clamp_to_viewport(pos, width, height));
        }
    }

    pub fn set_os_position(&mut self, x: f64, y: f64, width: u32, height: u32) {
        if !self.captured {
            self.position = Some(clamp_to_viewport([x, y], width, height));
        }
    }

    pub fn apply_delta(&mut self, dx: f64, dy: f64, scale_factor: f64, width: u32, height: u32) {
        if !self.captured {
            return;
        }
        // On macOS, NSEvent::deltaX/deltaY are reported in logical display points.
        let gain = if cfg!(target_os = "macos") {
            scale_factor.max(1.0)
        } else {
            1.0
        };
        let current = self.position.unwrap_or_else(|| center(width, height));
        self.position = Some(clamp_to_viewport(
            [current[0] + dx * gain, current[1] + dy * gain],
            width,
            height,
        ));
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if let Some(pos) = self.position {
            self.position = Some(clamp_to_viewport(pos, width, height));
        }
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn prepare(
        &mut self,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        scale_factor: f64,
    ) -> Option<usize> {
        if !self.captured {
            return None;
        }
        let pos = self.position.unwrap_or_else(|| center(width, height));
        let scale = (scale_factor as f32).clamp(1.0, 4.0);
        let values = [
            width as f32,
            height as f32,
            pos[0] as f32,
            pos[1] as f32,
            scale,
            0.0,
            0.0,
            0.0,
        ];
        let mut bytes = [0_u8; 32];
        for (dst, v) in bytes.chunks_exact_mut(4).zip(values) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
        let slot = self.slot;
        self.slot = (slot + 1) % SLOTS;
        queue.write_buffer(&self.uniforms[slot], 0, &bytes);
        Some(slot)
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, slot: usize) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.groups[slot], &[]);
        pass.draw(0..4, 0..1);
    }
}

fn center(width: u32, height: u32) -> [f64; 2] {
    [f64::from(width) * 0.5, f64::from(height) * 0.5]
}

fn clamp_to_viewport(pos: [f64; 2], width: u32, height: u32) -> [f64; 2] {
    let max_x = f64::from(width.saturating_sub(1));
    let max_y = f64::from(height.saturating_sub(1));
    [pos[0].clamp(0.0, max_x), pos[1].clamp(0.0, max_y)]
}

#[test]
fn clamp_and_center_keep_cursor_inside_viewport() {
    assert_eq!(center(1920, 1080), [960.0, 540.0]);
    assert_eq!(
        clamp_to_viewport([-10.0, 2000.0], 1920, 1080),
        [0.0, 1079.0]
    );
    assert_eq!(clamp_to_viewport([50.0, 60.0], 1, 1), [0.0, 0.0]);
}

#[test]
fn validate_cursor_shader() {
    let source = include_str!("cursor.wgsl");
    let module = wgpu::naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
}
