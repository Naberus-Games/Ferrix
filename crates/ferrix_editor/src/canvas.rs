//! Headless-testable Figma-style UI canvas state: snap-to-grid move/resize,
//! constraint-based sizing, margin anchors, undo/redo, and RON/JSON sync.
use ferrix_ui::{
    Align, Dim, Direction, Edges, Justify, LayoutEngine, LayoutStyle, PaintStyle, Position, Rect,
    UiNode, UiTree, Widget,
};
use glam::Vec2;
use std::{fs, path::Path};

pub const GRID_STEP: f32 = 8.0;
pub const MIN_NODE_SIZE: f32 = 16.0;
pub const ARTBOARD_W: f32 = 640.0;
pub const ARTBOARD_H: f32 = 360.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorH {
    Left,
    Right,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorV {
    Top,
    Bottom,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeAxis {
    Width,
    Height,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Body,
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl Handle {
    pub const CORNERS_AND_EDGES: [Self; 8] = [
        Self::NW,
        Self::N,
        Self::NE,
        Self::E,
        Self::SE,
        Self::S,
        Self::SW,
        Self::W,
    ];

    pub fn pos(self, r: Rect) -> Vec2 {
        match self {
            Self::Body => Vec2::new(r.x + r.width * 0.5, r.y + r.height * 0.5),
            Self::NW => Vec2::new(r.x, r.y),
            Self::N => Vec2::new(r.x + r.width * 0.5, r.y),
            Self::NE => Vec2::new(r.x + r.width, r.y),
            Self::E => Vec2::new(r.x + r.width, r.y + r.height * 0.5),
            Self::SE => Vec2::new(r.x + r.width, r.y + r.height),
            Self::S => Vec2::new(r.x + r.width * 0.5, r.y + r.height),
            Self::SW => Vec2::new(r.x, r.y + r.height),
            Self::W => Vec2::new(r.x, r.y + r.height * 0.5),
        }
    }
}

#[derive(Clone, Debug)]
struct DragSession {
    node_id: String,
    handle: Handle,
    start_mouse: Vec2,
    start_rect: Rect,
    parent_rect: Rect,
    before_tree: UiTree,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Id,
    Content,
    Size,
}

/// Interactive component variant state in the UI Canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum CanvasVariant {
    #[default]
    Default,
    Hover,
    Active,
    Disabled,
}

impl CanvasVariant {
    pub const ALL: [Self; 4] = [Self::Default, Self::Hover, Self::Active, Self::Disabled];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Hover => "Hover",
            Self::Active => "Active",
            Self::Disabled => "Disabled",
        }
    }
}

/// Transition interpolation curve between UI component variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TransitionCurve {
    Linear,
    #[default]
    EaseOut,
    Spring,
}

impl TransitionCurve {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Linear => Self::EaseOut,
            Self::EaseOut => Self::Spring,
            Self::Spring => Self::Linear,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::EaseOut => "EaseOut",
            Self::Spring => "Spring",
        }
    }

    /// Evaluate transition curve at normalized progress `t` in `[0, 1]`.
    #[must_use]
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::EaseOut => 1.0 - (1.0 - t) * (1.0 - t),
            Self::Spring => {
                let s = 1.0 - (-6.0 * t).exp() * (std::f32::consts::TAU * t).cos();
                s.clamp(0.0, 1.15)
            }
        }
    }
}

/// Per-variant visual property override for a UI component node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VariantOverride {
    pub opacity: f32,
    pub radius: f32,
}

pub struct Canvas {
    pub draft: Option<(Field, String)>,
    pub tree: UiTree,
    pub engine: LayoutEngine,
    pub selected: Option<String>,
    pub snap_grid: bool,
    pub grid_step: f32,
    pub artboard: Vec2,
    pub pan: Vec2,
    pub zoom: f32,
    pub active_variant: CanvasVariant,
    pub transition_curve: TransitionCurve,
    pub transition_ms: u32,
    pub variants: std::collections::BTreeMap<(String, CanvasVariant), VariantOverride>,
    pub notice: String,
    drag: Option<DragSession>,
    undo: Vec<UiTree>,
    redo: Vec<UiTree>,
    next_id: u32,
}

impl Default for Canvas {
    fn default() -> Self {
        let mut canvas = Self {
            draft: None,
            tree: default_hud_tree(),
            engine: LayoutEngine::new(),
            selected: Some("vitals_card".into()),
            snap_grid: true,
            grid_step: GRID_STEP,
            artboard: Vec2::new(ARTBOARD_W, ARTBOARD_H),
            pan: Vec2::ZERO,
            zoom: 1.0,
            active_variant: CanvasVariant::Default,
            transition_curve: TransitionCurve::EaseOut,
            transition_ms: 180,
            variants: std::collections::BTreeMap::new(),
            notice: String::new(),
            drag: None,
            undo: Vec::new(),
            redo: Vec::new(),
            next_id: 1,
        };
        canvas.solve();
        canvas
    }
}

impl Canvas {
    /// Load `.ferrix/hud.ron` or `.ferrix/hud.json` if present, else default template.
    pub fn load_startup(root: &Path) -> Self {
        let mut canvas = Self::default();
        let ron_path = root.join("hud.ron");
        let json_path = root.join("hud.json");
        if let Ok(src) = fs::read_to_string(&ron_path) {
            if let Ok(tree) = parse_tree(&src, false) {
                canvas.tree = tree;
                canvas.selected = first_child_id(&canvas.tree);
                canvas.solve();
            }
        } else if let Ok(src) = fs::read_to_string(&json_path) {
            if let Ok(tree) = parse_tree(&src, true) {
                canvas.tree = tree;
                canvas.selected = first_child_id(&canvas.tree);
                canvas.solve();
            }
        }
        canvas
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan.x = (self.pan.x + dx).clamp(-1200.0, 1200.0);
        self.pan.y = (self.pan.y + dy).clamp(-1200.0, 1200.0);
    }

    pub fn zoom_by(&mut self, delta_y: f32) {
        self.zoom = (self.zoom * (delta_y * 0.004).exp()).clamp(0.4, 2.5);
    }

    pub fn reset_view(&mut self) {
        self.pan = Vec2::ZERO;
        self.zoom = 1.0;
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn solve(&mut self) {
        let w = self.artboard.x.round().max(64.0) as u32;
        let h = self.artboard.y.round().max(64.0) as u32;
        let _ = self.engine.solve(&self.tree, w, h, 1.0);
    }

    #[cfg(test)]
    pub fn set_artboard(&mut self, width: f32, height: f32) {
        let next = Vec2::new(width.max(120.0), height.max(120.0));
        if (self.artboard - next).length_squared() > 0.25 {
            self.artboard = next;
            self.solve();
        }
    }

    pub fn selected_node(&self) -> Option<&UiNode> {
        let id = self.selected.as_deref()?;
        find_node(&self.tree.root, id)
    }

    pub fn selected_rect(&self) -> Option<Rect> {
        let id = self.selected.as_deref()?;
        self.engine.find(id).map(|n| n.bounds)
    }

    pub fn parent_rect_of(&self, id: &str) -> Rect {
        let parent_id = find_parent_id(&self.tree.root, id).unwrap_or(self.tree.root.id.as_str());
        self.engine.find(parent_id).map_or(
            Rect {
                x: 0.0,
                y: 0.0,
                width: self.artboard.x,
                height: self.artboard.y,
            },
            |n| n.bounds,
        )
    }

    pub fn hit_handle(&self, artboard_pt: Vec2) -> Option<(String, Handle)> {
        if let Some(id) = &self.selected
            && let Some(solved) = self.engine.find(id)
        {
            for handle in Handle::CORNERS_AND_EDGES {
                if handle.pos(solved.bounds).distance(artboard_pt) <= 8.0 {
                    return Some((id.clone(), handle));
                }
            }
        }
        let hit = self.engine.hit_test(artboard_pt.x, artboard_pt.y)?;
        if hit == self.tree.root.id {
            None
        } else {
            Some((hit.to_owned(), Handle::Body))
        }
    }

    pub fn press(&mut self, artboard_pt: Vec2) -> bool {
        self.draft = None;
        if let Some((id, handle)) = self.hit_handle(artboard_pt) {
            self.selected = Some(id.clone());
            if let Some(solved) = self.engine.find(&id) {
                let parent_rect = self.parent_rect_of(&id);
                self.drag = Some(DragSession {
                    node_id: id,
                    handle,
                    start_mouse: artboard_pt,
                    start_rect: solved.bounds,
                    parent_rect,
                    before_tree: self.tree.clone(),
                });
            }
            return true;
        }
        let had = self.selected.take().is_some();
        self.drag = None;
        had
    }

    pub fn drag_move(&mut self, artboard_pt: Vec2, invert_snap: bool) -> bool {
        let Some(session) = self.drag.clone() else {
            return false;
        };
        let snap = self.snap_grid ^ invert_snap;
        let step = self.grid_step.max(1.0);
        let q = |v: f32| if snap { (v / step).round() * step } else { v };

        let delta = artboard_pt - session.start_mouse;
        let mut r = session.start_rect;
        match session.handle {
            Handle::Body => {
                r.x = q(r.x + delta.x);
                r.y = q(r.y + delta.y);
            }
            handle => {
                let (mut left, mut top) = (r.x, r.y);
                let (mut right, mut bottom) = (r.x + r.width, r.y + r.height);
                if matches!(handle, Handle::W | Handle::NW | Handle::SW) {
                    left = q(left + delta.x).min(right - MIN_NODE_SIZE);
                }
                if matches!(handle, Handle::E | Handle::NE | Handle::SE) {
                    right = q(right + delta.x).max(left + MIN_NODE_SIZE);
                }
                if matches!(handle, Handle::N | Handle::NW | Handle::NE) {
                    top = q(top + delta.y).min(bottom - MIN_NODE_SIZE);
                }
                if matches!(handle, Handle::S | Handle::SW | Handle::SE) {
                    bottom = q(bottom + delta.y).max(top + MIN_NODE_SIZE);
                }
                r = Rect {
                    x: left,
                    y: top,
                    width: (right - left).max(MIN_NODE_SIZE),
                    height: (bottom - top).max(MIN_NODE_SIZE),
                };
            }
        }

        if let Some(node) = find_node_mut(&mut self.tree.root, &session.node_id) {
            apply_rect_preserving_anchors(node, r, session.parent_rect);
            self.solve();
            self.notice = format!(
                "{}  {:.0},{:.0}  {:.0}×{:.0}{}",
                session.node_id,
                r.x - session.parent_rect.x,
                r.y - session.parent_rect.y,
                r.width,
                r.height,
                if snap { " [snap]" } else { "" }
            );
            return true;
        }
        false
    }

    pub fn release(&mut self) -> bool {
        let Some(session) = self.drag.take() else {
            return false;
        };
        if self.tree != session.before_tree {
            self.undo.push(session.before_tree);
            self.redo.clear();
            self.notice = "UI Modified".into();
            return true;
        }
        false
    }

    pub fn cancel_drag(&mut self) -> bool {
        let Some(session) = self.drag.take() else {
            return false;
        };
        self.tree = session.before_tree;
        self.solve();
        self.notice.clear();
        true
    }

    pub fn anchor_h(&self, id: &str) -> AnchorH {
        find_node(&self.tree.root, id).map_or(AnchorH::Left, |n| {
            match (
                n.layout.inset.left.is_some(),
                n.layout.inset.right.is_some(),
            ) {
                (true, true) => AnchorH::Stretch,
                (false, true) => AnchorH::Right,
                _ => AnchorH::Left,
            }
        })
    }

    pub fn anchor_v(&self, id: &str) -> AnchorV {
        find_node(&self.tree.root, id).map_or(AnchorV::Top, |n| {
            match (
                n.layout.inset.top.is_some(),
                n.layout.inset.bottom.is_some(),
            ) {
                (true, true) => AnchorV::Stretch,
                (false, true) => AnchorV::Bottom,
                _ => AnchorV::Top,
            }
        })
    }

    pub fn set_anchor_h(&mut self, anchor: AnchorH) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let Some(rect) = self.engine.find(&id).map(|n| n.bounds) else {
            return false;
        };
        let parent = self.parent_rect_of(&id);
        let before = self.tree.clone();
        let Some(node) = find_node_mut(&mut self.tree.root, &id) else {
            return false;
        };
        node.layout.position = Position::Absolute;
        let rel_left = (rect.x - parent.x).round();
        let rel_right = ((parent.x + parent.width) - (rect.x + rect.width)).round();
        match anchor {
            AnchorH::Left => {
                node.layout.inset.left = Some(rel_left);
                node.layout.inset.right = None;
                if matches!(node.layout.width, Dim::Auto) {
                    node.layout.width = Dim::Px(rect.width.round());
                }
            }
            AnchorH::Right => {
                node.layout.inset.left = None;
                node.layout.inset.right = Some(rel_right);
                if matches!(node.layout.width, Dim::Auto) {
                    node.layout.width = Dim::Px(rect.width.round());
                }
            }
            AnchorH::Stretch => {
                node.layout.inset.left = Some(rel_left);
                node.layout.inset.right = Some(rel_right);
                node.layout.width = Dim::Auto;
            }
        }
        self.commit_change(before, "Updated horizontal anchor")
    }

    pub fn set_anchor_v(&mut self, anchor: AnchorV) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let Some(rect) = self.engine.find(&id).map(|n| n.bounds) else {
            return false;
        };
        let parent = self.parent_rect_of(&id);
        let before = self.tree.clone();
        let Some(node) = find_node_mut(&mut self.tree.root, &id) else {
            return false;
        };
        node.layout.position = Position::Absolute;
        let rel_top = (rect.y - parent.y).round();
        let rel_bottom = ((parent.y + parent.height) - (rect.y + rect.height)).round();
        match anchor {
            AnchorV::Top => {
                node.layout.inset.top = Some(rel_top);
                node.layout.inset.bottom = None;
                if matches!(node.layout.height, Dim::Auto) {
                    node.layout.height = Dim::Px(rect.height.round());
                }
            }
            AnchorV::Bottom => {
                node.layout.inset.top = None;
                node.layout.inset.bottom = Some(rel_bottom);
                if matches!(node.layout.height, Dim::Auto) {
                    node.layout.height = Dim::Px(rect.height.round());
                }
            }
            AnchorV::Stretch => {
                node.layout.inset.top = Some(rel_top);
                node.layout.inset.bottom = Some(rel_bottom);
                node.layout.height = Dim::Auto;
            }
        }
        self.commit_change(before, "Updated vertical anchor")
    }

    pub fn toggle_percent_size(&mut self, axis: SizeAxis) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let Some(rect) = self.engine.find(&id).map(|n| n.bounds) else {
            return false;
        };
        let parent = self.parent_rect_of(&id);
        let before = self.tree.clone();
        let Some(node) = find_node_mut(&mut self.tree.root, &id) else {
            return false;
        };
        match axis {
            SizeAxis::Width => {
                node.layout.width = if matches!(node.layout.width, Dim::Percent(_)) {
                    Dim::Px(rect.width.round())
                } else {
                    let pct = ((rect.width / parent.width.max(1.0)) * 100.0).clamp(1.0, 100.0);
                    Dim::Percent((pct * 10.0).round() / 10.0)
                };
                if node.layout.inset.left.is_some() && node.layout.inset.right.is_some() {
                    node.layout.inset.right = None;
                }
            }
            SizeAxis::Height => {
                node.layout.height = if matches!(node.layout.height, Dim::Percent(_)) {
                    Dim::Px(rect.height.round())
                } else {
                    let pct = ((rect.height / parent.height.max(1.0)) * 100.0).clamp(1.0, 100.0);
                    Dim::Percent((pct * 10.0).round() / 10.0)
                };
                if node.layout.inset.top.is_some() && node.layout.inset.bottom.is_some() {
                    node.layout.inset.bottom = None;
                }
            }
        }
        self.commit_change(before, "Updated sizing constraint")
    }

    pub fn adjust_radius(&mut self, delta: f32) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let before = self.tree.clone();
        let Some(node) = find_node_mut(&mut self.tree.root, &id) else {
            return false;
        };
        node.style.radius = (node.style.radius + delta).clamp(0.0, 64.0);
        self.commit_change(before, "Updated corner radius")
    }

    pub fn toggle_clip(&mut self) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let before = self.tree.clone();
        let Some(node) = find_node_mut(&mut self.tree.root, &id) else {
            return false;
        };
        node.layout.clip = !node.layout.clip;
        self.commit_change(before, "Toggled clipping")
    }

    pub fn field_text(node: &UiNode, field: Field) -> String {
        match field {
            Field::Id => node.id.clone(),
            Field::Size => node.font_size.to_string(),
            Field::Content => match &node.widget {
                Widget::Panel => String::new(),
                Widget::Button(s) | Widget::Label(s) => s.clone(),
                Widget::Menu(options) => options.join(" | "),
                Widget::Slider(value) => value.to_string(),
            },
        }
    }

    pub fn finish_field(&mut self) -> bool {
        let Some((field, input)) = self.draft.take() else {
            return false;
        };
        let Some(id) = &self.selected else {
            return false;
        };
        let before = self.tree.clone();
        let Some(node) = find_node_mut(&mut self.tree.root, id) else {
            return false;
        };
        match field {
            Field::Id => node.id = input.trim().into(),
            Field::Size => node.font_size = input.parse().unwrap_or(f32::NAN),
            Field::Content => match &mut node.widget {
                Widget::Panel => return false,
                Widget::Button(s) | Widget::Label(s) => s.clone_from(&input),
                Widget::Menu(options) => {
                    *options = input.split('|').map(|s| s.trim().to_owned()).collect();
                }
                Widget::Slider(value) => *value = input.parse().unwrap_or(f32::NAN),
            },
        }
        let new_id = node.id.clone();
        if let Err(e) = self.tree.validate() {
            self.tree = before;
            self.notice = e.to_string();
            self.draft = Some((field, input));
            return false;
        }
        self.selected = Some(new_id);
        self.commit_change(before, "Updated widget")
    }

    pub fn add_panel(&mut self) -> bool {
        self.add_widget(Widget::Panel)
    }
    pub fn add_widget(&mut self, widget: Widget) -> bool {
        self.draft = None;
        let prefix = match widget {
            Widget::Panel => "panel",
            Widget::Label(_) => "label",
            Widget::Button(_) => "button",
            Widget::Menu(_) => "menu",
            Widget::Slider(_) => "slider",
        };
        let before = self.tree.clone();
        let mut id = format!("{prefix}_{}", self.next_id);
        while find_node(&self.tree.root, &id).is_some() {
            self.next_id += 1;
            id = format!("{prefix}_{}", self.next_id);
        }
        self.next_id += 1;
        let offset = 24.0 + f32::from((self.next_id % 6) as u8) * 16.0;
        let mut panel = UiNode::new(id.clone())
            .with_layout(LayoutStyle {
                position: Position::Absolute,
                width: Dim::Px(144.0),
                height: Dim::Px(48.0),
                inset: Edges {
                    left: Some(offset),
                    top: Some(offset),
                    right: None,
                    bottom: None,
                },
                ..LayoutStyle::default()
            })
            .with_style(PaintStyle {
                fill: Some([0.11, 0.14, 0.20, 0.90]),
                border_color: Some([0.42, 0.87, 0.80, 0.95]),
                border_width: 1.5,
                radius: 8.0,
                opacity: 1.0,
            });
        if matches!(widget, Widget::Label(_)) {
            panel.style = PaintStyle::default();
        }
        panel.widget = widget;
        self.tree.root.children.push(panel);
        if !self.commit_change(before, "Added UI node") {
            return false;
        }
        self.selected = Some(id);
        true
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        if id == self.tree.root.id {
            return false;
        }
        let before = self.tree.clone();
        if remove_node(&mut self.tree.root, &id) {
            self.selected = None;
            return self.commit_change(before, "Deleted node");
        }
        false
    }

    pub fn history(&mut self, redo: bool) -> bool {
        self.cancel_drag();
        let next = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        let Some(tree) = next else {
            return false;
        };
        let prev = std::mem::replace(&mut self.tree, tree);
        if redo {
            self.undo.push(prev);
        } else {
            self.redo.push(prev);
        }
        if let Some(sel) = &self.selected
            && find_node(&self.tree.root, sel).is_none()
        {
            self.selected = None;
        }
        self.solve();
        self.notice = if redo { "UI Redone" } else { "UI Undone" }.into();
        true
    }

    /// Switch the active UI component variant and apply any stored override for the selected node.
    pub fn set_variant(&mut self, variant: CanvasVariant) -> bool {
        if self.active_variant == variant {
            return false;
        }
        if let Some(sel) = self.selected.clone()
            && let Some(node) = find_node(&self.tree.root, &sel)
        {
            self.variants.insert(
                (sel.clone(), self.active_variant),
                VariantOverride {
                    opacity: node.style.opacity,
                    radius: node.style.radius,
                },
            );
            let before = self.tree.clone();
            if let Some(ov) = self.variants.get(&(sel.clone(), variant)).copied()
                && let Some(target) = find_node_mut(&mut self.tree.root, &sel)
            {
                target.style.opacity = ov.opacity;
                target.style.radius = ov.radius;
                self.active_variant = variant;
                return self.commit_change(before, &format!("Variant: {}", variant.label()));
            }
        }
        self.active_variant = variant;
        self.notice = format!("Variant: {}", variant.label());
        true
    }

    /// Cycle the component transition state machine curve (`Linear` -> `EaseOut` -> `Spring`).
    pub fn cycle_transition_curve(&mut self) {
        self.transition_curve = self.transition_curve.next();
        self.notice = format!(
            "Transition: {} ({}ms, mid={:.2})",
            self.transition_curve.label(),
            self.transition_ms,
            self.transition_curve.sample(0.5)
        );
    }

    pub fn apply_external(&mut self, tree: UiTree) {
        if self.tree == tree {
            return;
        }
        self.drag = None;
        self.draft = None;
        self.tree = tree;
        if let Some(sel) = &self.selected
            && find_node(&self.tree.root, sel).is_none()
        {
            self.selected = first_child_id(&self.tree);
        }
        self.solve();
        self.notice = "Synced HUD from disk".into();
    }

    /// Atomically write both `.ferrix/hud.ron` and `.ferrix/hud.json`.
    /// # Errors
    /// Returns an error if validation, serialization, or file I/O fails.
    pub fn save_sync(&mut self, root: &Path) -> Result<(), String> {
        ferrix_scene::save_hud(root, &self.tree).map_err(|e| e.to_string())?;
        self.notice = "Synced .ferrix/hud.ron + hud.json".into();
        Ok(())
    }

    fn commit_change(&mut self, before: UiTree, message: &str) -> bool {
        if self.tree == before {
            return false;
        }
        if self.tree.validate().is_err() {
            self.tree = before;
            return false;
        }
        self.undo.push(before);
        self.redo.clear();
        self.solve();
        self.notice = message.into();
        true
    }
}

pub fn parse_tree(source: &str, is_json: bool) -> Result<UiTree, String> {
    let tree: UiTree = if is_json {
        serde_json::from_str(source).map_err(|e| e.to_string())?
    } else {
        UiTree::from_ron(source).map_err(|e| e.to_string())?
    };
    tree.validate().map_err(|e| e.to_string())?;
    Ok(tree)
}

fn apply_rect_preserving_anchors(node: &mut UiNode, r: Rect, parent: Rect) {
    node.layout.position = Position::Absolute;
    let rel_left = (r.x - parent.x).round();
    let rel_top = (r.y - parent.y).round();
    let rel_right = ((parent.x + parent.width) - (r.x + r.width)).round();
    let rel_bottom = ((parent.y + parent.height) - (r.y + r.height)).round();

    let h_left = node.layout.inset.left.is_some();
    let h_right = node.layout.inset.right.is_some();
    match (h_left, h_right) {
        (true, true) => {
            node.layout.inset.left = Some(rel_left);
            node.layout.inset.right = Some(rel_right);
            node.layout.width = Dim::Auto;
        }
        (false, true) => {
            node.layout.inset.right = Some(rel_right);
            node.layout.width = to_dim(node.layout.width, r.width, parent.width);
        }
        _ => {
            node.layout.inset.left = Some(rel_left);
            node.layout.width = to_dim(node.layout.width, r.width, parent.width);
        }
    }

    let v_top = node.layout.inset.top.is_some();
    let v_bottom = node.layout.inset.bottom.is_some();
    match (v_top, v_bottom) {
        (true, true) => {
            node.layout.inset.top = Some(rel_top);
            node.layout.inset.bottom = Some(rel_bottom);
            node.layout.height = Dim::Auto;
        }
        (false, true) => {
            node.layout.inset.bottom = Some(rel_bottom);
            node.layout.height = to_dim(node.layout.height, r.height, parent.height);
        }
        _ => {
            node.layout.inset.top = Some(rel_top);
            node.layout.height = to_dim(node.layout.height, r.height, parent.height);
        }
    }
}

fn to_dim(existing: Dim, px: f32, parent_px: f32) -> Dim {
    match existing {
        Dim::Percent(_) => {
            let pct = ((px / parent_px.max(1.0)) * 100.0).clamp(1.0, 100.0);
            Dim::Percent((pct * 10.0).round() / 10.0)
        }
        _ => Dim::Px(px.round()),
    }
}

fn first_child_id(tree: &UiTree) -> Option<String> {
    tree.root.children.first().map(|c| c.id.clone())
}

fn find_node<'a>(root: &'a UiNode, id: &str) -> Option<&'a UiNode> {
    if root.id == id {
        return Some(root);
    }
    root.children.iter().find_map(|c| find_node(c, id))
}

fn find_node_mut<'a>(root: &'a mut UiNode, id: &str) -> Option<&'a mut UiNode> {
    if root.id == id {
        return Some(root);
    }
    root.children.iter_mut().find_map(|c| find_node_mut(c, id))
}

fn find_parent_id<'a>(root: &'a UiNode, id: &str) -> Option<&'a str> {
    for c in &root.children {
        if c.id == id {
            return Some(root.id.as_str());
        }
        if let Some(found) = find_parent_id(c, id) {
            return Some(found);
        }
    }
    None
}

fn remove_node(root: &mut UiNode, id: &str) -> bool {
    if let Some(pos) = root.children.iter().position(|c| c.id == id) {
        root.children.remove(pos);
        return true;
    }
    root.children.iter_mut().any(|c| remove_node(c, id))
}

pub fn default_hud_tree() -> UiTree {
    UiTree::new(
        UiNode::new("hud_root")
            .with_layout(LayoutStyle {
                direction: Direction::Column,
                width: Dim::Percent(100.0),
                height: Dim::Percent(100.0),
                ..LayoutStyle::default()
            })
            .with_children(vec![
                UiNode::new("top_banner")
                    .with_layout(LayoutStyle {
                        position: Position::Absolute,
                        height: Dim::Px(32.0),
                        inset: Edges {
                            left: Some(24.0),
                            top: Some(16.0),
                            right: Some(24.0),
                            bottom: None,
                        },
                        padding: Edges::xy(12.0, 6.0),
                        align: Align::Center,
                        justify: Justify::SpaceBetween,
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.08, 0.10, 0.14, 0.88]),
                        border_color: Some([0.32, 0.37, 0.45, 0.95]),
                        border_width: 1.0,
                        radius: 6.0,
                        opacity: 1.0,
                    }),
                UiNode::new("vitals_card")
                    .with_layout(LayoutStyle {
                        position: Position::Absolute,
                        width: Dim::Px(200.0),
                        height: Dim::Px(64.0),
                        inset: Edges {
                            left: Some(24.0),
                            top: None,
                            right: None,
                            bottom: Some(24.0),
                        },
                        padding: Edges::xy(12.0, 10.0),
                        gap: [0.0, 8.0],
                        direction: Direction::Column,
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.07, 0.09, 0.13, 0.88]),
                        border_color: Some([0.42, 0.87, 0.80, 0.95]),
                        border_width: 1.5,
                        radius: 8.0,
                        opacity: 1.0,
                    }),
                UiNode::new("status_pill")
                    .with_layout(LayoutStyle {
                        position: Position::Absolute,
                        width: Dim::Px(112.0),
                        height: Dim::Px(32.0),
                        inset: Edges {
                            left: None,
                            top: None,
                            right: Some(24.0),
                            bottom: Some(24.0),
                        },
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.07, 0.09, 0.13, 0.88]),
                        border_color: Some([0.32, 0.37, 0.45, 0.95]),
                        border_width: 1.0,
                        radius: 16.0,
                        opacity: 1.0,
                    }),
            ]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_to_grid_move_and_resize_preserve_undo_history() {
        let mut canvas = Canvas::default();
        let start = canvas.engine.find("vitals_card").unwrap().bounds;
        assert!(canvas.press(Vec2::new(start.x + 20.0, start.y + 20.0)));
        assert!(canvas.drag_move(Vec2::new(start.x + 33.0, start.y + 20.0), false));
        assert!(canvas.release());

        let moved = canvas.engine.find("vitals_card").unwrap().bounds;
        // 13px delta snaps to +16px on the 8px grid.
        assert_eq!(moved.x, start.x + 16.0);
        assert_eq!(moved.y, start.y);

        // Resize East handle by +22px -> snaps to +24px.
        let east = Handle::E.pos(moved);
        assert!(canvas.press(east));
        assert!(canvas.drag_move(east + Vec2::new(22.0, 0.0), false));
        assert!(canvas.release());
        let resized = canvas.engine.find("vitals_card").unwrap().bounds;
        assert_eq!(resized.width, moved.width + 24.0);

        // Undo reverts resize, then move.
        assert!(canvas.history(false));
        assert_eq!(canvas.engine.find("vitals_card").unwrap().bounds, moved);
        assert!(canvas.history(false));
        assert_eq!(canvas.engine.find("vitals_card").unwrap().bounds, start);
        assert!(canvas.history(true));
        assert_eq!(canvas.engine.find("vitals_card").unwrap().bounds, moved);
    }

    #[test]
    fn margin_anchors_and_percent_constraints_track_artboard_resize() {
        let mut canvas = Canvas {
            selected: Some("status_pill".into()),
            ..Canvas::default()
        };
        // status_pill is right-anchored (24px from right edge).
        assert_eq!(canvas.anchor_h("status_pill"), AnchorH::Right);
        assert_eq!(canvas.anchor_v("status_pill"), AnchorV::Bottom);

        // Switching to Stretch preserves visual position at 640x360 and stretches on resize.
        let before = canvas.selected_rect().unwrap();
        assert!(canvas.set_anchor_h(AnchorH::Stretch));
        assert_eq!(canvas.selected_rect().unwrap(), before);
        canvas.set_artboard(840.0, 360.0);
        let stretched = canvas.selected_rect().unwrap();
        assert_eq!(stretched.width, before.width + 200.0);

        // Toggle percent width on vitals_card and verify proportional scaling.
        canvas.selected = Some("vitals_card".into());
        assert!(canvas.toggle_percent_size(SizeAxis::Width));
        let pct_before = canvas.selected_rect().unwrap().width;
        canvas.set_artboard(1680.0, 360.0);
        let pct_after = canvas.selected_rect().unwrap().width;
        assert!((pct_after - pct_before * 2.0).abs() <= 2.0);
    }

    #[test]
    fn ron_and_json_sync_roundtrip_and_reject_invalid() {
        let mut canvas = Canvas::default();
        assert!(canvas.add_panel());
        let dir = std::env::temp_dir().join(format!("ferrix_canvas_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        canvas.save_sync(&dir).unwrap();

        let ron_src = fs::read_to_string(dir.join("hud.ron")).unwrap();
        let json_src = fs::read_to_string(dir.join("hud.json")).unwrap();
        assert_eq!(parse_tree(&ron_src, false).unwrap(), canvas.tree);
        assert_eq!(parse_tree(&json_src, true).unwrap(), canvas.tree);
        assert!(parse_tree("{not valid", true).is_err());
        assert!(parse_tree("(version: 1, root: (id: \"\"))", false).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn canvas_pan_zoom_and_camera_fly_mode_behave_smoothly() {
        let mut canvas = Canvas::default();
        canvas.pan_by(40.0, -25.0);
        canvas.zoom_by(100.0);
        assert_eq!(canvas.pan, Vec2::new(40.0, -25.0));
        assert!(canvas.zoom > 1.0 && canvas.zoom <= 2.5);
        canvas.reset_view();
        assert_eq!(canvas.pan, Vec2::ZERO);
        assert_eq!(canvas.zoom, 1.0);

        let mut cam = crate::viewport::Camera::default();
        let eye_before = cam.eye();
        cam.fly_look(0.4, -0.2);
        // Fly look rotates in place around eye.
        assert!(cam.eye().distance(eye_before) < 1e-4);
        cam.fly_move(1.0, 0.0, 0.0, 2.0);
        assert!(cam.eye().distance(eye_before) > 1.9);
    }
}

#[test]
fn widget_fields_are_atomic_and_round_trip() {
    let mut canvas = Canvas::default();
    assert!(canvas.add_widget(Widget::Menu(vec!["First".into()])));
    canvas.draft = Some((Field::Content, "Normal | Inverted".into()));
    assert!(canvas.finish_field());
    let tree = canvas.tree.clone();
    assert_eq!(
        parse_tree(&serde_json::to_string(&tree).unwrap(), true).unwrap(),
        tree
    );
    assert_eq!(parse_tree(&tree.to_ron().unwrap(), false).unwrap(), tree);
    canvas.draft = Some((Field::Id, tree.root.id.clone()));
    assert!(!canvas.finish_field());
    assert_eq!(canvas.tree, tree);
    assert!(canvas.history(false));
    assert_ne!(canvas.tree, tree);
    assert!(canvas.history(true));
    assert_eq!(canvas.tree, tree);
}
