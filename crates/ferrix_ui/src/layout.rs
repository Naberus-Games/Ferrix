//! Taffy-backed flexbox layout solver with physical pixel scaling, clip propagation,
//! localization/accessibility support, hit testing, and flat GPU instance generation.
use crate::a11y::{A11yRole, A11ySettings, FocusManager, srgb_to_linear_rgba};
use crate::l10n::{L10nDiagnostic, LocaleId, LocalizationCatalog};
use crate::tree::{
    Align, Dim, Direction, Edges, Justify, LayoutStyle, Position, UiError, UiNode, UiTree,
};
use bytemuck::{Pod, Zeroable};
use taffy::prelude::*;

/// Screen-space rectangle in physical pixels (`x`, `y` from top-left).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    /// Intersect two rectangles, returning an empty rectangle when disjoint.
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        Self {
            x: left,
            y: top,
            width: (right - left).max(0.0),
            height: (bottom - top).max(0.0),
        }
    }

    /// True if `(px, py)` lies inside the rectangle.
    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        self.width > 0.
            && self.height > 0.
            && px >= self.x
            && px < self.x + self.width
            && py >= self.y
            && py < self.y + self.height
    }
}

/// Solved physical-pixel placement, accessibility metadata, and clip rectangle for one UI node.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedNode {
    pub id: String,
    pub bounds: Rect,
    pub clip: Rect,
    pub widget: crate::Widget,
    pub a11y_role: A11yRole,
    pub a11y_label: Option<String>,
    pub tab_index: Option<i32>,
    pub disabled: bool,
    pub hidden: bool,
    pub(crate) font_px: f32,
    pub(crate) opacity: f32,
    pub(crate) bg_srgb: Option<[f32; 4]>,
    pub(crate) background: Option<QuadInstance>,
}

impl SolvedNode {
    /// Effective semantic role (authored `a11y_role` or inferred from `widget`).
    #[must_use]
    pub const fn effective_role(&self) -> A11yRole {
        if self.a11y_role.is_none() {
            A11yRole::inferred_from_widget(&self.widget)
        } else {
            self.a11y_role
        }
    }

    /// Effective accessible name (`a11y_label`, or fallback to widget label/button text).
    #[must_use]
    pub fn accessible_name(&self) -> Option<&str> {
        if let Some(label) = self.a11y_label.as_deref() {
            if !label.trim().is_empty() {
                return Some(label);
            }
        }
        match &self.widget {
            crate::Widget::Label(text) | crate::Widget::Button(text) if !text.is_empty() => {
                Some(text.as_str())
            }
            _ => None,
        }
    }

    /// True if the node is not hidden, has non-zero opacity, and has non-empty clipped bounds.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        if self.hidden || self.opacity <= 0.0 {
            return false;
        }
        let visible = self.bounds.intersect(self.clip);
        visible.width > 0.0 && visible.height > 0.0
    }

    /// True if this node can receive programmatic focus (including negative `tab_index`).
    #[must_use]
    pub fn is_programmatically_focusable(&self) -> bool {
        self.is_visible()
            && !self.disabled
            && (self.tab_index.is_some() || self.effective_role().is_interactive())
    }

    /// True if this node participates in sequential `Tab` / `Shift+Tab` focus traversal.
    #[must_use]
    pub fn is_tab_focusable(&self) -> bool {
        self.is_programmatically_focusable() && self.tab_index.is_none_or(|i| i >= 0)
    }
}

/// GPU-ready instanced rounded-rectangle descriptor in physical pixel coordinates.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct QuadInstance {
    /// `[x, y, width, height]` in physical pixels.
    pub rect: [f32; 4],
    /// `[clip_min_x, clip_min_y, clip_max_x, clip_max_y]` in physical pixels.
    pub clip: [f32; 4],
    /// Linear RGBA fill color (alpha premultiplied by node opacity).
    pub fill: [f32; 4],
    /// Linear RGBA border color, or glyph UV bounds.
    pub border_color: [f32; 4],
    /// `[corner_radius_px, border_width_px, glyph_range_px, 0.0]` in physical pixels.
    pub metrics: [f32; 4],
}

/// Reusable `taffy` layout solver that retains internal buffers across resizes.
pub struct LayoutEngine {
    taffy: TaffyTree<()>,
    solved: Vec<SolvedNode>,
    instances: Vec<QuadInstance>,
    effective_scale: f32,
    solve_count: u64,
}

impl Default for LayoutEngine {
    fn default() -> Self {
        Self {
            taffy: TaffyTree::default(),
            solved: Vec::new(),
            instances: Vec::new(),
            effective_scale: 1.0,
            solve_count: 0,
        }
    }
}

impl LayoutEngine {
    /// Create a fresh layout engine.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Solve `tree` for a physical display target of `width × height` pixels at `scale_factor`.
    ///
    /// Logical dimensions inside `tree` are multiplied by `scale_factor` (clamped to `>= 0.25`)
    /// so elements remain crisp at native display resolution even when the 3D scene is upscaled.
    ///
    /// # Errors
    /// Returns [`UiError`] if `tree` fails validation.
    ///
    /// # Panics
    /// Panics only if the internal `taffy` tree invariants are broken.
    pub fn solve(
        &mut self,
        tree: &UiTree,
        width: u32,
        height: u32,
        scale_factor: f32,
    ) -> Result<(), UiError> {
        self.solve_with_state(
            tree,
            width,
            height,
            scale_factor,
            &crate::UiState::default(),
        )
    }

    /// Solve while preserving live control values across geometry changes.
    /// # Errors
    /// Returns the validation error of an invalid tree.
    /// # Panics
    /// Only on an internal Taffy invariant violation.
    pub fn solve_with_state(
        &mut self,
        tree: &UiTree,
        width: u32,
        height: u32,
        scale_factor: f32,
        state: &crate::UiState,
    ) -> Result<(), UiError> {
        self.solve_with_a11y(
            tree,
            width,
            height,
            scale_factor,
            state,
            &A11ySettings::default(),
            None,
        )
    }

    /// Solve `tree` with accessibility settings (UI scale factor, high-contrast remapping)
    /// and optional keyboard focus-ring rendering.
    ///
    /// # Errors
    /// Returns [`UiError`] if `tree` fails validation.
    ///
    /// # Panics
    /// Only on an internal Taffy invariant violation.
    #[allow(clippy::too_many_arguments)]
    pub fn solve_with_a11y(
        &mut self,
        tree: &UiTree,
        width: u32,
        height: u32,
        display_scale: f32,
        state: &crate::UiState,
        a11y: &A11ySettings,
        focus: Option<&FocusManager>,
    ) -> Result<(), UiError> {
        let mut unused_diags = Vec::new();
        self.solve_internal(
            tree,
            None,
            width,
            height,
            display_scale,
            state,
            a11y,
            focus,
            &mut unused_diags,
        )
    }

    /// Solve `tree` while resolving node `text_key` values against `catalog` and `locale`
    /// without mutating `tree`, applying accessibility settings and focus-ring emission.
    ///
    /// # Errors
    /// Returns [`UiError`] if `tree` fails validation.
    ///
    /// # Panics
    /// Only on an internal Taffy invariant violation.
    #[allow(clippy::too_many_arguments)]
    pub fn solve_localized_with_a11y(
        &mut self,
        tree: &UiTree,
        catalog: &LocalizationCatalog,
        locale: &LocaleId,
        width: u32,
        height: u32,
        display_scale: f32,
        state: &crate::UiState,
        a11y: &A11ySettings,
        focus: Option<&FocusManager>,
    ) -> Result<Vec<L10nDiagnostic>, UiError> {
        let mut diagnostics = Vec::new();
        self.solve_internal(
            tree,
            Some((catalog, locale)),
            width,
            height,
            display_scale,
            state,
            a11y,
            focus,
            &mut diagnostics,
        )?;
        Ok(diagnostics)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_internal(
        &mut self,
        tree: &UiTree,
        l10n: Option<(&LocalizationCatalog, &LocaleId)>,
        width: u32,
        height: u32,
        display_scale: f32,
        state: &crate::UiState,
        a11y: &A11ySettings,
        focus: Option<&FocusManager>,
        diagnostics: &mut Vec<L10nDiagnostic>,
    ) -> Result<(), UiError> {
        tree.validate()?;
        self.taffy.clear();
        self.solved.clear();
        self.instances.clear();
        self.solve_count = self.solve_count.saturating_add(1);

        let scale = a11y.effective_scale(display_scale);
        self.effective_scale = scale;

        if width == 0 || height == 0 {
            return Ok(());
        }
        #[allow(clippy::cast_precision_loss)]
        let viewport = Rect {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
        };
        let logical_size = Size {
            width: AvailableSpace::Definite(viewport.width / scale),
            height: AvailableSpace::Definite(viewport.height / scale),
        };

        let root_id = build_taffy(&mut self.taffy, &tree.root);
        self.taffy
            .compute_layout(root_id, logical_size)
            .expect("taffy layout computation");

        let mut ctx = CollectContext {
            scale,
            a11y,
            l10n,
            diagnostics,
            solved: &mut self.solved,
        };
        collect(
            &self.taffy,
            root_id,
            &tree.root,
            0.0,
            0.0,
            1.0,
            false,
            false,
            viewport,
            &mut ctx,
        );
        self.repaint_with_a11y(state, a11y, focus);
        Ok(())
    }

    /// Refresh widget visuals without recomputing geometry.
    pub fn repaint(&mut self, state: &crate::UiState) {
        self.repaint_with_a11y(state, &A11ySettings::default(), None);
    }

    /// Refresh widget visuals and keyboard focus-ring SDF quad without re-solving layout.
    pub fn repaint_with_focus(
        &mut self,
        state: &crate::UiState,
        focus: &FocusManager,
        a11y: &A11ySettings,
    ) {
        self.repaint_with_a11y(state, a11y, Some(focus));
    }

    fn repaint_with_a11y(
        &mut self,
        state: &crate::UiState,
        a11y: &A11ySettings,
        focus: Option<&FocusManager>,
    ) {
        self.instances.clear();
        state.paint_with_a11y(&self.solved, a11y, &mut self.instances);
        if let Some(focus) = focus {
            focus.emit_focus_ring(
                &self.solved,
                a11y,
                self.effective_scale,
                &mut self.instances,
            );
        }
    }

    /// Effective physical pixel scale (`display_scale * clamped_ui_scale`) used in the last solve.
    #[must_use]
    pub const fn effective_scale(&self) -> f32 {
        self.effective_scale
    }

    /// Number of full Taffy layout solves performed by this engine.
    #[must_use]
    pub const fn solve_count(&self) -> u64 {
        self.solve_count
    }

    /// All solved nodes in pre-order (paint order).
    #[must_use]
    pub fn nodes(&self) -> &[SolvedNode] {
        &self.solved
    }

    /// Flat GPU instances ready for [`crate::UiRenderer::prepare`].
    #[must_use]
    pub fn instances(&self) -> &[QuadInstance] {
        &self.instances
    }

    /// Find a solved node by its stable identifier.
    #[must_use]
    pub fn find(&self, id: &str) -> Option<&SolvedNode> {
        self.solved.iter().find(|n| n.id == id)
    }

    /// Return the topmost visible node covering physical pixel `(x, y)` within its active clip
    /// rectangle.
    #[must_use]
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&str> {
        self.solved
            .iter()
            .rev()
            .find(|n| !n.hidden && n.bounds.intersect(n.clip).contains(x, y))
            .map(|n| n.id.as_str())
    }
}

fn map_dim(dim: Dim) -> Dimension {
    match dim {
        Dim::Auto => Dimension::auto(),
        Dim::Px(v) => Dimension::length(v),
        Dim::Percent(v) => Dimension::percent(v / 100.0),
    }
}

fn map_min_dim(dim: Dim) -> LengthPercentageAuto {
    match dim {
        Dim::Auto => LengthPercentageAuto::auto(),
        Dim::Px(v) => LengthPercentageAuto::length(v),
        Dim::Percent(v) => LengthPercentageAuto::percent(v / 100.0),
    }
}

fn map_margin(edges: Edges) -> taffy::Rect<LengthPercentageAuto> {
    taffy::Rect {
        left: edges.left.map_or(
            LengthPercentageAuto::length(0.0),
            LengthPercentageAuto::length,
        ),
        top: edges.top.map_or(
            LengthPercentageAuto::length(0.0),
            LengthPercentageAuto::length,
        ),
        right: edges.right.map_or(
            LengthPercentageAuto::length(0.0),
            LengthPercentageAuto::length,
        ),
        bottom: edges.bottom.map_or(
            LengthPercentageAuto::length(0.0),
            LengthPercentageAuto::length,
        ),
    }
}

fn map_padding(edges: Edges) -> taffy::Rect<LengthPercentage> {
    taffy::Rect {
        left: LengthPercentage::length(edges.left.unwrap_or(0.0)),
        top: LengthPercentage::length(edges.top.unwrap_or(0.0)),
        right: LengthPercentage::length(edges.right.unwrap_or(0.0)),
        bottom: LengthPercentage::length(edges.bottom.unwrap_or(0.0)),
    }
}

fn map_inset(edges: Edges) -> taffy::Rect<LengthPercentageAuto> {
    taffy::Rect {
        left: edges
            .left
            .map_or(LengthPercentageAuto::auto(), LengthPercentageAuto::length),
        top: edges
            .top
            .map_or(LengthPercentageAuto::auto(), LengthPercentageAuto::length),
        right: edges
            .right
            .map_or(LengthPercentageAuto::auto(), LengthPercentageAuto::length),
        bottom: edges
            .bottom
            .map_or(LengthPercentageAuto::auto(), LengthPercentageAuto::length),
    }
}

fn map_style(l: &LayoutStyle) -> Style {
    Style {
        display: Display::Flex,
        flex_direction: match l.direction {
            Direction::Row => FlexDirection::Row,
            Direction::Column => FlexDirection::Column,
        },
        position: match l.position {
            Position::Relative => taffy::Position::Relative,
            Position::Absolute => taffy::Position::Absolute,
        },
        size: Size {
            width: map_dim(l.width),
            height: map_dim(l.height),
        },
        min_size: Size {
            width: map_min_dim(l.min_width),
            height: map_min_dim(l.min_height),
        },
        margin: map_margin(l.margin),
        padding: map_padding(l.padding),
        inset: map_inset(l.inset),
        gap: Size {
            width: LengthPercentage::length(l.gap[0]),
            height: LengthPercentage::length(l.gap[1]),
        },
        justify_content: match l.justify {
            Justify::Start => JustifyContent::FLEX_START,
            Justify::Center => JustifyContent::CENTER,
            Justify::End => JustifyContent::FLEX_END,
            Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
            Justify::SpaceAround => JustifyContent::SPACE_AROUND,
            Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
        },
        align_items: match l.align {
            Align::Start => AlignItems::FLEX_START,
            Align::Center => AlignItems::CENTER,
            Align::End => AlignItems::FLEX_END,
            Align::Stretch => AlignItems::STRETCH,
        },
        flex_grow: l.flex_grow,
        flex_shrink: l.flex_shrink,
        ..Style::default()
    }
}

fn build_taffy(taffy: &mut TaffyTree<()>, node: &UiNode) -> NodeId {
    let children: Vec<NodeId> = node
        .children
        .iter()
        .map(|c| build_taffy(taffy, c))
        .collect();
    let style = map_style(&node.layout);
    taffy
        .new_with_children(style, &children)
        .expect("taffy node creation")
}

struct CollectContext<'a> {
    scale: f32,
    a11y: &'a A11ySettings,
    l10n: Option<(&'a LocalizationCatalog, &'a LocaleId)>,
    diagnostics: &'a mut Vec<L10nDiagnostic>,
    solved: &'a mut Vec<SolvedNode>,
}

#[allow(clippy::too_many_arguments)]
fn collect(
    taffy: &TaffyTree<()>,
    id: NodeId,
    node: &UiNode,
    parent_x: f32,
    parent_y: f32,
    parent_opacity: f32,
    parent_disabled: bool,
    parent_hidden: bool,
    clip: Rect,
    ctx: &mut CollectContext<'_>,
) {
    let layout = taffy.layout(id).expect("solved layout");
    let logical_x = parent_x + layout.location.x;
    let logical_y = parent_y + layout.location.y;
    let scale = ctx.scale;
    let bounds = Rect {
        x: (logical_x * scale).round(),
        y: (logical_y * scale).round(),
        width: (layout.size.width * scale).round(),
        height: (layout.size.height * scale).round(),
    };

    let widget = if let Some((catalog, locale)) = ctx.l10n {
        node.resolve_widget_text(catalog, locale, ctx.diagnostics)
    } else {
        node.widget.clone()
    };
    let effective_role = if node.a11y_role.is_none() {
        A11yRole::inferred_from_widget(&widget)
    } else {
        node.a11y_role
    };
    let effective_disabled = parent_disabled || node.disabled;
    let effective_hidden = parent_hidden || node.hidden;
    let paint_style = if ctx.a11y.high_contrast {
        ctx.a11y
            .high_contrast_palette
            .remap_paint(node.style, effective_role.is_interactive())
    } else {
        node.style
    };
    let effective_opacity = if effective_hidden {
        0.0
    } else {
        (parent_opacity * paint_style.opacity).clamp(0.0, 1.0)
    };

    let mut item = SolvedNode {
        id: node.id.clone(),
        bounds,
        clip,
        widget,
        a11y_role: node.a11y_role,
        a11y_label: node.a11y_label.clone(),
        tab_index: node.tab_index,
        disabled: effective_disabled,
        hidden: effective_hidden,
        font_px: node.font_size * scale,
        opacity: effective_opacity,
        bg_srgb: paint_style.fill,
        background: None,
    };

    let visible = bounds.intersect(clip);
    let fill = srgb_to_linear_rgba(paint_style.fill, effective_opacity);
    let border_color = srgb_to_linear_rgba(paint_style.border_color, effective_opacity);
    let border_width = (paint_style.border_width * scale).max(0.0);
    let has_paint = fill[3] > 0.0 || (border_color[3] > 0.0 && border_width > 0.0);
    if !effective_hidden && has_paint && visible.width > 0.0 && visible.height > 0.0 {
        let max_radius = 0.5 * bounds.width.min(bounds.height);
        let radius = (paint_style.radius * scale).clamp(0.0, max_radius);
        item.background = Some(QuadInstance {
            rect: [bounds.x, bounds.y, bounds.width, bounds.height],
            clip: [clip.x, clip.y, clip.x + clip.width, clip.y + clip.height],
            fill,
            border_color,
            metrics: [radius, border_width, 0.0, 0.0],
        });
    }

    ctx.solved.push(item);
    let child_clip = if node.layout.clip { visible } else { clip };
    let child_ids = taffy.children(id).expect("taffy children");
    for (child_id, child_node) in child_ids.into_iter().zip(&node.children) {
        collect(
            taffy,
            child_id,
            child_node,
            logical_x,
            logical_y,
            effective_opacity,
            effective_disabled,
            effective_hidden,
            child_clip,
            ctx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a11y::{FocusDirection, WcagLevel, meets_wcag};
    use crate::l10n::StringTable;
    use crate::tree::PaintStyle;
    use crate::{UiState, Widget};

    fn sample_scaled_tree() -> UiTree {
        UiTree::new(
            UiNode::new("root")
                .with_layout(LayoutStyle {
                    direction: Direction::Column,
                    width: Dim::Percent(100.0),
                    height: Dim::Percent(100.0),
                    padding: Edges::all(10.0),
                    gap: [0.0, 8.0],
                    ..LayoutStyle::default()
                })
                .with_children(vec![
                    UiNode::new("card")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(100.0),
                            height: Dim::Px(40.0),
                            ..LayoutStyle::default()
                        })
                        .with_style(PaintStyle {
                            fill: Some([0.3, 0.32, 0.34, 0.5]),
                            border_color: Some([0.35, 0.37, 0.4, 0.6]),
                            border_width: 1.0,
                            radius: 4.0,
                            opacity: 0.8,
                        })
                        .with_widget(Widget::Button("Play".into()))
                        .with_text_key("menu.play"),
                    UiNode::new("hidden_box")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(100.0),
                            height: Dim::Px(40.0),
                            ..LayoutStyle::default()
                        })
                        .with_style(PaintStyle {
                            fill: Some([0.8, 0.2, 0.2, 1.0]),
                            ..PaintStyle::default()
                        })
                        .with_hidden(true)
                        .with_children(vec![
                            UiNode::new("hidden_child")
                                .with_layout(LayoutStyle {
                                    width: Dim::Px(50.0),
                                    height: Dim::Px(20.0),
                                    ..LayoutStyle::default()
                                })
                                .with_widget(Widget::Button("Ghost".into())),
                        ]),
                ]),
        )
    }

    #[test]
    fn ui_scale_factor_scales_layout_geometry_and_typography() {
        let tree = sample_scaled_tree();
        let state = UiState::default();
        let mut engine = LayoutEngine::new();

        for (user_scale, expected_clamped) in [(0.75, 0.75), (1.0, 1.0), (1.5, 1.5), (2.5, 2.5)] {
            let a11y = A11ySettings::new().with_ui_scale(user_scale);
            engine
                .solve_with_a11y(&tree, 1600, 900, 2.0, &state, &a11y, None)
                .unwrap();
            let effective = 2.0 * expected_clamped;
            assert!((engine.effective_scale() - effective).abs() < 1e-4);
            let card = engine.find("card").unwrap();
            assert!((card.bounds.x - 10.0 * effective).abs() < 1.0);
            assert!((card.bounds.y - 10.0 * effective).abs() < 1.0);
            assert!((card.bounds.width - 100.0 * effective).abs() < 1.0);
            assert!((card.bounds.height - 40.0 * effective).abs() < 1.0);
            assert!((card.font_px - 16.0 * effective).abs() < 1e-3);
        }

        // Hidden node and its descendants are excluded from hit_test and paint
        let hidden = engine.find("hidden_box").unwrap();
        assert!(hidden.hidden);
        assert!(hidden.background.is_none());
        assert!(engine.find("hidden_child").unwrap().hidden);
        assert_ne!(
            engine.hit_test(hidden.bounds.x + 5.0, hidden.bounds.y + 5.0),
            Some("hidden_box")
        );
    }

    #[test]
    fn high_contrast_and_localized_solve_with_focus_only_repaint() {
        let tree = sample_scaled_tree();
        let en = LocaleId::new("en").unwrap();
        let fr = LocaleId::new("fr").unwrap();
        let mut catalog = LocalizationCatalog::new(en.clone());
        let mut fr_table = StringTable::new();
        fr_table.insert_text("menu.play", "Jouer").unwrap();
        catalog.insert_table(fr.clone(), fr_table);

        let state = UiState::default();
        let a11y = A11ySettings::new()
            .with_high_contrast(true)
            .with_reduced_motion(true);
        let mut focus = FocusManager::new();
        let mut engine = LayoutEngine::new();

        let diags = engine
            .solve_localized_with_a11y(
                &tree,
                &catalog,
                &fr,
                1280,
                720,
                1.0,
                &state,
                &a11y,
                Some(&focus),
            )
            .unwrap();
        assert_eq!(diags, []);
        assert_eq!(engine.solve_count(), 1);

        let card = engine.find("card").unwrap();
        assert_eq!(card.widget, Widget::Button("Jouer".into()));
        assert_eq!(card.accessible_name(), Some("Jouer"));
        assert_eq!(card.effective_role(), A11yRole::Button);
        assert_eq!(
            card.bg_srgb,
            Some(a11y.high_contrast_palette.interactive_surface)
        );
        assert!(meets_wcag(
            a11y.high_contrast_palette.foreground,
            card.bg_srgb.unwrap(),
            WcagLevel::AaaNormal
        ));
        // Source tree remains unmutated
        assert_eq!(tree.root.children[0].widget, Widget::Button("Play".into()));

        // Moving keyboard focus updates instances without re-solving layout
        let before_count = engine.instances().len();
        assert_eq!(
            focus.navigate(engine.nodes(), FocusDirection::Next),
            Some("card")
        );
        assert!(focus.take_dirty());
        engine.repaint_with_focus(&state, &focus, &a11y);
        assert_eq!(engine.solve_count(), 1);
        assert_eq!(engine.instances().len(), before_count + 1);
    }
}
