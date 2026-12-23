#[cfg(feature = "blend")]
mod blend;
mod character;
mod cursor;
mod hud;
#[cfg(all(target_os = "macos", feature = "metalfx"))]
mod metalfx;
mod pacing;
mod profile;
mod ui;
use ferrix_core::prelude::*;
use ferrix_render::upscale::{
    self, Backend, Spatial, UpscalerBackend, UpscalerConfig, UpscalerInputs,
};
use ferrix_render::{CubeRenderer, visibility::VisibilityRenderer};
use profile::{FRAMES, WARMUP};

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
    event::{DeviceEvent, DeviceId, ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorGrabMode, Window, WindowId},
};

enum Renderer {
    Character(Box<character::Demo>),
    Forward(CubeRenderer),
    Visibility(Box<VisibilityRenderer>),
}

impl Renderer {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        temporal: bool,
    ) -> Result<Self> {
        let lighting = std::env::args().any(|a| a == "--gi");
        let mut args = std::env::args().skip(1);
        let watching = std::env::args().any(|a| a == "--watch-blend");
        if watching || args.any(|arg| matches!(arg.as_str(), "--character" | "--portrait")) {
            if temporal || lighting || std::env::args().any(|a| a == "--visibility") {
                return Err("character requires forward rendering".into());
            }
            let path = (!watching)
                .then(|| args.next())
                .flatten()
                .filter(|p| !p.starts_with("--"));
            return Ok(Self::Character(Box::new(character::Demo::new(
                device,
                format,
                width,
                height,
                path.as_deref(),
            )?)));
        }
        if std::env::args().any(|arg| arg == "--refit") {
            return Err("--refit requires --character or --portrait".into());
        }
        let renderer = if temporal {
            VisibilityRenderer::new_temporal(
                device,
                lighting.then_some(queue),
                format,
                width,
                height,
            )
        } else if lighting {
            VisibilityRenderer::new_gi(device, queue, format, width, height)
        } else if std::env::args().any(|a| a == "--visibility") {
            VisibilityRenderer::new(device, format, width, height)
        } else {
            return Ok(Self::Forward(CubeRenderer::new(
                device, format, width, height,
            )));
        }
        .ok_or("selected preview requires visibility and compatible storage limits")?;
        if lighting {
            println!(
                "Ground GI | {}",
                if renderer.uses_ray_queries() {
                    "hardware ray queries"
                } else {
                    "analytic GPU intersections"
                }
            );
        }
        Ok(Self::Visibility(Box::new(renderer)))
    }
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

// This preview rotates in place instead of running the sandbox movement system.
#[derive(serde::Serialize, serde::Deserialize)]
struct Velocity(Vec3);

fn prefab() -> Result<Transform> {
    let mut registry = SceneRegistry::default();
    registry.register::<Velocity>("sandbox.velocity")?;
    let mut world = World::new();
    let ids = registry.instantiate(
        &mut world,
        include_str!("../../sandbox/assets/cube.prefab.ron"),
    )?;
    let id = ids.get(&SceneId(1)).ok_or("missing cube")?;
    Ok(*world
        .get::<Transform>(*id)
        .ok_or("missing cube transform")?)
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
    if std::env::args().any(|arg| arg == "--low-latency") {
        config.desired_maximum_frame_latency = 1;
    }
    println!(
        "Requested frame latency {} | modes {:?}",
        config.desired_maximum_frame_latency, caps.present_modes
    );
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

struct Preview {
    pacer: Option<pacing::Pacer>,
    monitor: Option<winit::monitor::MonitorHandle>,
    profile: Option<profile::Profile>,
    hud: Option<hud::Hud>,
    ui: Option<ui::Overlay>,
    cursor: cursor::SoftwareCursor,
    window: Arc<Window>,
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    scaler: Option<Box<dyn UpscalerBackend>>,
    base: Transform,
    start: Instant,
    fullscreen: bool,
    occluded: bool,
    minimized: bool,
    frames: u64,
}

impl Drop for Preview {
    fn drop(&mut self) {
        if self.cursor.is_captured() {
            self.set_cursor_capture(false, false);
        }
    }
}

impl Preview {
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
        if self.fullscreen == enable {
            return;
        }
        self.fullscreen = enable;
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
    }

    fn create_window(events: &ActiveEventLoop, fullscreen: bool) -> Result<Arc<Window>> {
        let mut attrs = Window::default_attributes()
            .with_title("Ferrix — Cube")
            .with_inner_size(LogicalSize::new(960, 640));
        #[cfg(target_os = "macos")]
        {
            // Hide Menu Bar and Dock completely in fullscreen (instead of AutoHide)
            // so mouse motion never pulls system chrome over the game frame.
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
            // Instant borderless fullscreen on the current desktop: no slow macOS Spaces
            // transition, instant Cmd+Tab, full-screen coverage without titlebar/dock/menubar.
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
        scale: UpscalerConfig,
        temporal: bool,
    ) -> Result<Option<Box<dyn UpscalerBackend>>> {
        let want_metalfx = std::env::args().any(|a| a == "--metalfx");
        if temporal {
            #[cfg(all(target_os = "macos", feature = "metalfx"))]
            if want_metalfx {
                return Ok(Some(Box::new(metalfx::MetalFxUpscaler::new(
                    device, queue, scale, true,
                )?)));
            }
            let _ = want_metalfx;
            Ok(Some(Box::new(upscale::Temporal::new(
                device, queue, scale,
            )?)))
        } else if std::env::args().any(|a| a == "--upscale-linear") {
            Ok(Some(Box::new(Spatial::new(
                device,
                scale,
                Backend::Linear,
            )?)))
        } else if want_metalfx {
            #[cfg(all(target_os = "macos", feature = "metalfx"))]
            {
                Ok(Some(upscale::select(device, scale, |backend| {
                    (backend == Backend::MetalFx)
                        .then(|| metalfx::MetalFxUpscaler::new(device, queue, scale, false).ok())
                        .flatten()
                        .map(|s| Box::new(s) as Box<dyn UpscalerBackend>)
                })?))
            }
            #[cfg(not(all(target_os = "macos", feature = "metalfx")))]
            {
                Ok(Some(upscale::select(device, scale, |_| None)?))
            }
        } else if std::env::args().any(|a| a == "--upscale") {
            Ok(Some(upscale::select(device, scale, |_| None)?))
        } else {
            Ok(None)
        }
    }

    async fn new(events: &ActiveEventLoop, uncapped: bool) -> Result<Self> {
        let base = prefab()?;
        let fullscreen = std::env::args().any(|arg| arg == "--fullscreen");
        let window = Self::create_window(events, fullscreen)?;
        let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
            events.owned_display_handle(),
        ));
        desc.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all());
        let instance = wgpu::Instance::new(desc);
        let surface = instance.create_surface(window.clone())?;
        let profiling = std::env::args().any(|a| a == "--profile-frames");
        let features = if profiling {
            wgpu::Features::TIMESTAMP_QUERY
        } else {
            wgpu::Features::empty()
        };
        let (adapter, device, queue) = ferrix_render::adapter::connect_with_optional_features(
            &instance,
            Some(&surface),
            features,
        )
        .await?;
        let size = window.inner_size();
        let config = presentation_config(&surface, &adapter, size, uncapped)?;
        surface.configure(&device, &config);
        let output = [config.width, config.height];
        let scale = UpscalerConfig::quality(output, config.format);
        let temporal = std::env::args().any(|a| a == "--temporal");
        let scaler = Self::build_scaler(&device, &queue, scale, temporal)?;
        let [width, height] = scaler.as_ref().map_or(output, |s| {
            println!(
                "Upscaler {:?} | {:?} -> {:?}",
                s.backend(),
                s.config().input,
                output
            );
            s.config().input
        });
        let renderer = Renderer::new(&device, &queue, config.format, width, height, temporal)?;
        let hud = (!std::env::args().any(|a| a == "--no-hud"))
            .then(|| hud::Hud::new(&device, config.format));
        let ui = std::env::args()
            .any(|a| a == "--ui")
            .then(|| ui::Overlay::new(&device, config.format));
        let cursor = cursor::SoftwareCursor::new(&device, config.format);
        let monitor = window.current_monitor();
        let vsync = vsync_period(monitor.as_ref(), config.present_mode);
        let mut preview = Self {
            pacer: std::env::args()
                .any(|a| a == "--pace")
                .then(|| pacing::Pacer::new(vsync)),
            monitor,
            profile: profiling.then(|| {
                profile::Profile::new(&device, Self::pass_names(&renderer), scaler.is_some())
            }),
            hud,
            ui,
            cursor,
            window,
            instance,
            surface,
            config,
            device,
            queue,
            renderer,
            scaler,
            base,
            start: Instant::now(),
            fullscreen,
            occluded: false,
            minimized: size.width == 0 || size.height == 0,
            frames: 0,
        };
        if preview.fullscreen {
            preview.set_cursor_capture(true, false);
        }
        Ok(preview)
    }

    fn pass_names(renderer: &Renderer) -> Vec<&'static str> {
        match renderer {
            Renderer::Forward(_) => vec!["forward"],
            Renderer::Visibility(_) => vec!["visibility", "resolve"],
            Renderer::Character(d) => {
                let mut passes = vec!["skin"];
                if d.renderer.hierarchy().is_some() {
                    passes.push("refit");
                }
                passes.push("character");
                if d.renderer.is_portrait() {
                    passes.push("diffusion");
                }
                passes
            }
        }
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
        self.minimized = size.width == 0 || size.height == 0;
        if self.minimized || (size.width, size.height) == (self.config.width, self.config.height) {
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
        match &mut self.renderer {
            Renderer::Character(r) => r.renderer.resize(&self.device, width, height),
            Renderer::Forward(r) => r.resize(&self.device, width, height),
            Renderer::Visibility(r) => r.resize(&self.device, width, height),
        }
        self.cursor.resize(size.width, size.height);
        Ok(())
    }

    fn encode_overlay(
        overlays: (
            Option<&mut ui::Overlay>,
            Option<&mut hud::Hud>,
            &mut cursor::SoftwareCursor,
        ),
        encoder: &mut wgpu::CommandEncoder,
        gpu: (&wgpu::Device, &wgpu::Queue),
        view: &wgpu::TextureView,
        viewport: ([u32; 2], f64),
    ) {
        let (ui, hud, cursor) = overlays;
        let (device, queue) = gpu;
        let ([width, height], scale_factor) = viewport;
        if let Some(ui) = ui {
            ui.encode(device, queue, encoder, view, [width, height], scale_factor);
        }
        let (hud, hud_slot) = match hud {
            Some(hud) => {
                let slot = hud.prepare(queue, width, height, scale_factor);
                (Some(hud), Some(slot))
            }
            None => (None, None),
        };
        let cursor_slot = cursor.prepare(queue, width, height, scale_factor);
        if hud_slot.is_none() && cursor_slot.is_none() {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Overlay"),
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
        if let (Some(hud), Some(slot)) = (hud, hud_slot) {
            hud.draw(&mut pass, slot);
        }
        if let Some(slot) = cursor_slot {
            cursor.draw(&mut pass, slot);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn redraw(&mut self) -> Result<()> {
        let profile = self.profile.as_mut().filter(|_| self.frames >= WARMUP);
        let start = (profile.is_some() || self.pacer.is_some()).then(Instant::now);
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
        let stride = profile.as_ref().map_or(0, |p| p.stride());
        let queries = profile.as_ref().and_then(|p| p.queries());
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut model = self.base;
        let angle = (self.start.elapsed().as_secs_f64() * 0.75) % std::f64::consts::TAU;
        #[allow(clippy::cast_possible_truncation)]
        let spin = Quat::from_rotation_y(angle as f32);
        model.rotation = spin * model.rotation;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let color = self.scaler.as_ref().map_or(&view, |s| s.color());
        #[allow(clippy::cast_precision_loss)]
        let vp = ferrix_render::camera(self.config.width as f32 / self.config.height as f32);
        match &mut self.renderer {
            Renderer::Character(r) => r.draw(&mut encoder, &self.queue, color, queries),
            Renderer::Forward(r) => {
                r.encode_profiled(
                    &mut encoder,
                    &self.queue,
                    color,
                    model.matrix(),
                    vp,
                    queries,
                );
            }
            Renderer::Visibility(r) => {
                r.encode_profiled(
                    &mut encoder,
                    &self.queue,
                    color,
                    model.matrix(),
                    vp,
                    queries,
                );
            }
        }
        if let Some(s) = &mut self.scaler {
            if s.backend() == Backend::MetalFx {
                self.queue.submit([encoder.finish()]);
                encoder = self
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            }
            s.evaluate_profiled(
                &mut encoder,
                UpscalerInputs {
                    output: &view,
                    temporal: match &self.renderer {
                        Renderer::Visibility(r) => r.temporal_inputs(),
                        Renderer::Forward(_) | Renderer::Character(_) => None,
                    },
                },
                queries.map(|(q, i)| wgpu::RenderPassTimestampWrites {
                    query_set: q,
                    beginning_of_pass_write_index: Some(i + stride - 2),
                    end_of_pass_write_index: Some(i + stride - 1),
                }),
            )?;
        }
        Self::encode_overlay(
            (self.ui.as_mut(), self.hud.as_mut(), &mut self.cursor),
            &mut encoder,
            (&self.device, &self.queue),
            &view,
            (
                [self.config.width, self.config.height],
                self.window.scale_factor(),
            ),
        );
        self.queue.submit([encoder.finish()]);
        let submitted = profile.as_ref().map(|_| Instant::now());
        self.window.pre_present_notify();
        self.queue.present(frame);
        let presented = Instant::now();
        if let Some(hud) = &mut self.hud {
            hud.tick(presented);
        }
        if let (Some(p), Some(a), Some(b), Some(c)) = (profile, start, acquired, submitted) {
            p.record(a, b, c);
        }
        if let (Some(pacer), Some(a), Some(b)) = (&mut self.pacer, start, acquired) {
            pacer.presented(b, presented, b - a);
        }
        self.frames += 1;
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Ok(())
    }
}

struct Benchmark {
    previous: Option<Instant>,
    samples: Vec<f64>,
}

impl Benchmark {
    fn record(&mut self, preview: &Preview) -> bool {
        if preview.frames < WARMUP {
            return false;
        }
        let now = Instant::now();
        if let Some(last) = self.previous.replace(now) {
            self.samples.push((now - last).as_secs_f64() * 1000.);
        }
        if self.samples.len() < FRAMES as usize {
            return false;
        }
        let input = preview
            .scaler
            .as_ref()
            .map_or([preview.config.width, preview.config.height], |s| {
                s.config().input
            });
        println!(
            "Render {}x{} | adaptive pacing {}",
            input[0],
            input[1],
            preview.pacer.is_some()
        );
        let mut sorted = self.samples.clone();
        sorted.sort_unstable_by(f64::total_cmp);
        let tail = sorted.len().div_ceil(100);
        let split = sorted.len() - tail;
        let fps = f64::from(FRAMES) * 1000. / self.samples.iter().sum::<f64>();
        let low = f64::from(FRAMES.div_ceil(100)) * 1000. / sorted[split..].iter().sum::<f64>();
        println!(
            "{}x{} {:?} | {FRAMES} frames after {WARMUP} warmup | {fps:.1} FPS | 1% low {low:.1} FPS | p99 {:.3} ms",
            preview.config.width,
            preview.config.height,
            preview.config.present_mode,
            sorted[split - 1]
        );
        true
    }
}

#[derive(Default)]
struct App {
    benchmark: Option<Benchmark>,
    preview: Option<Preview>,
    error: Option<Box<dyn Error>>,
    modifiers: ModifiersState,
    smoke: bool,
    uncapped: bool,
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

impl App {
    fn handle_redraw(&mut self, events: &ActiveEventLoop) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        #[cfg(feature = "blend")]
        if let Renderer::Character(d) = &mut preview.renderer {
            let size = preview
                .scaler
                .as_ref()
                .map_or([preview.config.width, preview.config.height], |s| {
                    s.config().input
                });
            if d.reload(&preview.device, size) {
                preview.frames = 0;
                if let Some(bench) = &mut self.benchmark {
                    bench.previous = None;
                    bench.samples.clear();
                }
                if let Some(profile) = &mut preview.profile {
                    profile.reset();
                }
            }
            if d.waiting() {
                if (self.smoke || self.benchmark.is_some())
                    && preview.start.elapsed() > Duration::from_secs(60)
                {
                    self.error = Some("timed out waiting for first Blender asset".into());
                    events.exit();
                    return;
                }
                preview.frames = 0;
            }
        }
        let before = preview.frames;
        if let Err(error) = preview.redraw() {
            self.error = Some(error);
            events.exit();
            return;
        }
        if before != preview.frames
            && self
                .benchmark
                .as_mut()
                .is_some_and(|bench| bench.record(preview))
        {
            if let (Some(p), Some(bench)) = (&mut preview.profile, &self.benchmark) {
                self.error = p
                    .report(&preview.device, &preview.queue, &bench.samples)
                    .err();
            }
            events.exit();
            return;
        }
        if self.smoke {
            if preview.frames == 30 {
                let _ = preview
                    .window
                    .request_inner_size(PhysicalSize::new(620, 720));
            }
            if preview.frames >= 120 {
                println!(
                    "Presented {} frames, final size {}x{}",
                    preview.frames, preview.config.width, preview.config.height
                );
                events.exit();
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.preview.is_some() {
            return;
        }
        match pollster::block_on(Preview::new(events, self.uncapped)) {
            Ok(preview) => {
                preview.window.request_redraw();
                self.preview = Some(preview);
            }
            Err(e) => {
                self.error = Some(e);
                events.exit();
            }
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        if events.exiting() || preview.occluded || preview.minimized {
            events.set_control_flow(ControlFlow::Wait);
            return;
        }
        if let Some(pacer) = &mut preview.pacer {
            if let Some(deadline) = pacer.deadline.filter(|&d| d > Instant::now()) {
                events.set_control_flow(ControlFlow::WaitUntil(deadline));
            } else {
                events.set_control_flow(if self.uncapped {
                    ControlFlow::Poll
                } else {
                    ControlFlow::Wait
                });
                preview.window.request_redraw();
            }
        } else if self.uncapped {
            events.set_control_flow(ControlFlow::Poll);
            preview.window.request_redraw();
        }
    }

    fn device_event(&mut self, events: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if events.exiting() {
            return;
        }
        let Some(preview) = &mut self.preview else {
            return;
        };
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            preview.cursor.apply_delta(
                dx,
                dy,
                preview.window.scale_factor(),
                preview.config.width,
                preview.config.height,
            );
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if events.exiting() {
            return;
        }
        let Some(preview) = &mut self.preview else {
            return;
        };
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Resized(_)
        ) {
            preview.sync_monitor();
        }
        let interrupted = match &event {
            WindowEvent::Resized(size) => {
                (size.width, size.height) != (preview.config.width, preview.config.height)
            }
            WindowEvent::Occluded(true) => true,
            _ => false,
        };
        if interrupted {
            preview.reset_pacer();
            if let Some(bench) = &mut self.benchmark {
                preview.frames = 0;
                bench.previous = None;
                bench.samples.clear();
                if let Some(profile) = &mut preview.profile {
                    profile.reset();
                }
            }
        }
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                preview.cursor.set_os_position(
                    position.x,
                    position.y,
                    preview.config.width,
                    preview.config.height,
                );
                return;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } if preview.fullscreen && !preview.cursor.is_captured() => {
                preview.set_cursor_capture(true, false);
            }
            WindowEvent::CloseRequested => {
                preview.set_cursor_capture(false, false);
                events.exit();
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                if is_quit_shortcut(&event.logical_key, self.modifiers) {
                    preview.set_cursor_capture(false, true);
                    events.exit();
                } else if is_fullscreen_toggle(&event.logical_key, self.modifiers) {
                    preview.set_fullscreen(!preview.fullscreen);
                } else if let Renderer::Character(demo) = &mut preview.renderer {
                    demo.key(&event.logical_key);
                }
            }
            WindowEvent::Focused(focused) => {
                if preview.fullscreen {
                    preview.set_cursor_capture(focused, false);
                } else if !focused && preview.cursor.is_captured() {
                    preview.set_cursor_capture(false, false);
                }
            }
            WindowEvent::Resized(size) => {
                if let Err(e) = preview.resize(size) {
                    self.error = Some(e);
                    events.exit();
                    return;
                }
            }
            WindowEvent::Occluded(value) => preview.occluded = value,
            WindowEvent::RedrawRequested if !preview.occluded && !preview.minimized => {
                self.handle_redraw(events);
                if events.exiting() {
                    return;
                }
            }
            _ => return,
        }
        if let Some(preview) = &self.preview {
            if preview.pacer.is_none() && !self.uncapped && !preview.occluded && !preview.minimized
            {
                preview.window.request_redraw();
            }
        }
    }
}

fn main() -> Result<()> {
    for flag in ["--cook-blend", "--watch-blend"] {
        let mut args = std::env::args();
        if args.any(|a| a == flag) {
            let path = args
                .next()
                .filter(|p| !p.starts_with("--"))
                .ok_or("missing Blender source path")?;
            #[cfg(not(feature = "blend"))]
            return Err(format!("enable --features blend to use {flag} {path}").into());
            #[cfg(feature = "blend")]
            if flag == "--cook-blend" {
                return blend::once(&path);
            }
        }
    }
    let mut app = App {
        benchmark: std::env::args()
            .any(|a| a == "--bench-frames" || a == "--profile-frames")
            .then(|| Benchmark {
                previous: None,
                samples: Vec::with_capacity(FRAMES as usize),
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

#[test]
fn loads_cube_from_sandbox() {
    assert_eq!(prefab().unwrap(), Transform::from_xyz(0.0, 1.0, 0.0));
}
