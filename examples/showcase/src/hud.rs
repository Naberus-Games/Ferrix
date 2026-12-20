//! Native-resolution multi-line telemetry and control HUD drawn post-upscale.
use std::time::{Duration, Instant};

const SLOTS: usize = 3;
const COLS: usize = 40;
const ROWS: usize = 7;
const TOTAL_CHARS: usize = COLS * ROWS;
const UNIFORM_BYTES: usize = 16 + 18 * 16; // metrics vec4f + 18 vec4u
const UPDATE_INTERVAL: Duration = Duration::from_millis(250);
const INITIAL_INTERVAL: Duration = Duration::from_millis(100);
const SAMPLE_RING: usize = 240;

pub struct HudSnapshot<'a> {
    pub mode: &'a str,
    pub upscale: &'a str,
    pub render_size: [u32; 2],
    pub output_size: [u32; 2],
    pub uncapped: bool,
    pub paced: bool,
    pub entities: usize,
    pub motion: &'a str,
    pub meshlets: usize,
    pub triangles: u32,
    pub toast: &'a str,
}

pub struct Hud {
    pipeline: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; SLOTS],
    groups: [wgpu::BindGroup; SLOTS],
    slot: usize,
    visible: bool,
    last_frame: Option<Instant>,
    window_start: Instant,
    window_frames: u32,
    warmed: bool,
    samples_ms: [f32; SAMPLE_RING],
    sample_cursor: usize,
    sample_count: usize,
    fps_display: u32,
    ms_tenths_display: u32,
    low_fps_display: u32,
    bytes: [u8; UNIFORM_BYTES],
}

impl Hud {
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("hud.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Showcase HUD"),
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
                label: Some("Showcase HUD uniform"),
                size: UNIFORM_BYTES as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Showcase HUD bindings"),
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
            visible: true,
            last_frame: None,
            window_start: Instant::now(),
            window_frames: 0,
            warmed: false,
            samples_ms: [0.0; SAMPLE_RING],
            sample_cursor: 0,
            sample_count: 0,
            fps_display: 0,
            ms_tenths_display: 0,
            low_fps_display: 0,
            bytes: [0_u8; UNIFORM_BYTES],
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn toggle(&mut self) -> bool {
        self.visible = !self.visible;
        self.visible
    }

    pub fn tick(&mut self, now: Instant) {
        if let Some(prev) = self.last_frame.replace(now) {
            #[allow(clippy::cast_possible_truncation)]
            let ms = (now.saturating_duration_since(prev).as_secs_f64() * 1000.0) as f32;
            if ms > 0.0 && ms < 500.0 {
                self.samples_ms[self.sample_cursor] = ms;
                self.sample_cursor = (self.sample_cursor + 1) % SAMPLE_RING;
                self.sample_count = (self.sample_count + 1).min(SAMPLE_RING);
            }
        }
        self.window_frames = self.window_frames.saturating_add(1);
        let elapsed = now.saturating_duration_since(self.window_start);
        let interval = if self.warmed {
            UPDATE_INTERVAL
        } else {
            INITIAL_INTERVAL
        };
        if elapsed >= interval {
            let secs = elapsed.as_secs_f64();
            if secs > 0.0 && self.window_frames > 0 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    self.fps_display = (f64::from(self.window_frames) / secs)
                        .round()
                        .clamp(0.0, 9999.0) as u32;
                    self.ms_tenths_display = (secs * 10_000.0 / f64::from(self.window_frames))
                        .round()
                        .clamp(0.0, 999.0) as u32;
                }
                self.low_fps_display = self.compute_one_percent_low();
            }
            self.window_start = now;
            self.window_frames = 0;
            self.warmed = true;
        }
    }

    fn compute_one_percent_low(&self) -> u32 {
        if self.sample_count == 0 {
            return 0;
        }
        let mut sorted = [0.0_f32; SAMPLE_RING];
        let n = self.sample_count;
        sorted[..n].copy_from_slice(&self.samples_ms[..n]);
        sorted[..n].sort_unstable_by(f32::total_cmp);
        let tail = n.div_ceil(100);
        let split = n - tail;
        let sum: f32 = sorted[split..n].iter().sum();
        if sum <= 0.0 {
            return 0;
        }
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let low = (tail as f32 * 1000.0 / sum).round().clamp(0.0, 9999.0) as u32;
        low
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn prepare(
        &mut self,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        scale_factor: f64,
        snapshot: &HudSnapshot<'_>,
    ) -> Option<usize> {
        if !self.visible {
            return None;
        }
        let scale = (scale_factor as f32).clamp(1.0, 4.0);
        let pixel_scale = (scale * 1.15).round().max(1.0);
        let margin = (12.0 * scale).round();
        let layout = [width as f32, height as f32, margin, pixel_scale];
        for (dst, v) in self.bytes[..16].chunks_exact_mut(4).zip(layout) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
        let chars = &mut self.bytes[16..16 + TOTAL_CHARS];
        chars.fill(encode_char(' '));

        let ms_whole = self.ms_tenths_display / 10;
        let ms_frac = self.ms_tenths_display % 10;
        let sync = if snapshot.uncapped { "UNCAP" } else { "VSYNC" };
        let pace = if snapshot.paced { "PACE" } else { "FREE" };

        write_row_fmt(
            chars,
            0,
            format_args!(
                "{:4} FPS  {:2}.{} MS  1% LOW {:4}",
                self.fps_display, ms_whole, ms_frac, self.low_fps_display
            ),
        );
        write_row_fmt(
            chars,
            1,
            format_args!("MODE: {:12}  UP: {}", snapshot.mode, snapshot.upscale),
        );
        write_row_fmt(
            chars,
            2,
            format_args!(
                "{}X{}>{}X{} {} {}",
                snapshot.render_size[0],
                snapshot.render_size[1],
                snapshot.output_size[0],
                snapshot.output_size[1],
                sync,
                pace
            ),
        );
        write_row_fmt(
            chars,
            3,
            format_args!(
                "ECS: {:4} {}  LOD: {:2}M/{}T",
                snapshot.entities, snapshot.motion, snapshot.meshlets, snapshot.triangles
            ),
        );
        write_row(chars, 4, "[1-5]MODE [U]SCALE [V]SYNC [P]PACE [H]");
        write_row(chars, 5, "[C]CAM [SPC]MOT [+/-]ECS [[]]LOD [M]CL");
        write_row(
            chars,
            6,
            if snapshot.toast.is_empty() {
                "[S/L]RON [F11]FULL DRAG/ARR [ESC]QUIT"
            } else {
                snapshot.toast
            },
        );

        let slot = self.slot;
        self.slot = (slot + 1) % SLOTS;
        queue.write_buffer(&self.uniforms[slot], 0, &self.bytes);
        Some(slot)
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, slot: usize) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.groups[slot], &[]);
        pass.draw(0..4, 0..1);
    }
}

struct RowWriter<'a> {
    dst: &'a mut [u8],
    col: usize,
}

impl std::fmt::Write for RowWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for ch in s.chars() {
            if self.col >= self.dst.len() {
                break;
            }
            self.dst[self.col] = encode_char(ch);
            self.col += 1;
        }
        Ok(())
    }
}

fn write_row_fmt(buf: &mut [u8], row: usize, args: std::fmt::Arguments<'_>) {
    let start = row * COLS;
    let mut writer = RowWriter {
        dst: &mut buf[start..start + COLS],
        col: 0,
    };
    let _ = std::fmt::Write::write_fmt(&mut writer, args);
}

fn write_row(buf: &mut [u8], row: usize, text: &str) {
    let start = row * COLS;
    for (col, ch) in text.chars().take(COLS).enumerate() {
        buf[start + col] = encode_char(ch);
    }
}

fn encode_char(ch: char) -> u8 {
    match ch.to_ascii_uppercase() {
        '0'..='9' => ch as u8 - b'0',
        'A'..='Z' => 10 + (ch.to_ascii_uppercase() as u8 - b'A'),
        '.' => 37,
        ':' => 38,
        '/' => 39,
        '-' => 40,
        '+' => 41,
        '[' => 42,
        ']' => 43,
        '>' => 44,
        '|' => 45,
        '%' => 46,
        '*' => 47,
        _ => 36,
    }
}

#[test]
fn encodes_alphanumeric_and_symbol_glyphs() {
    assert_eq!(encode_char('0'), 0);
    assert_eq!(encode_char('a'), 10);
    assert_eq!(encode_char('Z'), 35);
    assert_eq!(encode_char(' '), 36);
    assert_eq!(encode_char('>'), 44);
    assert_eq!(encode_char('%'), 46);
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
