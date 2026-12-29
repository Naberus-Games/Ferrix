//! Standalone `horror_kit` vertical-slice executable (zero editor, `gpui`, or MCP symbols).
use ferrix_render::{
    scene::{SceneRenderer, save_rgba8_png},
    upscale::{self, UpscalerBackend, UpscalerConfig, UpscalerInputs},
};
use ferrix_scene::markers::TimelineState;
use ferrix_ui::{LayoutEngine, Pointer, UiAction, a11y::FocusDirection};
#[cfg(feature = "dev-overlay")]
use horror_kit::dev_overlay::DevOverlayHost;
use horror_kit::{
    corridor::CorridorRenderer,
    hud::{HorrorHud, build_hud_tree},
    scene_play::{LiveScene, PlayLifecycle},
    sim::{HorrorWorld, InputState},
};
use std::{
    collections::HashSet,
    error::Error,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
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
const CAPTURE_FRAME: u64 = 16;
const REVEAL_FADE_SECS: f32 = 0.22;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MouseMode {
    Free,
    Captured,
    Dragging,
}

#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)]
struct LaunchConfig {
    uncapped: bool,
    upscale: bool,
    scene_path: Option<PathBuf>,
    pak_paths: Vec<PathBuf>,
    pak_dir: Option<PathBuf>,
    pak_scene_rel: Option<String>,
    horror_mood: bool,
    timeline: TimelineState,
    spawn_id: Option<String>,
    flags_path: Option<PathBuf>,
    dev_overlay: bool,
    capture_out: Option<PathBuf>,
}

#[allow(clippy::struct_excessive_bools)]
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
    #[cfg(feature = "dev-overlay")]
    dev_overlay: Option<DevOverlayHost>,
    #[cfg(feature = "dev-overlay")]
    wireframes_gen: u64,
    #[cfg(feature = "dev-overlay")]
    last_wireframes_sync: Instant,
    capture_out: Option<PathBuf>,
    sim: HorrorWorld,
    gamepad: ferrix_input::GamepadHost,
    gamepad_mapping: ferrix_input::GamepadMapping,
    focus_layout: LayoutEngine,
    stick_nav_latched: bool,
    last_material_hot_reload: Instant,
    keys: HashSet<KeyCode>,
    mouse: MouseMode,
    last_cursor: Option<(f64, f64)>,
    pending_toggle_flash: bool,
    pending_interact: bool,
    last_frame: Instant,
    frames: u64,
    loading_scene: bool,
    load_progress: (usize, usize),
    reveal_elapsed: f32,
    minimized: bool,
}

impl SliceApp {
    #[allow(clippy::too_many_lines)]
    async fn new(events: &ActiveEventLoop, launch: &LaunchConfig) -> Result<Self> {
        let has_pak_source = !launch.pak_paths.is_empty() || launch.pak_dir.is_some();
        let title = if launch.dev_overlay {
            "Ferrix — Play Mode [Dev Overlay]"
        } else if launch.scene_path.is_some() || has_pak_source {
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
        config.present_mode = if launch.uncapped {
            wgpu::PresentMode::AutoNoVsync
        } else {
            wgpu::PresentMode::AutoVsync
        };
        surface.configure(&device, &config);

        let output = [config.width, config.height];
        let scaler = if launch.upscale {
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
        let (mut scene_renderer, mut live_scene) = if has_pak_source {
            let mut live = LiveScene::load_from_pak_sources(
                &launch.pak_paths,
                launch.pak_dir.as_deref(),
                launch.pak_scene_rel.as_deref(),
                launch.horror_mood,
            )?;
            live.set_timeline(launch.timeline);
            if let Some(spawn_id) = &launch.spawn_id {
                if !live.spawn_by_id(spawn_id) {
                    eprintln!("Warning: spawn point {spawn_id:?} not found in scene");
                }
            }
            if let Some(flags_path) = &launch.flags_path {
                live.load_flags(flags_path)?;
            }
            let sr = SceneRenderer::new(&device, &queue, config.format, w, h);
            (Some(sr), Some(live))
        } else if let Some(path) = &launch.scene_path {
            let mut live = LiveScene::load(path, launch.horror_mood)?;
            live.set_timeline(launch.timeline);
            if let Some(spawn_id) = &launch.spawn_id {
                if !live.spawn_by_id(spawn_id) {
                    eprintln!("Warning: spawn point {spawn_id:?} not found in scene");
                }
            }
            if let Some(flags_path) = &launch.flags_path {
                live.load_flags(flags_path)?;
            }
            let sr = SceneRenderer::new(&device, &queue, config.format, w, h);
            (Some(sr), Some(live))
        } else {
            (None, None)
        };
        let (loading_scene, load_progress) =
            if let (Some(live), Some(sr)) = (&mut live_scene, &mut scene_renderer) {
                let progress = live.preload_into(sr);
                (sr.assets_pending(), progress)
            } else {
                (false, (0, 0))
            };
        let hud_path = live_scene
            .as_ref()
            .map(|live| live.project_root().join(".ferrix/hud.ron"))
            .or_else(|| {
                launch
                    .scene_path
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|d| d.join("hud.ron"))
            });
        let hud = HorrorHud::with_custom_path(&device, config.format, hud_path);

        #[cfg(feature = "dev-overlay")]
        let dev_overlay = if launch.dev_overlay {
            live_scene
                .as_ref()
                .map(|live| DevOverlayHost::new(&device, config.format, live))
        } else {
            None
        };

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
            #[cfg(feature = "dev-overlay")]
            dev_overlay,
            #[cfg(feature = "dev-overlay")]
            wireframes_gen: 0,
            #[cfg(feature = "dev-overlay")]
            last_wireframes_sync: Instant::now(),
            capture_out: launch.capture_out.clone(),
            sim: HorrorWorld::new(),
            gamepad: ferrix_input::GamepadHost::new(),
            gamepad_mapping: ferrix_input::GamepadMapping::default(),
            focus_layout: LayoutEngine::new(),
            stick_nav_latched: false,
            last_material_hot_reload: Instant::now(),
            corridor_audio: None,
            keys: HashSet::new(),
            mouse: MouseMode::Free,
            last_cursor: None,
            pending_toggle_flash: false,
            pending_interact: false,
            last_frame: Instant::now(),
            frames: 0,
            loading_scene,
            load_progress,
            reveal_elapsed: if loading_scene { 0.0 } else { REVEAL_FADE_SECS },
            minimized: size.width == 0 || size.height == 0,
        })
    }

    fn left_button(&mut self, state: ElementState) {
        if self.mouse == MouseMode::Free {
            let ptr = if state == ElementState::Pressed {
                Pointer::Down
            } else {
                Pointer::Up
            };
            if self.overlay_input(ptr) || self.hud_input(ptr) {
                return;
            }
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

    #[cfg(feature = "dev-overlay")]
    fn overlay_input(&mut self, event: Pointer) -> bool {
        if let (Some(dev), Some(live)) = (&mut self.dev_overlay, &mut self.live_scene) {
            return dev.pointer(event, live);
        }
        false
    }

    #[cfg(not(feature = "dev-overlay"))]
    #[allow(clippy::unused_self)]
    fn overlay_input(&mut self, _event: Pointer) -> bool {
        false
    }

    fn hud_input(&mut self, event: Pointer) -> bool {
        let (consumed, action) = self.hud.pointer(event);
        if let Some(UiAction::Click("flashlight")) = action {
            self.pending_toggle_flash = true;
        }
        consumed
    }

    fn set_mouse_capture(&mut self, captured: bool) {
        let _ = self.overlay_input(Pointer::Cancel);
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
                return !self.overlay_input(Pointer::Cancel) && !self.hud_input(Pointer::Cancel);
            }
            if !repeat {
                #[cfg(feature = "dev-overlay")]
                if matches!(code, KeyCode::F1 | KeyCode::Backquote) {
                    if let Some(dev) = &mut self.dev_overlay {
                        dev.toggle_visible();
                        if dev.is_visible() && self.mouse == MouseMode::Captured {
                            self.set_mouse_capture(false);
                        }
                        return false;
                    }
                }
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

    fn sync_lifecycle_audio(&mut self, lifecycle: &mut PlayLifecycle, allow_device_audio: bool) {
        if let Some(live) = &mut self.live_scene {
            let _ = lifecycle.sync_scene_audio(live);
            return;
        }
        if lifecycle.should_pause_audio() {
            self.corridor_audio = None;
        } else if allow_device_audio && self.corridor_audio.is_none() {
            self.corridor_audio =
                ferrix_audio::SceneAudio::new(&self.sim.world, std::path::Path::new("."));
        }
    }

    fn navigate_controller_focus(
        &mut self,
        lifecycle: &mut PlayLifecycle,
        direction: FocusDirection,
    ) {
        let snap = self.sim.snapshot();
        let tree = build_hud_tree(snap);
        #[allow(clippy::cast_possible_truncation)]
        let scale = self.window.scale_factor() as f32;
        if self
            .focus_layout
            .solve(&tree, self.config.width, self.config.height, scale)
            .is_ok()
        {
            let _ = lifecycle.navigate_focus(self.focus_layout.nodes(), direction);
        }
    }

    fn sample_input(
        &mut self,
        automated: bool,
        lifecycle: &mut PlayLifecycle,
    ) -> (InputState, bool, f32) {
        if automated {
            return (
                InputState {
                    forward: 0.4,
                    turn_x: 0.25,
                    ..InputState::default()
                },
                false,
                0.0,
            );
        }
        let [look_mult, vertical_sign] = self.hud.look();
        self.gamepad_mapping.invert_y = vertical_sign < 0.0;
        let pad = self.gamepad.poll(&self.gamepad_mapping);
        let _ = lifecycle.sync_gamepad_count(pad.connected_count);
        let pad_active = pad.move_vec[0].hypot(pad.move_vec[1]) > 0.1
            || pad.look_vec[0].hypot(pad.look_vec[1]) > 0.1
            || !pad.held.is_empty();
        if pad_active {
            lifecycle.on_gamepad_activity();
        }
        if pad.was_just_pressed(ferrix_input::GamepadAction::Pause) {
            if self.mouse == MouseMode::Captured {
                self.set_mouse_capture(false);
            }
            if lifecycle.should_use_controller_focus() {
                self.navigate_controller_focus(lifecycle, FocusDirection::Next);
            }
        }
        if self.mouse == MouseMode::Free && lifecycle.should_use_controller_focus() {
            if let Some(dir) = stick_focus_direction(pad.move_vec) {
                if !self.stick_nav_latched {
                    self.stick_nav_latched = true;
                    self.navigate_controller_focus(lifecycle, dir);
                }
            } else {
                self.stick_nav_latched = false;
            }
        } else {
            self.stick_nav_latched = false;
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
        let freecam_vert = axis(KeyCode::KeyE, KeyCode::KeyQ)
            - f32::from(u8::from(self.keys.contains(&KeyCode::ControlLeft)));
        self.pending_toggle_flash = false;
        self.pending_interact = false;
        (input, jump, freecam_vert.clamp(-1.0, 1.0))
    }

    fn encode_frame_into(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        snap: horror_kit::sim::FrameSnapshot,
    ) -> Result<()> {
        let color = self.scaler.as_ref().map_or(target, |s| s.color());
        let [rw, rh] = self
            .scaler
            .as_ref()
            .map_or([self.config.width, self.config.height], |s| {
                s.config().input
            });
        if let (Some(live), Some(sr)) = (&mut self.live_scene, &mut self.scene_renderer) {
            #[cfg(feature = "dev-overlay")]
            if let Some(dev) = &self.dev_overlay {
                let wf_gen = dev.wireframes_generation();
                let toggles = dev.wireframes();
                let refresh_due = toggles.lights
                    && self.last_wireframes_sync.elapsed() >= Duration::from_millis(100);
                if wf_gen != self.wireframes_gen || refresh_due {
                    let lines = live.build_debug_wireframes(toggles);
                    sr.set_debug_lines(&lines);
                    self.wireframes_gen = wf_gen;
                    self.last_wireframes_sync = Instant::now();
                }
            } else if self.wireframes_gen != 0 {
                sr.set_debug_lines(&[]);
                self.wireframes_gen = 0;
            }
            live.encode(sr, encoder, &self.queue, color, rw, rh);
        } else {
            self.corridor.encode(encoder, &self.queue, color, snap);
        }
        if let Some(s) = &mut self.scaler {
            s.evaluate(
                encoder,
                UpscalerInputs {
                    output: target,
                    temporal: None,
                },
            )?;
        }
        let scale = self.window.scale_factor();
        // Composite crisp `ferrix_ui` HUD post-upscale at native display resolution.
        self.hud.encode(
            (&self.device, &self.queue),
            encoder,
            target,
            [self.config.width, self.config.height],
            scale,
            snap,
        );
        #[cfg(feature = "dev-overlay")]
        if let Some(dev) = &mut self.dev_overlay {
            dev.encode(
                (&self.device, &self.queue),
                encoder,
                target,
                [self.config.width, self.config.height],
                scale,
            );
        }
        if self.reveal_elapsed < REVEAL_FADE_SECS {
            let t = (self.reveal_elapsed / REVEAL_FADE_SECS).clamp(0.0, 1.0);
            let alpha = (1.0 - t) * (1.0 - t);
            self.hud.encode_fade(
                (&self.device, &self.queue),
                encoder,
                target,
                [self.config.width, self.config.height],
                scale,
                alpha,
            );
        }
        Ok(())
    }

    fn capture_png_frame(
        &mut self,
        out_path: &std::path::Path,
        snap: horror_kit::sim::FrameSnapshot,
    ) -> Result<()> {
        let width = self.config.width.max(1);
        let height = self.config.height.max(1);
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("horror_kit capture target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("horror_kit capture encoder"),
            });
        self.encode_frame_into(&mut encoder, &view, snap)?;

        let unpadded_bpr = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("horror_kit capture readback"),
            size: u64::from(padded_bpr) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(height),
                },
            },
            tex.size(),
        );
        let submission = self.queue.submit([encoder.finish()]);
        self.device.poll(wgpu::PollType::Wait {
            submission_index: submission,
            timeout: None,
        })?;
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })?;
        rx.recv()??;
        let mapped = slice.get_mapped_range()?;
        let is_bgra = matches!(
            self.config.format,
            wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Bgra8Unorm
        );
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height as usize {
            let start = row * padded_bpr as usize;
            let row_slice = &mapped[start..start + unpadded_bpr as usize];
            if is_bgra {
                for px in row_slice.chunks_exact(4) {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            } else {
                rgba.extend_from_slice(row_slice);
            }
        }
        drop(mapped);
        readback.unmap();
        save_rgba8_png(out_path, width, height, &rgba)?;
        println!(
            "Captured {}x{} frame to {}",
            width,
            height,
            out_path.display()
        );
        Ok(())
    }

    fn draw_loading_frame(&mut self) -> Result<()> {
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
        let scale = self.window.scale_factor();
        self.hud.encode_loading(
            (&self.device, &self.queue),
            &mut encoder,
            &view,
            [self.config.width, self.config.height],
            scale,
            self.load_progress,
        );
        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(frame);
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Ok(())
    }

    fn redraw(&mut self, automated: bool, lifecycle: &mut PlayLifecycle) -> Result<()> {
        if self.loading_scene {
            if let (Some(live), Some(sr)) = (&mut self.live_scene, &mut self.scene_renderer) {
                self.load_progress = live.preload_into(sr);
                if !sr.assets_pending() {
                    self.loading_scene = false;
                    self.last_frame = Instant::now();
                    self.reveal_elapsed = if automated || self.capture_out.is_some() {
                        REVEAL_FADE_SECS
                    } else {
                        0.0
                    };
                }
            } else {
                self.loading_scene = false;
            }
        }
        if self.loading_scene {
            return self.draw_loading_frame();
        }

        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_frame);
        self.last_frame = now;
        if self.reveal_elapsed < REVEAL_FADE_SECS {
            self.reveal_elapsed = (self.reveal_elapsed + dt.as_secs_f32()).min(REVEAL_FADE_SECS);
        }
        #[cfg(feature = "dev-overlay")]
        if let Some(dev) = &mut self.dev_overlay {
            dev.record_frame_ms(dt.as_secs_f32() * 1000.0);
        }
        if let (Some(live), Some(sr)) = (&self.live_scene, &mut self.scene_renderer) {
            if live.pak_mount().is_none()
                && self.last_material_hot_reload.elapsed() >= Duration::from_millis(500)
            {
                self.last_material_hot_reload = Instant::now();
                let _ = sr.poll_material_hot_reload(&self.device, &self.queue, live.project_root());
            }
        }
        let (input, jump, freecam_vert) = self.sample_input(automated, lifecycle);
        let snap = if let Some(live) = &mut self.live_scene {
            live.set_freecam_vertical(freecam_vert);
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
            #[cfg(feature = "dev-overlay")]
            if let Some(dev) = &mut self.dev_overlay {
                dev.sync_from_scene(live);
            }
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

        if self.frames == CAPTURE_FRAME {
            if let Some(out_path) = self.capture_out.take() {
                self.capture_png_frame(&out_path, snap)?;
            }
        }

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
        self.encode_frame_into(&mut encoder, &view, snap)?;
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
    lifecycle: PlayLifecycle,
    error: Option<Box<dyn Error>>,
    mode: RunMode,
    launch: LaunchConfig,
    audio: AudioMode,
    bench_prev: Option<Instant>,
    bench_samples: Vec<f64>,
}

impl ApplicationHandler for Host {
    fn suspended(&mut self, _events: &ActiveEventLoop) {
        let _ = self.lifecycle.on_suspended();
        let allow_audio = matches!(self.audio, AudioMode::Device);
        if let Some(app) = &mut self.app {
            app.set_mouse_capture(false);
            app.keys.clear();
            app.sync_lifecycle_audio(&mut self.lifecycle, allow_audio);
        }
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        let _ = self.lifecycle.on_resumed();
        let allow_audio = matches!(self.audio, AudioMode::Device);
        if let Some(app) = &mut self.app {
            app.last_frame = Instant::now();
            app.sync_lifecycle_audio(&mut self.lifecycle, allow_audio);
            app.window.request_redraw();
            return;
        }
        match pollster::block_on(SliceApp::new(events, &self.launch)) {
            Ok(mut app) => {
                if allow_audio {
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
                if app.mouse == MouseMode::Captured
                    && self.mode == RunMode::Interactive
                    && !self.lifecycle.should_pause_render()
                {
                    self.lifecycle.on_keyboard_or_mouse_input();
                    app.apply_mouse_delta(dx, dy);
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(app) = &mut self.app else {
            return;
        };
        let allow_audio = matches!(self.audio, AudioMode::Device);
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::Focused(focused) => {
                let _ = self.lifecycle.on_focus_changed(focused);
                if !focused {
                    app.set_mouse_capture(false);
                    app.keys.clear();
                }
                app.sync_lifecycle_audio(&mut self.lifecycle, allow_audio);
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } if self.mode == RunMode::Interactive => {
                self.lifecycle.on_keyboard_or_mouse_input();
                app.left_button(state);
            }
            WindowEvent::CursorMoved { position, .. } if self.mode == RunMode::Interactive => {
                if app.mouse == MouseMode::Free {
                    #[allow(clippy::cast_possible_truncation)]
                    let move_evt = Pointer::Move(position.x as f32, position.y as f32);
                    if !app.overlay_input(move_evt) {
                        app.hud_input(move_evt);
                    }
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
                self.lifecycle.on_keyboard_or_mouse_input();
                if let PhysicalKey::Code(code) = event.physical_key {
                    let pressed = event.state == ElementState::Pressed;
                    if app.handle_key(code, pressed, event.repeat) {
                        events.exit();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                if self.lifecycle.should_pause_render() {
                    return;
                }
                if !app.minimized {
                    if let Err(err) =
                        app.redraw(self.mode != RunMode::Interactive, &mut self.lifecycle)
                    {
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

fn flag_value(args: &[String], flag: &str) -> Result<Option<String>> {
    let mut i = 1usize;
    while i < args.len() {
        if args[i] == flag {
            let val = args
                .get(i + 1)
                .filter(|v| !v.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))?;
            return Ok(Some(val.clone()));
        }
        i += 1;
    }
    Ok(None)
}

fn flag_values(args: &[String], flag: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < args.len() {
        if args[i] == flag {
            let val = args
                .get(i + 1)
                .filter(|v| !v.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))?;
            out.push(val.clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    Ok(out)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dev_overlay = args.iter().any(|a| a == "--dev-overlay");
    #[cfg(not(feature = "dev-overlay"))]
    if dev_overlay {
        return Err(
            "horror_kit was compiled without the `dev-overlay` feature; rebuild with `--features dev-overlay`"
                .into(),
        );
    }

    let timeline = match flag_value(&args, "--state")? {
        Some(raw) => TimelineState::parse(&raw).ok_or_else(|| {
            format!(
                "invalid --state {raw:?}; expected one of: all, past, present, ash, double_exposure"
            )
        })?,
        None => TimelineState::All,
    };
    let spawn_id = flag_value(&args, "--spawn")?;
    let flags_path = flag_value(&args, "--flags")?.map(PathBuf::from);
    let capture_out = flag_value(&args, "--capture-out")?.map(PathBuf::from);
    let pak_paths: Vec<PathBuf> = flag_values(&args, "--pak")?
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let pak_dir = flag_value(&args, "--pak-dir")?.map(PathBuf::from);
    let explicit_scene = flag_value(&args, "--scene")?;
    let has_pak_source = !pak_paths.is_empty() || pak_dir.is_some();

    let (scene_path, pak_scene_rel) = if has_pak_source {
        (None, explicit_scene)
    } else {
        let resolved = explicit_scene.map(PathBuf::from).or_else(|| {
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
        (resolved, None)
    };

    let mode = if args.iter().any(|a| a == "--smoke-test") {
        RunMode::Smoke
    } else if args.iter().any(|a| a == "--bench-frames") {
        RunMode::Bench
    } else {
        RunMode::Interactive
    };

    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut host = Host {
        app: None,
        lifecycle: PlayLifecycle::new(),
        error: None,
        mode,
        launch: LaunchConfig {
            uncapped: args.iter().any(|a| a == "--uncapped"),
            upscale: args.iter().any(|a| a == "--upscale"),
            scene_path,
            pak_paths,
            pak_dir,
            pak_scene_rel,
            horror_mood: args.iter().any(|a| a == "--horror"),
            timeline,
            spawn_id,
            flags_path,
            dev_overlay,
            capture_out,
        },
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

fn stick_focus_direction(move_vec: [f32; 2]) -> Option<FocusDirection> {
    const THRESHOLD: f32 = 0.65;
    let [x, y] = move_vec;
    if x.abs() < THRESHOLD && y.abs() < THRESHOLD {
        return None;
    }
    if x.abs() >= y.abs() {
        Some(if x > 0.0 {
            FocusDirection::Right
        } else {
            FocusDirection::Left
        })
    } else {
        Some(if y > 0.0 {
            FocusDirection::Up
        } else {
            FocusDirection::Down
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stick_focus_direction_maps_cardinals_and_ignores_deadzone() {
        assert_eq!(stick_focus_direction([0.2, -0.3]), None);
        assert_eq!(
            stick_focus_direction([0.85, 0.1]),
            Some(FocusDirection::Right)
        );
        assert_eq!(
            stick_focus_direction([-0.85, 0.1]),
            Some(FocusDirection::Left)
        );
        assert_eq!(stick_focus_direction([0.1, 0.9]), Some(FocusDirection::Up));
        assert_eq!(
            stick_focus_direction([0.1, -0.9]),
            Some(FocusDirection::Down)
        );
    }

    #[test]
    fn repeatable_pak_and_pak_dir_flags_parse_cleanly() {
        let args: Vec<String> = vec![
            "horror_kit",
            "--pak",
            "dist/core.pak",
            "--pak",
            "dist/ep01.pak",
            "--pak-dir",
            "dist/demo",
            "--scene",
            "scenes/main.ron",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(
            flag_values(&args, "--pak").unwrap(),
            vec!["dist/core.pak", "dist/ep01.pak"]
        );
        assert_eq!(
            flag_value(&args, "--pak-dir").unwrap().as_deref(),
            Some("dist/demo")
        );
        assert_eq!(
            flag_value(&args, "--scene").unwrap().as_deref(),
            Some("scenes/main.ron")
        );

        let missing: Vec<String> = vec!["horror_kit".into(), "--pak".into(), "--mute".into()];
        assert!(flag_values(&missing, "--pak").is_err());
    }
}
