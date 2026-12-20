//! Ferrix's desktop scene preview. All authoring dependencies stay in this binary.
mod editing;
mod gizmo;
mod surface;
mod transform;
mod ui;
mod viewport;

use ferrix_core::prelude::{Name, Quat, SceneId, SceneRegistry, Transform, Vec3, World};
use gpui::{
    App, Bounds, FocusHandle, MouseButton, Pixels, Point, RenderImage, Window, WindowBounds,
    WindowOptions, prelude::*, px, size,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use surface::{DeliveredFrame, FramePayload};
use viewport::{Camera, Request, Viewport};

const SCENE: &str = include_str!("../../../examples/sandbox/assets/start.ron");
const PREFAB: &str = include_str!("../../../examples/sandbox/assets/cube.prefab.ron");
const BENCH_WARMUP: u32 = 60;
const BENCH_SAMPLES: usize = 300;

#[derive(serde::Serialize, serde::Deserialize)]
struct Velocity(Vec3);

struct Scene {
    world: World,
    cube: ferrix_core::Entity,
}

impl Scene {
    fn load() -> Result<Self, String> {
        let registry = Self::registry()?;
        let mut world = registry.from_ron(SCENE).map_err(|e| e.to_string())?;
        let ids = registry
            .instantiate(&mut world, PREFAB)
            .map_err(|e| e.to_string())?;
        let cube = *ids.get(&SceneId(1)).ok_or("Missing cube prefab root")?;
        world
            .get::<Transform>(cube)
            .ok_or("Missing cube transform")?;
        Ok(Self { world, cube })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Selection {
    Entity(ferrix_core::Entity),
    Asset(&'static str),
}

enum ViewportDisplay {
    #[cfg(target_os = "macos")]
    Surface(surface::macos::SharedSurface),
    Image(Arc<RenderImage>),
}

#[derive(Default)]
struct Smoke {
    frames: u32,
    phase: u8,
    max_exchange: Duration,
}

struct Bench {
    warmup: u32,
    last_frame: Option<Instant>,
    frame_times: Vec<Duration>,
    exchange_times: Vec<Duration>,
    render_times: Vec<Duration>,
}

impl Bench {
    fn new() -> Self {
        Self {
            warmup: 0,
            last_frame: None,
            frame_times: Vec::with_capacity(BENCH_SAMPLES),
            exchange_times: Vec::with_capacity(BENCH_SAMPLES),
            render_times: Vec::with_capacity(BENCH_SAMPLES),
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn report(&self, adapter: &str, width: u32, height: u32) {
        let mut frames = self.frame_times.clone();
        let mut exchanges = self.exchange_times.clone();
        let mut renders = self.render_times.clone();
        frames.sort_unstable();
        exchanges.sort_unstable();
        renders.sort_unstable();

        let avg = |samples: &[Duration]| -> f64 {
            let total: f64 = samples.iter().map(Duration::as_secs_f64).sum();
            (total / samples.len().max(1) as f64) * 1000.0
        };
        let p99 = |sorted: &[Duration]| -> f64 {
            let idx = (sorted.len() * 99 / 100).min(sorted.len().saturating_sub(1));
            sorted.get(idx).map_or(0.0, Duration::as_secs_f64) * 1000.0
        };
        let avg_frame_ms = avg(&frames);
        let p99_frame_ms = p99(&frames);
        let avg_fps = if avg_frame_ms > 0.0 {
            1000.0 / avg_frame_ms
        } else {
            0.0
        };
        let low_count = (frames.len() / 100).max(1);
        let one_pct_low_ms = avg(&frames[frames.len().saturating_sub(low_count)..]);
        let one_pct_low_fps = if one_pct_low_ms > 0.0 {
            1000.0 / one_pct_low_ms
        } else {
            0.0
        };
        println!(
            "Viewport bench | {adapter} | {width}x{height} | {} samples (after {BENCH_WARMUP} warmup)\n  \
             Pacing:   avg {avg_fps:.1} FPS ({avg_frame_ms:.2} ms) | 1% low {one_pct_low_fps:.1} FPS ({one_pct_low_ms:.2} ms) | p99 {p99_frame_ms:.2} ms\n  \
             Exchange: avg {:.4} ms | p99 {:.4} ms\n  \
             Worker:   avg {:.3} ms | p99 {:.3} ms",
            frames.len(),
            avg(&exchanges),
            p99(&exchanges),
            avg(&renders),
            p99(&renders),
        );
    }
}

struct Editor {
    scene: Scene,
    controls: editing::Controls,
    extent: glam::Vec2,
    selection: Selection,
    focus: FocusHandle,
    viewport: Viewport,
    display: Option<ViewportDisplay>,
    error: Option<String>,
    camera: Camera,
    drag: Option<Point<Pixels>>,
    playing: Option<Instant>,
    angle: f32,
    panels: bool,
    left: f32,
    right: f32,
    resizing: Option<ui::Side>,
    expanded: bool,
    smoke: Option<Smoke>,
    bench: Option<Bench>,
    gizmo_cache: Rc<RefCell<gizmo::GizmoCache>>,
}

impl Editor {
    fn rotation(&self) -> f32 {
        self.angle
            + self
                .playing
                .map_or(0.0, |start| start.elapsed().as_secs_f32() * 0.75)
    }
    fn toggle(&mut self) {
        self.cancel();
        if self.playing.is_some() {
            self.angle = self.rotation() % std::f32::consts::TAU;
            self.playing = None;
        } else {
            self.playing = Some(Instant::now());
        }
    }
    fn reset(&mut self) {
        self.cancel();
        self.camera = Camera::default();
        self.angle = 0.0;
        self.playing = None;
    }

    fn smoke_frame(
        &mut self,
        payload: &FramePayload,
        exchange: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(smoke) = &mut self.smoke else {
            return;
        };
        let center = payload
            .center_brightness()
            .expect("verify rendered cube pixel");
        assert!(center > 100, "missing cube (center brightness {center})");
        smoke.max_exchange = smoke.max_exchange.max(exchange);
        smoke.frames += 1;
        if smoke.phase != 0 {
            return;
        }
        if smoke.frames == 5 {
            self.left = 275.;
        }
        if smoke.frames == 10 || smoke.frames == 20 {
            self.camera.yaw += 0.2;
            self.left = 222.;
            window.on_next_frame(|window, cx| {
                window.dispatch_keystroke(gpui::Keystroke::parse("tab").unwrap(), cx);
            });
        }
        if smoke.frames == 15 {
            assert!(!self.panels, "Tab should hide panels");
        }
        if smoke.frames == 25 {
            assert!(self.panels, "Tab should restore panels");
        }
        if smoke.frames == 26 {
            smoke.phase = 1;
            let editor = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| {
                // Exercise UE5 W/E/R tool switching, modal cancel, direct gizmo edits, undo/redo.
                for key in ["e", "r", "w", "g", "x", "1", "escape"] {
                    window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                }
                let _ = editor.update(cx, |this, _| {
                    // Simulate direct UE5 Rotate Y drag (+30 deg) -> Undo -> Redo.
                    this.begin(
                        transform::Tool::Rotate,
                        transform::Input::Handle,
                        transform::Constraint::Axis(1),
                        glam::Vec2::ZERO,
                    );
                    if let Some(edit) = &mut this.controls.edit {
                        edit.number = "30".into();
                    }
                    this.commit();
                });
                for key in ["ctrl-z", "ctrl-shift-z"] {
                    window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                }
                let _ = editor.update(cx, |this, _| {
                    // Simulate direct UE5 Move X handle drag (+0.2).
                    this.begin(
                        transform::Tool::Move,
                        transform::Input::Handle,
                        transform::Constraint::Axis(0),
                        glam::Vec2::ZERO,
                    );
                    if let Some(edit) = &mut this.controls.edit {
                        edit.number = "0.2".into();
                    }
                    this.commit();
                    let final_tool = match std::env::args()
                        .find_map(|a| a.strip_prefix("--smoke-tool=").map(str::to_owned))
                        .as_deref()
                    {
                        Some("rotate") => transform::Tool::Rotate,
                        Some("scale") => transform::Tool::Scale,
                        _ => transform::Tool::Move,
                    };
                    this.set_tool(final_tool);
                });
                let _ = editor.update(cx, |this, cx| {
                    if let Some(smoke) = &mut this.smoke {
                        smoke.phase = 2;
                    }
                    cx.notify();
                });
            });
        }
    }

    fn smoke_settle(
        &mut self,
        request: Request,
        model: Transform,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(smoke) = &mut self.smoke else {
            return false;
        };
        if smoke.phase == 2 && self.viewport.is_settled(request) {
            assert!(
                (model.translation.x - 0.2).abs() < 0.0001
                    && (model.translation.y - 1.0).abs() < 0.0001,
                "move preview failed {model:?}"
            );
            assert!(
                model
                    .rotation
                    .abs_diff_eq(Quat::from_rotation_y(30.0_f32.to_radians()), 0.001),
                "rotation history failed {model:?}"
            );
            assert!(
                model.scale.abs_diff_eq(Vec3::ONE, 0.0001),
                "scale undo failed {model:?}"
            );
            smoke.phase = 3;
            window.request_animation_frame();
            return true;
        }
        if smoke.phase == 3 {
            #[cfg(target_os = "macos")]
            if self.viewport.mode == surface::TransportMode::ZeroCopy {
                assert!(
                    smoke.max_exchange < Duration::from_micros(200),
                    "zero-copy surface exchange exceeded 0.2 ms target: {:.4} ms",
                    smoke.max_exchange.as_secs_f64() * 1000.0
                );
            }
            #[cfg(feature = "capture")]
            window
                .render_to_image()
                .expect("GPUI capture")
                .save("target/editor.png")
                .expect("save capture");
            println!(
                "Editor smoke passed | {} | {} frames | max exchange {:.4} ms",
                self.viewport.adapter,
                smoke.frames,
                smoke.max_exchange.as_secs_f64() * 1000.0
            );
            cx.quit();
            return true;
        }
        false
    }

    fn bench_frame(
        &mut self,
        exchange: Duration,
        render_total: Duration,
        width: u32,
        height: u32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(bench) = &mut self.bench else {
            return false;
        };
        let now = Instant::now();
        if bench.warmup < BENCH_WARMUP {
            bench.warmup += 1;
            bench.last_frame = Some(now);
            return false;
        }
        if let Some(prev) = bench.last_frame.replace(now) {
            bench.frame_times.push(now.saturating_duration_since(prev));
            bench.exchange_times.push(exchange);
            bench.render_times.push(render_total);
        }
        if bench.frame_times.len() >= BENCH_SAMPLES {
            bench.report(&self.viewport.adapter, width, height);
            cx.quit();
            return true;
        }
        false
    }

    fn present_frame(
        &mut self,
        delivered: DeliveredFrame,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let swap_start = Instant::now();
        let mut total_exchange = delivered.exchange;
        let payload = delivered.payload;
        self.smoke_frame(&payload, total_exchange, window, cx);
        let new_display = match payload {
            #[cfg(target_os = "macos")]
            FramePayload::Surface(shared) => ViewportDisplay::Surface(shared),
            FramePayload::Image(frame) => {
                ViewportDisplay::Image(Arc::new(RenderImage::new(vec![frame])))
            }
        };
        if let Some(ViewportDisplay::Image(old)) = self.display.replace(new_display) {
            cx.drop_image(old, Some(window));
        }
        total_exchange += swap_start.elapsed();
        self.bench_frame(
            total_exchange,
            delivered.render_total,
            request.width,
            request.height,
            cx,
        )
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn update_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.viewport_size();
        let width = (f32::from(size.width)
            - if self.panels {
                self.left + self.right + 2. * ui::DIVIDER
            } else {
                0.0
            })
        .max(64.);
        let height = (f32::from(size.height) - ui::CHROME).max(64.);
        self.extent = glam::vec2(width, height);
        let scale = window.scale_factor().min(1920. / width).min(1440. / height);
        let (w, h) = match self.viewport.mode {
            #[cfg(target_os = "macos")]
            surface::TransportMode::ZeroCopy => {
                // Native 1:1 pixel dimensions (rounded to even for 4:2:0 chroma alignment).
                let w = (((width * scale).round() as u32).max(2) + 1) & !1;
                let h = (((height * scale).round() as u32).max(2) + 1) & !1;
                (w, h)
            }
            surface::TransportMode::Portable => {
                // Portable CPU readback rounds width to 64 px (256-byte row alignment).
                let columns = (width * scale / 64.).round().max(1.);
                let w = columns as u32 * 64;
                let h = (((height * columns * 64. / width).round() as u32).max(2) + 1) & !1;
                (w, h)
            }
        };
        let mut model = *self
            .scene
            .world
            .get::<Transform>(self.scene.cube)
            .expect("validated cube");
        model.rotation = Quat::from_rotation_y(self.rotation()) * model.rotation;
        let request = Request {
            width: w,
            height: h,
            model: model.matrix(),
            camera: self.camera,
        };
        match self.viewport.update(request) {
            Ok((delivered, pending)) => {
                if let Some(frame) = delivered
                    && self.present_frame(frame, request, window, cx)
                {
                    return;
                }
                if self.smoke_settle(request, model, window, cx) {
                    return;
                }
                if pending || self.playing.is_some() {
                    window.request_animation_frame();
                }
            }
            Err(msg) => {
                assert!(
                    self.smoke.is_none() && self.bench.is_none(),
                    "Viewport failed: {msg}"
                );
                self.error = Some(msg);
                self.playing = None;
            }
        }
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.error.is_none() {
            self.update_view(window, cx);
        }
        self.layout(cx)
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let smoke = args.iter().any(|a| a == "--smoke-test");
    let bench = args.iter().any(|a| a == "--bench-viewport");
    let force_portable = args.iter().any(|a| a == "--portable")
        || std::env::var_os("FERRIX_VIEWPORT_PORTABLE").is_some();
    let scene = Scene::startup(smoke || bench)?;
    let viewport = Viewport::new(force_portable)?;
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.), px(540.))),
                ..WindowOptions::default()
            },
            move |window, cx| {
                window.set_window_title("Ferrix  —  Sandbox");
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                cx.new(|_| Editor {
                    selection: Selection::Entity(scene.cube),
                    scene,
                    controls: editing::Controls::default(),
                    extent: glam::Vec2::ONE,
                    focus,
                    viewport,
                    display: None,
                    error: None,
                    camera: Camera::default(),
                    drag: None,
                    playing: (smoke || bench).then(Instant::now),
                    angle: 0.0,
                    panels: true,
                    left: 222.,
                    right: 260.,
                    resizing: None,
                    expanded: true,
                    smoke: smoke.then(Smoke::default),
                    bench: bench.then(Bench::new),
                    gizmo_cache: Rc::new(RefCell::new(gizmo::GizmoCache::default())),
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(())
}

#[test]
fn preview_uses_stable_prefab_root() {
    let scene = Scene::load().unwrap();
    assert_eq!(scene.world.len(), 2);
    assert_eq!(scene.world.get::<Name>(scene.cube).unwrap().0, "Cube");
    assert_eq!(scene.world.get::<SceneId>(scene.cube), Some(&SceneId(2)));
}
