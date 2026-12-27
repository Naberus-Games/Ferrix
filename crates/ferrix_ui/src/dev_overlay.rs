//! Feature-gated (`#[cfg(feature = "dev-overlay")]`) runtime developer overlay built purely
//! on `ferrix_ui`'s existing `taffy` flexbox layout and MSDF widget renderer.
//!
//! Stripped completely from release builds when the `dev-overlay` feature is disabled,
//! with zero `gpui`, `egui`, or external GUI dependencies.

use crate::{
    Align, Dim, Direction, Edges, Justify, LayoutStyle, PaintStyle, UiAction, UiNode, UiTree,
    Widget,
};

/// Ordered narrative timeline labels matching `ferrix_scene::TimelineState::ALL`.
pub const TIMELINE_LABELS: [&str; 5] = ["All", "Past", "Present", "Ash", "DoubleExposure"];

/// Minimum volumetric fog density exposed by the live environment slider.
pub const FOG_DENSITY_MIN: f32 = 0.0;
/// Maximum volumetric fog density exposed by the live environment slider.
pub const FOG_DENSITY_MAX: f32 = 0.20;

/// Minimum linear exposure multiplier exposed by the live environment slider.
pub const EXPOSURE_MIN: f32 = 0.25;
/// Maximum linear exposure multiplier exposed by the live environment slider.
pub const EXPOSURE_MAX: f32 = 3.0;

/// Minimum spotlight outer cone half-angle (degrees) exposed by the live slider.
pub const SPOTLIGHT_OUTER_MIN_DEG: f32 = 10.0;
/// Maximum spotlight outer cone half-angle (degrees) exposed by the live slider.
pub const SPOTLIGHT_OUTER_MAX_DEG: f32 = 55.0;

/// Minimum spatial audio emitter outer radius (meters) exposed by the live slider.
pub const AUDIO_RADIUS_MIN: f32 = 2.0;
/// Maximum spatial audio emitter outer radius (meters) exposed by the live slider.
pub const AUDIO_RADIUS_MAX: f32 = 40.0;

pub const ID_FREECAM: &str = "dev_freecam";
pub const ID_DROP_PLAYER: &str = "dev_drop_player";
pub const ID_SPAWN_MENU: &str = "dev_spawn_menu";
pub const ID_TIMELINE_MENU: &str = "dev_timeline_menu";
pub const ID_WIRE_TRIGGERS: &str = "dev_wire_triggers";
pub const ID_WIRE_COLLIDERS: &str = "dev_wire_colliders";
pub const ID_WIRE_NAVMESH: &str = "dev_wire_navmesh";
pub const ID_WIRE_AUDIO: &str = "dev_wire_audio";
pub const ID_WIRE_LIGHTS: &str = "dev_wire_lights";
pub const ID_FOG_SLIDER: &str = "dev_fog_slider";
pub const ID_EXPOSURE_SLIDER: &str = "dev_exposure_slider";
pub const ID_SPOTLIGHT_SLIDER: &str = "dev_spotlight_slider";
pub const ID_AUDIO_RADIUS_SLIDER: &str = "dev_audio_radius_slider";
pub const ID_SAVE_OVERRIDES: &str = "dev_save_overrides";

/// Toggle switches for 3D spatial debug wireframes rendered by `SceneRenderer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct WireframeToggles {
    pub triggers: bool,
    pub colliders: bool,
    pub navmesh: bool,
    pub audio: bool,
    pub lights: bool,
}

impl WireframeToggles {
    /// Enable every spatial wireframe overlay category.
    #[must_use]
    pub const fn all_enabled() -> Self {
        Self {
            triggers: true,
            colliders: true,
            navmesh: true,
            audio: true,
            lights: true,
        }
    }

    /// Returns `true` if at least one wireframe category is enabled.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.triggers || self.colliders || self.navmesh || self.audio || self.lights
    }
}

/// Live frame-pacing readout displayed in the top navigation bar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DevOverlayTelemetry {
    pub fps: f32,
    pub low_1pct_fps: f32,
    pub frame_ms: f32,
}

/// Retained model rendered into the `dev-overlay` `UiTree`.
#[derive(Clone, Debug, PartialEq)]
pub struct DevOverlayState {
    pub freecam: bool,
    pub active_timeline_idx: usize,
    pub spawn_names: Vec<String>,
    pub active_spawn_idx: usize,
    pub wireframes: WireframeToggles,
    pub fog_density: f32,
    pub exposure: f32,
    pub spotlight_outer_deg: f32,
    pub audio_outer_radius: f32,
    pub selected_entity_label: String,
    pub telemetry: DevOverlayTelemetry,
    pub status_message: String,
    pub visible: bool,
}

impl Default for DevOverlayState {
    fn default() -> Self {
        Self {
            freecam: false,
            active_timeline_idx: 0,
            spawn_names: vec!["Default".to_owned()],
            active_spawn_idx: 0,
            wireframes: WireframeToggles::default(),
            fog_density: 0.018,
            exposure: 1.0,
            spotlight_outer_deg: 23.0,
            audio_outer_radius: 12.0,
            selected_entity_label: "Scene Environment".to_owned(),
            telemetry: DevOverlayTelemetry::default(),
            status_message: "F1/~ Toggle | Tab Cursor".to_owned(),
            visible: true,
        }
    }
}

/// Decoded high-level developer action emitted by `dev_*` widgets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DevOverlayAction {
    ToggleFreecam,
    DropPlayerHere,
    SelectSpawn(usize),
    SelectTimeline(usize),
    ToggleTriggers,
    ToggleColliders,
    ToggleNavMesh,
    ToggleAudio,
    ToggleLights,
    SetFogDensity(f32),
    SetExposure(f32),
    SetSpotlightOuter(f32),
    SetAudioRadius(f32),
    SaveOverrides,
}

fn normalize(value: f32, min: f32, max: f32) -> f32 {
    if !value.is_finite() || (max - min).abs() <= f32::EPSILON {
        return 0.0;
    }
    ((value - min) / (max - min)).clamp(0.0, 1.0)
}

fn denormalize(norm: f32, min: f32, max: f32) -> f32 {
    let t = if norm.is_finite() {
        norm.clamp(0.0, 1.0)
    } else {
        0.0
    };
    min + (max - min) * t
}

/// Decode a raw `ferrix_ui::UiAction` from `dev_*` controls into a typed [`DevOverlayAction`].
#[must_use]
pub fn decode_action(action: UiAction<'_>) -> Option<DevOverlayAction> {
    match action {
        UiAction::Click(ID_FREECAM) => Some(DevOverlayAction::ToggleFreecam),
        UiAction::Click(ID_DROP_PLAYER) => Some(DevOverlayAction::DropPlayerHere),
        UiAction::Selected(ID_SPAWN_MENU, idx) => Some(DevOverlayAction::SelectSpawn(idx)),
        UiAction::Selected(ID_TIMELINE_MENU, idx) => Some(DevOverlayAction::SelectTimeline(idx)),
        UiAction::Click(ID_WIRE_TRIGGERS) => Some(DevOverlayAction::ToggleTriggers),
        UiAction::Click(ID_WIRE_COLLIDERS) => Some(DevOverlayAction::ToggleColliders),
        UiAction::Click(ID_WIRE_NAVMESH) => Some(DevOverlayAction::ToggleNavMesh),
        UiAction::Click(ID_WIRE_AUDIO) => Some(DevOverlayAction::ToggleAudio),
        UiAction::Click(ID_WIRE_LIGHTS) => Some(DevOverlayAction::ToggleLights),
        UiAction::Changed(ID_FOG_SLIDER, v) => Some(DevOverlayAction::SetFogDensity(denormalize(
            v,
            FOG_DENSITY_MIN,
            FOG_DENSITY_MAX,
        ))),
        UiAction::Changed(ID_EXPOSURE_SLIDER, v) => Some(DevOverlayAction::SetExposure(
            denormalize(v, EXPOSURE_MIN, EXPOSURE_MAX),
        )),
        UiAction::Changed(ID_SPOTLIGHT_SLIDER, v) => Some(DevOverlayAction::SetSpotlightOuter(
            denormalize(v, SPOTLIGHT_OUTER_MIN_DEG, SPOTLIGHT_OUTER_MAX_DEG),
        )),
        UiAction::Changed(ID_AUDIO_RADIUS_SLIDER, v) => Some(DevOverlayAction::SetAudioRadius(
            denormalize(v, AUDIO_RADIUS_MIN, AUDIO_RADIUS_MAX),
        )),
        UiAction::Click(ID_SAVE_OVERRIDES) => Some(DevOverlayAction::SaveOverrides),
        _ => None,
    }
}

fn sanitize_menu_items(items: &[String], fallback: &str) -> Vec<String> {
    let mut out: Vec<String> = items
        .iter()
        .take(16)
        .filter_map(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(truncate_ascii_safe(trimmed, 120))
            }
        })
        .collect();
    if out.is_empty() {
        out.push(fallback.to_owned());
    }
    out
}

fn truncate_ascii_safe(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn pill_button(
    id: &str,
    label: impl Into<String>,
    width: f32,
    active: bool,
    accent: [f32; 4],
) -> UiNode {
    let fill = if active {
        accent
    } else {
        [0.09, 0.12, 0.17, 0.90]
    };
    let border = if active {
        [
            (accent[0] + 0.18).min(1.0),
            (accent[1] + 0.18).min(1.0),
            (accent[2] + 0.18).min(1.0),
            1.0,
        ]
    } else {
        [0.24, 0.30, 0.39, 0.85]
    };
    let mut node = UiNode::new(id)
        .with_layout(LayoutStyle {
            width: Dim::Px(width),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some(fill),
            border_color: Some(border),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Button(label.into()));
    node.font_size = 11.5;
    node
}

fn slider_row(label_id: &str, slider_id: &str, label_text: &str, norm_val: f32) -> UiNode {
    let mut label = UiNode::new(label_id)
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(16.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label(truncate_ascii_safe(label_text, 240)));
    label.font_size = 11.0;

    let mut slider = UiNode::new(slider_id)
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(20.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.07, 0.09, 0.13, 0.85]),
            border_color: Some([0.20, 0.28, 0.38, 0.75]),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Slider(norm_val.clamp(0.0, 1.0)));
    slider.font_size = 12.0;

    UiNode::new(format!("{slider_id}_group"))
        .with_layout(LayoutStyle {
            direction: Direction::Column,
            width: Dim::Percent(100.0),
            gap: [0.0, 2.0],
            ..LayoutStyle::default()
        })
        .with_children(vec![label, slider])
}

/// Build the declarative `ferrix_ui::UiTree` for the live runtime developer overlay.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_dev_overlay_tree(state: &DevOverlayState) -> UiTree {
    let active_timeline = TIMELINE_LABELS
        .get(state.active_timeline_idx)
        .copied()
        .unwrap_or("All");
    let spawn_items = sanitize_menu_items(&state.spawn_names, "Default");
    let active_spawn = spawn_items
        .get(state.active_spawn_idx)
        .map_or("Default", String::as_str);

    let mut brand = UiNode::new("dev_brand")
        .with_layout(LayoutStyle {
            width: Dim::Px(42.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.11, 0.44, 0.56, 0.95]),
            border_color: Some([0.30, 0.82, 0.96, 1.0]),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Label("DEV".to_owned()));
    brand.font_size = 11.0;

    let freecam_btn = pill_button(
        ID_FREECAM,
        if state.freecam {
            "Freecam ON"
        } else {
            "Freecam OFF"
        },
        96.0,
        state.freecam,
        [0.10, 0.46, 0.58, 0.95],
    );

    let drop_btn = pill_button(
        ID_DROP_PLAYER,
        "Drop Player",
        90.0,
        false,
        [0.14, 0.42, 0.34, 0.95],
    );

    let mut spawn_lbl = UiNode::new("dev_spawn_lbl")
        .with_layout(LayoutStyle {
            width: Dim::Px(96.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label(truncate_ascii_safe(
            &format!("Sp: {active_spawn}"),
            48,
        )));
    spawn_lbl.font_size = 11.0;

    let mut spawn_menu = UiNode::new(ID_SPAWN_MENU)
        .with_layout(LayoutStyle {
            width: Dim::Px(104.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.09, 0.12, 0.17, 0.95]),
            border_color: Some([0.28, 0.38, 0.50, 0.9]),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Menu(spawn_items));
    spawn_menu.font_size = 11.0;

    let mut timeline_lbl = UiNode::new("dev_timeline_lbl")
        .with_layout(LayoutStyle {
            width: Dim::Px(114.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.14, 0.11, 0.22, 0.90]),
            border_color: Some([0.46, 0.34, 0.72, 0.85]),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Label(format!("TL: {active_timeline}")));
    timeline_lbl.font_size = 11.0;

    let mut timeline_menu = UiNode::new(ID_TIMELINE_MENU)
        .with_layout(LayoutStyle {
            width: Dim::Px(112.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.09, 0.12, 0.17, 0.95]),
            border_color: Some([0.28, 0.38, 0.50, 0.9]),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Menu(
            TIMELINE_LABELS.iter().map(|s| (*s).to_owned()).collect(),
        ));
    timeline_menu.font_size = 11.0;

    let fps = if state.telemetry.fps.is_finite() {
        state.telemetry.fps.max(0.0)
    } else {
        0.0
    };
    let low = if state.telemetry.low_1pct_fps.is_finite() {
        state.telemetry.low_1pct_fps.max(0.0)
    } else {
        0.0
    };
    let ms = if state.telemetry.frame_ms.is_finite() {
        state.telemetry.frame_ms.max(0.0)
    } else {
        0.0
    };

    let mut telemetry = UiNode::new("dev_telemetry")
        .with_layout(LayoutStyle {
            width: Dim::Px(204.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.06, 0.08, 0.12, 0.92]),
            border_color: Some([0.24, 0.36, 0.44, 0.85]),
            border_width: 1.0,
            radius: 4.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Label(format!(
            "{fps:.0} FPS | 1%: {low:.0} | {ms:.2}ms"
        )));
    telemetry.font_size = 11.0;

    let nav_left = UiNode::new("dev_nav_controls")
        .with_layout(LayoutStyle {
            direction: Direction::Row,
            align: Align::Center,
            gap: [6.0, 0.0],
            ..LayoutStyle::default()
        })
        .with_children(vec![
            brand,
            freecam_btn,
            drop_btn,
            spawn_lbl,
            spawn_menu,
            timeline_lbl,
            timeline_menu,
        ]);

    let topbar = UiNode::new("dev_topbar")
        .with_layout(LayoutStyle {
            direction: Direction::Row,
            width: Dim::Percent(100.0),
            height: Dim::Px(36.0),
            padding: Edges::xy(8.0, 4.0),
            justify: Justify::SpaceBetween,
            align: Align::Center,
            gap: [6.0, 0.0],
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.04, 0.055, 0.085, 0.88]),
            border_color: Some([0.22, 0.36, 0.48, 0.90]),
            border_width: 1.0,
            radius: 6.0,
            opacity: 1.0,
        })
        .with_children(vec![nav_left, telemetry]);

    let mut wire_title = UiNode::new("dev_wire_title")
        .with_layout(LayoutStyle {
            width: Dim::Px(78.0),
            height: Dim::Px(24.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label("Wireframes:".to_owned()));
    wire_title.font_size = 11.0;

    let wireframe_bar = UiNode::new("dev_wireframe_bar")
        .with_layout(LayoutStyle {
            direction: Direction::Row,
            height: Dim::Px(32.0),
            padding: Edges::xy(8.0, 4.0),
            align: Align::Center,
            gap: [6.0, 0.0],
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.04, 0.055, 0.085, 0.82]),
            border_color: Some([0.18, 0.28, 0.38, 0.80]),
            border_width: 1.0,
            radius: 5.0,
            opacity: 1.0,
        })
        .with_children(vec![
            wire_title,
            pill_button(
                ID_WIRE_TRIGGERS,
                "Triggers",
                76.0,
                state.wireframes.triggers,
                [0.14, 0.48, 0.24, 0.95],
            ),
            pill_button(
                ID_WIRE_COLLIDERS,
                "Colliders",
                80.0,
                state.wireframes.colliders,
                [0.16, 0.34, 0.62, 0.95],
            ),
            pill_button(
                ID_WIRE_NAVMESH,
                "NavMesh",
                78.0,
                state.wireframes.navmesh,
                [0.10, 0.48, 0.48, 0.95],
            ),
            pill_button(
                ID_WIRE_AUDIO,
                "Audio",
                64.0,
                state.wireframes.audio,
                [0.48, 0.20, 0.56, 0.95],
            ),
            pill_button(
                ID_WIRE_LIGHTS,
                "Lights",
                64.0,
                state.wireframes.lights,
                [0.58, 0.36, 0.10, 0.95],
            ),
        ]);

    let mut inspector_title = UiNode::new("dev_inspector_title")
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(20.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label("Live Overrides".to_owned()));
    inspector_title.font_size = 13.0;

    let selected_text = if state.selected_entity_label.trim().is_empty() {
        "Target: Scene Environment".to_owned()
    } else {
        truncate_ascii_safe(&format!("Target: {}", state.selected_entity_label), 160)
    };
    let mut selected_lbl = UiNode::new("dev_selected_entity")
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(18.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.07, 0.10, 0.15, 0.85]),
            radius: 3.0,
            ..PaintStyle::default()
        })
        .with_widget(Widget::Label(selected_text));
    selected_lbl.font_size = 11.0;

    let fog_row = slider_row(
        "dev_fog_label",
        ID_FOG_SLIDER,
        &format!("Fog Density: {:.3}", state.fog_density),
        normalize(state.fog_density, FOG_DENSITY_MIN, FOG_DENSITY_MAX),
    );
    let exposure_row = slider_row(
        "dev_exposure_label",
        ID_EXPOSURE_SLIDER,
        &format!("Exposure: {:.2}x", state.exposure),
        normalize(state.exposure, EXPOSURE_MIN, EXPOSURE_MAX),
    );
    let spot_row = slider_row(
        "dev_spotlight_label",
        ID_SPOTLIGHT_SLIDER,
        &format!("Spot Outer: {:.1} deg", state.spotlight_outer_deg),
        normalize(
            state.spotlight_outer_deg,
            SPOTLIGHT_OUTER_MIN_DEG,
            SPOTLIGHT_OUTER_MAX_DEG,
        ),
    );
    let audio_row = slider_row(
        "dev_audio_radius_label",
        ID_AUDIO_RADIUS_SLIDER,
        &format!("Audio Radius: {:.1} m", state.audio_outer_radius),
        normalize(state.audio_outer_radius, AUDIO_RADIUS_MIN, AUDIO_RADIUS_MAX),
    );

    let mut save_btn = UiNode::new(ID_SAVE_OVERRIDES)
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(28.0),
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.11, 0.44, 0.36, 0.96]),
            border_color: Some([0.28, 0.84, 0.70, 1.0]),
            border_width: 1.0,
            radius: 5.0,
            opacity: 1.0,
        })
        .with_widget(Widget::Button("Save .overrides.ron".to_owned()));
    save_btn.font_size = 12.0;

    let status_text = if state.status_message.trim().is_empty() {
        "F1/~ Toggle | Tab Cursor".to_owned()
    } else {
        truncate_ascii_safe(&state.status_message, 160)
    };
    let mut status_lbl = UiNode::new("dev_status")
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(18.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label(status_text));
    status_lbl.font_size = 10.5;

    let inspector = UiNode::new("dev_inspector")
        .with_layout(LayoutStyle {
            direction: Direction::Column,
            width: Dim::Px(268.0),
            padding: Edges::all(10.0),
            gap: [0.0, 6.0],
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.04, 0.055, 0.085, 0.88]),
            border_color: Some([0.22, 0.36, 0.48, 0.90]),
            border_width: 1.0,
            radius: 6.0,
            opacity: 1.0,
        })
        .with_children(vec![
            inspector_title,
            selected_lbl,
            fog_row,
            exposure_row,
            spot_row,
            audio_row,
            save_btn,
            status_lbl,
        ]);

    let body_row = UiNode::new("dev_body_row")
        .with_layout(LayoutStyle {
            direction: Direction::Row,
            width: Dim::Percent(100.0),
            flex_grow: 1.0,
            justify: Justify::End,
            align: Align::Start,
            ..LayoutStyle::default()
        })
        .with_children(vec![inspector]);

    let root = UiNode::new("dev_overlay_root")
        .with_layout(LayoutStyle {
            direction: Direction::Column,
            width: Dim::Percent(100.0),
            height: Dim::Percent(100.0),
            padding: Edges::all(10.0),
            gap: [0.0, 6.0],
            align: Align::Start,
            ..LayoutStyle::default()
        })
        .with_hidden(!state.visible)
        .with_children(vec![topbar, wireframe_bar, body_row]);

    UiTree::new(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayoutEngine, UiState};

    #[test]
    fn dev_overlay_tree_validates_and_solves_at_960x600_and_1920x1080() {
        let state = DevOverlayState {
            freecam: true,
            active_timeline_idx: 1,
            spawn_names: vec!["barn_door".into(), "attic_hatch".into()],
            active_spawn_idx: 0,
            wireframes: WireframeToggles::all_enabled(),
            fog_density: 0.045,
            exposure: 1.25,
            spotlight_outer_deg: 28.0,
            audio_outer_radius: 16.0,
            selected_entity_label: "ColdLamp (#7)".into(),
            telemetry: DevOverlayTelemetry {
                fps: 120.0,
                low_1pct_fps: 112.4,
                frame_ms: 8.33,
            },
            status_message: "Saved overrides".into(),
            visible: true,
        };
        let tree = build_dev_overlay_tree(&state);
        tree.validate().unwrap();

        let ui_state = UiState::default();
        let mut engine = LayoutEngine::new();
        for (w, h) in [(960, 600), (1920, 1080)] {
            engine
                .solve_with_state(&tree, w, h, 1.0, &ui_state)
                .unwrap();
            assert_ne!(engine.instances(), []);
            let topbar = engine.find("dev_topbar").unwrap();
            assert!(topbar.bounds.width > 0.0 && topbar.bounds.height > 0.0);
            let inspector = engine.find("dev_inspector").unwrap();
            assert!(
                inspector.bounds.x + inspector.bounds.width
                    <= f32::from(u16::try_from(w).unwrap()) + 1.0,
                "inspector overflows width {w}: {:?}",
                inspector.bounds
            );
            assert!(
                inspector.bounds.y + inspector.bounds.height
                    <= f32::from(u16::try_from(h).unwrap()) + 1.0,
                "inspector overflows height {h}: {:?}",
                inspector.bounds
            );
        }

        // Empty spawn list falls back cleanly without breaking Menu validation.
        let empty_spawns = DevOverlayState {
            spawn_names: Vec::new(),
            ..DevOverlayState::default()
        };
        build_dev_overlay_tree(&empty_spawns).validate().unwrap();
    }

    #[test]
    fn decode_action_handles_every_dev_overlay_control() {
        assert_eq!(
            decode_action(UiAction::Click(ID_FREECAM)),
            Some(DevOverlayAction::ToggleFreecam)
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_DROP_PLAYER)),
            Some(DevOverlayAction::DropPlayerHere)
        );
        assert_eq!(
            decode_action(UiAction::Selected(ID_SPAWN_MENU, 2)),
            Some(DevOverlayAction::SelectSpawn(2))
        );
        assert_eq!(
            decode_action(UiAction::Selected(ID_TIMELINE_MENU, 3)),
            Some(DevOverlayAction::SelectTimeline(3))
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_WIRE_TRIGGERS)),
            Some(DevOverlayAction::ToggleTriggers)
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_WIRE_COLLIDERS)),
            Some(DevOverlayAction::ToggleColliders)
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_WIRE_NAVMESH)),
            Some(DevOverlayAction::ToggleNavMesh)
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_WIRE_AUDIO)),
            Some(DevOverlayAction::ToggleAudio)
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_WIRE_LIGHTS)),
            Some(DevOverlayAction::ToggleLights)
        );
        assert_eq!(
            decode_action(UiAction::Click(ID_SAVE_OVERRIDES)),
            Some(DevOverlayAction::SaveOverrides)
        );

        let Some(DevOverlayAction::SetFogDensity(fog)) =
            decode_action(UiAction::Changed(ID_FOG_SLIDER, 0.5))
        else {
            panic!("expected SetFogDensity");
        };
        assert!((fog - 0.10).abs() < 1e-5);

        let Some(DevOverlayAction::SetExposure(exp)) =
            decode_action(UiAction::Changed(ID_EXPOSURE_SLIDER, 1.0))
        else {
            panic!("expected SetExposure");
        };
        assert!((exp - EXPOSURE_MAX).abs() < 1e-5);

        let Some(DevOverlayAction::SetSpotlightOuter(deg)) =
            decode_action(UiAction::Changed(ID_SPOTLIGHT_SLIDER, 0.0))
        else {
            panic!("expected SetSpotlightOuter");
        };
        assert!((deg - SPOTLIGHT_OUTER_MIN_DEG).abs() < 1e-5);

        let Some(DevOverlayAction::SetAudioRadius(rad)) =
            decode_action(UiAction::Changed(ID_AUDIO_RADIUS_SLIDER, 0.5))
        else {
            panic!("expected SetAudioRadius");
        };
        assert!((rad - 21.0).abs() < 1e-5);

        assert_eq!(decode_action(UiAction::Click("unrelated_widget")), None);
    }
}
