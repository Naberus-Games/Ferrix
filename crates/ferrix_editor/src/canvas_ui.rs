//! GPUI rendering and inspector controls for the Figma-style UI Canvas.
use crate::{
    Editor,
    canvas::{AnchorH, AnchorV, Canvas, CanvasVariant, Field, Handle, SizeAxis},
};
use ferrix_ui::{Dim, UiNode, Widget};
use glam::Vec2;
use gpui::{
    Div, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollEvent, canvas, div, prelude::*, px, rgb, rgba,
};
use std::cell::Cell;

thread_local! {
    /// Captured screen-space `(origin, size)` of `canvas_view` from GPUI canvas prepaint.
    static UI_CANVAS_BOUNDS: Cell<Option<(Vec2, Vec2)>> = const { Cell::new(None) };
}

fn rgba_u32(c: [f32; 4], opacity: f32) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (ch(c[0]) << 24) | (ch(c[1]) << 16) | (ch(c[2]) << 8) | ch(c[3] * opacity)
}

fn find_node<'a>(root: &'a UiNode, id: &str) -> Option<&'a UiNode> {
    if root.id == id {
        return Some(root);
    }
    root.children.iter().find_map(|c| find_node(c, id))
}

impl Editor {
    fn canvas_view_size(&self) -> Vec2 {
        UI_CANVAS_BOUNDS.with(|c| {
            c.get().map_or(self.extent, |(_, size)| {
                Vec2::new(size.x.max(1.0), size.y.max(1.0))
            })
        })
    }

    pub fn canvas_origin(&self) -> Vec2 {
        let view = self.canvas_view_size();
        let board = self.canvas.artboard * self.canvas.zoom;
        Vec2::new(
            ((view.x - board.x) * 0.5).floor() + self.canvas.pan.x,
            ((view.y - board.y) * 0.5).floor() + self.canvas.pan.y,
        )
    }

    pub fn canvas_local(&self, p: Point<Pixels>) -> Vec2 {
        let local = UI_CANVAS_BOUNDS.with(|c| {
            c.get().map_or_else(
                || self.local(p),
                |(origin, _)| Vec2::new(f32::from(p.x), f32::from(p.y)) - origin,
            )
        });
        (local - self.canvas_origin()) / self.canvas.zoom.max(0.1)
    }

    pub fn canvas_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let accent = self.workspace.palette.accent;
        let border = self.workspace.palette.border;
        let muted = self.workspace.palette.muted;
        let snap = self.canvas.snap_grid;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .id("canvas-add")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(0x21_40_3f))
                    .text_color(rgb(accent))
                    .child("+ Panel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.canvas.add_panel();
                        this.auto_save_hud();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("canvas-snap")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .when(snap, |s| s.bg(rgb(0x3b_33_1c)).text_color(rgb(0xec_cb_5b)))
                    .when(!snap, |s| {
                        s.text_color(rgb(muted)).hover(|s| s.bg(rgb(border)))
                    })
                    .child("Grid 8px")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.canvas.snap_grid = !this.canvas.snap_grid;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("canvas-sync")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .hover(|s| s.bg(rgb(border)))
                    .child("Sync")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let root = this.ferrix_dir();
                        if let Err(err) = this.canvas.save_sync(&root) {
                            this.canvas.notice = format!("Sync failed: {err}");
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("canvas-reset-view")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .text_color(rgb(muted))
                    .hover(|s| s.bg(rgb(border)))
                    .child(format!("{:.0}%", self.canvas.zoom * 100.0))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.canvas.reset_view();
                        cx.notify();
                    })),
            )
    }

    fn draw_canvas_grid(mut artboard: Div, board: Vec2, zoom: f32) -> Div {
        let step = 32.0 * zoom;
        let bw = board.x * zoom;
        let bh = board.y * zoom;
        let mut x = step;
        while x < bw {
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(0.))
                    .w(px(1.))
                    .h(px(bh))
                    .bg(rgba(0xff_ff_ff_08)),
            );
            x += step;
        }
        let mut y = step;
        while y < bh {
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(y))
                    .w(px(bw))
                    .h(px(1.))
                    .bg(rgba(0xff_ff_ff_08)),
            );
            y += step;
        }
        artboard
    }

    fn widget_preview(el: Div, node: &UiNode, width: f32, zoom: f32) -> Div {
        let el = el
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_color(rgba(rgba_u32([1.; 4], node.style.opacity)))
            .text_size(px(node.font_size * zoom));
        match &node.widget {
            Widget::Panel => el,
            Widget::Button(s) | Widget::Label(s) => el.child(s.clone()),
            Widget::Menu(items) => el.child(items.first().cloned().unwrap_or_default()),
            Widget::Slider(v) => {
                let h = node.font_size * zoom * 0.25;
                let d = h * 3.;
                el.child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(h))
                        .rounded(px(h))
                        .bg(rgb(0x7c_89_95))
                        .child(
                            div()
                                .h_full()
                                .w(px(width * zoom * v))
                                .rounded(px(h))
                                .bg(rgb(0x68_df_d3)),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px((width * zoom - d) * v))
                                .top(px(-h))
                                .size(px(d))
                                .rounded(px(d))
                                .bg(rgb(0xff_ff_ff)),
                        ),
                )
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn canvas_view(&self, cx: &mut Context<Self>) -> Div {
        let origin = self.canvas_origin();
        let zoom = self.canvas.zoom;
        let board = self.canvas.artboard;
        let accent = self.workspace.palette.accent;

        let mut artboard = div()
            .absolute()
            .left(px(origin.x))
            .top(px(origin.y))
            .w(px(board.x * zoom))
            .h(px(board.y * zoom))
            .overflow_hidden()
            .bg(rgb(0x10_14_1c))
            .border_1()
            .border_color(rgb(self.workspace.palette.border));

        if self.canvas.snap_grid {
            artboard = Self::draw_canvas_grid(artboard, board, zoom);
        }

        for solved in self.canvas.engine.nodes().iter().skip(1) {
            let Some(node) = find_node(&self.canvas.tree.root, &solved.id) else {
                continue;
            };
            let b = solved.bounds;
            let mut el = div()
                .absolute()
                .left(px(b.x * zoom))
                .top(px(b.y * zoom))
                .w(px(b.width * zoom))
                .h(px(b.height * zoom))
                .rounded(px(node.style.radius * zoom));
            if let Some(fill) = node.style.fill {
                el = el.bg(rgba(rgba_u32(fill, node.style.opacity)));
            }
            if let Some(border) = node.style.border_color
                && node.style.border_width > 0.0
            {
                el = el
                    .border(px((node.style.border_width * zoom).max(1.0)))
                    .border_color(rgba(rgba_u32(border, node.style.opacity)));
            }
            artboard = artboard.child(Self::widget_preview(el, node, b.width, zoom));
        }

        if let Some(sel_id) = self.canvas.selected.as_deref()
            && let Some(rect) = self.canvas.selected_rect()
        {
            artboard = self.draw_canvas_selection(artboard, sel_id, rect, zoom, accent);
        }

        let bounds_tracker = canvas(
            |bounds, _, _| {
                UI_CANVAS_BOUNDS.with(|c| {
                    c.set(Some((
                        Vec2::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                        Vec2::new(f32::from(bounds.size.width), f32::from(bounds.size.height)),
                    )));
                });
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(0x0c_10_17))
            .when(self.canvas.is_dragging(), gpui::Styled::cursor_grabbing)
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                let delta = e.delta.pixel_delta(px(24.));
                let dx = f32::from(delta.x);
                let dy = f32::from(delta.y);
                if e.modifiers.control || e.modifiers.platform {
                    this.canvas.zoom_by(dy);
                } else {
                    this.canvas.pan_by(dx, dy);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let pt = this.canvas_local(e.position);
                    this.canvas.press(pt);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.canvas.cancel_drag();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.canvas.is_dragging() {
                    let pt = this.canvas_local(e.position);
                    let invert_snap = e.modifiers.control || e.modifiers.platform;
                    if this.canvas.drag_move(pt, invert_snap) {
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.canvas.release() {
                        this.auto_save_hud();
                        cx.notify();
                    }
                }),
            )
            .child(bounds_tracker)
            .child(artboard)
    }

    fn draw_canvas_selection(
        &self,
        mut artboard: Div,
        sel_id: &str,
        r: ferrix_ui::Rect,
        zoom: f32,
        accent: u32,
    ) -> Div {
        let p = self.canvas.parent_rect_of(sel_id);
        let guide_color = rgba(0xf3_8e_92_aa);
        let h_anchor = self.canvas.anchor_h(sel_id);
        let v_anchor = self.canvas.anchor_v(sel_id);
        let mid_y = (r.y + r.height * 0.5) * zoom;
        let mid_x = (r.x + r.width * 0.5) * zoom;

        if matches!(h_anchor, AnchorH::Left | AnchorH::Stretch) && r.x > p.x {
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px(p.x * zoom))
                    .top(px(mid_y))
                    .w(px((r.x - p.x) * zoom))
                    .h(px(1.))
                    .bg(guide_color),
            );
        }
        if matches!(h_anchor, AnchorH::Right | AnchorH::Stretch) && p.x + p.width > r.x + r.width {
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px((r.x + r.width) * zoom))
                    .top(px(mid_y))
                    .w(px(((p.x + p.width) - (r.x + r.width)) * zoom))
                    .h(px(1.))
                    .bg(guide_color),
            );
        }
        if matches!(v_anchor, AnchorV::Top | AnchorV::Stretch) && r.y > p.y {
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px(mid_x))
                    .top(px(p.y * zoom))
                    .w(px(1.))
                    .h(px((r.y - p.y) * zoom))
                    .bg(guide_color),
            );
        }
        if matches!(v_anchor, AnchorV::Bottom | AnchorV::Stretch) && p.y + p.height > r.y + r.height
        {
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px(mid_x))
                    .top(px((r.y + r.height) * zoom))
                    .w(px(1.))
                    .h(px(((p.y + p.height) - (r.y + r.height)) * zoom))
                    .bg(guide_color),
            );
        }

        artboard = artboard.child(
            div()
                .absolute()
                .left(px(r.x * zoom))
                .top(px(r.y * zoom))
                .w(px(r.width * zoom))
                .h(px(r.height * zoom))
                .border_1()
                .border_color(rgb(accent)),
        );

        for handle in Handle::CORNERS_AND_EDGES {
            let hp = handle.pos(r) * zoom;
            artboard = artboard.child(
                div()
                    .absolute()
                    .left(px(hp.x - 4.0))
                    .top(px(hp.y - 4.0))
                    .size(px(8.))
                    .bg(rgb(0xff_ff_ff))
                    .border_1()
                    .border_color(rgb(accent)),
            );
        }
        artboard
    }

    fn inspector_btn(
        &self,
        cid: &'static str,
        label: &'static str,
        active: bool,
    ) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        div()
            .id(cid)
            .cursor_pointer()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(if active { 0x1f_46_40 } else { 0x1e_22_2d }))
            .px(px(9.))
            .py(px(4.))
            .text_size(px(11.))
            .when(active, |s| {
                s.bg(rgb(0x13_26_24)).text_color(rgb(theme.accent))
            })
            .when(!active, |s| {
                s.bg(rgb(0x0b_0d_11))
                    .text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.border)))
            })
            .child(label)
    }

    fn anchor_rows(&self, id: &str, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let h_cur = self.canvas.anchor_h(id);
        let v_cur = self.canvas.anchor_v(id);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Horizontal Margin Anchor"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        self.inspector_btn("ah-l", "Left", h_cur == AnchorH::Left)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.set_anchor_h(AnchorH::Left);
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("ah-r", "Right", h_cur == AnchorH::Right)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.set_anchor_h(AnchorH::Right);
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("ah-s", "Stretch", h_cur == AnchorH::Stretch)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.set_anchor_h(AnchorH::Stretch);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Vertical Margin Anchor"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        self.inspector_btn("av-t", "Top", v_cur == AnchorV::Top)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.set_anchor_v(AnchorV::Top);
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("av-b", "Bottom", v_cur == AnchorV::Bottom)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.set_anchor_v(AnchorV::Bottom);
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("av-s", "Stretch", v_cur == AnchorV::Stretch)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.set_anchor_v(AnchorV::Stretch);
                                cx.notify();
                            })),
                    ),
            )
    }

    fn sizing_rows(&self, node: &UiNode, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let w_pct = matches!(node.layout.width, Dim::Percent(_));
        let h_pct = matches!(node.layout.height, Dim::Percent(_));
        let radius = node.style.radius;
        let clip_on = node.layout.clip;
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Constraint Sizing"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        self.inspector_btn("sz-w", if w_pct { "W: %" } else { "W: px" }, w_pct)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.toggle_percent_size(SizeAxis::Width);
                                this.auto_save_hud();
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("sz-h", if h_pct { "H: %" } else { "H: px" }, h_pct)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.toggle_percent_size(SizeAxis::Height);
                                this.auto_save_hud();
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("clip-tgl", "Clip", clip_on)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.toggle_clip();
                                this.auto_save_hud();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child(format!("Radius: {radius:.0}px")),
                    )
                    .child(
                        self.inspector_btn("rad-dec", "-", false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.adjust_radius(-2.0);
                                this.auto_save_hud();
                                cx.notify();
                            })),
                    )
                    .child(
                        self.inspector_btn("rad-inc", "+", false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas.adjust_radius(2.0);
                                this.auto_save_hud();
                                cx.notify();
                            })),
                    ),
            )
            .child(self.variant_rows(cx))
            .child(
                self.inspector_btn("canvas-del", "Delete Node", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.canvas.delete_selected();
                        this.auto_save_hud();
                        cx.notify();
                    })),
            )
    }

    fn variant_rows(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut pills = div().flex().flex_wrap().gap(px(4.));
        for (i, variant) in CanvasVariant::ALL.into_iter().enumerate() {
            let active = self.canvas.active_variant == variant;
            pills = pills.child(
                div()
                    .id(("var-pill", i))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(10.))
                    .when(active, |s| {
                        s.bg(rgb(theme.accent))
                            .text_color(rgb(0xff_ff_ff))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |s| {
                        s.bg(rgb(theme.bar))
                            .text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    })
                    .child(variant.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.canvas.set_variant(variant) {
                            this.auto_save_hud();
                        }
                        cx.notify();
                    })),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Component Variants & Transitions"),
            )
            .child(pills)
            .child(
                div()
                    .id("trans-curve")
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(8.))
                    .py(px(4.))
                    .bg(rgb(theme.bar))
                    .text_size(px(11.))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(format!(
                        "Transition: {} · {}ms",
                        self.canvas.transition_curve.label(),
                        self.canvas.transition_ms
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.canvas.cycle_transition_curve();
                        cx.notify();
                    })),
            )
    }

    fn widget_palette(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div().flex().flex_wrap().gap(px(4.)).p(px(8.));
        for (id, name, widget) in [
            ("new-label", "+ Label", Widget::Label("Label".into())),
            ("new-button", "+ Button", Widget::Button("Button".into())),
            ("new-slider", "+ Slider", Widget::Slider(0.5)),
            (
                "new-menu",
                "+ Menu",
                Widget::Menu(vec!["First".into(), "Second".into()]),
            ),
        ] {
            bar = bar.child(self.inspector_btn(id, name, false).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.canvas.add_widget(widget.clone());
                    this.auto_save_hud();
                    cx.notify();
                },
            )));
        }
        bar
    }

    fn widget_fields(&self, node: &UiNode, cx: &mut Context<Self>) -> Div {
        let label = match node.widget {
            Widget::Panel => "",
            Widget::Slider(_) => "Value 0–1",
            Widget::Menu(_) => "Items (|)",
            _ => "Text",
        };
        let mut fields = div().flex().flex_col().gap(px(4.));
        for (id, caption, field) in [
            ("widget-id", "ID", Field::Id),
            ("widget-value", label, Field::Content),
            ("widget-size", "Font px", Field::Size),
        ] {
            if caption.is_empty()
                || (field == Field::Size
                    && matches!(node.widget, Widget::Panel | Widget::Slider(_)))
            {
                continue;
            }
            let value = Canvas::field_text(node, field);
            let active = self.canvas.draft.as_ref().filter(|(f, _)| *f == field);
            let display = active.map_or_else(|| value.clone(), |(_, s)| format!("{s}▏"));
            fields = fields.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .rounded(px(4.))
                    .p(px(5.))
                    .text_size(px(12.))
                    .bg(rgb(0x0b_0d_11))
                    .text_color(rgb(if active.is_some() {
                        self.workspace.palette.accent
                    } else {
                        0xe0_e6_f1
                    }))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(format!("{caption}    {display}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.canvas.draft = Some((field, value.clone()));
                        cx.notify();
                    })),
            );
        }
        fields
    }

    pub fn canvas_inspector(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.right))
            .my(px(10.))
            .mr(px(10.))
            .rounded(px(14.))
            .overflow_hidden()
            .bg(rgb(theme.panel))
            .border_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(38.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(rgb(theme.border))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("UI Canvas Inspector"),
            )
            .child(self.widget_palette(cx));

        let Some(node) = self.canvas.selected_node() else {
            return panel.child(
                div()
                    .p(px(14.))
                    .text_color(rgb(theme.muted))
                    .child("Select a UI element on the canvas or click + Panel."),
            );
        };
        let Some(rect) = self.canvas.selected_rect() else {
            return panel;
        };

        panel.child(
            div()
                .id("widget-inspector")
                .flex_1()
                .overflow_y_scroll()
                .min_h_0()
                .p(px(14.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(self.widget_fields(node, cx))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(theme.muted))
                        .child(format!(
                            "X {:.0}  Y {:.0}  ·  W {:.0}  H {:.0}",
                            rect.x, rect.y, rect.width, rect.height
                        )),
                )
                .child(self.anchor_rows(&node.id, cx))
                .child(self.sizing_rows(node, cx)),
        )
    }
}
