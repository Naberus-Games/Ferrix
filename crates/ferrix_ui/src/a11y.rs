//! Accessibility settings, WCAG 2.1 color contrast helpers, semantic roles,
//! high-contrast remapping, and keyboard focus navigation for `ferrix_ui`.
use crate::layout::{QuadInstance, Rect, SolvedNode};
use crate::tree::{PaintStyle, UiError};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Minimum supported user accessibility UI scale factor (`75%`).
pub const MIN_UI_SCALE: f32 = 0.75;
/// Maximum supported user accessibility UI scale factor (`250%`).
pub const MAX_UI_SCALE: f32 = 2.5;

/// WCAG 2.1 AA minimum contrast ratio for large text and non-text UI components.
pub const WCAG_AA_LARGE_RATIO: f32 = 3.0;
/// WCAG 2.1 AA minimum contrast ratio for normal body text.
pub const WCAG_AA_NORMAL_RATIO: f32 = 4.5;
/// WCAG 2.1 AAA minimum contrast ratio for large text.
pub const WCAG_AAA_LARGE_RATIO: f32 = 4.5;
/// WCAG 2.1 AAA minimum contrast ratio for normal body text.
pub const WCAG_AAA_NORMAL_RATIO: f32 = 7.0;

/// Semantic accessibility role attached to a [`crate::UiNode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum A11yRole {
    #[default]
    None,
    Button,
    Checkbox,
    Slider,
    TextInput,
    Heading,
    Region,
    List,
    ListItem,
    Menu,
    MenuItem,
    Alert,
    Status,
    Label,
    Dialog,
}

impl A11yRole {
    /// Returns `true` when no explicit semantic role is authored.
    #[must_use]
    pub const fn is_none(self) -> bool {
        matches!(self, Self::None)
    }

    /// Returns `true` for roles that represent interactive, focusable controls.
    #[must_use]
    pub const fn is_interactive(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::Checkbox
                | Self::Slider
                | Self::TextInput
                | Self::Menu
                | Self::MenuItem
        )
    }

    /// Infer a default role from a node's [`crate::Widget`] when `a11y_role` is [`Self::None`].
    #[must_use]
    pub const fn inferred_from_widget(widget: &crate::Widget) -> Self {
        match widget {
            crate::Widget::Panel => Self::None,
            crate::Widget::Label(_) => Self::Label,
            crate::Widget::Button(_) => Self::Button,
            crate::Widget::Slider(_) => Self::Slider,
            crate::Widget::Menu(_) => Self::Menu,
        }
    }
}

/// Target WCAG 2.1 contrast conformance level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WcagLevel {
    /// AA large text (>= 18pt / 14pt bold) or UI graphics/borders (`3.0:1`).
    AaLarge,
    /// AA normal text (`4.5:1`).
    AaNormal,
    /// AAA large text (`4.5:1`).
    AaaLarge,
    /// AAA normal text (`7.0:1`).
    AaaNormal,
}

impl WcagLevel {
    /// Minimum contrast ratio required for this WCAG level.
    #[must_use]
    pub const fn min_ratio(self) -> f32 {
        match self {
            Self::AaLarge => WCAG_AA_LARGE_RATIO,
            Self::AaNormal | Self::AaaLarge => WCAG_AA_NORMAL_RATIO,
            Self::AaaNormal => WCAG_AAA_NORMAL_RATIO,
        }
    }
}

/// Convert a single sRGB channel (`0.0..=1.0`) to linear luminance space.
#[must_use]
pub fn srgb_channel_to_linear(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert an optional sRGB RGBA color with node opacity to linear RGBA for GPU shaders.
#[must_use]
pub fn srgb_to_linear_rgba(color: Option<[f32; 4]>, opacity: f32) -> [f32; 4] {
    let Some([r, g, b, a]) = color else {
        return [0.0; 4];
    };
    [
        srgb_channel_to_linear(r),
        srgb_channel_to_linear(g),
        srgb_channel_to_linear(b),
        (a * opacity).clamp(0.0, 1.0),
    ]
}

/// Compute WCAG 2.1 relative luminance (`0.0..=1.0`) from sRGB `[r, g, b]` in `0.0..=1.0`.
#[must_use]
pub fn relative_luminance(rgb: [f32; 3]) -> f32 {
    let r = srgb_channel_to_linear(rgb[0]);
    let g = srgb_channel_to_linear(rgb[1]);
    let b = srgb_channel_to_linear(rgb[2]);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Alpha-composite sRGB foreground `fg` over sRGB background `bg`.
#[must_use]
pub fn composite_srgb(fg: [f32; 4], bg: [f32; 4]) -> [f32; 4] {
    let a = fg[3].clamp(0.0, 1.0);
    let inv = 1.0 - a;
    [
        (fg[0].clamp(0.0, 1.0) * a + bg[0].clamp(0.0, 1.0) * inv).clamp(0.0, 1.0),
        (fg[1].clamp(0.0, 1.0) * a + bg[1].clamp(0.0, 1.0) * inv).clamp(0.0, 1.0),
        (fg[2].clamp(0.0, 1.0) * a + bg[2].clamp(0.0, 1.0) * inv).clamp(0.0, 1.0),
        (a + bg[3].clamp(0.0, 1.0) * inv).clamp(0.0, 1.0),
    ]
}

/// Compute WCAG 2.1 contrast ratio (`1.0..=21.0`) between sRGB `fg` and `bg`.
///
/// Translucent foreground colors (`fg[3] < 1.0`) are composited over `bg` before computing
/// luminance.
#[must_use]
pub fn contrast_ratio(fg: [f32; 4], bg: [f32; 4]) -> f32 {
    let blended_fg = if fg[3] < 1.0 {
        composite_srgb(fg, bg)
    } else {
        fg
    };
    let l1 = relative_luminance([blended_fg[0], blended_fg[1], blended_fg[2]]);
    let l2 = relative_luminance([bg[0], bg[1], bg[2]]);
    let lighter = l1.max(l2);
    let darker = l1.min(l2);
    (lighter + 0.05) / (darker + 0.05)
}

/// Check whether `fg` over `bg` satisfies `level`'s minimum WCAG 2.1 contrast ratio.
#[must_use]
pub fn meets_wcag(fg: [f32; 4], bg: [f32; 4], level: WcagLevel) -> bool {
    contrast_ratio(fg, bg) >= level.min_ratio()
}

/// Return `fg` unchanged if it already achieves `min_ratio` over `bg`, otherwise choose
/// pure white or pure black (whichever yields higher WCAG contrast against `bg`).
#[must_use]
pub fn ensure_contrast(fg: [f32; 4], bg: [f32; 4], min_ratio: f32) -> [f32; 4] {
    if contrast_ratio(fg, bg) >= min_ratio {
        return fg;
    }
    let white = [1.0, 1.0, 1.0, 1.0];
    let black = [0.0, 0.0, 0.0, 1.0];
    if contrast_ratio(white, bg) >= contrast_ratio(black, bg) {
        white
    } else {
        black
    }
}

/// Color palette used when [`A11ySettings::high_contrast`] is enabled.
///
/// All surface/foreground/border pairings in the default palette exceed WCAG 2.1 AAA (`>= 7.0:1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HighContrastPalette {
    /// Background fill for non-interactive panels (`sRGB RGBA`).
    pub surface: [f32; 4],
    /// Background fill for interactive widgets (`sRGB RGBA`).
    pub interactive_surface: [f32; 4],
    /// Primary text and glyph foreground (`sRGB RGBA`).
    pub foreground: [f32; 4],
    /// Border color for non-interactive panels (`sRGB RGBA`).
    pub border: [f32; 4],
    /// Border color for interactive controls (`sRGB RGBA`).
    pub interactive_border: [f32; 4],
    /// High-visibility accent color for active fills (e.g., slider progress).
    pub accent: [f32; 4],
    /// Minimum border thickness in logical pixels in high-contrast mode.
    pub min_border_width: f32,
}

impl Default for HighContrastPalette {
    fn default() -> Self {
        Self {
            surface: [0.03, 0.03, 0.05, 1.0],
            interactive_surface: [0.06, 0.06, 0.1, 1.0],
            foreground: [1.0, 1.0, 1.0, 1.0],
            border: [0.92, 0.94, 0.98, 1.0],
            interactive_border: [1.0, 0.92, 0.16, 1.0],
            accent: [0.2, 0.94, 1.0, 1.0],
            min_border_width: 2.0,
        }
    }
}

impl HighContrastPalette {
    /// Remap a node's [`PaintStyle`] to high-contrast colors while preserving geometry and
    /// hidden (`opacity <= 0.0`) visibility.
    #[must_use]
    pub fn remap_paint(&self, style: PaintStyle, is_interactive: bool) -> PaintStyle {
        if style.opacity <= 0.0 {
            return style;
        }
        let has_fill = style.fill.is_some_and(|c| c[3] > 0.0);
        let has_border = style.border_color.is_some_and(|c| c[3] > 0.0) && style.border_width > 0.0;

        let fill = if has_fill || is_interactive {
            Some(if is_interactive {
                self.interactive_surface
            } else {
                self.surface
            })
        } else {
            None
        };

        let (border_color, border_width) = if has_border || is_interactive || has_fill {
            let color = if is_interactive {
                self.interactive_border
            } else {
                self.border
            };
            (Some(color), style.border_width.max(self.min_border_width))
        } else {
            (None, 0.0)
        };

        PaintStyle {
            fill,
            border_color,
            border_width,
            radius: style.radius,
            opacity: 1.0,
        }
    }
}

/// Visual styling for the SDF keyboard focus ring emitted in the native HUD pass.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FocusRingStyle {
    /// Whether to draw a focus indicator ring around the keyboard-focused node.
    pub enabled: bool,
    /// Focus ring stroke color in standard mode (`sRGB RGBA`).
    pub color: [f32; 4],
    /// Focus ring stroke color in high-contrast mode (`sRGB RGBA`).
    pub high_contrast_color: [f32; 4],
    /// Ring stroke width in logical pixels.
    pub width: f32,
    /// Outward offset from node bounds in logical pixels.
    pub offset: f32,
    /// Extra corner radius added to the node's corner radius in logical pixels.
    pub radius_extra: f32,
}

impl Default for FocusRingStyle {
    fn default() -> Self {
        Self {
            enabled: true,
            color: [0.28, 0.86, 1.0, 1.0],
            high_contrast_color: [1.0, 0.92, 0.0, 1.0],
            width: 2.5,
            offset: 2.0,
            radius_extra: 2.0,
        }
    }
}

/// Runtime accessibility preferences applied during layout solving and HUD repainting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct A11ySettings {
    /// User UI scale multiplier clamped to [`MIN_UI_SCALE`]`..=`[`MAX_UI_SCALE`] (`0.75..=2.5`).
    pub ui_scale: f32,
    /// Remap surfaces, borders, and widget foregrounds to WCAG AAA high-contrast colors.
    pub high_contrast: bool,
    /// Prefer instant state transitions and suppress non-essential UI motion.
    pub reduced_motion: bool,
    /// Focus-ring stroke configuration for keyboard navigation.
    pub focus_ring: FocusRingStyle,
    /// Palette used when `high_contrast` is enabled.
    pub high_contrast_palette: HighContrastPalette,
}

impl Default for A11ySettings {
    fn default() -> Self {
        Self {
            ui_scale: 1.0,
            high_contrast: false,
            reduced_motion: false,
            focus_ring: FocusRingStyle::default(),
            high_contrast_palette: HighContrastPalette::default(),
        }
    }
}

impl A11ySettings {
    /// Create default accessibility settings (`ui_scale = 1.0`, standard contrast).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder helper to set `ui_scale` (clamped into `0.75..=2.5`, falling back to `1.0` for NaN).
    #[must_use]
    pub fn with_ui_scale(mut self, scale: f32) -> Self {
        self.ui_scale = clamp_ui_scale(scale);
        self
    }

    /// Builder helper to enable or disable high-contrast remapping.
    #[must_use]
    pub const fn with_high_contrast(mut self, enabled: bool) -> Self {
        self.high_contrast = enabled;
        self
    }

    /// Builder helper to enable or disable reduced motion.
    #[must_use]
    pub const fn with_reduced_motion(mut self, enabled: bool) -> Self {
        self.reduced_motion = enabled;
        self
    }

    /// Builder helper to customize focus-ring styling.
    #[must_use]
    pub const fn with_focus_ring(mut self, focus_ring: FocusRingStyle) -> Self {
        self.focus_ring = focus_ring;
        self
    }

    /// Return `ui_scale` safely clamped to `0.75..=2.5`.
    #[must_use]
    pub fn clamped_ui_scale(&self) -> f32 {
        clamp_ui_scale(self.ui_scale)
    }

    /// Combined physical pixel scale factor (`display_scale * clamped_ui_scale`).
    #[must_use]
    pub fn effective_scale(&self, display_scale: f32) -> f32 {
        let base = if display_scale.is_finite() {
            display_scale.max(0.25)
        } else {
            1.0
        };
        base * self.clamped_ui_scale()
    }

    /// Effective focus-ring sRGB color taking `high_contrast` into account.
    #[must_use]
    pub const fn effective_focus_ring_color(&self) -> [f32; 4] {
        if self.high_contrast {
            self.focus_ring.high_contrast_color
        } else {
            self.focus_ring.color
        }
    }

    /// Validate all numeric and color fields in these settings.
    ///
    /// # Errors
    /// Returns [`UiError::InvalidNumber`] if `ui_scale` is outside `0.75..=2.5` or any
    /// color/dimension field is invalid.
    pub fn validate(&self) -> Result<(), UiError> {
        let bad = |field: &'static str| UiError::InvalidNumber {
            id: "a11y_settings".to_string(),
            field,
        };
        if !self.ui_scale.is_finite() || !(MIN_UI_SCALE..=MAX_UI_SCALE).contains(&self.ui_scale) {
            return Err(bad("ui_scale"));
        }
        if !valid_rgba(self.focus_ring.color) {
            return Err(bad("focus_ring.color"));
        }
        if !valid_rgba(self.focus_ring.high_contrast_color) {
            return Err(bad("focus_ring.high_contrast_color"));
        }
        if !self.focus_ring.width.is_finite() || self.focus_ring.width < 0.0 {
            return Err(bad("focus_ring.width"));
        }
        if !self.focus_ring.offset.is_finite() || self.focus_ring.offset < 0.0 {
            return Err(bad("focus_ring.offset"));
        }
        if !self.focus_ring.radius_extra.is_finite() || self.focus_ring.radius_extra < 0.0 {
            return Err(bad("focus_ring.radius_extra"));
        }
        let p = &self.high_contrast_palette;
        for (color, field) in [
            (p.surface, "high_contrast_palette.surface"),
            (
                p.interactive_surface,
                "high_contrast_palette.interactive_surface",
            ),
            (p.foreground, "high_contrast_palette.foreground"),
            (p.border, "high_contrast_palette.border"),
            (
                p.interactive_border,
                "high_contrast_palette.interactive_border",
            ),
            (p.accent, "high_contrast_palette.accent"),
        ] {
            if !valid_rgba(color) {
                return Err(bad(field));
            }
        }
        if !p.min_border_width.is_finite() || p.min_border_width < 0.0 {
            return Err(bad("high_contrast_palette.min_border_width"));
        }
        Ok(())
    }
}

fn clamp_ui_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE)
    } else {
        1.0
    }
}

fn valid_rgba(color: [f32; 4]) -> bool {
    color
        .iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
}

/// Keyboard focus movement command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusDirection {
    /// Forward sequential traversal (`Tab`).
    Next,
    /// Reverse sequential traversal (`Shift+Tab`).
    Previous,
    /// Spatial navigation upward (`ArrowUp`).
    Up,
    /// Spatial navigation downward (`ArrowDown`).
    Down,
    /// Spatial navigation leftward (`ArrowLeft`).
    Left,
    /// Spatial navigation rightward (`ArrowRight`).
    Right,
}

/// Manages keyboard focus state, sequential and directional traversal, and SDF focus-ring
/// emission without requiring a Taffy layout re-solve when only focus changes.
#[derive(Debug, Clone, Default)]
pub struct FocusManager {
    focused: Option<String>,
    dirty: bool,
}

impl FocusManager {
    /// Create a focus manager with no active focus.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stable identifier of the currently focused node, if any.
    #[must_use]
    pub fn focused(&self) -> Option<&str> {
        self.focused.as_deref()
    }

    /// Consume and return whether focus changed since the last repaint.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Clear focus, returning `true` if a node was previously focused.
    pub fn clear(&mut self) -> bool {
        if self.focused.take().is_some() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Programmatically focus `id` if it exists in `nodes` and is enabled, visible, and
    /// focusable (including nodes with negative `tab_index`).
    pub fn focus(&mut self, nodes: &[SolvedNode], id: &str) -> bool {
        let Some(node) = nodes.iter().find(|n| n.id == id) else {
            return false;
        };
        if !node.is_programmatically_focusable() {
            return false;
        }
        if self.focused.as_deref() != Some(id) {
            self.focused = Some(id.to_string());
            self.dirty = true;
        }
        true
    }

    /// Ensure the currently focused node still exists and remains focusable after a layout
    /// update. Clears focus and returns `true` if focus was invalidated.
    pub fn reconcile(&mut self, nodes: &[SolvedNode]) -> bool {
        let Some(current) = self.focused.as_deref() else {
            return false;
        };
        let still_valid = nodes
            .iter()
            .any(|n| n.id == current && n.is_programmatically_focusable());
        if still_valid {
            false
        } else {
            self.focused = None;
            self.dirty = true;
            true
        }
    }

    /// Compute the deterministic sequential Tab order across `nodes`.
    ///
    /// Ordering rules:
    /// - Hidden, disabled, zero-opacity, or fully clipped nodes are skipped.
    /// - Nodes with `tab_index: Some(i)` where `i < 0` are excluded from Tab cycling
    ///   (but remain focusable via [`Self::focus`]).
    /// - Nodes with explicit non-negative `tab_index: Some(i)` come first in ascending `i`
    ///   order (ties broken by pre-order document position).
    /// - Interactive nodes with `tab_index: None` follow in document order.
    #[must_use]
    pub fn tab_order<'a>(&self, nodes: &'a [SolvedNode]) -> Vec<&'a SolvedNode> {
        let mut candidates: Vec<(usize, &'a SolvedNode)> = nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.is_tab_focusable())
            .collect();
        candidates.sort_by(|(idx_a, a), (idx_b, b)| {
            let key_a = match a.tab_index {
                Some(t) => (0u8, t, *idx_a),
                None => (1u8, 0, *idx_a),
            };
            let key_b = match b.tab_index {
                Some(t) => (0u8, t, *idx_b),
                None => (1u8, 0, *idx_b),
            };
            key_a.cmp(&key_b)
        });
        candidates.into_iter().map(|(_, n)| n).collect()
    }

    /// Advance focus forward (`Tab`), wrapping from the last focusable node to the first.
    pub fn tab_next(&mut self, nodes: &[SolvedNode]) -> Option<&str> {
        self.step_tab(nodes, true)
    }

    /// Move focus backward (`Shift+Tab`), wrapping from the first focusable node to the last.
    pub fn tab_prev(&mut self, nodes: &[SolvedNode]) -> Option<&str> {
        self.step_tab(nodes, false)
    }

    /// Move focus according to `direction` (`Next`/`Previous` for Tab/Shift+Tab, or
    /// `Up`/`Down`/`Left`/`Right` for spatial directional navigation).
    pub fn navigate(&mut self, nodes: &[SolvedNode], direction: FocusDirection) -> Option<&str> {
        match direction {
            FocusDirection::Next => self.tab_next(nodes),
            FocusDirection::Previous => self.tab_prev(nodes),
            FocusDirection::Up
            | FocusDirection::Down
            | FocusDirection::Left
            | FocusDirection::Right => self.step_directional(nodes, direction),
        }
    }

    /// Build the SDF focus-ring [`QuadInstance`] for the currently focused node, if visible
    /// and enabled in `settings`.
    #[must_use]
    pub fn focus_ring_quad(
        &self,
        nodes: &[SolvedNode],
        settings: &A11ySettings,
        scale: f32,
    ) -> Option<QuadInstance> {
        if !settings.focus_ring.enabled {
            return None;
        }
        let id = self.focused.as_deref()?;
        let node = nodes.iter().find(|n| n.id == id)?;
        if !node.is_programmatically_focusable() {
            return None;
        }
        let safe_scale = if scale.is_finite() {
            scale.max(0.25)
        } else {
            1.0
        };
        let border_width = (settings.focus_ring.width.max(1.0) * safe_scale).max(1.0);
        let offset = settings.focus_ring.offset.max(0.0) * safe_scale;
        let raw = Rect {
            x: node.bounds.x - offset,
            y: node.bounds.y - offset,
            width: node.bounds.width + offset * 2.0,
            height: node.bounds.height + offset * 2.0,
        };
        let ring = raw.intersect(node.clip);
        if ring.width <= 0.0 || ring.height <= 0.0 {
            return None;
        }
        let base_radius = node.background.map_or(0.0, |bg| bg.metrics[0]);
        let max_radius = 0.5 * ring.width.min(ring.height);
        let radius = (base_radius + settings.focus_ring.radius_extra.max(0.0) * safe_scale)
            .clamp(0.0, max_radius);
        let border_color =
            srgb_to_linear_rgba(Some(settings.effective_focus_ring_color()), node.opacity);
        if border_color[3] <= 0.0 {
            return None;
        }
        Some(QuadInstance {
            rect: [ring.x, ring.y, ring.width, ring.height],
            clip: [
                node.clip.x,
                node.clip.y,
                node.clip.x + node.clip.width,
                node.clip.y + node.clip.height,
            ],
            fill: [0.0; 4],
            border_color,
            metrics: [radius, border_width, 0.0, 0.0],
        })
    }

    /// Append the SDF focus-ring quad (if any) to `out`. Returns `true` if a quad was pushed.
    pub fn emit_focus_ring(
        &self,
        nodes: &[SolvedNode],
        settings: &A11ySettings,
        scale: f32,
        out: &mut Vec<QuadInstance>,
    ) -> bool {
        if let Some(quad) = self.focus_ring_quad(nodes, settings, scale) {
            out.push(quad);
            true
        } else {
            false
        }
    }

    fn step_tab(&mut self, nodes: &[SolvedNode], forward: bool) -> Option<&str> {
        let order = self.tab_order(nodes);
        if order.is_empty() {
            self.clear();
            return None;
        }
        let next_idx = match self
            .focused
            .as_deref()
            .and_then(|id| order.iter().position(|n| n.id == id))
        {
            Some(pos) => {
                if forward {
                    (pos + 1) % order.len()
                } else {
                    (pos + order.len() - 1) % order.len()
                }
            }
            None => {
                if forward {
                    0
                } else {
                    order.len() - 1
                }
            }
        };
        let target_id = order[next_idx].id.as_str();
        if self.focused.as_deref() != Some(target_id) {
            self.focused = Some(target_id.to_string());
            self.dirty = true;
        }
        self.focused.as_deref()
    }

    fn step_directional(&mut self, nodes: &[SolvedNode], dir: FocusDirection) -> Option<&str> {
        let order = self.tab_order(nodes);
        if order.is_empty() {
            self.clear();
            return None;
        }
        let Some(current_id) = self.focused.as_deref() else {
            let first = order[0].id.clone();
            self.focused = Some(first);
            self.dirty = true;
            return self.focused.as_deref();
        };
        let Some(current) = nodes
            .iter()
            .find(|n| n.id == current_id && n.is_programmatically_focusable())
        else {
            let first = order[0].id.clone();
            self.focused = Some(first);
            self.dirty = true;
            return self.focused.as_deref();
        };

        let cur = current.bounds.intersect(current.clip);
        let cur_center = [cur.x + cur.width * 0.5, cur.y + cur.height * 0.5];

        let mut best: Option<(f32, usize, &str)> = None;
        for (doc_idx, cand_node) in order.iter().enumerate() {
            if cand_node.id == current.id {
                continue;
            }
            let cand = cand_node.bounds.intersect(cand_node.clip);
            let cand_center = [cand.x + cand.width * 0.5, cand.y + cand.height * 0.5];
            let dx = cand_center[0] - cur_center[0];
            let dy = cand_center[1] - cur_center[1];

            let (primary_dist, primary_gap, perp_gap) = match dir {
                FocusDirection::Right => (
                    dx,
                    (cand.x - (cur.x + cur.width)).max(0.0),
                    interval_gap(cur.y, cur.y + cur.height, cand.y, cand.y + cand.height),
                ),
                FocusDirection::Left => (
                    -dx,
                    (cur.x - (cand.x + cand.width)).max(0.0),
                    interval_gap(cur.y, cur.y + cur.height, cand.y, cand.y + cand.height),
                ),
                FocusDirection::Down => (
                    dy,
                    (cand.y - (cur.y + cur.height)).max(0.0),
                    interval_gap(cur.x, cur.x + cur.width, cand.x, cand.x + cand.width),
                ),
                FocusDirection::Up => (
                    -dy,
                    (cur.y - (cand.y + cand.height)).max(0.0),
                    interval_gap(cur.x, cur.x + cur.width, cand.x, cand.x + cand.width),
                ),
                FocusDirection::Next | FocusDirection::Previous => unreachable!(),
            };

            if primary_dist <= 0.5 {
                continue;
            }
            if perp_gap > primary_dist * 3.0 {
                continue;
            }
            let center_dist = dx.hypot(dy);
            let score = primary_gap + 2.5 * perp_gap + 0.1 * center_dist;
            let replace = match best {
                None => true,
                Some((best_score, best_idx, _)) => match score.total_cmp(&best_score) {
                    Ordering::Less => true,
                    Ordering::Equal => doc_idx < best_idx,
                    Ordering::Greater => false,
                },
            };
            if replace {
                best = Some((score, doc_idx, cand_node.id.as_str()));
            }
        }

        if let Some((_, _, target_id)) = best {
            if self.focused.as_deref() != Some(target_id) {
                self.focused = Some(target_id.to_string());
                self.dirty = true;
            }
        }
        self.focused.as_deref()
    }
}

/// Gap between two 1D intervals `[a0, a1]` and `[b0, b1]`, or `0.0` if they overlap.
fn interval_gap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    if a1 < b0 {
        b0 - a1
    } else if b1 < a0 {
        a0 - b1
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wcag_contrast_ratio_matches_reference_values() {
        let white = [1.0, 1.0, 1.0, 1.0];
        let black = [0.0, 0.0, 0.0, 1.0];
        let ratio = contrast_ratio(white, black);
        assert!((ratio - 21.0).abs() < 1e-3);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 1e-4);
        assert!(meets_wcag(white, black, WcagLevel::AaaNormal));
        assert!(!meets_wcag(
            [0.5, 0.5, 0.5, 1.0],
            white,
            WcagLevel::AaNormal
        ));
        // #767676 on white is the canonical WCAG AA 4.54:1 boundary
        let gray_ch = f32::from(0x76u8) / 255.0;
        let gray = [gray_ch, gray_ch, gray_ch, 1.0];
        let gray_ratio = contrast_ratio(gray, white);
        assert!((gray_ratio - 4.54).abs() < 0.05);
        assert!(meets_wcag(gray, white, WcagLevel::AaNormal));
        assert!(!meets_wcag(gray, white, WcagLevel::AaaNormal));

        // Translucent foreground is composited over background
        let faint_white = [1.0, 1.0, 1.0, 0.2];
        assert!(contrast_ratio(faint_white, black) < contrast_ratio(white, black));
    }

    #[test]
    fn high_contrast_palette_and_remapping_guarantee_aaa() {
        let palette = HighContrastPalette::default();
        assert!(meets_wcag(
            palette.foreground,
            palette.surface,
            WcagLevel::AaaNormal
        ));
        assert!(meets_wcag(
            palette.foreground,
            palette.interactive_surface,
            WcagLevel::AaaNormal
        ));
        assert!(meets_wcag(
            palette.interactive_border,
            palette.interactive_surface,
            WcagLevel::AaaNormal
        ));
        assert!(meets_wcag(
            palette.accent,
            palette.interactive_surface,
            WcagLevel::AaaNormal
        ));

        let low_contrast = PaintStyle {
            fill: Some([0.45, 0.46, 0.48, 0.5]),
            border_color: Some([0.5, 0.5, 0.52, 0.6]),
            border_width: 1.0,
            radius: 6.0,
            opacity: 0.7,
        };
        let remapped = palette.remap_paint(low_contrast, true);
        assert_eq!(remapped.fill, Some(palette.interactive_surface));
        assert_eq!(remapped.border_color, Some(palette.interactive_border));
        assert!(remapped.border_width >= palette.min_border_width);
        assert!((remapped.radius - 6.0).abs() < f32::EPSILON);
        assert!((remapped.opacity - 1.0).abs() < f32::EPSILON);

        // Hidden paint remains hidden
        let hidden = PaintStyle {
            opacity: 0.0,
            ..low_contrast
        };
        assert!((palette.remap_paint(hidden, true).opacity).abs() < f32::EPSILON);

        // ensure_contrast boosts poor foreground colors to meet threshold
        let boosted = ensure_contrast([0.4, 0.4, 0.4, 1.0], [0.35, 0.35, 0.35, 1.0], 7.0);
        assert!(contrast_ratio(boosted, [0.35, 0.35, 0.35, 1.0]) >= 4.5);
    }

    #[test]
    fn settings_clamp_and_validate_ui_scale() {
        let low = A11ySettings::new().with_ui_scale(0.1);
        assert!((low.ui_scale - MIN_UI_SCALE).abs() < f32::EPSILON);
        let high = A11ySettings::new().with_ui_scale(9.0);
        assert!((high.ui_scale - MAX_UI_SCALE).abs() < f32::EPSILON);
        let nan = A11ySettings::new().with_ui_scale(f32::NAN);
        assert!((nan.ui_scale - 1.0).abs() < f32::EPSILON);
        assert!((high.effective_scale(2.0) - 5.0).abs() < f32::EPSILON);
        assert!(high.validate().is_ok());

        let invalid = A11ySettings {
            ui_scale: 3.0,
            ..A11ySettings::default()
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn focus_manager_tab_cycling_order_and_skipping_disabled_hidden_nodes() {
        use crate::{Dim, Direction, LayoutEngine, LayoutStyle, UiNode, UiTree, Widget};

        let sized_btn = |id: &str, label: &str| {
            UiNode::new(id)
                .with_layout(LayoutStyle {
                    width: Dim::Px(100.0),
                    height: Dim::Px(30.0),
                    ..LayoutStyle::default()
                })
                .with_widget(Widget::Button(label.into()))
        };

        let tree = UiTree::new(
            UiNode::new("root")
                .with_layout(LayoutStyle {
                    direction: Direction::Column,
                    width: Dim::Px(400.0),
                    height: Dim::Px(400.0),
                    ..LayoutStyle::default()
                })
                .with_children(vec![
                    sized_btn("auto_first", "Auto"),
                    sized_btn("explicit_two", "Two").with_tab_index(2),
                    UiNode::new("explicit_zero")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(100.0),
                            height: Dim::Px(30.0),
                            ..LayoutStyle::default()
                        })
                        .with_a11y_role(A11yRole::Region)
                        .with_tab_index(0),
                    sized_btn("programmatic_only", "Modal").with_tab_index(-1),
                    sized_btn("disabled_btn", "Disabled").with_disabled(true),
                    UiNode::new("disabled_group")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(100.0),
                            height: Dim::Px(30.0),
                            ..LayoutStyle::default()
                        })
                        .with_disabled(true)
                        .with_children(vec![sized_btn("disabled_child", "Disabled Child")]),
                    sized_btn("hidden_btn", "Hidden").with_hidden(true),
                    sized_btn("zero_opacity", "Invisible").with_style(PaintStyle {
                        opacity: 0.0,
                        ..PaintStyle::default()
                    }),
                ]),
        );

        let mut engine = LayoutEngine::new();
        engine.solve(&tree, 400, 400, 1.0).unwrap();
        let mut focus = FocusManager::new();

        // Tab order: explicit non-negative tab_index ascending (0, 2), then unindexed interactive.
        let order: Vec<&str> = focus
            .tab_order(engine.nodes())
            .into_iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(order, vec!["explicit_zero", "explicit_two", "auto_first"]);

        // Tab cycling wraps cleanly
        assert_eq!(focus.tab_next(engine.nodes()), Some("explicit_zero"));
        assert_eq!(focus.tab_next(engine.nodes()), Some("explicit_two"));
        assert_eq!(focus.tab_next(engine.nodes()), Some("auto_first"));
        assert_eq!(focus.tab_next(engine.nodes()), Some("explicit_zero"));

        // Shift+Tab wraps backward
        assert_eq!(focus.tab_prev(engine.nodes()), Some("auto_first"));
        assert_eq!(focus.tab_prev(engine.nodes()), Some("explicit_two"));

        // Programmatic focus works for tab_index = -1, rejected for disabled/hidden/zero-opacity
        assert!(focus.focus(engine.nodes(), "programmatic_only"));
        assert_eq!(focus.focused(), Some("programmatic_only"));
        assert!(!focus.focus(engine.nodes(), "disabled_btn"));
        assert!(!focus.focus(engine.nodes(), "disabled_child"));
        assert!(!focus.focus(engine.nodes(), "hidden_btn"));
        assert!(!focus.focus(engine.nodes(), "zero_opacity"));
    }

    #[test]
    fn focus_manager_directional_navigation_and_reconcile() {
        use crate::{Dim, Edges, LayoutEngine, LayoutStyle, Position, UiNode, UiTree, Widget};

        let make_btn = |id: &str, x: f32, y: f32, disabled: bool| {
            UiNode::new(id)
                .with_layout(LayoutStyle {
                    position: Position::Absolute,
                    width: Dim::Px(80.0),
                    height: Dim::Px(30.0),
                    inset: Edges {
                        left: Some(x),
                        top: Some(y),
                        right: None,
                        bottom: None,
                    },
                    ..LayoutStyle::default()
                })
                .with_widget(Widget::Button(id.into()))
                .with_disabled(disabled)
        };

        let tree = UiTree::new(
            UiNode::new("root")
                .with_layout(LayoutStyle {
                    width: Dim::Px(500.0),
                    height: Dim::Px(300.0),
                    ..LayoutStyle::default()
                })
                .with_children(vec![
                    make_btn("top_left", 20.0, 20.0, false),
                    make_btn("top_right", 200.0, 20.0, false),
                    make_btn("mid_disabled", 20.0, 80.0, true),
                    make_btn("bot_left", 20.0, 140.0, false),
                    make_btn("bot_right", 200.0, 140.0, false),
                ]),
        );

        let mut engine = LayoutEngine::new();
        engine.solve(&tree, 500, 300, 1.0).unwrap();
        let mut focus = FocusManager::new();

        assert!(focus.focus(engine.nodes(), "top_left"));
        assert_eq!(
            focus.navigate(engine.nodes(), FocusDirection::Right),
            Some("top_right")
        );
        // No candidate further right -> keeps focus without marking dirty
        let _ = focus.take_dirty();
        assert_eq!(
            focus.navigate(engine.nodes(), FocusDirection::Right),
            Some("top_right")
        );
        assert!(!focus.take_dirty());

        assert_eq!(
            focus.navigate(engine.nodes(), FocusDirection::Down),
            Some("bot_right")
        );
        assert_eq!(
            focus.navigate(engine.nodes(), FocusDirection::Left),
            Some("bot_left")
        );
        // Up skips mid_disabled and lands on top_left
        assert_eq!(
            focus.navigate(engine.nodes(), FocusDirection::Up),
            Some("top_left")
        );

        // Focus ring switches color under high contrast and respects disabled flag
        let std_ring = focus
            .focus_ring_quad(engine.nodes(), &A11ySettings::new(), 1.0)
            .unwrap();
        let hc_ring = focus
            .focus_ring_quad(
                engine.nodes(),
                &A11ySettings::new().with_high_contrast(true),
                1.0,
            )
            .unwrap();
        assert_ne!(std_ring.border_color, hc_ring.border_color);
        let no_ring = A11ySettings::new().with_focus_ring(FocusRingStyle {
            enabled: false,
            ..FocusRingStyle::default()
        });
        assert!(
            focus
                .focus_ring_quad(engine.nodes(), &no_ring, 1.0)
                .is_none()
        );

        // Reconcile clears focus when the focused node becomes hidden
        let mut updated = tree;
        updated.root.children[0].hidden = true;
        engine.solve(&updated, 500, 300, 1.0).unwrap();
        assert!(focus.reconcile(engine.nodes()));
        assert_eq!(focus.focused(), None);
        assert!(focus.take_dirty());
    }
}
