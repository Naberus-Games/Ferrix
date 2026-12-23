//! Standalone `horror_kit` vertical-slice executable (zero editor, `gpui`, or MCP symbols).
use ferrix_render::{
    scene::SceneRenderer,
    upscale::{self, UpscalerBackend, UpscalerConfig, UpscalerInputs},
};
use ferrix_ui::{Pointer, UiAction};
use horror_kit::{
    corridor::CorridorRenderer,
    hud::HorrorHud,
    scene_play::LiveScene,
    sim::{HorrorWorld, InputState},
};
use std::{collections::HashSet, error::Error, path::PathBuf, sync::Arc, time::Instant};
use wgpu::CurrentSurfaceTexture as Frame;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalSize},
    event::{DeviceEvent, DeviceId, ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::{CursorGrabMode, Window, WindowId},
};

const BENCH_WARMUP: u64 = 120;
const BENCH_FRAMES: u32 = 600;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MouseMode {
    Free,
    Captured,
    Dragging,
}

struct SliceApp {
    window: Arc<Window>,
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    corridor: CorridorRenderer,
    scene_renderer: Option<SceneRenderer>,
    live_scene: Option<LiveScene>,
    corridor_audio: Option<ferrix_audio::SceneAudio>,
    scaler: Option<Box<dyn UpscalerBackend>>,
    hud: HorrorHud,
    sim: HorrorWorld,
    gamepad: ferrix_input::GamepadHost,
    gamepad_mapping: ferrix_input::GamepadMapping,
    keys: HashSet<KeyCode>,
    mouse: MouseMode,
    last_cursor: Option<(f64, f64)>,
    pending_toggle_flash: bool,
    pending_interact: bool,
    last_frame: Instant,
    frames: u64,
    minimized: bool,
}

impl SliceApp {
    async fn new(
        events: &ActiveEventLoop,
        uncapped: bool,
        use_upscale: bool,
        scene_path: Option<PathBuf>,
        horror_mood: bool,
    ) -> Result<Self> {
        let title = if scene_path.is_some() {
            "Ferrix — Play Mode"
        } else {
            "Ferrix — Horror Vertical Slice"
        };
        let window = Arc::new(
            events.create_window(
                Window::default_attributes()
                    .with_title(title)
                    .with_inner_size(LogicalSize::new(960.0, 640.0)),
            )?,
        );
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance.create_surface(window.clone())?;
        let (adapter, device, queue) =
            ferrix_render::adapter::connect(&instance, Some(&surface)).await?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("unsupported surface")?;
        let caps = surface.get_capabilities(&adapter);
        config.format = caps
            .formats
            .into_iter()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
                )
            })
            .ok_or("missing sRGB surface format")?;
        config.present_mode = if uncapped {
            wgpu::PresentMode::AutoNoVsync
        } else {
            wgpu::PresentMode::AutoVsync
        };
        surface.configure(&device, &config);

        let output = [config.width, config.height];
        let scaler = if use_upscale {
            let s = upscale::select(
                &device,
                UpscalerConfig::quality(output, config.format),
                |_| None,
            )?;
            println!(
                "Horror Slice Upscaler {:?} | {:?} -> {:?}",
                s.backend(),
                s.config().input,
                output
            );
            Some(s)
        } else {
            None
        };
        let [w, h] = scaler.as_ref().map_or(output, |s| s.config().input);
        let corridor = CorridorRenderer::new(&device, config.format, w, h);
        let hud_path = scene_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|d| d.join("hud.ron"));
        let (scene_renderer, live_scene) = if let Some(path) = scene_path {
            let live = LiveScene::load(&path, horror_mood)?;
            let sr = SceneRenderer::new(&device, &queue, config.format, w, h);
            (Some(sr), Some(live))
        } else {
            (None, None)
        };
        let hud = HorrorHud::with_custom_path(&device, config.format, hud_path);
        Ok(Self {
            window,
            instance,
            surface,
            config,
            device,
            queue,
            corridor,
            scene_renderer,
            live_scene,
            scaler,
            hud,
            sim: HorrorWorld::new(),
            gamepad: ferrix_input::GamepadHost::new(),
            gamepad_mapping: ferrix_input::GamepadMapping::default(),
            corridor_audio: None,
            keys: HashSet::new(),
            mouse: MouseMode::Free,
            last_cursor: None,
            pending_toggle_flash: false,
            pending_interact: false,
            last_frame: Instant::now(),
            frames: 0,
            minimized: size.width == 0 || size.height == 0,
        })
    }

    fn left_button(&mut self, state: ElementState) {
        if self.mouse == MouseMode::Free
            && self.hud_input(if state == ElementState::Pressed {
                Pointer::Down
            } else {
                Pointer::Up
            })
        {
            return;
        }
        if state == ElementState::Pressed {
            if self.mouse != MouseMode::Captured {
                self.set_mouse_capture(true);
            }
        } else if self.mouse == MouseMode::Dragging {
            self.mouse = MouseMode::Free;
            self.last_cursor = None;
        }
    }

    fn hud_input(&mut self, event: Pointer) -> bool {
        let (consumed, action) = self.hud.pointer(event);
        if let Some(UiAction::Click("flashlight")) = action {
            self.pending_toggle_flash = true;
        }
        consumed
    }

    fn set_mouse_capture(&mut self, captured: bool) {
        self.hud_input(Pointer::Cancel);
        self.last_cursor = None;
        if captured {
            let grabbed = self.window.set_cursor_grab(CursorGrabMode::Locked).is_ok()
                || self
                    .window
                    .set_cursor_grab(CursorGrabMode::Confined)
                    .is_ok();
            if grabbed {
                self.mouse = MouseMode::Captured;
                self.window.set_cursor_visible(false);
            } else {
                self.mouse = MouseMode::Dragging;
            }
        } else {
            self.mouse = MouseMode::Free;
            self.window.set_cursor_visible(true);
            let _ = self.window.set_cursor_grab(CursorGrabMode::None);
        }
    }

    fn handle_key(&mut self, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        if pressed {
            if code == KeyCode::Escape {
                if self.mouse == MouseMode::Captured {
                    self.set_mouse_capture(false);
                    return false;
                }
                return !self.hud_input(Pointer::Cancel);
            }
            if !repeat {
                match code {
                    KeyCode::KeyF => self.pending_toggle_flash = true,
                    KeyCode::KeyE => self.pending_interact = true,
                    KeyCode::Tab => self.set_mouse_capture(self.mouse != MouseMode::Captured),
                    _ => {}
                }
            }
            self.keys.insert(code);
        } else {
            self.keys.remove(&code);
        }
        false
    }

    fn apply_mouse_delta(&mut self, dx: f64, dy: f64) {
        const SENSITIVITY: f32 = 0.0028;
        let [multiplier, vertical_sign] = self.hud.look();
        let gain = SENSITIVITY * multiplier;
        #[allow(clippy::cast_possible_truncation)]
        let (dyaw, dpitch) = (dx as f32 * gain, dy as f32 * gain * vertical_sign);
        if let Some(live) = &mut self.live_scene {
            live.apply_look(dyaw, dpitch);
        } else {
            self.sim.apply_look_delta(dyaw, dpitch);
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
        let [w, h] = if let Some(s) = &mut self.scaler {
            s.initialize(
                &self.device,
                UpscalerConfig::quality(output, self.config.format),
            )?;
            s.config().input
        } else {
            output
        };
        self.corridor.resize(&self.device, w, h);
        if let Some(sr) = &mut self.scene_renderer {
            sr.resize(&self.device, w, h);
        }
        Ok(())
    }

    fn sample_input(&mut self, automated: bool) -> (InputState, bool) {
        if automated {
            return (
                InputState {
                    forward: 0.4,
                    turn_x: 0.25,
                    ..InputState::default()
                },
                false,
            );
        }
        let [look_mult, vertical_sign] = self.hud.look();
        self.gamepad_mapping.invert_y = vertical_sign < 0.0;
        let pad = self.gamepad.poll(&self.gamepad_mapping);
        if pad.was_just_pressed(ferrix_input::GamepadAction::Pause)
            && self.mouse == MouseMode::Captured
        {
            self.set_mouse_capture(false);
        }

        let axis = |pos: KeyCode, neg: KeyCode| {
            f32::from(u8::from(self.keys.contains(&pos)))
                - f32::from(u8::from(self.keys.contains(&neg)))
        };
        let input = InputState {
            forward: (axis(KeyCode::KeyW, KeyCode::KeyS) + pad.move_vec[1]).clamp(-1.0, 1.0),
            right: (axis(KeyCode::KeyD, KeyCode::KeyA) + pad.move_vec[0]).clamp(-1.0, 1.0),
            turn_x: axis(KeyCode::ArrowRight, KeyCode::ArrowLeft) + pad.look_vec[0] * look_mult,
            turn_y: axis(KeyCode::ArrowUp, KeyCode::ArrowDown) + pad.look_vec[1] * look_mult,
            sprint: self.keys.contains(&KeyCode::ShiftLeft)
                || self.keys.contains(&KeyCode::ShiftRight)
                || pad.is_held(ferrix_input::GamepadAction::Sprint),
            toggle_flashlight: self.pending_toggle_flash
                || pad.was_just_pressed(ferrix_input::GamepadAction::Flashlight),
            interact: self.pending_interact
                || pad.was_just_pressed(ferrix_input::GamepadAction::Interact),
        };
        let jump =
            self.keys.contains(&KeyCode::Space) || pad.is_held(ferrix_input::GamepadAction::Jump);
        self.pending_toggle_flash = false;
        self.pending_interact = false;
        (input, jump)
    }

    fn redraw(&mut self, automated: bool) -> Result<()> {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_frame);
        self.last_frame = now;
        let (input, jump) = self.sample_input(automated);
        let mut snap = if let Some(live) = &mut self.live_scene {
            live.advance(
                dt,
                input.forward,
                input.right,
                jump,
                input.turn_x,
                input.turn_y,
                input.sprint,
                input.toggle_flashlight,
            );
            let mut s = self.sim.snapshot();
            s.battery = live.battery;
            s.stamina = live.stamina;
            s.flashlight_intensity = if live.flashlight_on { 1.0 } else { 0.0 };
            s
        } else {
            self.sim.advance(dt, input);
            let snapshot = self.sim.snapshot();
            if let Some(audio) = &mut self.corridor_audio {
                audio.movement(snapshot.eye, true, input.sprint);
                let rotation = glam::Quat::from_rotation_arc(glam::Vec3::NEG_Z, snapshot.forward);
                audio.sync(&self.sim.world, snapshot.eye, rotation, |_| false);
            }
            snapshot
        };
        let _ = &mut snap;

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

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let color = self.scaler.as_ref().map_or(&view, |s| s.color());
        let [rw, rh] = self
            .scaler
            .as_ref()
            .map_or([self.config.width, self.config.height], |s| {
                s.config().input
            });
        if let (Some(live), Some(sr)) = (&mut self.live_scene, &mut self.scene_renderer) {
            live.encode(sr, &mut encoder, &self.queue, color, rw, rh);
        } else {
            self.corridor.encode(&mut encoder, &self.queue, color, snap);
        }
        if let Some(s) = &mut self.scaler {
            s.evaluate(
                &mut encoder,
                UpscalerInputs {
                    output: &view,
                    temporal: None,
                },
            )?;
        }
        // Composite crisp `ferrix_ui` HUD post-upscale at native display resolution.
        self.hud.encode(
            (&self.device, &self.queue),
            &mut encoder,
            &view,
            [self.config.width, self.config.height],
            self.window.scale_factor(),
            snap,
        );
        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(frame);
        self.frames += 1;
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunMode {
    Interactive,
    Smoke,
    Bench,
}

enum AudioMode {
    Device,
    Muted,
}
struct Host {
    app: Option<SliceApp>,
    error: Option<Box<dyn Error>>,
    mode: RunMode,
    uncapped: bool,
    upscale: bool,
    scene_path: Option<PathBuf>,
    horror_mood: bool,
    audio: AudioMode,
    bench_prev: Option<Instant>,
    bench_samples: Vec<f64>,
}

impl ApplicationHandler for Host {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.app.is_some() {
            return;
        }
        match pollster::block_on(SliceApp::new(
            events,
            self.uncapped,
            self.upscale,
            self.scene_path.clone(),
            self.horror_mood,
        )) {
            Ok(mut app) => {
                if matches!(self.audio, AudioMode::Device) {
                    if let Some(live) = &mut app.live_scene {
                        live.enable_audio();
                    } else {
                        app.corridor_audio = ferrix_audio::SceneAudio::new(
                            &app.sim.world,
                            std::path::Path::new("."),
                        );
                    }
                }
                app.window.request_redraw();
                self.app = Some(app);
            }
            Err(err) => {
                self.error = Some(err);
                events.exit();
            }
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if let Some(app) = &mut self.app {
                if app.mouse == MouseMode::Captured && self.mode == RunMode::Interactive {
                    app.apply_mouse_delta(dx, dy);
                }
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(app) = &mut self.app else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::Focused(false) => app.set_mouse_capture(false),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } if self.mode == RunMode::Interactive => {
                app.left_button(state);
            }
            WindowEvent::CursorMoved { position, .. } if self.mode == RunMode::Interactive => {
                if app.mouse == MouseMode::Free {
                    #[allow(clippy::cast_possible_truncation)]
                    app.hud_input(Pointer::Move(position.x as f32, position.y as f32));
                }
                if app.mouse == MouseMode::Dragging {
                    if let Some((lx, ly)) = app.last_cursor {
                        app.apply_mouse_delta(position.x - lx, position.y - ly);
                    }
                    app.last_cursor = Some((position.x, position.y));
                }
            }
            WindowEvent::Resized(size) => {
                if let Err(err) = app.resize(size) {
                    self.error = Some(err);
                    events.exit();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    let pressed = event.state == ElementState::Pressed;
                    if app.handle_key(code, pressed, event.repeat) {
                        events.exit();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                if !app.minimized {
                    if let Err(err) = app.redraw(self.mode != RunMode::Interactive) {
                        self.error = Some(err);
                        events.exit();
                        return;
                    }
                }
                if self.mode == RunMode::Smoke {
                    if app.frames == 60 {
                        let _ = app
                            .window
                            .request_inner_size(LogicalSize::new(620.0, 720.0));
                    }
                    if app.frames >= 120 {
                        println!(
                            "Horror slice smoke passed | {} frames, final size {}x{}",
                            app.frames, app.config.width, app.config.height
                        );
                        events.exit();
                        return;
                    }
                } else if self.mode == RunMode::Bench && app.frames >= BENCH_WARMUP {
                    let now = Instant::now();
                    if let Some(prev) = self.bench_prev.replace(now) {
                        self.bench_samples.push((now - prev).as_secs_f64() * 1000.0);
                    }
                    if self.bench_samples.len() >= BENCH_FRAMES as usize {
                        let mut sorted = self.bench_samples.clone();
                        sorted.sort_unstable_by(f64::total_cmp);
                        let tail = sorted.len().div_ceil(100);
                        let split = sorted.len() - tail;
                        let fps = f64::from(BENCH_FRAMES) * 1000.0
                            / self.bench_samples.iter().sum::<f64>();
                        let low = f64::from(BENCH_FRAMES.div_ceil(100)) * 1000.0
                            / sorted[split..].iter().sum::<f64>();
                        println!(
                            "Horror slice {}x{} {:?} | {BENCH_FRAMES} frames after {BENCH_WARMUP} warmup | {fps:.1} FPS | 1% low {low:.1} FPS | p99 {:.3} ms",
                            app.config.width,
                            app.config.height,
                            app.config.present_mode,
                            sorted[split - 1]
                        );
                        events.exit();
                        return;
                    }
                }
                app.window.request_redraw();
            }
            _ => {}
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mode = if args.iter().any(|a| a == "--smoke-test") {
        RunMode::Smoke
    } else if args.iter().any(|a| a == "--bench-frames") {
        RunMode::Bench
    } else {
        RunMode::Interactive
    };
    let scene_path = args
        .windows(2)
        .find(|w| w[0] == "--scene")
        .map(|w| PathBuf::from(&w[1]))
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let dir = exe.parent()?;
            let data = if cfg!(target_os = "macos") {
                dir.join("../Resources")
            } else {
                dir.join("data")
            };
            let main_entry = data.join("scenes/main.ron");
            if main_entry.is_file() {
                return Some(main_entry);
            }
            let legacy = data.join(".ferrix/sandbox.ron");
            legacy.is_file().then_some(legacy)
        });
    let horror_mood = args.iter().any(|a| a == "--horror");
    let mut host = Host {
        app: None,
        error: None,
        mode,
        uncapped: args.iter().any(|a| a == "--uncapped"),
        upscale: args.iter().any(|a| a == "--upscale"),
        scene_path,
        horror_mood,
        audio: if args.iter().any(|a| a == "--mute") {
            AudioMode::Muted
        } else {
            AudioMode::Device
        },
        bench_prev: None,
        bench_samples: Vec::new(),
    };
    event_loop.run_app(&mut host)?;
    if let Some(err) = host.error {
        return Err(err);
    }
    Ok(())
}
