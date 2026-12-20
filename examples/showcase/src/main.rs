//! Interactive all-features showcase for Ferrix.
//!
//! Exercises M0.2 ECS, M0.3 fixed clock + scratch arena, M0.4 RON scenes &
//! prefabs, M1.1 forward 4x MSAA, M2.1 CPU meshlet cooking & DAG LOD,
//! M2.2 visibility buffer, M2.3 `ReSTIR` ground GI, M2.4 spatial/temporal
//! upscaling, edge-locked/adaptive pacing, borderless game fullscreen, and
//! an in-game GPU cursor — all switchable live at runtime.
mod arena;
mod camera;
mod cursor;
mod hud;
mod pacing;
mod sim;

use arena::ArenaRenderer;
use camera::Camera;
use ferrix_render::upscale::{
    self, Backend, Spatial, UpscalerBackend, UpscalerConfig, UpscalerInputs,
};
use ferrix_render::{CubeRenderer, visibility::VisibilityRenderer};
use hud::HudSnapshot;
use sim::Simulation;

use std::{
    error::Error,
    sync::Arc,
    time::{Duration, Instant},
};
use wgpu::CurrentSurfaceTexture as Frame;
#[cfg(target_os = "macos")]
use winit::platform::macos::{WindowAttributesExtMacOS, WindowExtMacOS};
#[cfg(not(target_os = "macos"))]
use winit::window::Fullscreen;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorGrabMode, Window, WindowId},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const WARMUP: u64 = 120;
const BENCH_FRAMES: usize = 600;
const TOAST_TTL: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderMode {
    Forward,
    Visibility,
    Gi,
    GiTemporal,
    Arena,
}

impl RenderMode {
    fn from_arg(arg: &str) -> Option<Self> {
        match arg {
            "1" | "forward" => Some(Self::Forward),
            "2" | "visibility" => Some(Self::Visibility),
            "3" | "gi" => Some(Self::Gi),
            "4" | "temporal" => Some(Self::GiTemporal),
            "5" | "arena" | "meshlet" => Some(Self::Arena),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Forward => "1 FORWARD 4X",
            Self::Visibility => "2 VISIBILITY",
            Self::Gi => "3 RESTIR GI",
            Self::GiTemporal => "4 GI+TEMP",
            Self::Arena => "5 MSHLT+ECS",
        }
    }

    fn supports_temporal(self) -> bool {
        matches!(self, Self::Visibility | Self::Gi | Self::GiTemporal)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpscaleMode {
    Native,
    Linear,
    Cubic,
    Temporal,
}

impl UpscaleMode {
    fn next(self) -> Self {
        match self {
            Self::Native => Self::Linear,
            Self::Linear => Self::Cubic,
            Self::Cubic => Self::Temporal,
            Self::Temporal => Self::Native,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Native => "NATIVE",
            Self::Linear => "LINEAR",
            Self::Cubic => "CUBIC",
            Self::Temporal => "TEMPORAL",
        }
    }
}

enum ActivePipeline {
    Forward(CubeRenderer),
    Visibility(Box<VisibilityRenderer>),
    Arena,
}

#[derive(Default)]
struct KeysHeld {
    bits: u8,
}

impl KeysHeld {
    const UP: u8 = 1 << 0;
    const DOWN: u8 = 1 << 1;
    const LEFT: u8 = 1 << 2;
    const RIGHT: u8 = 1 << 3;
    const PAGE_UP: u8 = 1 << 4;
    const PAGE_DOWN: u8 = 1 << 5;

    fn set(&mut self, mask: u8, pressed: bool) {
        if pressed {
            self.bits |= mask;
        } else {
            self.bits &= !mask;
        }
    }

    fn axis(&self, pos: u8, neg: u8) -> f32 {
        f32::from((self.bits & pos) != 0) - f32::from((self.bits & neg) != 0)
    }
}

#[derive(Default)]
struct WindowFlags {
    bits: u8,
}

impl WindowFlags {
    const FULLSCREEN: u8 = 1 << 0;
    const UNCAPPED: u8 = 1 << 1;
    const OCCLUDED: u8 = 1 << 2;
    const MINIMIZED: u8 = 1 << 3;
    const DRAGGING: u8 = 1 << 4;

    fn has(&self, mask: u8) -> bool {
        (self.bits & mask) != 0
    }

    fn set(&mut self, mask: u8, value: bool) {
        if value {
            self.bits |= mask;
        } else {
            self.bits &= !mask;
        }
    }
}

struct Toast {
    message: String,
    expires: Instant,
}

impl Toast {
    fn empty() -> Self {
        Self {
            message: String::new(),
            expires: Instant::now(),
        }
    }

    fn set(&mut self, msg: impl Into<String>) {
        self.message = msg.into();
        self.expires = Instant::now() + TOAST_TTL;
    }

    fn active(&self, now: Instant) -> &str {
        if now < self.expires {
            &self.message
        } else {
            ""
        }
    }
}

struct Showcase {
    pacer: Option<pacing::Pacer>,
    monitor: Option<winit::monitor::MonitorHandle>,
    hud: hud::Hud,
    cursor: cursor::SoftwareCursor,
    window: Arc<Window>,
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    mode: RenderMode,
    upscale: UpscaleMode,
    effective_upscale: UpscaleMode,
    pipeline: ActivePipeline,
    arena: ArenaRenderer,
    scaler: Option<Box<dyn UpscalerBackend>>,
    sim: Simulation,
    camera: Camera,
    keys: KeysHeld,
    last_drag_pos: Option<[f64; 2]>,
    last_tick: Instant,
    toast: Toast,
    flags: WindowFlags,
    frames: u64,
}

impl Drop for Showcase {
    fn drop(&mut self) {
        if self.cursor.is_captured() {
            self.set_cursor_capture(false, false);
        }
    }
}

fn presentation_config(
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
    size: PhysicalSize<u32>,
    uncapped: bool,
) -> Result<wgpu::SurfaceConfiguration> {
    let mut config = surface
        .get_default_config(adapter, size.width.max(1), size.height.max(1))
        .ok_or("unsupported surface")?;
    let caps = surface.get_capabilities(adapter);
    config.format = caps
        .formats
        .into_iter()
        .find(|format| {
            matches!(
                format,
                wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
            )
        })
        .ok_or("missing sRGB surface format")?;
    config.present_mode = if uncapped {
        wgpu::PresentMode::AutoNoVsync
    } else {
        wgpu::PresentMode::AutoVsync
    };
    Ok(config)
}

fn vsync_period(
    monitor: Option<&winit::monitor::MonitorHandle>,
    present_mode: wgpu::PresentMode,
) -> Option<Duration> {
    if matches!(
        present_mode,
        wgpu::PresentMode::AutoNoVsync | wgpu::PresentMode::Immediate | wgpu::PresentMode::Mailbox
    ) {
        return None;
    }
    let mhz = monitor
        .and_then(winit::monitor::MonitorHandle::refresh_rate_millihertz)
        .filter(|&rate| rate >= 10_000)?;
    Some(Duration::from_nanos(1_000_000_000_000 / u64::from(mhz)))
}

fn create_window(events: &ActiveEventLoop, fullscreen: bool) -> Result<Arc<Window>> {
    let mut attrs = Window::default_attributes()
        .with_title("Ferrix — Feature Showcase")
        .with_inner_size(LogicalSize::new(1120, 720));
    #[cfg(target_os = "macos")]
    {
        attrs = attrs.with_borderless_game(true);
        if fullscreen {
            attrs = attrs.with_has_shadow(false);
        }
    }
    #[cfg(not(target_os = "macos"))]
    if fullscreen {
        attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
    }
    let window = Arc::new(events.create_window(attrs)?);
    #[cfg(target_os = "macos")]
    if fullscreen {
        let _ = window.set_simple_fullscreen(true);
    }
    if std::env::args().any(|arg| arg == "--always-on-top") {
        window.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
    }
    Ok(window)
}

fn build_scaler(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    output: [u32; 2],
    format: wgpu::TextureFormat,
    mode: RenderMode,
    requested: UpscaleMode,
) -> Result<(Option<Box<dyn UpscalerBackend>>, UpscaleMode)> {
    let effective = if requested == UpscaleMode::Temporal && !mode.supports_temporal() {
        UpscaleMode::Cubic
    } else {
        requested
    };
    let scale = UpscalerConfig::quality(output, format);
    let scaler: Option<Box<dyn UpscalerBackend>> = match effective {
        UpscaleMode::Native => None,
        UpscaleMode::Linear => Some(Box::new(Spatial::new(device, scale, Backend::Linear)?)),
        UpscaleMode::Cubic => Some(upscale::select(device, scale, |_| None)?),
        UpscaleMode::Temporal => Some(Box::new(upscale::Temporal::new(device, queue, scale)?)),
    };
    Ok((scaler, effective))
}

fn build_pipeline(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    size: [u32; 2],
    mode: RenderMode,
    effective_upscale: UpscaleMode,
) -> Result<ActivePipeline> {
    let [width, height] = size;
    let temporal = effective_upscale == UpscaleMode::Temporal;
    match mode {
        RenderMode::Forward => Ok(ActivePipeline::Forward(CubeRenderer::new(
            device, format, width, height,
        ))),
        RenderMode::Visibility => {
            let r = if temporal {
                VisibilityRenderer::new_temporal(device, None, format, width, height)
            } else {
                VisibilityRenderer::new(device, format, width, height)
            }
            .ok_or("visibility renderer unsupported on this device")?;
            Ok(ActivePipeline::Visibility(Box::new(r)))
        }
        RenderMode::Gi | RenderMode::GiTemporal => {
            let r = if temporal {
                VisibilityRenderer::new_temporal(device, Some(queue), format, width, height)
            } else {
                VisibilityRenderer::new_gi(device, queue, format, width, height)
            }
            .ok_or("GI renderer unsupported on this device")?;
            Ok(ActivePipeline::Visibility(Box::new(r)))
        }
        RenderMode::Arena => Ok(ActivePipeline::Arena),
    }
}

impl Showcase {
    async fn new(events: &ActiveEventLoop, uncapped: bool) -> Result<Self> {
        let fullscreen = std::env::args().any(|arg| arg == "--fullscreen");
        let mode = parse_mode_arg().unwrap_or(RenderMode::GiTemporal);
        let upscale = if mode == RenderMode::GiTemporal {
            UpscaleMode::Temporal
        } else {
            UpscaleMode::Native
        };
        let window = create_window(events, fullscreen)?;
        let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
            events.owned_display_handle(),
        ));
        desc.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all());
        let instance = wgpu::Instance::new(desc);
        let surface = instance.create_surface(window.clone())?;
        let (adapter, device, queue) = ferrix_render::adapter::connect_with_optional_features(
            &instance,
            Some(&surface),
            wgpu::Features::empty(),
        )
        .await?;
        let size = window.inner_size();
        let config = presentation_config(&surface, &adapter, size, uncapped)?;
        surface.configure(&device, &config);

        let output = [config.width, config.height];
        let (scaler, effective_upscale) =
            build_scaler(&device, &queue, output, config.format, mode, upscale)?;
        let render_size = scaler.as_ref().map_or(output, |s| s.config().input);
        let pipeline = build_pipeline(
            &device,
            &queue,
            config.format,
            render_size,
            mode,
            effective_upscale,
        )?;
        let arena = ArenaRenderer::new(
            &device,
            &queue,
            config.format,
            render_size[0],
            render_size[1],
        );

        let mut hud = hud::Hud::new(&device, config.format);
        if std::env::args().any(|arg| arg == "--no-hud") {
            hud.set_visible(false);
        }
        let cursor = cursor::SoftwareCursor::new(&device, config.format);
        let sim = Simulation::new()?;
        let monitor = window.current_monitor();
        let vsync = vsync_period(monitor.as_ref(), config.present_mode);
        let mut camera = Camera::default();
        if mode == RenderMode::Arena {
            camera.select_preset(3);
        }

        let mut flags = WindowFlags::default();
        flags.set(WindowFlags::FULLSCREEN, fullscreen);
        flags.set(WindowFlags::UNCAPPED, uncapped);
        flags.set(WindowFlags::MINIMIZED, size.width == 0 || size.height == 0);
        let mut showcase = Self {
            pacer: std::env::args()
                .any(|arg| arg == "--pace")
                .then(|| pacing::Pacer::new(vsync)),
            monitor,
            hud,
            cursor,
            window,
            instance,
            surface,
            config,
            device,
            queue,
            mode,
            upscale,
            effective_upscale,
            pipeline,
            arena,
            scaler,
            sim,
            camera,
            keys: KeysHeld::default(),
            last_drag_pos: None,
            last_tick: Instant::now(),
            toast: Toast::empty(),
            flags,
            frames: 0,
        };
        if showcase.flags.has(WindowFlags::FULLSCREEN) {
            showcase.set_cursor_capture(true, false);
        }
        showcase.toast.set("FERRIX SHOWCASE READY [1-5] [H]");
        Ok(showcase)
    }

    fn render_size(&self) -> [u32; 2] {
        self.scaler
            .as_ref()
            .map_or([self.config.width, self.config.height], |s| {
                s.config().input
            })
    }

    fn rebuild_pipeline(&mut self) -> Result<()> {
        let output = [self.config.width.max(1), self.config.height.max(1)];
        let (scaler, effective) = build_scaler(
            &self.device,
            &self.queue,
            output,
            self.config.format,
            self.mode,
            self.upscale,
        )?;
        let render_size = scaler.as_ref().map_or(output, |s| s.config().input);
        self.pipeline = build_pipeline(
            &self.device,
            &self.queue,
            self.config.format,
            render_size,
            self.mode,
            effective,
        )?;
        self.arena
            .resize(&self.device, render_size[0], render_size[1]);
        self.scaler = scaler;
        self.effective_upscale = effective;
        Ok(())
    }

    fn switch_mode(&mut self, next: RenderMode) -> Result<()> {
        self.mode = next;
        if next == RenderMode::GiTemporal {
            self.upscale = UpscaleMode::Temporal;
        } else if next == RenderMode::Arena && self.upscale == UpscaleMode::Temporal {
            self.upscale = UpscaleMode::Native;
        }
        self.rebuild_pipeline()?;
        if next == RenderMode::Arena {
            self.camera.select_preset(3);
        }
        self.toast.set(format!("MODE {}", next.label()));
        Ok(())
    }

    fn cycle_upscale(&mut self) -> Result<()> {
        self.upscale = self.upscale.next();
        self.rebuild_pipeline()?;
        if self.upscale == self.effective_upscale {
            self.toast
                .set(format!("UPSCALE {}", self.effective_upscale.label()));
        } else {
            self.toast
                .set(format!("UP {} (FALLBACK)", self.effective_upscale.label()));
        }
        Ok(())
    }

    fn toggle_vsync(&mut self) {
        let next = !self.flags.has(WindowFlags::UNCAPPED);
        self.flags.set(WindowFlags::UNCAPPED, next);
        self.config.present_mode = if next {
            wgpu::PresentMode::AutoNoVsync
        } else {
            wgpu::PresentMode::AutoVsync
        };
        self.surface.configure(&self.device, &self.config);
        self.reset_pacer();
        self.toast.set(if next { "UNCAPPED" } else { "VSYNC ON" });
    }

    fn toggle_pacing(&mut self) {
        if self.pacer.is_some() {
            self.pacer = None;
            self.toast.set("PACING OFF");
        } else {
            let period = vsync_period(self.monitor.as_ref(), self.config.present_mode);
            self.pacer = Some(pacing::Pacer::new(period));
            self.toast.set("PACING ON");
        }
    }

    fn reset_temporal_history(&mut self) {
        if let ActivePipeline::Visibility(r) = &self.pipeline {
            r.reset_motion();
        }
    }

    fn set_cursor_capture(&mut self, captured: bool, warp_os_cursor: bool) {
        if !captured && warp_os_cursor {
            if let Some([x, y]) = self.cursor.position() {
                let _ = self.window.set_cursor_position(PhysicalPosition::new(x, y));
            }
        }
        self.window.set_cursor_visible(!captured);
        if captured {
            if self.window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                let _ = self.window.set_cursor_grab(CursorGrabMode::Confined);
            }
        } else {
            let _ = self.window.set_cursor_grab(CursorGrabMode::None);
        }
        let size = self.window.inner_size();
        self.cursor.set_captured(
            captured,
            size.width.max(self.config.width),
            size.height.max(self.config.height),
        );
    }

    fn set_fullscreen(&mut self, enable: bool) {
        if self.flags.has(WindowFlags::FULLSCREEN) == enable {
            return;
        }
        self.flags.set(WindowFlags::FULLSCREEN, enable);
        #[cfg(target_os = "macos")]
        {
            if enable {
                self.window.set_has_shadow(false);
                if !self.window.simple_fullscreen() && self.window.fullscreen().is_none() {
                    let _ = self.window.set_simple_fullscreen(true);
                }
            } else {
                if self.window.simple_fullscreen() {
                    let _ = self.window.set_simple_fullscreen(false);
                }
                if self.window.fullscreen().is_some() {
                    self.window.set_fullscreen(None);
                }
                self.window.set_has_shadow(true);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.window
                .set_fullscreen(enable.then_some(Fullscreen::Borderless(None)));
        }
        self.sync_monitor();
        self.reset_pacer();
        self.set_cursor_capture(enable, !enable);
        self.toast.set(if enable {
            "BORDERLESS FULLSCREEN"
        } else {
            "WINDOWED MODE"
        });
    }

    fn reset_pacer(&mut self) {
        if let Some(pacer) = &mut self.pacer {
            pacer.reset(vsync_period(
                self.monitor.as_ref(),
                self.config.present_mode,
            ));
        }
    }

    fn sync_monitor(&mut self) {
        let current = self.window.current_monitor();
        if current != self.monitor {
            self.monitor = current;
            self.reset_pacer();
        }
    }

    fn resize(&mut self, size: PhysicalSize<u32>) -> Result<()> {
        let minimized = size.width == 0 || size.height == 0;
        self.flags.set(WindowFlags::MINIMIZED, minimized);
        if minimized || (size.width, size.height) == (self.config.width, self.config.height) {
            return Ok(());
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        let output = [size.width, size.height];
        let [width, height] = if let Some(s) = &mut self.scaler {
            s.initialize(
                &self.device,
                UpscalerConfig::quality(output, self.config.format),
            )?;
            s.config().input
        } else {
            output
        };
        match &mut self.pipeline {
            ActivePipeline::Forward(r) => r.resize(&self.device, width, height),
            ActivePipeline::Visibility(r) => r.resize(&self.device, width, height),
            ActivePipeline::Arena => {}
        }
        self.arena.resize(&self.device, width, height);
        self.cursor.resize(size.width, size.height);
        Ok(())
    }

    fn update_camera_keys(&mut self, dt: f32) {
        let fwd = self.keys.axis(KeysHeld::UP, KeysHeld::DOWN);
        let right = self.keys.axis(KeysHeld::RIGHT, KeysHeld::LEFT);
        let up = self.keys.axis(KeysHeld::PAGE_UP, KeysHeld::PAGE_DOWN);
        if fwd != 0.0 || right != 0.0 || up != 0.0 {
            self.camera.pan_local(fwd, right, up, dt);
        }
    }

    fn encode_overlay(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        now: Instant,
    ) {
        let snapshot = HudSnapshot {
            mode: self.mode.label(),
            upscale: self.effective_upscale.label(),
            render_size: self.render_size(),
            output_size: [self.config.width, self.config.height],
            uncapped: self.flags.has(WindowFlags::UNCAPPED),
            paced: self.pacer.is_some(),
            entities: self.sim.entity_count(),
            motion: self.sim.motion().label(),
            meshlets: self.arena.active_meshlets(),
            triangles: self.arena.active_triangles(),
            toast: self.toast.active(now),
        };
        let scale_factor = self.window.scale_factor();
        let hud_slot = self.hud.prepare(
            &self.queue,
            self.config.width,
            self.config.height,
            scale_factor,
            &snapshot,
        );
        let cursor_slot = self.cursor.prepare(
            &self.queue,
            self.config.width,
            self.config.height,
            scale_factor,
        );
        if hud_slot.is_none() && cursor_slot.is_none() {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Showcase overlay"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        if let Some(slot) = hud_slot {
            self.hud.draw(&mut pass, slot);
        }
        if let Some(slot) = cursor_slot {
            self.cursor.draw(&mut pass, slot);
        }
    }

    fn redraw(&mut self) -> Result<()> {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;
        self.sim.update(dt);
        self.update_camera_keys(dt.as_secs_f32().min(0.1));

        let start = self.pacer.is_some().then(Instant::now);
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            Frame::Success(frame) => (frame, false),
            Frame::Suboptimal(frame) => (frame, true),
            Frame::Timeout | Frame::Occluded => return Ok(()),
            Frame::Outdated | Frame::Lost => {
                self.surface = self.instance.create_surface(self.window.clone())?;
                self.surface.configure(&self.device, &self.config);
                return Ok(());
            }
            Frame::Validation => return Err("surface validation failed".into()),
        };
        let acquired = start.map(|_| Instant::now());
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let color = self.scaler.as_ref().map_or(&view, |s| s.color());
        #[allow(clippy::cast_precision_loss)]
        let vp = self
            .camera
            .view_projection(self.config.width as f32 / self.config.height as f32);
        let hero_model = self.sim.hero_matrix();

        match &self.pipeline {
            ActivePipeline::Forward(r) => {
                r.encode_with_camera(&mut encoder, &self.queue, color, hero_model, vp);
            }
            ActivePipeline::Visibility(r) => {
                r.encode_with_camera(&mut encoder, &self.queue, color, hero_model, vp);
            }
            ActivePipeline::Arena => {
                self.arena.encode(
                    &mut encoder,
                    &self.queue,
                    color,
                    vp,
                    self.sim.orbiter_matrices(),
                );
            }
        }
        if let Some(s) = &mut self.scaler {
            s.evaluate(
                &mut encoder,
                UpscalerInputs {
                    output: &view,
                    temporal: match &self.pipeline {
                        ActivePipeline::Visibility(r) => r.temporal_inputs(),
                        ActivePipeline::Forward(_) | ActivePipeline::Arena => None,
                    },
                },
            )?;
        }

        self.encode_overlay(&mut encoder, &view, now);

        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(frame);
        let presented = Instant::now();
        self.hud.tick(presented);
        if let (Some(pacer), Some(a), Some(b)) = (&mut self.pacer, start, acquired) {
            pacer.presented(b, presented, b - a);
        }
        self.frames += 1;
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Ok(())
    }

    fn handle_key(&mut self, key: &Key, modifiers: ModifiersState, events: &ActiveEventLoop) {
        if is_quit_shortcut(key, modifiers) {
            self.set_cursor_capture(false, true);
            events.exit();
            return;
        }
        if is_fullscreen_toggle(key, modifiers) {
            self.set_fullscreen(!self.flags.has(WindowFlags::FULLSCREEN));
            return;
        }
        let result: Result<()> = match key {
            Key::Named(NamedKey::Space) => {
                let m = self.sim.cycle_motion();
                self.toast.set(format!("MOTION {}", m.label()));
                Ok(())
            }
            Key::Character(c) => match c.to_ascii_lowercase().as_str() {
                "1" => self.switch_mode(RenderMode::Forward),
                "2" => self.switch_mode(RenderMode::Visibility),
                "3" => self.switch_mode(RenderMode::Gi),
                "4" => self.switch_mode(RenderMode::GiTemporal),
                "5" => self.switch_mode(RenderMode::Arena),
                "u" => self.cycle_upscale(),
                "v" => {
                    self.toggle_vsync();
                    Ok(())
                }
                "p" => {
                    self.toggle_pacing();
                    Ok(())
                }
                "h" => {
                    let on = self.hud.toggle();
                    if on {
                        self.toast.set("HUD ON");
                    }
                    Ok(())
                }
                "c" => {
                    let name = self.camera.next_preset();
                    self.reset_temporal_history();
                    self.toast.set(format!("CAM CUT: {name}"));
                    Ok(())
                }
                "r" => {
                    self.reset_temporal_history();
                    self.toast.set("HISTORY RESET");
                    Ok(())
                }
                "m" => {
                    let on = self.arena.toggle_cluster_colors();
                    self.toast.set(if on {
                        "MESHLET COLORS ON"
                    } else {
                        "MESHLET SHADED"
                    });
                    Ok(())
                }
                "+" | "=" => self
                    .sim
                    .step_entity_tier(1)
                    .map(|msg| self.toast.set(msg))
                    .map_err(Into::into),
                "-" | "_" => self
                    .sim
                    .step_entity_tier(-1)
                    .map(|msg| self.toast.set(msg))
                    .map_err(Into::into),
                "]" => {
                    let msg = self.arena.step_lod(&self.queue, 1);
                    self.toast.set(msg);
                    Ok(())
                }
                "[" => {
                    let msg = self.arena.step_lod(&self.queue, -1);
                    self.toast.set(msg);
                    Ok(())
                }
                "s" => self
                    .sim
                    .verify_ron_roundtrip()
                    .map(|msg| self.toast.set(msg))
                    .map_err(Into::into),
                "l" => self
                    .sim
                    .reload_scene()
                    .map(|msg| {
                        self.reset_temporal_history();
                        self.toast.set(msg);
                    })
                    .map_err(Into::into),
                _ => Ok(()),
            },
            _ => Ok(()),
        };
        if let Err(err) = result {
            self.toast.set(format!("ERR: {err}"));
        }
    }

    fn update_nav_key(&mut self, key: &Key, pressed: bool) {
        match key {
            Key::Named(NamedKey::ArrowUp) => self.keys.set(KeysHeld::UP, pressed),
            Key::Named(NamedKey::ArrowDown) => self.keys.set(KeysHeld::DOWN, pressed),
            Key::Named(NamedKey::ArrowLeft) => self.keys.set(KeysHeld::LEFT, pressed),
            Key::Named(NamedKey::ArrowRight) => self.keys.set(KeysHeld::RIGHT, pressed),
            Key::Character(c) if c.eq_ignore_ascii_case("e") => {
                self.keys.set(KeysHeld::PAGE_UP, pressed);
            }
            Key::Character(c) if c.eq_ignore_ascii_case("q") => {
                self.keys.set(KeysHeld::PAGE_DOWN, pressed);
            }
            _ => {}
        }
    }

    fn handle_pointer_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor.set_os_position(
                    position.x,
                    position.y,
                    self.config.width,
                    self.config.height,
                );
                if self.flags.has(WindowFlags::DRAGGING) && !self.cursor.is_captured() {
                    if let Some([lx, ly]) = self.last_drag_pos {
                        #[allow(clippy::cast_possible_truncation)]
                        self.camera
                            .orbit((position.x - lx) as f32, (position.y - ly) as f32);
                    }
                    self.last_drag_pos = Some([position.x, position.y]);
                }
                true
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let pressed = *state == ElementState::Pressed;
                self.flags.set(WindowFlags::DRAGGING, pressed);
                if !pressed {
                    self.last_drag_pos = None;
                } else if self.flags.has(WindowFlags::FULLSCREEN) && !self.cursor.is_captured() {
                    self.set_cursor_capture(true, false);
                }
                true
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y,
                    #[allow(clippy::cast_possible_truncation)]
                    MouseScrollDelta::PixelDelta(p) => (p.y / 30.0) as f32,
                };
                self.camera.zoom(lines);
                true
            }
            _ => false,
        }
    }
}

struct Benchmark {
    previous: Option<Instant>,
    samples: Vec<f64>,
}

impl Benchmark {
    fn record(&mut self, showcase: &Showcase) -> bool {
        if showcase.frames < WARMUP {
            return false;
        }
        let now = Instant::now();
        if let Some(last) = self.previous.replace(now) {
            self.samples.push((now - last).as_secs_f64() * 1000.0);
        }
        if self.samples.len() < BENCH_FRAMES {
            return false;
        }
        let input = showcase.render_size();
        let mut sorted = self.samples.clone();
        sorted.sort_unstable_by(f64::total_cmp);
        let tail = sorted.len().div_ceil(100);
        let split = sorted.len() - tail;
        #[allow(clippy::cast_precision_loss)]
        let fps = BENCH_FRAMES as f64 * 1000.0 / self.samples.iter().sum::<f64>();
        #[allow(clippy::cast_precision_loss)]
        let low = BENCH_FRAMES.div_ceil(100) as f64 * 1000.0 / sorted[split..].iter().sum::<f64>();
        println!(
            "Showcase {} | {} ({}x{} -> {}x{}) | {:?} | pace={} | {fps:.1} FPS | 1% low {low:.1} FPS | p99 {:.3} ms",
            showcase.mode.label(),
            showcase.effective_upscale.label(),
            input[0],
            input[1],
            showcase.config.width,
            showcase.config.height,
            showcase.config.present_mode,
            showcase.pacer.is_some(),
            sorted[split - 1]
        );
        true
    }
}

#[derive(Default)]
struct App {
    benchmark: Option<Benchmark>,
    showcase: Option<Showcase>,
    error: Option<Box<dyn Error>>,
    modifiers: ModifiersState,
    smoke: bool,
    uncapped: bool,
}

impl App {
    fn advance_smoke(&mut self, events: &ActiveEventLoop) -> Result<()> {
        let Some(showcase) = &mut self.showcase else {
            return Ok(());
        };
        match showcase.frames {
            20 => {
                showcase.switch_mode(RenderMode::Forward)?;
                let _ = showcase
                    .window
                    .request_inner_size(PhysicalSize::new(720, 540));
            }
            40 => {
                showcase.switch_mode(RenderMode::Visibility)?;
                showcase.upscale = UpscaleMode::Cubic;
                showcase.rebuild_pipeline()?;
            }
            60 => {
                showcase.switch_mode(RenderMode::Gi)?;
                showcase.upscale = UpscaleMode::Linear;
                showcase.rebuild_pipeline()?;
                let _ = showcase.camera.next_preset();
                showcase.reset_temporal_history();
            }
            80 => {
                showcase.switch_mode(RenderMode::Arena)?;
                let _ = showcase.arena.step_lod(&showcase.queue, 3);
                let _ = showcase.sim.step_entity_tier(1)?;
                let _ = showcase.sim.verify_ron_roundtrip()?;
            }
            120 => {
                println!(
                    "Showcase smoke passed | {} frames | final {}x{} | {} entities | LOD {} ({} meshlets, {} tris) | {} sim ticks",
                    showcase.frames,
                    showcase.config.width,
                    showcase.config.height,
                    showcase.sim.entity_count(),
                    showcase.arena.lod_index(),
                    showcase.arena.active_meshlets(),
                    showcase.arena.active_triangles(),
                    showcase.sim.ticks(),
                );
                events.exit();
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_redraw(&mut self, events: &ActiveEventLoop) {
        let Some(showcase) = &mut self.showcase else {
            return;
        };
        let before = showcase.frames;
        if let Err(error) = showcase.redraw() {
            self.error = Some(error);
            events.exit();
            return;
        }
        if before != showcase.frames
            && self
                .benchmark
                .as_mut()
                .is_some_and(|bench| bench.record(showcase))
        {
            events.exit();
            return;
        }
        if self.smoke {
            if let Err(error) = self.advance_smoke(events) {
                self.error = Some(error);
                events.exit();
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.showcase.is_some() {
            return;
        }
        match pollster::block_on(Showcase::new(events, self.uncapped)) {
            Ok(showcase) => {
                showcase.window.request_redraw();
                self.showcase = Some(showcase);
            }
            Err(err) => {
                self.error = Some(err);
                events.exit();
            }
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let Some(showcase) = &mut self.showcase else {
            return;
        };
        if events.exiting()
            || showcase.flags.has(WindowFlags::OCCLUDED)
            || showcase.flags.has(WindowFlags::MINIMIZED)
        {
            events.set_control_flow(ControlFlow::Wait);
            return;
        }
        let uncapped = showcase.flags.has(WindowFlags::UNCAPPED);
        if let Some(pacer) = &mut showcase.pacer {
            if let Some(deadline) = pacer.deadline.filter(|&d| d > Instant::now()) {
                events.set_control_flow(ControlFlow::WaitUntil(deadline));
            } else {
                events.set_control_flow(if uncapped {
                    ControlFlow::Poll
                } else {
                    ControlFlow::Wait
                });
                showcase.window.request_redraw();
            }
        } else if uncapped {
            events.set_control_flow(ControlFlow::Poll);
            showcase.window.request_redraw();
        }
    }

    fn device_event(&mut self, events: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if events.exiting() {
            return;
        }
        let Some(showcase) = &mut self.showcase else {
            return;
        };
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if showcase.flags.has(WindowFlags::DRAGGING) && showcase.cursor.is_captured() {
                #[allow(clippy::cast_possible_truncation)]
                showcase.camera.orbit(dx as f32, dy as f32);
            } else {
                showcase.cursor.apply_delta(
                    dx,
                    dy,
                    showcase.window.scale_factor(),
                    showcase.config.width,
                    showcase.config.height,
                );
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if events.exiting() {
            return;
        }
        let Some(showcase) = &mut self.showcase else {
            return;
        };
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Resized(_)
        ) {
            showcase.sync_monitor();
        }
        if showcase.handle_pointer_event(&event) {
            return;
        }
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
                return;
            }
            WindowEvent::CloseRequested => {
                showcase.set_cursor_capture(false, false);
                events.exit();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                showcase.update_nav_key(&event.logical_key, pressed);
                if pressed && !event.repeat {
                    showcase.handle_key(&event.logical_key, self.modifiers, events);
                }
            }
            WindowEvent::Focused(focused) => {
                if !focused {
                    showcase.flags.set(WindowFlags::DRAGGING, false);
                    showcase.last_drag_pos = None;
                }
                if showcase.flags.has(WindowFlags::FULLSCREEN) {
                    showcase.set_cursor_capture(focused, false);
                } else if !focused && showcase.cursor.is_captured() {
                    showcase.set_cursor_capture(false, false);
                }
            }
            WindowEvent::Resized(size) => {
                if let Err(err) = showcase.resize(size) {
                    self.error = Some(err);
                    events.exit();
                    return;
                }
            }
            WindowEvent::Occluded(value) => showcase.flags.set(WindowFlags::OCCLUDED, value),
            WindowEvent::RedrawRequested
                if !showcase.flags.has(WindowFlags::OCCLUDED)
                    && !showcase.flags.has(WindowFlags::MINIMIZED) =>
            {
                self.handle_redraw(events);
                if events.exiting() {
                    return;
                }
            }
            _ => return,
        }
        if let Some(showcase) = &self.showcase {
            if showcase.pacer.is_none()
                && !showcase.flags.has(WindowFlags::UNCAPPED)
                && !showcase.flags.has(WindowFlags::OCCLUDED)
                && !showcase.flags.has(WindowFlags::MINIMIZED)
            {
                showcase.window.request_redraw();
            }
        }
    }
}

fn parse_mode_arg() -> Option<RenderMode> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--mode" {
            return args.next().and_then(|v| RenderMode::from_arg(&v));
        }
    }
    None
}

fn is_fullscreen_toggle(key: &Key, modifiers: ModifiersState) -> bool {
    match key {
        Key::Named(NamedKey::F11) => true,
        Key::Named(NamedKey::Enter) => modifiers.alt_key() || modifiers.super_key(),
        Key::Character(c) => {
            c.eq_ignore_ascii_case("f") && modifiers.super_key() && modifiers.control_key()
        }
        _ => false,
    }
}

fn is_quit_shortcut(key: &Key, modifiers: ModifiersState) -> bool {
    match key {
        Key::Named(NamedKey::Escape) => true,
        Key::Character(c) => c.eq_ignore_ascii_case("q") && modifiers.super_key(),
        _ => false,
    }
}

fn main() -> Result<()> {
    let mut app = App {
        benchmark: std::env::args()
            .any(|a| a == "--bench-frames")
            .then(|| Benchmark {
                previous: None,
                samples: Vec::with_capacity(BENCH_FRAMES),
            }),
        smoke: std::env::args().any(|a| a == "--smoke-test"),
        uncapped: std::env::args().any(|a| a == "--uncapped"),
        ..App::default()
    };
    EventLoop::new()?.run_app(&mut app)?;
    if let Some(err) = app.error {
        return Err(err);
    }
    Ok(())
}
