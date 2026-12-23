//! Ferrix's desktop scene preview. All authoring dependencies stay in this binary.
mod anim_editor;
mod anim_editor_ui;
mod canvas;
mod canvas_ui;
mod code_editor;
mod dcc_gizmo;
mod dcc_gizmo_ui;
mod editing;
mod export_modal;
mod export_ui;
mod gizmo;
mod material_graph;
mod material_graph_ui;
mod material_preview;
mod physics;
mod surface;
mod transform;
mod ui;
mod viewport;
mod workspace;

use ferrix_core::prelude::{Name, Quat, SceneId, SceneRegistry, Transform, Vec3, World};
use gpui::{
    App, Bounds, FocusHandle, KeyBinding, Menu, MenuItem, MouseButton, Pixels, Point, RenderImage,
    SystemMenuType, Window, WindowBounds, WindowOptions, actions, prelude::*, px, size,
};

actions!(
    ferrix_editor,
    [
        NewScene,
        OpenDocumentModal,
        SaveDocument,
        SaveAsPrefab,
        ExportBundle,
        UndoEdit,
        RedoEdit,
        ToggleTimelineDock,
        ToggleSidePanels,
        ToggleSettingsModal,
        SwitchSceneMode,
        SwitchUiMode,
        SwitchCodeMode,
        SwitchMaterialsMode,
        TogglePlayMode,
        QuitEditor,
    ]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum EditorThemePreset {
    #[default]
    Charcoal,
    Midnight,
    HighContrast,
}

impl EditorThemePreset {
    pub const ALL: [Self; 3] = [Self::Charcoal, Self::Midnight, Self::HighContrast];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Charcoal => "Charcoal",
            Self::Midnight => "Midnight",
            Self::HighContrast => "High Contrast",
        }
    }

    #[must_use]
    pub const fn palette(self) -> workspace::Palette {
        match self {
            Self::Charcoal => workspace::Palette {
                chrome: 0x11_11_14,
                panel: 0x14_14_18,
                bar: 0x1a_1a_20,
                border: 0x26_26_2e,
                text: 0xf4_f4_f6,
                muted: 0x8a_8a_96,
                accent: 0x3b_82_f6,
            },
            Self::Midnight => workspace::Palette {
                chrome: 0x0c_12_20,
                panel: 0x10_17_28,
                bar: 0x17_21_36,
                border: 0x24_33_52,
                text: 0xf1_f5_f9,
                muted: 0x89_9b_b8,
                accent: 0x38_bd_f8,
            },
            Self::HighContrast => workspace::Palette {
                chrome: 0x08_08_0a,
                panel: 0x0d_0d_10,
                bar: 0x18_18_1f,
                border: 0x4b_55_63,
                text: 0xff_ff_ff,
                muted: 0xc0_c4_cc,
                accent: 0x60_a5_fa,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EditorSettings {
    pub theme: EditorThemePreset,
    pub auto_save: bool,
    pub grid_snap: bool,
    pub show_grid: bool,
    pub fly_speed: f32,
    pub export_target: ferrix_hub::ExportTarget,
    /// Optional project-relative or absolute custom game icon (`.png`, `.icns`, `.ico`).
    #[serde(default)]
    pub game_icon: Option<String>,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            theme: EditorThemePreset::Charcoal,
            auto_save: true,
            grid_snap: false,
            show_grid: true,
            fly_speed: 6.0,
            export_target: ferrix_hub::ExportTarget::host_default(),
            game_icon: None,
        }
    }
}

impl EditorSettings {
    fn load(ferrix_dir: &Path) -> Self {
        let path = ferrix_dir.join("editor_settings.ron");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| ron::from_str(&s).ok())
            .unwrap_or_default()
    }
}

pub(crate) struct SceneTab {
    pub title: String,
    pub path: PathBuf,
    pub kind: ferrix_core::prelude::DocumentKind,
    pub dirty: bool,
    pub inactive_scene: Option<Scene>,
    pub selection: Option<Selection>,
}
use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    process::{Child, Command},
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

use ferrix_scene::{MeshShape, PointLight, Script, ScriptKind, Visual};
struct Scene {
    world: World,
    cube: Option<ferrix_core::Entity>,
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
        Ok(Self {
            world,
            cube: Some(cube),
        })
    }

    pub fn first_entity(&self) -> Option<ferrix_core::Entity> {
        if let Some(c) = self.cube
            && self.world.get::<Transform>(c).is_some()
        {
            return Some(c);
        }
        let mut items: Vec<_> = self.world.query::<SceneId>().collect();
        items.sort_by_key(|(_, id)| **id);
        items
            .into_iter()
            .find(|(e, _)| self.world.get::<Transform>(*e).is_some())
            .map(|(e, _)| e)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProjectTemplateKind {
    Empty,
    Starter,
    HorrorSlice,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AssetKind {
    Folder,
    Prefab,
    Scene,
    Script,
    Model,
    Audio,
    Shader,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: AssetKind,
    pub depth: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Selection {
    Entity(ferrix_core::Entity),
    Asset(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BottomTab {
    Assets,
    Timeline,
    Console,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct ConsoleEntry {
    pub level: LogLevel,
    pub message: String,
}

#[derive(Clone, PartialEq)]
pub enum ContextTarget {
    Entity(ferrix_core::Entity),
    Asset(usize),
    SceneEmpty,
}

#[derive(Clone)]
pub struct ContextMenu {
    pub position: Point<Pixels>,
    pub target: ContextTarget,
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
    origin: Option<Vec3>,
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

#[allow(clippy::struct_excessive_bools, clippy::struct_field_names)] // Independent UI toggles.
struct Editor {
    project_root: PathBuf,
    project_name: gpui::SharedString,
    project_template: ProjectTemplateKind,
    asset_dir: PathBuf,
    expanded_dirs: HashSet<PathBuf>,
    assets: Vec<AssetEntry>,
    dragging_asset: Option<(usize, Point<Pixels>)>,
    last_scene_mtime: Option<std::time::SystemTime>,
    workspace: workspace::Workspace,
    tool_labels: [gpui::SharedString; 3],
    canvas: canvas::Canvas,
    canvas_mode: bool,
    code_mode: bool,
    material_mode: bool,
    pub(crate) material_graph: material_graph::MaterialGraphEditor,
    pub(crate) material_preview: material_preview::MaterialPreviewState,
    loaded_material_slots: HashSet<String>,
    pub(crate) anim_editor: anim_editor::AnimEditorState,
    pub(crate) dcc: dcc_gizmo::DccViewportState,
    code_editor: code_editor::CodeEditor,
    bottom_tab: BottomTab,
    bottom_open: bool,
    bottom_height: f32,
    timeline_focused: bool,
    hierarchy_filter: String,
    filtering_hierarchy: bool,
    collapsed_sections: HashSet<&'static str>,
    console_log: Vec<ConsoleEntry>,
    viewport_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    window_size: gpui::Size<Pixels>,
    context_menu: Option<ContextMenu>,
    renaming_entity: Option<(ferrix_core::Entity, String)>,
    fly_mode: bool,
    fly_keys: HashSet<String>,
    fly_drag: Option<Point<Pixels>>,
    orbit_drag: Option<Point<Pixels>>,
    last_fly_tick: Option<Instant>,
    game_process: Option<Child>,
    scene: Scene,
    scene_tabs: Vec<SceneTab>,
    active_tab: usize,
    settings: EditorSettings,
    settings_open: bool,
    open_modal: bool,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    open_menu_bar: Option<&'static str>,
    controls: editing::Controls,
    extent: glam::Vec2,
    selection: Option<Selection>,
    focus: FocusHandle,
    viewport: Viewport,
    display: Option<ViewportDisplay>,
    error: Option<String>,
    camera: Camera,
    drag: Option<Point<Pixels>>,
    playing: Option<Instant>,
    angle: f32,
    timeline_open: bool,
    timeline_time: f32,
    timeline_playing: bool,
    timeline_last_tick: Option<Instant>,
    export_target: ferrix_hub::ExportTarget,
    pub(crate) export_mgr: export_modal::ExportManager,
    scene_preview: bool,
    panels: bool,
    left: f32,
    right: f32,
    resizing: Option<ui::Side>,
    expanded: bool,
    smoke: Option<Smoke>,
    bench: Option<Bench>,
    gizmo_cache: Rc<RefCell<gizmo::GizmoCache>>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        if let Some(mut child) = self.game_process.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Editor {
    pub fn ferrix_dir(&self) -> PathBuf {
        self.project_root.join(".ferrix")
    }

    pub fn poll_game(&mut self) {
        if let Some(child) = &mut self.game_process
            && let Ok(Some(_)) = child.try_wait()
        {
            self.game_process = None;
            self.controls.notice = "Game exited".into();
        }
    }

    pub fn is_play_active(&self) -> bool {
        self.game_process.is_some()
    }

    pub fn auto_save_hud(&mut self) {
        if self.smoke.is_some() || self.bench.is_some() {
            return;
        }
        let dir = self.ferrix_dir();
        let _ = self.canvas.save_sync(&dir);
    }

    pub fn toggle_play_game(&mut self) {
        self.poll_game();
        if let Some(mut child) = self.game_process.take() {
            let _ = child.kill();
            let _ = child.wait();
            self.controls.notice = "Stopped Play Mode".into();
            return;
        }
        self.auto_save_scene();
        self.auto_save_hud();
        let (scene_path, _) = self.active_tab_target();
        let horror = self.project_template == ProjectTemplateKind::HorrorSlice;
        let res = if let Some(bin) = find_workspace_bin("horror_kit") {
            let mut cmd = Command::new(bin);
            cmd.arg("--upscale").arg("--scene").arg(&scene_path);
            if horror {
                cmd.arg("--horror");
            }
            cmd.spawn()
        } else {
            let mut cmd = Command::new("cargo");
            cmd.args([
                "run",
                "--release",
                "--no-default-features",
                "-p",
                "horror_kit",
                "--",
                "--upscale",
                "--scene",
            ]);
            cmd.arg(&scene_path);
            if horror {
                cmd.arg("--horror");
            }
            cmd.spawn()
        };
        match res {
            Ok(child) => {
                self.game_process = Some(child);
                self.controls.notice =
                    "Play Mode running (live 1:1 scene — edits auto-reload)".into();
            }
            Err(err) => {
                self.controls.notice = format!("Play launch failed: {err}");
            }
        }
    }

    fn step_fly_camera(&mut self) -> bool {
        let active = (self.fly_mode || self.fly_drag.is_some()) && !self.canvas_mode;
        if !active || self.fly_keys.is_empty() {
            self.last_fly_tick = None;
            return false;
        }
        let now = Instant::now();
        let dt = self
            .last_fly_tick
            .replace(now)
            .map_or(1.0 / 60.0, |prev| {
                now.saturating_duration_since(prev).as_secs_f32()
            })
            .min(0.05);
        let axis = |pos: &str, neg: &str| {
            f32::from(u8::from(self.fly_keys.contains(pos)))
                - f32::from(u8::from(self.fly_keys.contains(neg)))
        };
        let fwd = axis("w", "s");
        let right = axis("d", "a");
        let up = axis("e", "q");
        if fwd != 0.0 || right != 0.0 || up != 0.0 {
            let base = self.settings.fly_speed.clamp(1.0, 30.0);
            let speed = if self.fly_keys.contains("shift") {
                base * 2.2
            } else {
                base
            };
            self.camera.fly_move(fwd, right, up, speed * dt);
            return true;
        }
        false
    }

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
            assert_eq!(self.panels, self.scene_preview, "Tab should toggle panels");
        }
        if smoke.frames == 25 {
            assert_ne!(self.panels, self.scene_preview, "Tab should restore panels");
        }
        if smoke.frames == 26 {
            smoke.phase = 1;
            let editor = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| {
                // Exercise UE5 W/E/R tool switching, modal cancel, direct gizmo edits, undo/redo.
                // Keep the transient move inside the center pixel probe until Escape.
                for key in ["e", "r", "w", "g", "x", "0", ".", "1", "escape"] {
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
                    if std::env::args().any(|a| a == "export") {
                        this.open_export_modal();
                    }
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
        request: &Request,
        model: Transform,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(smoke) = &mut self.smoke else {
            return false;
        };
        let origin = *smoke.origin.get_or_insert(model.translation);
        if smoke.phase == 2 && self.viewport.is_settled(request) {
            assert!(
                (model.translation.x - (origin.x + 0.2)).abs() < 0.0001
                    && (model.translation.y - origin.y).abs() < 0.0001,
                "move preview failed {model:?} (origin {origin:?})"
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
        request: &Request,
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

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines
    )]
    fn update_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_game();
        let flying = self.step_fly_camera();
        let size = window.viewport_size();
        self.window_size = size;
        let width = (f32::from(size.width) - self.left_offset() - self.right_offset()).max(64.);
        let height = (f32::from(size.height) - self.top_offset() - self.bottom_offset()).max(64.);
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
        // Keep the smoke probe on the illuminated face regardless of pipeline startup time.
        let spin = match &self.smoke {
            Some(smoke) if self.playing.is_some() => {
                f32::from(u16::try_from(smoke.frames).unwrap_or_default()) * 0.01
            }
            _ => self.rotation(),
        };
        let active_entity = match self.selection {
            Some(Selection::Entity(id)) if self.scene.world.get::<Transform>(id).is_some() => {
                Some(id)
            }
            _ => self.scene.first_entity(),
        };
        if self.timeline_open && !self.anim_editor.is_dragging() {
            self.anim_sync_from_scene();
        }
        if self.timeline_playing || self.anim_editor.playing {
            let now = Instant::now();
            let dt = self
                .timeline_last_tick
                .map_or(0.0, |prev| {
                    now.saturating_duration_since(prev).as_secs_f32()
                })
                .min(0.1);
            self.timeline_last_tick = Some(now);
            self.anim_editor.playing = true;
            if self.anim_editor.step_playback(dt) {
                self.timeline_time = self.anim_editor.current_time;
                self.timeline_playing = self.anim_editor.playing;
                let clip = self.anim_editor.clip.clone();
                ferrix_anim::apply_clip(&mut self.scene.world, &clip, self.timeline_time);
            } else {
                self.timeline_playing = self.anim_editor.playing;
            }
        } else {
            self.timeline_last_tick = None;
        }
        let world_tfs = ferrix_core::hierarchy::propagate_transforms(&self.scene.world);
        let mut ordered: Vec<_> = self
            .scene
            .world
            .query::<SceneId>()
            .filter_map(|(id, sid)| world_tfs.get(&id).copied().map(|t| (id, sid.0, t)))
            .collect();
        ordered.sort_by_key(|(_, sid, _)| *sid);
        let mut model_tf = Transform::IDENTITY;
        let mut objects = Vec::with_capacity(ordered.len());
        let mut lights = Vec::new();
        for (id, _, mut m) in ordered {
            if Some(id) == self.scene.cube && spin != 0.0 {
                m.rotation = Quat::from_rotation_y(spin) * m.rotation;
            }
            if Some(id) == active_entity {
                model_tf = m;
            }
            let light = self.scene.world.get::<PointLight>(id).copied();
            if let Some(l) = light {
                lights.push(ferrix_render::scene::SceneLight {
                    position: m.translation.to_array(),
                    range: l.range,
                    color: l.color,
                    intensity: l.intensity,
                });
            }
            let mesh = self
                .scene
                .world
                .get::<ferrix_render::scene::MeshAsset>(id)
                .map(|a| a.path.clone());
            let visual = self.scene.world.get::<Visual>(id).copied();
            let mut vis = visual.unwrap_or_default();
            if visual.is_none()
                && mesh.is_none()
                && light.is_none()
                && (self.scene.world.get::<ferrix_audio::Emitter>(id).is_some()
                    || self
                        .scene
                        .world
                        .get::<ferrix_audio::ReverbZone>(id)
                        .is_some())
            {
                m.scale = Vec3::splat(0.24);
                vis.shape = MeshShape::Sphere;
                vis.color = [0.18, 0.88, 0.55];
                vis.emissive = 0.65;
            }
            if visual.is_none() && mesh.is_some() {
                vis.color = [1.; 3];
                vis.roughness = 1.;
            }
            if let Some(l) = light.filter(|_| visual.is_none() && mesh.is_none()) {
                m.scale = Vec3::splat(0.28);
                m.rotation = Quat::IDENTITY;
                vis = Visual {
                    shape: MeshShape::Sphere,
                    color: l.color,
                    roughness: 0.2,
                    emissive: 2.2,
                };
            }
            let material = self
                .scene
                .world
                .get::<ferrix_scene::MaterialSlots>(id)
                .and_then(|slots| slots.slot(0))
                .map(|s| Arc::new(s.to_owned()));
            if let Some(key) = material.as_deref() {
                self.ensure_material_slot_uploaded(key);
            }
            objects.push(ferrix_render::scene::SceneObject {
                mesh,
                material,
                model: m.matrix(),
                color: vis.color,
                roughness: vis.roughness,
                emissive: vis.emissive,
                shape: vis.shape.to_primitive(),
                selected: Some(id) == active_entity && self.playing.is_none(),
            });
        }
        let horror_mood = self.project_template == ProjectTemplateKind::HorrorSlice;
        let env = if horror_mood {
            ferrix_render::scene::SceneEnvironment {
                fog_color: [0.003, 0.004, 0.007],
                fog_density: 0.068,
                ambient_color: [0.025, 0.030, 0.042],
                sun_intensity: 0.0,
                show_grid: false,
                spotlight: Some(ferrix_render::scene::SceneSpotlight::flashlight(
                    self.camera.eye(),
                    (self.camera.center - self.camera.eye()).normalize_or_zero(),
                    1.,
                )),
            }
        } else {
            ferrix_render::scene::SceneEnvironment {
                show_grid: self.settings.show_grid,
                ..ferrix_render::scene::SceneEnvironment::default()
            }
        };
        let request = Request {
            width: w,
            height: h,
            objects: Arc::from(objects),
            lights: Arc::from(lights),
            env,
            camera: self.camera,
        };
        if let Some((wgsl, selected_only)) = self.material_preview.take_pending_shader() {
            let tex = wgsl
                .as_deref()
                .and_then(ferrix_render::scene::extract_material_texture_path)
                .and_then(|rel| {
                    let full = self.project_root.join(rel);
                    ferrix_render::scene::load_rgba8_texture(&full).ok()
                });
            self.viewport.set_material_wgsl(wgsl, tex, selected_only);
        }
        match self.viewport.update(request.clone()) {
            Ok((delivered, pending)) => {
                if let Some(status) = self.viewport.take_material_status() {
                    let is_err = status.is_err();
                    self.material_preview.record_gpu_result(status);
                    if is_err {
                        self.controls.notice = self.material_preview.status_text();
                    }
                }
                if let Some(frame) = delivered
                    && self.present_frame(frame, &request, window, cx)
                {
                    return;
                }
                if self.smoke_settle(&request, model_tf, window, cx) {
                    return;
                }
                if pending || flying || self.playing.is_some() || self.timeline_playing {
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

fn find_workspace_bin(name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(name);
        if sibling.exists() {
            return Some(sibling);
        }
    }
    for profile in ["release", "debug"] {
        let candidate = Path::new("target").join(profile).join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn project_template(root: &Path) -> ProjectTemplateKind {
    let manifest = root.join(".ferrix/project.ron");
    if let Ok(src) = std::fs::read_to_string(manifest) {
        for line in src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("template:") {
                let val = rest.trim().trim_end_matches(',');
                return match val {
                    "Empty" => ProjectTemplateKind::Empty,
                    "HorrorSlice" => ProjectTemplateKind::HorrorSlice,
                    _ => ProjectTemplateKind::Starter,
                };
            }
        }
    }
    ProjectTemplateKind::Starter
}

#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn scan_asset_tree(root: &Path, expanded: &HashSet<PathBuf>) -> Vec<AssetEntry> {
    let mut out = Vec::new();
    scan_tree_rec(root, expanded, 0, &mut out);
    out
}

fn scan_tree_rec(dir: &Path, expanded: &HashSet<PathBuf>, depth: usize, out: &mut Vec<AssetEntry>) {
    if depth > 6 {
        return;
    }
    let mut folders = Vec::new();
    let mut files = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                folders.push((name.to_owned(), path));
            } else if path.is_file() {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default();
                let lower = name.to_ascii_lowercase();
                let kind = if lower.ends_with(".prefab.ron") {
                    AssetKind::Prefab
                } else if ext.eq_ignore_ascii_case("fx")
                    || lower.ends_with(".script.ron")
                    || ext.eq_ignore_ascii_case("rs")
                {
                    AssetKind::Script
                } else if ext.eq_ignore_ascii_case("ron") {
                    AssetKind::Scene
                } else if ext.eq_ignore_ascii_case("glb") || ext.eq_ignore_ascii_case("gltf") {
                    AssetKind::Model
                } else if ["wav", "ogg", "mp3", "flac"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
                {
                    AssetKind::Audio
                } else if ext.eq_ignore_ascii_case("wgsl") {
                    AssetKind::Shader
                } else {
                    AssetKind::Other
                };
                files.push(AssetEntry {
                    name: name.to_owned(),
                    path,
                    kind,
                    depth,
                });
            }
        }
    }
    folders.sort_by_key(|(n, _)| n.to_lowercase());
    files.sort_by_key(|a| a.name.to_lowercase());
    for (name, path) in folders {
        let is_open = expanded.contains(&path);
        out.push(AssetEntry {
            name,
            path: path.clone(),
            kind: AssetKind::Folder,
            depth,
        });
        if is_open {
            scan_tree_rec(&path, expanded, depth + 1, out);
        }
    }
    out.extend(files);
}

fn project_display_name(root: &Path) -> String {
    let manifest = root.join(".ferrix/project.ron");
    if let Ok(src) = std::fs::read_to_string(manifest)
        && let Some(line) = src.lines().find(|l| l.trim_start().starts_with("name:"))
        && let Some((_, rest)) = line.split_once(':')
    {
        let clean = rest.trim().trim_end_matches(',').trim_matches('"');
        if !clean.is_empty() {
            return clean.to_owned();
        }
    }
    root.file_name()
        .map_or_else(|| "Untitled".into(), |s| s.to_string_lossy().into_owned())
}

fn parse_project(args: &[String]) -> (PathBuf, String) {
    let root = args
        .windows(2)
        .find(|w| w[0] == "--project")
        .map_or_else(|| PathBuf::from("."), |w| PathBuf::from(&w[1]));
    let name = if root == Path::new(".") && !root.join(".ferrix/project.ron").is_file() {
        "Untitled".to_owned()
    } else {
        project_display_name(&root)
    };
    (root, name)
}

struct EditorInit {
    view: String,
    selected: Option<ferrix_core::Entity>,
    project_root: PathBuf,
    project_name: String,
    project_template: ProjectTemplateKind,
    ferrix_dir: PathBuf,
    scene_path: PathBuf,
    scene: Scene,
    viewport: Viewport,
    smoke: bool,
    bench: bool,
    start_play: bool,
}

impl Editor {
    #[allow(clippy::too_many_lines)]
    fn from_init(init: EditorInit, focus: FocusHandle) -> Self {
        let initial_selection = init
            .selected
            .or_else(|| init.scene.first_entity())
            .map(Selection::Entity);
        let auto = init.smoke || init.bench;
        let asset_dir = init.project_root.clone();
        let mut expanded_dirs = HashSet::new();
        for sub in ["assets", "scripts", "scenes"] {
            let p = init.project_root.join(sub);
            if p.is_dir() {
                expanded_dirs.insert(p);
            }
        }
        let assets = if init.view == "scene" {
            Vec::new()
        } else {
            scan_asset_tree(&init.project_root, &expanded_dirs)
        };
        let last_scene_mtime = std::fs::metadata(&init.scene_path)
            .ok()
            .and_then(|m| m.modified().ok());
        let in_editor_play = init.start_play && init.project_template == ProjectTemplateKind::Empty;
        let initial_camera = if init.smoke {
            Camera {
                yaw: -0.95,
                ..Camera::default()
            }
        } else if init.project_template == ProjectTemplateKind::HorrorSlice {
            Camera {
                yaw: 0.14,
                center: Vec3::new(0.0, 1.4, -7.5),
                pitch: 0.10,
                distance: 10.0,
            }
        } else {
            Camera::default()
        };
        let settings = EditorSettings::load(&init.ferrix_dir);
        let workspace = workspace::Workspace {
            palette: settings.theme.palette(),
            ..workspace::Workspace::default()
        };
        let initial_path = init.scene_path;
        let initial_title = initial_path
            .file_name()
            .map_or_else(|| "main.ron".into(), |n| n.to_string_lossy().into_owned());
        let scene_tabs = vec![SceneTab {
            title: initial_title,
            path: initial_path,
            kind: ferrix_core::prelude::DocumentKind::Scene,
            dirty: false,
            inactive_scene: None,
            selection: initial_selection,
        }];
        let material_graph = if auto {
            material_graph::MaterialGraphEditor::default()
        } else {
            material_graph::MaterialGraphEditor::load_startup(&init.project_root)
        };
        let mut collapsed_sections = HashSet::new();
        collapsed_sections.insert("bmesh");
        collapsed_sections.insert("audio");
        collapsed_sections.insert("nav");
        collapsed_sections.insert("anim");
        let bottom_open = matches!(init.view.as_str(), "assets" | "timeline");
        let bottom_tab = if init.view == "timeline" {
            BottomTab::Timeline
        } else {
            BottomTab::Assets
        };
        let bottom_height = f32::from(workspace.layout.assets_height);
        let initial_console = vec![ConsoleEntry {
            level: LogLevel::Info,
            message: format!(
                "Ferrix Studio ready · {} ({})",
                init.project_name, init.viewport.adapter
            ),
        }];
        let export_mgr = export_modal::ExportManager::load(
            &init.project_root,
            &init.project_name,
            settings.export_target,
            settings.game_icon.as_deref(),
        );
        let export_target = export_mgr.active_target();
        Self {
            project_root: init.project_root,
            project_name: gpui::SharedString::from(init.project_name),
            project_template: init.project_template,
            asset_dir,
            expanded_dirs,
            assets,
            dragging_asset: None,
            last_scene_mtime,
            workspace,
            tool_labels: workspace::Keys::default().labels(),
            canvas: if auto {
                canvas::Canvas::default()
            } else {
                canvas::Canvas::load_startup(&init.ferrix_dir)
            },
            canvas_mode: init.view == "ui",
            code_mode: init.view == "code",
            material_mode: init.view == "materials",
            material_graph,
            material_preview: material_preview::MaterialPreviewState::default(),
            loaded_material_slots: HashSet::new(),
            anim_editor: anim_editor::AnimEditorState::default(),
            dcc: dcc_gizmo::DccViewportState::default(),
            code_editor: code_editor::CodeEditor::default(),
            bottom_tab,
            bottom_open,
            bottom_height,
            timeline_focused: init.view == "timeline",
            hierarchy_filter: String::new(),
            filtering_hierarchy: false,
            collapsed_sections,
            console_log: initial_console,
            viewport_bounds: Rc::new(std::cell::Cell::new(None)),
            window_size: size(px(1280.), px(800.)),
            context_menu: None,
            renaming_entity: None,
            fly_mode: in_editor_play,
            fly_keys: HashSet::new(),
            fly_drag: None,
            orbit_drag: None,
            last_fly_tick: None,
            game_process: None,
            selection: initial_selection,
            scene: init.scene,
            scene_tabs,
            active_tab: 0,
            settings,
            settings_open: false,
            open_modal: false,
            open_menu_bar: None,
            controls: editing::Controls::default(),
            extent: glam::Vec2::ONE,
            focus,
            viewport: init.viewport,
            display: None,
            error: None,
            camera: initial_camera,
            drag: None,
            playing: (auto || in_editor_play).then(Instant::now),
            angle: 0.0,
            timeline_open: init.view == "timeline",
            timeline_time: 0.0,
            timeline_playing: false,
            timeline_last_tick: None,
            export_target,
            export_mgr,
            scene_preview: init.view == "scene",
            panels: init.view != "scene",
            left: 222.,
            right: 260.,
            resizing: None,
            expanded: true,
            smoke: init.smoke.then(Smoke::default),
            bench: init.bench.then(Bench::new),
            gizmo_cache: Rc::new(RefCell::new(gizmo::GizmoCache::default())),
        }
    }
}

#[cfg(target_os = "macos")]
fn set_macos_dock_icon() {
    use objc2::{AnyThread as _, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    const ICON_PNG: &[u8] = include_bytes!("../../../assets/icons/ferrix_editor.png");
    if let Some(mtm) = MainThreadMarker::new() {
        let data = NSData::with_bytes(ICON_PNG);
        if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
            let app = NSApplication::sharedApplication(mtm);
            #[allow(unsafe_code)]
            unsafe {
                app.setApplicationIconImage(Some(&img));
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let smoke = args.iter().any(|a| a == "--smoke-test");
    let bench = args.iter().any(|a| a == "--bench-viewport");
    let start_play = args.iter().any(|a| a == "--play");
    let force_portable = args.iter().any(|a| a == "--portable")
        || std::env::var_os("FERRIX_VIEWPORT_PORTABLE").is_some();
    let has_project = args.iter().any(|a| a == "--project");
    let (project_root, project_name) = parse_project(&args);
    let project_template = project_template(&project_root);
    let ferrix_dir = project_root.join(".ferrix");
    let option = |flag: &str| -> Result<Option<&str>, String> {
        args.iter()
            .position(|s| s == flag)
            .map(|i| {
                args.get(i + 1)
                    .map(String::as_str)
                    .ok_or_else(|| format!("missing value for {flag}"))
            })
            .transpose()
    };
    let (scene_path, scene) = if let Some(raw_scene) = option("--scene")? {
        let p = PathBuf::from(raw_scene);
        let full = if p.is_absolute() {
            p
        } else {
            project_root.join(p)
        };
        let loaded = Scene::open(&full)?;
        (full, loaded)
    } else {
        let default_path = if (smoke || bench) && !has_project {
            project_root.join(ferrix_hub::DEFAULT_MAIN_SCENE)
        } else {
            ferrix_hub::resolve_main_scene(&project_root)
        };
        let loaded = Scene::startup_at(&default_path, (smoke || bench) && !has_project)?;
        (default_path, loaded)
    };
    let view = option("--view")?.unwrap_or("editor").to_owned();
    if !matches!(
        view.as_str(),
        "scene" | "editor" | "ui" | "code" | "materials" | "assets" | "timeline" | "export"
    ) {
        return Err(format!("unknown view {view}"));
    }
    let selected = option("--select")?
        .map(|raw| {
            let id = raw.parse::<u64>().map_err(|e| e.to_string())?;
            scene
                .world
                .query::<SceneId>()
                .find(|(_, key)| key.0 == id)
                .map(|(entity, _)| entity)
                .ok_or_else(|| format!("unknown scene ID {id}"))
        })
        .transpose()?;
    let viewport = Viewport::new(force_portable)?;
    let updates = if smoke || bench {
        None
    } else {
        Some(workspace::watch(
            viewport.device.clone(),
            ferrix_dir.clone(),
        )?)
    };
    let init = EditorInit {
        view,
        selected,
        project_root,
        project_name,
        project_template,
        ferrix_dir,
        scene_path,
        scene,
        viewport,
        smoke,
        bench,
        start_play,
    };
    gpui_platform::application().run(move |cx: &mut App| {
        #[cfg(target_os = "macos")]
        set_macos_dock_icon();
        let shortcut = |keys, action| {
            KeyBinding::load(keys, action, None, false, None, cx).expect("valid editor shortcut")
        };
        cx.bind_keys([
            shortcut("secondary-n", Box::new(NewScene)),
            shortcut("secondary-o", Box::new(OpenDocumentModal)),
            shortcut("secondary-s", Box::new(SaveDocument)),
            shortcut("secondary-shift-s", Box::new(SaveAsPrefab)),
            shortcut("secondary-e", Box::new(ExportBundle)),
            shortcut("secondary-z", Box::new(UndoEdit)),
            shortcut("secondary-shift-z", Box::new(RedoEdit)),
            shortcut("secondary-,", Box::new(ToggleSettingsModal)),
            shortcut("secondary-q", Box::new(QuitEditor)),
        ]);
        cx.set_menus(vec![
            Menu::new("Ferrix Editor").items([
                MenuItem::action("Settings…", ToggleSettingsModal),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit Ferrix Editor", QuitEditor),
            ]),
            Menu::new("File").items([
                MenuItem::action("New Scene", NewScene),
                MenuItem::action("Open Scene / Prefab…", OpenDocumentModal),
                MenuItem::separator(),
                MenuItem::action("Save", SaveDocument),
                MenuItem::action("Save as Prefab…", SaveAsPrefab),
                MenuItem::separator(),
                MenuItem::action("Export Project…", ExportBundle),
            ]),
            Menu::new("Edit").items([
                MenuItem::action("Undo", UndoEdit),
                MenuItem::action("Redo", RedoEdit),
                MenuItem::separator(),
                MenuItem::action("Preferences…", ToggleSettingsModal),
            ]),
            Menu::new("Scene").items([
                MenuItem::action("Play / Stop Game", TogglePlayMode),
                MenuItem::separator(),
                MenuItem::action("3D Scene Mode", SwitchSceneMode),
                MenuItem::action("UI Canvas Mode", SwitchUiMode),
                MenuItem::action("Code Editor Mode", SwitchCodeMode),
                MenuItem::action("Material Graph Mode", SwitchMaterialsMode),
            ]),
            Menu::new("View").items([
                MenuItem::action("Toggle Timeline Dock", ToggleTimelineDock),
                MenuItem::action("Toggle Side Panels", ToggleSidePanels),
            ]),
        ]);
        cx.on_action(|_: &QuitEditor, cx| cx.quit());
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let initial_size = if init.view == "scene" {
            size(px(960.), px(600.))
        } else {
            size(px(1280.), px(800.))
        };
        let bounds = Bounds::centered(None, initial_size, cx);
        let title_name = format!("{} · {}", init.project_name, init.view);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.), px(540.))),
                ..WindowOptions::default()
            },
            move |window, cx| {
                window.set_window_title(&format!("Ferrix  —  {title_name}"));
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                cx.new(|cx| {
                    if let Some(updates) = updates {
                        cx.spawn(async move |this, cx| {
                            while let Ok(update) = updates.recv().await {
                                if this
                                    .update(cx, |editor: &mut Editor, cx| {
                                        editor.reload(update);
                                        cx.notify();
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                        cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor().timer(Duration::from_secs(1)).await;
                                let keep_going = this.update(cx, |editor: &mut Editor, cx| {
                                    if editor.poll_live_project() {
                                        cx.notify();
                                    }
                                });
                                if keep_going.is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    let open_export = init.view == "export" && !init.smoke;
                    let mut editor = Editor::from_init(init, focus);
                    if selected.is_some() {
                        editor.focus_selected();
                    }
                    if open_export {
                        editor.open_export_modal();
                    }
                    editor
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
    let cube = scene.cube.unwrap();
    assert_eq!(scene.world.len(), 2);
    assert_eq!(scene.world.get::<Name>(cube).unwrap().0, "Cube");
    assert_eq!(scene.world.get::<SceneId>(cube), Some(&SceneId(2)));
}
