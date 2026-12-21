//! Declarative, deterministic UI node tree with validation and RON round-tripping.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

/// Maximum nodes allowed in a single validated UI tree.
pub const MAX_NODES: usize = 512;
/// Maximum nesting depth allowed in a single validated UI tree.
pub const MAX_DEPTH: usize = 16;
/// Maximum UTF-8 byte length for a node identifier.
pub const MAX_ID_BYTES: usize = 128;

/// Validation or serialization error for a declarative UI tree.
#[derive(Debug, Error)]
pub enum UiError {
    #[error("invalid widget on {0:?}")]
    InvalidWidget(String),
    #[error("UI tree exceeds maximum node count of {MAX_NODES}")]
    TooManyNodes,
    #[error("UI tree exceeds maximum nesting depth of {MAX_DEPTH}")]
    TooDeep,
    #[error("node id must be non-blank and at most {MAX_ID_BYTES} bytes")]
    InvalidId,
    #[error("duplicate node id {0:?}")]
    DuplicateId(String),
    #[error("node {id:?} has invalid numeric property {field}")]
    InvalidNumber { id: String, field: &'static str },
    #[error("RON parse error: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("RON write error: {0}")]
    RonWrite(#[from] ron::Error),
}

/// Flex container main-axis direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Direction {
    #[default]
    Row,
    Column,
}

/// Positioning mode within the parent container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Position {
    #[default]
    Relative,
    Absolute,
}

/// Main-axis justification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// Cross-axis alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Align {
    Start,
    Center,
    End,
    #[default]
    Stretch,
}

/// Dimension in logical pixels, parent percentage (`0.0..=100.0`), or automatic sizing.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum Dim {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
}

impl Dim {
    fn is_valid(self) -> bool {
        match self {
            Self::Auto => true,
            Self::Px(v) | Self::Percent(v) => v.is_finite() && v >= 0.0,
        }
    }
}

/// Four-sided spacing or inset values in logical pixels (`[left, top, right, bottom]`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Edges {
    pub left: Option<f32>,
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
}

impl Edges {
    /// Uniform spacing on all four sides.
    #[must_use]
    pub const fn all(v: f32) -> Self {
        Self {
            left: Some(v),
            top: Some(v),
            right: Some(v),
            bottom: Some(v),
        }
    }

    /// Horizontal (`x`) and vertical (`y`) symmetric spacing.
    #[must_use]
    pub const fn xy(x: f32, y: f32) -> Self {
        Self {
            left: Some(x),
            top: Some(y),
            right: Some(x),
            bottom: Some(y),
        }
    }

    fn all_finite(self, allow_negative: bool) -> bool {
        [self.left, self.top, self.right, self.bottom]
            .into_iter()
            .flatten()
            .all(|v| v.is_finite() && (allow_negative || v >= 0.0))
    }
}

/// Flexbox and anchor layout parameters in logical pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutStyle {
    pub direction: Direction,
    pub position: Position,
    pub width: Dim,
    pub height: Dim,
    pub min_width: Dim,
    pub min_height: Dim,
    pub margin: Edges,
    pub padding: Edges,
    pub inset: Edges,
    pub gap: [f32; 2],
    pub justify: Justify,
    pub align: Align,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    /// When true, descendants are clipped to this node's solved bounds.
    pub clip: bool,
}

impl Default for LayoutStyle {
    fn default() -> Self {
        Self {
            direction: Direction::Row,
            position: Position::Relative,
            width: Dim::Auto,
            height: Dim::Auto,
            min_width: Dim::Auto,
            min_height: Dim::Auto,
            margin: Edges::default(),
            padding: Edges::default(),
            inset: Edges::default(),
            gap: [0.0, 0.0],
            justify: Justify::Start,
            align: Align::Stretch,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            clip: false,
        }
    }
}

/// Visual paint parameters in sRGB RGBA (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaintStyle {
    /// Fill color as sRGB `[r, g, b, a]` in `0.0..=1.0`.
    pub fill: Option<[f32; 4]>,
    /// Border stroke color as sRGB `[r, g, b, a]` in `0.0..=1.0`.
    pub border_color: Option<[f32; 4]>,
    /// Inner border thickness in logical pixels.
    pub border_width: f32,
    /// Corner radius in logical pixels (clamped to half the shortest edge at render time).
    pub radius: f32,
    /// Opacity multiplier in `0.0..=1.0`.
    pub opacity: f32,
}

impl Default for PaintStyle {
    fn default() -> Self {
        Self {
            fill: None,
            border_color: None,
            border_width: 0.0,
            radius: 0.0,
            opacity: 1.0,
        }
    }
}

/// One node in a declarative UI hierarchy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiNode {
    pub id: String,
    pub layout: LayoutStyle,
    pub style: PaintStyle,
    #[serde(skip_serializing_if = "crate::Widget::is_panel")]
    pub widget: crate::Widget,
    #[serde(skip_serializing_if = "default_size")]
    pub font_size: f32,
    pub children: Vec<UiNode>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde predicate signature
fn default_size(size: &f32) -> bool {
    size.to_bits() == 16f32.to_bits()
}

impl Default for UiNode {
    fn default() -> Self {
        Self {
            id: "node".into(),
            layout: LayoutStyle::default(),
            style: PaintStyle::default(),
            widget: crate::Widget::Panel,
            font_size: 16.,
            children: Vec::new(),
        }
    }
}

impl UiNode {
    /// Create a container or visual element with a stable identifier.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_widget(mut self, widget: crate::Widget) -> Self {
        self.widget = widget;
        self
    }

    /// Builder helper to set layout properties.
    #[must_use]
    pub fn with_layout(mut self, layout: LayoutStyle) -> Self {
        self.layout = layout;
        self
    }

    /// Builder helper to set paint properties.
    #[must_use]
    pub fn with_style(mut self, style: PaintStyle) -> Self {
        self.style = style;
        self
    }

    /// Builder helper to attach child nodes.
    #[must_use]
    pub fn with_children(mut self, children: Vec<Self>) -> Self {
        self.children = children;
        self
    }
}

/// Versioned declarative UI document that can be solved and rendered at native resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTree {
    pub version: u32,
    pub root: UiNode,
}

impl UiTree {
    /// Current declarative UI schema version.
    pub const VERSION: u32 = 1;

    /// Construct a new UI tree with the current schema version.
    #[must_use]
    pub fn new(root: UiNode) -> Self {
        Self {
            version: Self::VERSION,
            root,
        }
    }

    /// Validate structural invariants (node count, depth, unique IDs, finite numeric properties).
    /// # Errors
    /// Returns [`UiError`] if any invariant is violated.
    pub fn validate(&self) -> Result<(), UiError> {
        let mut seen = BTreeSet::new();
        let mut count = 0usize;
        validate_node(&self.root, 1, &mut count, &mut seen)
    }

    /// Parse and validate a UI tree from RON text.
    /// # Errors
    /// Returns [`UiError`] on parse or validation failure.
    pub fn from_ron(source: &str) -> Result<Self, UiError> {
        let tree: Self = ron::from_str(source)?;
        tree.validate()?;
        Ok(tree)
    }

    /// Serialize this validated UI tree to deterministic, pretty-printed RON.
    /// # Errors
    /// Returns [`UiError`] on validation or formatting failure.
    pub fn to_ron(&self) -> Result<String, UiError> {
        self.validate()?;
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        Ok(ron::ser::to_string_pretty(self, config)?)
    }
}

fn valid_color(color: Option<[f32; 4]>) -> bool {
    color.is_none_or(|c| c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
}

fn validate_node(
    node: &UiNode,
    depth: usize,
    count: &mut usize,
    seen: &mut BTreeSet<String>,
) -> Result<(), UiError> {
    if depth > MAX_DEPTH {
        return Err(UiError::TooDeep);
    }
    *count += 1;
    if *count > MAX_NODES {
        return Err(UiError::TooManyNodes);
    }
    if node.id.trim().is_empty() || node.id.len() > MAX_ID_BYTES {
        return Err(UiError::InvalidId);
    }
    if !seen.insert(node.id.clone()) {
        return Err(UiError::DuplicateId(node.id.clone()));
    }
    let bad = |field: &'static str| UiError::InvalidNumber {
        id: node.id.clone(),
        field,
    };
    if !node.widget.valid() || !(1.0..=512.0).contains(&node.font_size) {
        return Err(UiError::InvalidWidget(node.id.clone()));
    }
    let l = &node.layout;
    if !l.width.is_valid() {
        return Err(bad("width"));
    }
    if !l.height.is_valid() {
        return Err(bad("height"));
    }
    if !l.min_width.is_valid() {
        return Err(bad("min_width"));
    }
    if !l.min_height.is_valid() {
        return Err(bad("min_height"));
    }
    if !l.margin.all_finite(true) {
        return Err(bad("margin"));
    }
    if !l.padding.all_finite(false) {
        return Err(bad("padding"));
    }
    if !l.inset.all_finite(true) {
        return Err(bad("inset"));
    }
    if !l.gap.iter().all(|v| v.is_finite() && *v >= 0.0) {
        return Err(bad("gap"));
    }
    if !l.flex_grow.is_finite() || l.flex_grow < 0.0 {
        return Err(bad("flex_grow"));
    }
    if !l.flex_shrink.is_finite() || l.flex_shrink < 0.0 {
        return Err(bad("flex_shrink"));
    }
    let s = &node.style;
    if !valid_color(s.fill) {
        return Err(bad("fill"));
    }
    if !valid_color(s.border_color) {
        return Err(bad("border_color"));
    }
    if !s.border_width.is_finite() || s.border_width < 0.0 {
        return Err(bad("border_width"));
    }
    if !s.radius.is_finite() || s.radius < 0.0 {
        return Err(bad("radius"));
    }
    if !s.opacity.is_finite() || !(0.0..=1.0).contains(&s.opacity) {
        return Err(bad("opacity"));
    }
    for child in &node.children {
        validate_node(child, depth + 1, count, seen)?;
    }
    Ok(())
}
