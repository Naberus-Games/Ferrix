//! Lightweight native-resolution FPS and frame-time overlay drawn post-upscale.
use std::time::{Duration, Instant};

const SLOTS: usize = 3;
const UPDATE_INTERVAL: Duration = Duration::from_millis(250);
const INITIAL_INTERVAL: Duration = Duration::from_millis(100);

const GLYPH_F: u8 = 10;
const GLYPH_P: u8 = 11;
const GLYPH_S: u8 = 12;
const GLYPH_M: u8 = 13;
const GLYPH_DOT: u8 = 14;
const GLYPH_SPACE: u8 = 15;

pub struct Hud {
    pipeline: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; SLOTS],
    groups: [wgpu::BindGroup; SLOTS],
    slot: usize,
    window_start: Instant,
    window_frames: u32,
    warmed: bool,
    chars: [u32; 4],
}

impl Hud {
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("hud.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("FPS overlay"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("quad"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("overlay"),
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
                label: Some("FPS overlay uniform"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("FPS overlay bindings"),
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
            window_start: Instant::now(),
            window_frames: 0,
            warmed: false,
            chars: pack_readout(0, 0),
        }
    }

    pub fn tick(&mut self, now: Instant) {
        self.window_frames = self.window_frames.saturating_add(1);
        let elapsed = now.saturating_duration_since(self.window_start);
        let interval = if self.warmed {
            UPDATE_INTERVAL
        } else {
            INITIAL_INTERVAL
        };
        if elapsed >= interval {
            let secs = elapsed.as_secs_f64();
            if secs > 0.0 {
                let fps = (f64::from(self.window_frames) / secs).round();
                let ms_tenths = (secs * 10_000.0 / f64::from(self.window_frames)).round();
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let fps_u32 = fps.clamp(0.0, 9999.0) as u32;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let ms_u32 = ms_tenths.clamp(0.0, 999.0) as u32;
                self.chars = pack_readout(fps_u32, ms_u32);
            }
            self.window_start = now;
            self.window_frames = 0;
            self.warmed = true;
        }
    }

    #[allow(clippy::cast_precision_loss)]
    pub fn prepare(
        &mut self,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        scale_factor: f64,
    ) -> usize {
        #[allow(clippy::cast_possible_truncation)]
        let scale = (scale_factor as f32).clamp(1.0, 4.0);
        let pixel_scale = (scale * 1.5).round().max(2.0);
        let margin = (12.0 * scale).round();
        let layout = [width as f32, height as f32, margin, pixel_scale];
        let mut bytes = [0_u8; 32];
        for (dst, v) in bytes[..16].chunks_exact_mut(4).zip(layout) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
        for (dst, word) in bytes[16..].chunks_exact_mut(4).zip(self.chars) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
        let slot = self.slot;
        self.slot = (slot + 1) % SLOTS;
        queue.write_buffer(&self.uniforms[slot], 0, &bytes);
        slot
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, slot: usize) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.groups[slot], &[]);
        pass.draw(0..4, 0..1);
    }
}

/// Format `" 120 FPS  8.3 MS"` (16 glyphs packed 4 per `u32`).
fn pack_readout(fps: u32, ms_tenths: u32) -> [u32; 4] {
    let mut glyphs = [GLYPH_SPACE; 16];
    let fps = fps.min(9999);
    let mut v = fps;
    let mut pos = 3_usize;
    loop {
        glyphs[pos] = u8::try_from(v % 10).expect("digit");
        v /= 10;
        if v == 0 || pos == 0 {
            break;
        }
        pos -= 1;
    }
    glyphs[5] = GLYPH_F;
    glyphs[6] = GLYPH_P;
    glyphs[7] = GLYPH_S;

    let ms_tenths = ms_tenths.min(999);
    let whole = ms_tenths / 10;
    let frac = ms_tenths % 10;
    if whole >= 10 {
        glyphs[9] = u8::try_from((whole / 10) % 10).expect("digit");
    }
    glyphs[10] = u8::try_from(whole % 10).expect("digit");
    glyphs[11] = GLYPH_DOT;
    glyphs[12] = u8::try_from(frac).expect("digit");
    glyphs[14] = GLYPH_M;
    glyphs[15] = GLYPH_S;

    std::array::from_fn(|w| {
        u32::from_le_bytes([
            glyphs[w * 4],
            glyphs[w * 4 + 1],
            glyphs[w * 4 + 2],
            glyphs[w * 4 + 3],
        ])
    })
}

#[test]
fn packs_fps_and_frame_time_readout() {
    let words = pack_readout(120, 83);
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    assert_eq!(
        bytes,
        vec![
            GLYPH_SPACE,
            1,
            2,
            0,
            GLYPH_SPACE,
            GLYPH_F,
            GLYPH_P,
            GLYPH_S,
            GLYPH_SPACE,
            GLYPH_SPACE,
            8,
            GLYPH_DOT,
            3,
            GLYPH_SPACE,
            GLYPH_M,
            GLYPH_S,
        ]
    );
}

#[test]
fn validate_hud_shader() {
    let source = include_str!("hud.wgsl");
    let module = wgpu::naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
}
