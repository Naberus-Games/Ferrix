//! Pointer routing, keyboard activation, and retained values, independent of window and GPU APIs.
use crate::a11y::{
    A11ySettings, FocusManager, WCAG_AAA_NORMAL_RATIO, ensure_contrast, srgb_to_linear_rgba,
};
use crate::{LayoutEngine, QuadInstance, Rect, SolvedNode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub enum Widget {
    #[default]
    Panel,
    Label(String),
    Button(String),
    Slider(f32),
    Menu(Vec<String>),
}
impl Widget {
    pub(crate) fn is_panel(&self) -> bool {
        matches!(self, Self::Panel)
    }
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Panel => true,
            Self::Label(s) | Self::Button(s) => s.len() <= 512,
            Self::Slider(v) => (0.0..=1.0).contains(v),
            Self::Menu(items) => {
                (1..=16).contains(&items.len())
                    && items.iter().all(|s| !s.trim().is_empty() && s.len() <= 128)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pointer {
    Move(f32, f32),
    Down,
    Up,
    Cancel,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiAction<'a> {
    Click(&'a str),
    Changed(&'a str, f32),
    Selected(&'a str, usize),
}

#[derive(Default)]
pub struct UiState {
    dirty: bool,
    cursor: Option<(f32, f32)>,
    pressed: Option<(String, Option<usize>)>,
    open: Option<String>,
    values: BTreeMap<String, f32>,
    choices: BTreeMap<String, usize>,
}

fn row(n: &SolvedNode, i: usize) -> Rect {
    let b = n.bounds;
    let offset = f32::from(u16::try_from(i + 1).unwrap_or_default()) * b.height;
    let count = if let Widget::Menu(v) = &n.widget {
        v.len()
    } else {
        0
    };
    let below = n.clip.y + n.clip.height - b.y - b.height;
    let above = b.y - n.clip.y;
    let up =
        below < b.height * f32::from(u16::try_from(count).unwrap_or_default()) && above > below;
    Rect {
        y: if up { b.y - offset } else { b.y + offset },
        ..b
    }
}

impl UiState {
    /// Consume the repaint flag after batching input events.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
    fn hit<'a>(&self, nodes: &'a [SolvedNode]) -> Option<(&'a SolvedNode, Option<usize>)> {
        let (x, y) = self.cursor?;
        if let Some(id) = &self.open {
            let n = nodes
                .iter()
                .find(|n| n.id == *id && !n.hidden && !n.disabled)?;
            if let Widget::Menu(items) = &n.widget {
                for i in 0..items.len() {
                    if row(n, i).intersect(n.clip).contains(x, y) {
                        return Some((n, Some(i)));
                    }
                }
            }
            return n
                .bounds
                .intersect(n.clip)
                .contains(x, y)
                .then_some((n, None));
        }
        nodes
            .iter()
            .rev()
            .find(|n| {
                !n.hidden
                    && !n.disabled
                    && n.opacity > 0.
                    && matches!(
                        n.widget,
                        Widget::Button(_) | Widget::Slider(_) | Widget::Menu(_)
                    )
                    && n.bounds.intersect(n.clip).contains(x, y)
            })
            .map(|n| (n, None))
    }

    /// Send physical cursor coordinates before Down/Up. Reset state when replacing the tree.
    /// Returns whether the HUD consumed the input and an optional application action.
    pub fn pointer<'a>(
        &mut self,
        layout: &'a LayoutEngine,
        event: Pointer,
    ) -> (bool, Option<UiAction<'a>>) {
        let nodes = layout.nodes();
        let old = self.hit(nodes).map(|(n, i)| (&n.id, i));
        self.dirty |= !matches!(event, Pointer::Move(..))
            && (old.is_some() || self.pressed.is_some() || self.open.is_some());
        if event == Pointer::Cancel {
            let consumed = self.open.is_some() || self.pressed.is_some();
            self.open = None;
            self.pressed = None;
            self.cursor = None;
            return (consumed, None);
        }
        if let Pointer::Move(x, y) = event {
            self.cursor = Some((x, y));
        }
        let hit = self.hit(nodes);
        self.dirty |= old != hit.map(|(n, i)| (&n.id, i));
        if event == Pointer::Down {
            self.pressed = hit.map(|(n, i)| (n.id.clone(), i));
            if hit.is_none() {
                return (self.open.take().is_some(), None);
            }
        }
        let Some((id, index)) = &self.pressed else {
            return (hit.is_some(), None);
        };
        let Some(n) = layout.find(id) else {
            self.pressed = None;
            return (true, None);
        };
        let mut action = None;
        if let (Widget::Slider(initial), Some((x, _))) = (&n.widget, self.cursor) {
            let value = ((x - n.bounds.x) / n.bounds.width).clamp(0., 1.);
            if value.is_finite() {
                if event == Pointer::Down {
                    self.values.entry(n.id.clone()).or_insert(*initial);
                }
                let Some(current) = self.values.get_mut(id) else {
                    return (true, None);
                };
                if current.to_bits() != value.to_bits() {
                    self.dirty = true;
                    *current = value;
                    action = Some(UiAction::Changed(&n.id, value));
                }
            }
        }
        if event == Pointer::Up {
            if hit.is_some_and(|(h, i)| h.id == *id && i == *index) {
                match (&n.widget, *index) {
                    (Widget::Button(_), _) => action = Some(UiAction::Click(&n.id)),
                    (Widget::Menu(_), Some(i)) => {
                        self.choices.insert(n.id.clone(), i);
                        self.open = None;
                        action = Some(UiAction::Selected(&n.id, i));
                    }
                    (Widget::Menu(_), None) => {
                        self.open = self.open.is_none().then(|| n.id.clone());
                    }
                    _ => {}
                }
            }
            self.pressed = None;
        }
        (true, action)
    }

    /// Trigger keyboard activation (`Enter` / `Space`) on the currently focused node.
    pub fn activate_focused<'a>(
        &mut self,
        layout: &'a LayoutEngine,
        focus: &FocusManager,
    ) -> Option<UiAction<'a>> {
        let id = focus.focused()?;
        let n = layout.find(id)?;
        if !n.is_programmatically_focusable() {
            return None;
        }
        match &n.widget {
            Widget::Button(_) => {
                self.dirty = true;
                Some(UiAction::Click(&n.id))
            }
            Widget::Menu(items) if !items.is_empty() => {
                let next = (self.choices.get(&n.id).copied().unwrap_or(0) + 1) % items.len();
                self.choices.insert(n.id.clone(), next);
                self.dirty = true;
                Some(UiAction::Selected(&n.id, next))
            }
            _ => None,
        }
    }

    /// Adjust a keyboard-focused slider by `delta` (clamped to `0.0..=1.0`).
    pub fn adjust_focused_slider<'a>(
        &mut self,
        layout: &'a LayoutEngine,
        focus: &FocusManager,
        delta: f32,
    ) -> Option<UiAction<'a>> {
        if !delta.is_finite() {
            return None;
        }
        let id = focus.focused()?;
        let n = layout.find(id)?;
        if !n.is_programmatically_focusable() {
            return None;
        }
        let Widget::Slider(initial) = &n.widget else {
            return None;
        };
        let entry = self.values.entry(n.id.clone()).or_insert(*initial);
        let next = (*entry + delta).clamp(0.0, 1.0);
        if entry.to_bits() != next.to_bits() {
            *entry = next;
            self.dirty = true;
            return Some(UiAction::Changed(&n.id, next));
        }
        None
    }

    pub(crate) fn paint_with_a11y(
        &self,
        nodes: &[SolvedNode],
        a11y: &A11ySettings,
        out: &mut Vec<QuadInstance>,
    ) {
        let hit = self.hit(nodes);
        let mut popup = None;
        let palette = &a11y.high_contrast_palette;
        for n in nodes {
            if n.hidden {
                continue;
            }
            if let Some(mut bg) = n.background {
                if n.disabled && !a11y.high_contrast {
                    bg.fill[3] *= 0.5;
                    bg.border_color[3] *= 0.5;
                }
                out.push(bg);
            }
            let b = n.bounds;
            if n.opacity <= 0. || b.width <= 0. || b.height <= 0. {
                continue;
            }
            if !n.disabled && hit.is_some_and(|(h, i)| h.id == n.id && i.is_none()) {
                let alpha = if self.pressed.is_some() { 0.24 } else { 0.11 };
                out.push(quad(
                    b,
                    n,
                    [1., 1., 1., alpha],
                    n.background.map_or(0., |q| q.metrics[0]),
                ));
            }
            let text_color = widget_text_color(n, a11y);
            match &n.widget {
                Widget::Panel => {}
                Widget::Label(s) | Widget::Button(s) => text(out, n, b, s, text_color),
                Widget::Slider(initial) => {
                    let v = *self.values.get(&n.id).unwrap_or(initial);
                    paint_slider(out, n, b, v, a11y);
                }
                Widget::Menu(items) => {
                    let i = self.choices.get(&n.id).copied().unwrap_or(0);
                    text(out, n, b, items.get(i).unwrap_or(&items[0]), text_color);
                    if self.open.as_ref() == Some(&n.id) {
                        popup = Some((n, items));
                    }
                }
            }
        }
        if let Some((n, items)) = popup {
            paint_menu_popup(out, n, items, hit, a11y, palette);
        }
    }
}

fn widget_text_color(n: &SolvedNode, a11y: &A11ySettings) -> [f32; 4] {
    if a11y.high_contrast {
        let palette = &a11y.high_contrast_palette;
        let bg = n.bg_srgb.unwrap_or(palette.surface);
        let srgb = ensure_contrast(palette.foreground, bg, WCAG_AAA_NORMAL_RATIO);
        srgb_to_linear_rgba(Some(srgb), 1.0)
    } else {
        let alpha = if n.disabled { 0.5 } else { 1.0 };
        [1., 1., 1., alpha]
    }
}

fn paint_slider(
    out: &mut Vec<QuadInstance>,
    n: &SolvedNode,
    b: Rect,
    value: f32,
    a11y: &A11ySettings,
) {
    let h = b.height.min(n.font_px) * 0.25;
    let track = Rect {
        y: b.y + (b.height - h) * 0.5,
        height: h,
        ..b
    };
    let palette = &a11y.high_contrast_palette;
    let (track_color, fill_color, thumb_color) = if a11y.high_contrast {
        (
            srgb_to_linear_rgba(Some(palette.border), 0.35),
            srgb_to_linear_rgba(Some(palette.accent), 1.0),
            srgb_to_linear_rgba(Some(palette.foreground), 1.0),
        )
    } else {
        ([0.2, 0.25, 0.3, 1.], [0.14, 0.74, 0.65, 1.], [1.; 4])
    };
    out.push(quad(track, n, track_color, h * 0.5));
    if value > 0. {
        out.push(quad(
            Rect {
                width: b.width * value,
                ..track
            },
            n,
            fill_color,
            h * 0.5,
        ));
    }
    let d = (h * 3.).min(b.width);
    out.push(quad(
        Rect {
            x: b.x + (b.width - d) * value,
            y: b.y + (b.height - d) * 0.5,
            width: d,
            height: d,
        },
        n,
        thumb_color,
        d * 0.5,
    ));
}

fn paint_menu_popup(
    out: &mut Vec<QuadInstance>,
    n: &SolvedNode,
    items: &[String],
    hit: Option<(&SolvedNode, Option<usize>)>,
    a11y: &A11ySettings,
    palette: &crate::a11y::HighContrastPalette,
) {
    for (i, s) in items.iter().enumerate() {
        let b = row(n, i);
        let hovered = hit.is_some_and(|(_, j)| j == Some(i));
        let (bg_color, item_text_color) = if a11y.high_contrast {
            let bg_srgb = if hovered {
                palette.interactive_border
            } else {
                palette.surface
            };
            let fg_srgb = ensure_contrast(palette.foreground, bg_srgb, WCAG_AAA_NORMAL_RATIO);
            (
                srgb_to_linear_rgba(Some(bg_srgb), 1.0),
                srgb_to_linear_rgba(Some(fg_srgb), 1.0),
            )
        } else {
            let color = if hovered {
                [0.08, 0.24, 0.25, 1.]
            } else {
                [0.025, 0.04, 0.065, 1.]
            };
            (color, [1.; 4])
        };
        out.push(quad(b, n, bg_color, 0.));
        text(out, n, b, s, item_text_color);
    }
}

fn quad(b: Rect, n: &SolvedNode, mut fill: [f32; 4], radius: f32) -> QuadInstance {
    let c = n.clip.intersect(b);
    fill[3] *= n.opacity;
    QuadInstance {
        rect: [b.x, b.y, b.width, b.height],
        clip: [c.x, c.y, c.x + c.width, c.y + c.height],
        fill,
        border_color: [0.; 4],
        metrics: [radius, 0., 0., 0.],
    }
}

// 256 little-endian records of nine floats, followed by sorted kerning pairs.
const FONT: &[u8] = include_bytes!("../fonts/font.bin");
fn float(bytes: &[u8]) -> f32 {
    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}
fn glyphs(s: &str) -> impl Iterator<Item = ([f32; 9], f32)> + '_ {
    let mut prev = 0;
    s.chars().map(move |c| {
        let code = u8::try_from(c).unwrap_or(b'?');
        let start = usize::from(code) * 36;
        let g = std::array::from_fn(|i| float(&FONT[start + i * 4..]));
        let pairs = &FONT[256 * 36..];
        let mut lo = 0;
        let mut hi = pairs.len() / 6;
        let mut kern = 0.;
        while lo < hi {
            let mid = usize::midpoint(lo, hi);
            let p = &pairs[mid * 6..];
            match [p[0], p[1]].cmp(&[prev, code]) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    kern = float(&p[2..]);
                    break;
                }
            }
        }
        prev = code;
        (g, kern)
    })
}
#[allow(clippy::many_single_char_names)]
fn text(out: &mut Vec<QuadInstance>, n: &SolvedNode, b: Rect, s: &str, color: [f32; 4]) {
    let size = n.font_px;
    let width = glyphs(s).map(|(g, k)| g[0] + k).sum::<f32>() * size;
    let mut x = b.x + ((b.width - width) * 0.5).max(0.);
    let baseline = b.y + b.height * 0.5 + size * 0.36;
    for ([advance, left, top, w, h, u, v, r, t], kern) in glyphs(s) {
        x += kern * size;
        if x + left * size >= b.x + b.width {
            break;
        }
        if w > 0. && h > 0. {
            let mut q = quad(b, n, color, 0.);
            q.rect = [x + left * size, baseline + top * size, w * size, h * size];
            q.border_color = [u, v, r, t];
            q.metrics[2] = (6. * size / 48.).max(1.);
            out.push(q);
        }
        x += advance * size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dim, Direction, LayoutStyle, UiNode, UiTree};

    #[test]
    fn disabled_and_hidden_widgets_ignore_pointer_and_support_keyboard_activation() {
        let tree = UiTree::new(
            UiNode::new("root")
                .with_layout(LayoutStyle {
                    direction: Direction::Column,
                    width: Dim::Px(300.0),
                    height: Dim::Px(200.0),
                    ..LayoutStyle::default()
                })
                .with_children(vec![
                    UiNode::new("btn_disabled")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(120.0),
                            height: Dim::Px(30.0),
                            ..LayoutStyle::default()
                        })
                        .with_widget(Widget::Button("Disabled".into()))
                        .with_disabled(true),
                    UiNode::new("btn_active")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(120.0),
                            height: Dim::Px(30.0),
                            ..LayoutStyle::default()
                        })
                        .with_widget(Widget::Button("Go".into())),
                    UiNode::new("vol")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(120.0),
                            height: Dim::Px(30.0),
                            ..LayoutStyle::default()
                        })
                        .with_widget(Widget::Slider(0.5)),
                    UiNode::new("mode")
                        .with_layout(LayoutStyle {
                            width: Dim::Px(120.0),
                            height: Dim::Px(30.0),
                            ..LayoutStyle::default()
                        })
                        .with_widget(Widget::Menu(vec!["Low".into(), "High".into()])),
                ]),
        );

        let mut engine = LayoutEngine::new();
        engine.solve(&tree, 300, 200, 1.0).unwrap();
        let mut ui = UiState::default();

        // Pointer over disabled button is ignored
        let disabled_bounds = engine.find("btn_disabled").unwrap().bounds;
        assert!(
            !ui.pointer(
                &engine,
                Pointer::Move(disabled_bounds.x + 10.0, disabled_bounds.y + 10.0)
            )
            .0
        );
        assert!(!ui.pointer(&engine, Pointer::Down).0);

        // Keyboard focus skips disabled button and activates button/slider/menu cleanly
        let mut focus = FocusManager::new();
        assert_eq!(focus.tab_next(engine.nodes()), Some("btn_active"));
        assert_eq!(
            ui.activate_focused(&engine, &focus),
            Some(UiAction::Click("btn_active"))
        );

        assert_eq!(focus.tab_next(engine.nodes()), Some("vol"));
        assert_eq!(
            ui.adjust_focused_slider(&engine, &focus, 0.25),
            Some(UiAction::Changed("vol", 0.75))
        );
        assert_eq!(
            ui.adjust_focused_slider(&engine, &focus, 1.0),
            Some(UiAction::Changed("vol", 1.0))
        );

        assert_eq!(focus.tab_next(engine.nodes()), Some("mode"));
        assert_eq!(
            ui.activate_focused(&engine, &focus),
            Some(UiAction::Selected("mode", 1))
        );
        assert_eq!(
            ui.activate_focused(&engine, &focus),
            Some(UiAction::Selected("mode", 0))
        );
    }
}
