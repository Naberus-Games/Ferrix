//! Declarative, deterministic UI node tree with validation, localization resolution,
//! accessibility metadata, and RON round-tripping.
use crate::a11y::A11yRole;
use crate::l10n::{L10nDiagnostic, LocaleId, LocalizationCatalog, MAX_L10N_KEY_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Maximum nodes allowed in a single validated UI tree.
pub const MAX_NODES: usize = 512;
/// Maximum nesting depth allowed in a single validated UI tree.
pub const MAX_DEPTH: usize = 16;
/// Maximum UTF-8 byte length for a node identifier.
pub const MAX_ID_BYTES: usize = 128;
/// Maximum UTF-8 byte length for an accessibility label.
pub const MAX_A11Y_LABEL_BYTES: usize = 512;
/// Maximum interpolation arguments attached to a single node.
pub const MAX_TEXT_ARGS: usize = 32;

/// Validation or serialization error for a declarative UI tree.
#[derive(Debug, Error)]
pub enum UiError {
    #[error("invalid widget on {0:?}")]
    InvalidWidget(String),
    #[error("invalid localization metadata on {0:?}")]
    InvalidLocalization(String),
    #[error("invalid accessibility metadata on {0:?}")]
    InvalidA11y(String),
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
    /// Optional localization catalog key resolved without mutating authored keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_key: Option<String>,
    /// Optional named `{placeholder}` arguments used when resolving `text_key`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub text_args: BTreeMap<String, String>,
    /// Optional pluralization count used when resolving plural `text_key` entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_count: Option<i64>,
    /// Optional explicit semantic accessibility role.
    #[serde(skip_serializing_if = "is_default_a11y_role")]
    pub a11y_role: A11yRole,
    /// Optional accessible name announced by assistive technology.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a11y_label: Option<String>,
    /// Optional explicit keyboard focus order (`>= 0` in Tab order, `< 0` programmatic only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_index: Option<i32>,
    /// When `true`, pointer and keyboard focus interactions skip this node and its subtree.
    #[serde(skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// When `true`, painting, pointer hit testing, and keyboard focus skip this node and subtree.
    #[serde(skip_serializing_if = "is_false")]
    pub hidden: bool,
    pub children: Vec<UiNode>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde predicate signature
fn default_size(size: &f32) -> bool {
    size.to_bits() == 16f32.to_bits()
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde predicate signature
const fn is_default_a11y_role(role: &A11yRole) -> bool {
    role.is_none()
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde predicate signature
const fn is_false(flag: &bool) -> bool {
    !*flag
}

impl Default for UiNode {
    fn default() -> Self {
        Self {
            id: "node".into(),
            layout: LayoutStyle::default(),
            style: PaintStyle::default(),
            widget: crate::Widget::Panel,
            font_size: 16.,
            text_key: None,
            text_args: BTreeMap::new(),
            text_count: None,
            a11y_role: A11yRole::None,
            a11y_label: None,
            tab_index: None,
            disabled: false,
            hidden: false,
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

    /// Builder helper to attach a localization catalog key.
    #[must_use]
    pub fn with_text_key(mut self, key: impl Into<String>) -> Self {
        self.text_key = Some(key.into());
        self
    }

    /// Builder helper to attach a single named interpolation argument for `text_key`.
    #[must_use]
    pub fn with_text_arg(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.text_args.insert(name.into(), value.into());
        self
    }

    /// Builder helper to attach named interpolation arguments for `text_key`.
    #[must_use]
    pub fn with_text_args(mut self, args: BTreeMap<String, String>) -> Self {
        self.text_args = args;
        self
    }

    /// Builder helper to attach a pluralization count for `text_key`.
    #[must_use]
    pub const fn with_text_count(mut self, count: i64) -> Self {
        self.text_count = Some(count);
        self
    }

    /// Builder helper to set the semantic accessibility role.
    #[must_use]
    pub const fn with_a11y_role(mut self, role: A11yRole) -> Self {
        self.a11y_role = role;
        self
    }

    /// Builder helper to set an explicit accessible label.
    #[must_use]
    pub fn with_a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    /// Builder helper to set an explicit keyboard `tab_index`.
    #[must_use]
    pub const fn with_tab_index(mut self, tab_index: i32) -> Self {
        self.tab_index = Some(tab_index);
        self
    }

    /// Builder helper to mark this node (and its subtree) disabled.
    #[must_use]
    pub const fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Builder helper to mark this node (and its subtree) hidden.
    #[must_use]
    pub const fn with_hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    /// Builder helper to attach child nodes.
    #[must_use]
    pub fn with_children(mut self, children: Vec<Self>) -> Self {
        self.children = children;
        self
    }

    /// Resolve this node's widget display text against `catalog` and `locale` without mutating
    /// authored keys or arguments.
    pub(crate) fn resolve_widget_text(
        &self,
        catalog: &LocalizationCatalog,
        locale: &LocaleId,
        diagnostics: &mut Vec<L10nDiagnostic>,
    ) -> crate::Widget {
        let Some(key) = self.text_key.as_deref() else {
            return self.widget.clone();
        };
        let resolved = catalog.format_with_options(locale, key, self.text_count, &self.text_args);
        diagnostics.extend(resolved.diagnostics.iter().cloned());
        match &self.widget {
            crate::Widget::Label(fallback) => {
                if resolved.is_missing() && !fallback.is_empty() {
                    crate::Widget::Label(fallback.clone())
                } else {
                    crate::Widget::Label(resolved.text)
                }
            }
            crate::Widget::Button(fallback) => {
                if resolved.is_missing() && !fallback.is_empty() {
                    crate::Widget::Button(fallback.clone())
                } else {
                    crate::Widget::Button(resolved.text)
                }
            }
            other => other.clone(),
        }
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

    /// Return a new [`UiTree`] whose `text_key` widget labels are resolved against `catalog`
    /// for `locale`, without mutating `self` or stripping authored keys/arguments.
    #[must_use]
    pub fn resolve_localized(
        &self,
        catalog: &LocalizationCatalog,
        locale: &LocaleId,
    ) -> (Self, Vec<L10nDiagnostic>) {
        let mut diagnostics = Vec::new();
        let root = resolve_node(&self.root, catalog, locale, &mut diagnostics);
        (
            Self {
                version: self.version,
                root,
            },
            diagnostics,
        )
    }
}

fn resolve_node(
    node: &UiNode,
    catalog: &LocalizationCatalog,
    locale: &LocaleId,
    diagnostics: &mut Vec<L10nDiagnostic>,
) -> UiNode {
    let mut cloned = node.clone();
    cloned.widget = node.resolve_widget_text(catalog, locale, diagnostics);
    cloned.children = node
        .children
        .iter()
        .map(|child| resolve_node(child, catalog, locale, diagnostics))
        .collect();
    cloned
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
    if let Some(key) = &node.text_key {
        if key.trim().is_empty() || key.len() > MAX_L10N_KEY_BYTES || key.trim() != key {
            return Err(UiError::InvalidLocalization(node.id.clone()));
        }
    }
    if node.text_args.len() > MAX_TEXT_ARGS
        || node.text_args.iter().any(|(k, v)| {
            k.trim().is_empty()
                || k.len() > MAX_L10N_KEY_BYTES
                || k.trim() != k
                || v.len() > MAX_A11Y_LABEL_BYTES
        })
    {
        return Err(UiError::InvalidLocalization(node.id.clone()));
    }
    if let Some(label) = &node.a11y_label {
        if label.trim().is_empty() || label.len() > MAX_A11Y_LABEL_BYTES {
            return Err(UiError::InvalidA11y(node.id.clone()));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Widget;
    use crate::l10n::{L10nDiagnostic, LocaleId, LocalizationCatalog, StringTable};

    #[test]
    fn ui_tree_ron_round_trip_with_l10n_and_a11y_metadata() {
        let tree = UiTree::new(
            UiNode::new("root")
                .with_a11y_role(A11yRole::Region)
                .with_a11y_label("Main HUD")
                .with_children(vec![
                    UiNode::new("greeting")
                        .with_widget(Widget::Label("Fallback".into()))
                        .with_text_key("hud.greeting")
                        .with_text_arg("name", "Sam")
                        .with_a11y_role(A11yRole::Heading),
                    UiNode::new("ammo")
                        .with_widget(Widget::Label(String::new()))
                        .with_text_key("hud.ammo")
                        .with_text_count(1),
                    UiNode::new("btn")
                        .with_widget(Widget::Button("Action".into()))
                        .with_tab_index(0)
                        .with_disabled(true),
                    UiNode::new("secret")
                        .with_widget(Widget::Button("Hidden".into()))
                        .with_hidden(true),
                ]),
        );
        let ron_a = tree.to_ron().unwrap();
        let parsed = UiTree::from_ron(&ron_a).unwrap();
        assert_eq!(tree, parsed);
        assert_eq!(ron_a, parsed.to_ron().unwrap());

        // Default/legacy nodes omit l10n and a11y fields cleanly
        let legacy = UiTree::new(UiNode::new("plain"));
        let legacy_ron = legacy.to_ron().unwrap();
        assert!(!legacy_ron.contains("text_key"));
        assert!(!legacy_ron.contains("a11y_role"));
        assert!(!legacy_ron.contains("tab_index"));
        assert!(!legacy_ron.contains("disabled"));
        assert!(!legacy_ron.contains("hidden"));
    }

    #[test]
    fn ui_tree_resolve_localized_preserves_authored_keys_and_switches_locales() {
        let en = LocaleId::new("en").unwrap();
        let es = LocaleId::new("es").unwrap();
        let es_mx = LocaleId::new("es-MX").unwrap();

        let mut english = StringTable::new();
        english
            .insert_text("hud.greeting", "Hello, {name}!")
            .unwrap()
            .insert_plural("hud.ammo", "{count} shell", "{count} shells")
            .unwrap();
        let mut spanish = StringTable::new();
        spanish
            .insert_text("hud.greeting", "¡Hola, {name}!")
            .unwrap()
            .insert_plural("hud.ammo", "{count} cartucho", "{count} cartuchos")
            .unwrap();

        let mut catalog = LocalizationCatalog::new(en.clone());
        catalog.insert_table(en.clone(), english);
        catalog.insert_table(es, spanish);

        let authored = UiTree::new(UiNode::new("root").with_children(vec![
            UiNode::new("greeting")
                .with_widget(Widget::Label("Default".into()))
                .with_text_key("hud.greeting")
                .with_text_arg("name", "Ada"),
            UiNode::new("ammo_one")
                .with_widget(Widget::Label(String::new()))
                .with_text_key("hud.ammo")
                .with_text_count(1),
            UiNode::new("ammo_many")
                .with_widget(Widget::Label(String::new()))
                .with_text_key("hud.ammo")
                .with_text_count(4),
            UiNode::new("missing_with_fallback")
                .with_widget(Widget::Button("Keep Me".into()))
                .with_text_key("hud.missing"),
            UiNode::new("missing_empty")
                .with_widget(Widget::Label(String::new()))
                .with_text_key("hud.missing_empty"),
        ]));

        let (resolved_mx, diags_mx) = authored.resolve_localized(&catalog, &es_mx);
        assert_eq!(
            resolved_mx.root.children[0].widget,
            Widget::Label("¡Hola, Ada!".into())
        );
        assert_eq!(
            resolved_mx.root.children[0].text_key.as_deref(),
            Some("hud.greeting")
        );
        assert_eq!(
            resolved_mx.root.children[1].widget,
            Widget::Label("1 cartucho".into())
        );
        assert_eq!(
            resolved_mx.root.children[2].widget,
            Widget::Label("4 cartuchos".into())
        );
        assert_eq!(
            resolved_mx.root.children[3].widget,
            Widget::Button("Keep Me".into())
        );
        assert_eq!(
            resolved_mx.root.children[4].widget,
            Widget::Label("[missing:hud.missing_empty]".into())
        );
        assert_eq!(diags_mx.len(), 2);
        assert!(matches!(diags_mx[0], L10nDiagnostic::MissingKey { .. }));

        // Source tree remained untouched, and switching locale works directly from resolved_mx too
        assert_eq!(
            authored.root.children[0].widget,
            Widget::Label("Default".into())
        );
        let (resolved_en, _) = resolved_mx.resolve_localized(&catalog, &en);
        assert_eq!(
            resolved_en.root.children[0].widget,
            Widget::Label("Hello, Ada!".into())
        );
        assert_eq!(
            resolved_en.root.children[1].widget,
            Widget::Label("1 shell".into())
        );
        assert_eq!(
            resolved_en.root.children[2].widget,
            Widget::Label("4 shells".into())
        );
    }

    #[test]
    fn validation_rejects_bad_l10n_and_a11y_fields() {
        let bad_key = UiTree::new(UiNode::new("root").with_text_key("   "));
        assert!(matches!(
            bad_key.validate(),
            Err(UiError::InvalidLocalization(_))
        ));

        let bad_arg = UiTree::new(UiNode::new("root").with_text_arg(" ", "val"));
        assert!(matches!(
            bad_arg.validate(),
            Err(UiError::InvalidLocalization(_))
        ));

        let bad_a11y = UiTree::new(UiNode::new("root").with_a11y_label("   "));
        assert!(matches!(bad_a11y.validate(), Err(UiError::InvalidA11y(_))));
    }
}
