//! Taffy-backed flexbox layout solver with physical pixel scaling, clip propagation,
//! hit testing, and flat GPU instance generation.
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

/// Solved physical-pixel placement and clip rectangle for a single UI node.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedNode {
    pub id: String,
    pub bounds: Rect,
    pub clip: Rect,
    pub widget: crate::Widget,
    pub(crate) font_px: f32,
    pub(crate) opacity: f32,
    pub(crate) background: Option<QuadInstance>,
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
#[derive(Default)]
pub struct LayoutEngine {
    taffy: TaffyTree<()>,
    solved: Vec<SolvedNode>,
    instances: Vec<QuadInstance>,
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
        tree.validate()?;
        self.taffy.clear();
        self.solved.clear();
        self.instances.clear();

        if width == 0 || height == 0 {
            return Ok(());
        }
        let scale = if scale_factor.is_finite() {
            scale_factor.max(0.25)
        } else {
            1.0
        };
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

        collect(
            &self.taffy,
            root_id,
            &tree.root,
            0.0,
            0.0,
            scale,
            1.0,
            viewport,
            &mut self.solved,
        );
        self.repaint(state);
        Ok(())
    }

    /// Refresh widget visuals without recomputing geometry.
    pub fn repaint(&mut self, state: &crate::UiState) {
        self.instances.clear();
        state.paint(&self.solved, &mut self.instances);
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

    /// Return the topmost node covering physical pixel `(x, y)` within its active clip rectangle.
    #[must_use]
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&str> {
        self.solved
            .iter()
            .rev()
            .find(|n| n.bounds.intersect(n.clip).contains(x, y))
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

/// Convert an sRGB channel (`0.0..=1.0`) to linear space for sRGB swapchains.
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn to_linear_rgba(color: Option<[f32; 4]>, opacity: f32) -> [f32; 4] {
    let Some([r, g, b, a]) = color else {
        return [0.0; 4];
    };
    [
        srgb_to_linear(r),
        srgb_to_linear(g),
        srgb_to_linear(b),
        (a * opacity).clamp(0.0, 1.0),
    ]
}

#[allow(clippy::too_many_arguments)]
fn collect(
    taffy: &TaffyTree<()>,
    id: NodeId,
    node: &UiNode,
    parent_x: f32,
    parent_y: f32,
    scale: f32,
    parent_opacity: f32,
    clip: Rect,
    solved: &mut Vec<SolvedNode>,
) {
    let layout = taffy.layout(id).expect("solved layout");
    let logical_x = parent_x + layout.location.x;
    let logical_y = parent_y + layout.location.y;
    let bounds = Rect {
        x: (logical_x * scale).round(),
        y: (logical_y * scale).round(),
        width: (layout.size.width * scale).round(),
        height: (layout.size.height * scale).round(),
    };
    let effective_opacity = (parent_opacity * node.style.opacity).clamp(0.0, 1.0);
    let mut item = SolvedNode {
        widget: node.widget.clone(),
        font_px: node.font_size * scale,
        opacity: effective_opacity,
        background: None,
        id: node.id.clone(),
        bounds,
        clip,
    };

    let visible = bounds.intersect(clip);
    let fill = to_linear_rgba(node.style.fill, effective_opacity);
    let border_color = to_linear_rgba(node.style.border_color, effective_opacity);
    let border_width = (node.style.border_width * scale).max(0.0);
    let has_paint = fill[3] > 0.0 || (border_color[3] > 0.0 && border_width > 0.0);
    if has_paint && visible.width > 0.0 && visible.height > 0.0 {
        let max_radius = 0.5 * bounds.width.min(bounds.height);
        let radius = (node.style.radius * scale).clamp(0.0, max_radius);
        item.background = Some(QuadInstance {
            rect: [bounds.x, bounds.y, bounds.width, bounds.height],
            clip: [clip.x, clip.y, clip.x + clip.width, clip.y + clip.height],
            fill,
            border_color,
            metrics: [radius, border_width, 0.0, 0.0],
        });
    }

    solved.push(item);
    let child_clip = if node.layout.clip { visible } else { clip };
    let child_ids = taffy.children(id).expect("taffy children");
    for (child_id, child_node) in child_ids.into_iter().zip(&node.children) {
        collect(
            taffy,
            child_id,
            child_node,
            logical_x,
            logical_y,
            scale,
            effective_opacity,
            child_clip,
            solved,
        );
    }
}
