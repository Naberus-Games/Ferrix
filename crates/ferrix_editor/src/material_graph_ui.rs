//! GPUI 0.3 rendering and inspector controls for the Visual Node-Graph Material Editor.

use crate::{
    Editor,
    material_graph::{NODE_HEADER_H, NodeKind, SOCKET_ROW_H, SocketType, WireEdge},
};
use ferrix_bmesh::material::{MaterialNode, NodeId, TextureChannel};
use glam::Vec2;
use gpui::{
    Context, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Path, PathBuilder, Pixels, Point, Rgba, ScrollEvent, canvas, div, point,
    prelude::*, px, rgb, rgba,
};
use std::cell::Cell;

thread_local! {
    /// Captured screen-space `(origin, size)` of `material_view` from GPUI canvas prepaint.
    static MATERIAL_VIEW_BOUNDS: Cell<Option<(Vec2, Vec2)>> = const { Cell::new(None) };
}

fn color_f32_to_u32(c: [f32; 3]) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (ch(c[0]) << 16) | (ch(c[1]) << 8) | ch(c[2])
}

fn rgb_with_alpha(rgb_val: u32, alpha: u32) -> u32 {
    (rgb_val << 8) | (alpha & 0xff)
}

fn build_bezier_wire(
    origin: Point<Pixels>,
    start: Vec2,
    end: Vec2,
    width: f32,
    color_rgba: u32,
) -> Option<(Path, Rgba)> {
    let dx = ((end.x - start.x).abs() * 0.5).clamp(32.0, 180.0);
    let p0 = start;
    let p1 = Vec2::new(start.x + dx, start.y);
    let p2 = Vec2::new(end.x - dx, end.y);
    let p3 = end;

    let mut builder = PathBuilder::stroke(px(width));
    builder.move_to(origin + point(px(p0.x), px(p0.y)));
    let steps = 16_u32;
    for i in 1..=steps {
        #[allow(clippy::cast_precision_loss)]
        let t = i as f32 / steps as f32;
        let inv = 1.0 - t;
        let pt = p0 * (inv * inv * inv)
            + p1 * (3.0 * inv * inv * t)
            + p2 * (3.0 * inv * t * t)
            + p3 * (t * t * t);
        builder.line_to(origin + point(px(pt.x), px(pt.y)));
    }
    builder.build().ok().map(|p| (p, rgba(color_rgba)))
}

impl Editor {
    fn material_view_size(&self) -> Vec2 {
        MATERIAL_VIEW_BOUNDS.with(|c| {
            c.get().map_or(self.extent, |(_, size)| {
                Vec2::new(size.x.max(1.0), size.y.max(1.0))
            })
        })
    }

    fn material_graph_pt(&self, pos: Point<Pixels>) -> Vec2 {
        let local = MATERIAL_VIEW_BOUNDS.with(|c| {
            c.get().map_or_else(
                || self.local(pos),
                |(origin, _)| Vec2::new(f32::from(pos.x), f32::from(pos.y)) - origin,
            )
        });
        self.material_graph.screen_to_graph(local)
    }

    fn mat_btn(&self, id: &'static str, label: &'static str, active: bool) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        div()
            .id(id)
            .flex_none()
            .whitespace_nowrap()
            .cursor_pointer()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(if active { theme.accent } else { theme.border }))
            .px(px(7.))
            .py(px(2.))
            .text_size(px(11.))
            .when(active, |s| {
                s.bg(rgb(0x16_2a_3a)).text_color(rgb(theme.accent))
            })
            .when(!active, |s| {
                s.bg(rgb(theme.bar))
                    .text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
            })
            .child(label)
    }

    /// Top toolbar controls when the Material Node-Graph workspace is active.
    #[allow(clippy::too_many_lines)]
    pub fn material_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let snap = self.material_graph.snap_grid;
        let zoom_pct = format!("{:.0}%", self.material_graph.zoom * 100.0);

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .id("mat-add-color")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(0x21_40_3f))
                    .text_color(rgb(theme.accent))
                    .child("+ Color")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let size = this.material_view_size();
                        this.material_graph
                            .add_node_near_center(NodeKind::ConstantColor, size);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-add-mix")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(theme.bar))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child("+ Mix")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let size = this.material_view_size();
                        this.material_graph
                            .add_node_near_center(NodeKind::MixColor, size);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-add-normal")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(0x28_24_54))
                    .text_color(rgb(0xa5_b4_fc))
                    .hover(|s| s.bg(rgb(0x37_30_a3)))
                    .child("+ Normal")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let size = this.material_view_size();
                        this.material_graph
                            .add_node_near_center(NodeKind::NormalMap, size);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-snap")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .when(snap, |s| s.bg(rgb(0x3b_33_1c)).text_color(rgb(0xec_cb_5b)))
                    .when(!snap, |s| {
                        s.text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)))
                    })
                    .child("Snap")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.material_graph.snap_grid = !this.material_graph.snap_grid;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-compile")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(theme.bar))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child("Compile")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this.material_graph.compile();
                        this.sync_material_preview();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-live-preview")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .when(self.material_preview.enabled, |s| {
                        s.bg(rgb(0x16_2a_3a)).text_color(rgb(theme.accent))
                    })
                    .when(!self.material_preview.enabled, |s| {
                        s.bg(rgb(theme.bar))
                            .text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    })
                    .child(if self.material_preview.enabled {
                        "3D: On"
                    } else {
                        "3D: Off"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_material_preview();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-apply-selected")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(theme.bar))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child("Apply")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_material_to_selected();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-save")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .bg(rgb(0x1b_3a_2f))
                    .text_color(rgb(0x68_df_d3))
                    .hover(|s| s.bg(rgb(0x25_4e_40)))
                    .child("Save")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let root = this.project_root.clone();
                        match this.material_graph.save(&root) {
                            Ok(_) => {
                                this.sync_material_preview();
                                this.controls.notice = this.material_graph.notice.clone();
                            }
                            Err(err) => {
                                this.material_graph.notice = format!("Save failed: {err}");
                                this.controls.notice = this.material_graph.notice.clone();
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("mat-reset-view")
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(zoom_pct)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.material_graph.reset_view();
                        cx.notify();
                    })),
            )
    }

    fn draw_material_grid(&self, mut container: Div) -> Div {
        let zoom = self.material_graph.zoom;
        let step = (32.0 * zoom).max(16.0);
        let view = self.material_view_size();
        let w = view.x.max(640.0);
        let h = view.y.max(360.0);
        let offset_x = self.material_graph.pan.x.rem_euclid(step);
        let offset_y = self.material_graph.pan.y.rem_euclid(step);

        let mut x = offset_x;
        while x < w {
            container = container.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(0.))
                    .w(px(1.))
                    .h(px(h))
                    .bg(rgba(0xff_ff_ff_08)),
            );
            x += step;
        }
        let mut y = offset_y;
        while y < h {
            container = container.child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(y))
                    .w(px(w))
                    .h(px(1.))
                    .bg(rgba(0xff_ff_ff_08)),
            );
            y += step;
        }
        container
    }

    fn render_wire_canvas(
        wires: Vec<WireEdge>,
        pending: Option<(Vec2, Vec2, SocketType)>,
        pan: Vec2,
        zoom: f32,
    ) -> impl IntoElement {
        canvas(
            |bounds, _, _| {
                MATERIAL_VIEW_BOUNDS.with(|c| {
                    c.set(Some((
                        Vec2::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                        Vec2::new(f32::from(bounds.size.width), f32::from(bounds.size.height)),
                    )));
                });
            },
            move |bounds, (), window, _| {
                let origin = bounds.origin;
                let to_screen = |p: Vec2| p * zoom + pan;
                for w in &wires {
                    let s = to_screen(w.start);
                    let e = to_screen(w.end);
                    let col = rgb_with_alpha(w.socket_type.color_rgb(), 0xd8);
                    if let Some((path, color)) =
                        build_bezier_wire(origin, s, e, (2.4 * zoom).max(1.5), col)
                    {
                        window.paint_path(path, color);
                    }
                }
                if let Some((start, end, sock_ty)) = pending {
                    let s = to_screen(start);
                    let e = to_screen(end);
                    let col = rgb_with_alpha(sock_ty.color_rgb(), 0xff);
                    if let Some((path, color)) =
                        build_bezier_wire(origin, s, e, (2.8 * zoom).max(2.0), col)
                    {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    #[allow(clippy::too_many_lines)]
    fn render_node_card(&self, id: NodeId, node: &MaterialNode) -> Div {
        let theme = self.workspace.palette;
        let zoom = self.material_graph.zoom;
        let pos = self
            .material_graph
            .graph_to_screen(self.material_graph.node_pos(id));
        let size = crate::material_graph::MaterialGraphEditor::node_size(node) * zoom;
        let kind = NodeKind::of(node);
        let selected = self.material_graph.selected == Some(id);
        let is_output = self.material_graph.graph.output == Some(id);
        let inputs = self.material_graph.input_sockets(id);
        let output = self.material_graph.output_socket(id);

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .h(px(NODE_HEADER_H * zoom))
            .px(px(8.0 * zoom))
            .overflow_hidden()
            .whitespace_nowrap()
            .bg(rgb(kind.header_rgb()))
            .text_size(px((11.0 * zoom).clamp(8.0, 16.0)))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(0xf8_fa_fc))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(format!("{} #{id}", kind.label())),
            )
            .when(is_output, |h| {
                h.child(
                    div()
                        .flex_none()
                        .rounded(px(3.))
                        .px(px(4.))
                        .bg(rgba(0x00_00_00_55))
                        .text_size(px((9.0 * zoom).clamp(7.0, 12.0)))
                        .child("OUT"),
                )
            });

        let mut body = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .bg(rgb(0x16_19_22));

        let row_count = inputs.len().max(usize::from(output.is_some())).max(1);
        for row_idx in 0..row_count {
            let mut row = div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(SOCKET_ROW_H * zoom))
                .px(px(10.0 * zoom))
                .text_size(px((10.5 * zoom).clamp(8.0, 15.0)));

            if let Some(inp) = inputs.get(row_idx) {
                let dot_col = inp.socket_type.color_rgb();
                row = row.child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(5.0 * zoom))
                        .child(
                            div()
                                .flex_none()
                                .size(px((8.0 * zoom).clamp(5.0, 12.0)))
                                .rounded(px(8.0 * zoom))
                                .border_1()
                                .border_color(rgb(dot_col))
                                .when(inp.connected.is_some(), |d| d.bg(rgb(dot_col))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(if inp.connected.is_some() {
                                    theme.text
                                } else {
                                    theme.muted
                                }))
                                .child(inp.slot.label()),
                        ),
                );
            } else {
                // Inline preview for leaf nodes on row 0.
                row = row.child(Self::leaf_preview(node, row_idx, zoom, theme.muted));
            }

            if row_idx == 0
                && let Some(out) = output
            {
                let dot_col = out.socket_type.color_rgb();
                row = row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(5.0 * zoom))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_color(rgb(theme.text))
                                .child(out.label),
                        )
                        .child(
                            div()
                                .flex_none()
                                .size(px((8.0 * zoom).clamp(5.0, 12.0)))
                                .rounded(px(8.0 * zoom))
                                .bg(rgb(dot_col)),
                        ),
                );
            }
            body = body.child(row);
        }

        div()
            .absolute()
            .left(px(pos.x))
            .top(px(pos.y))
            .w(px(size.x))
            .h(px(size.y))
            .rounded(px(8.0 * zoom))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(if selected { theme.accent } else { theme.border }))
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }

    fn leaf_preview(node: &MaterialNode, row_idx: usize, zoom: f32, muted: u32) -> Div {
        if row_idx != 0 {
            return div();
        }
        match node {
            MaterialNode::ConstantColor(c) => div()
                .flex()
                .items_center()
                .gap(px(5.0 * zoom))
                .child(
                    div()
                        .w(px(16.0 * zoom))
                        .h(px(12.0 * zoom))
                        .rounded(px(3.))
                        .bg(rgb(color_f32_to_u32(*c)))
                        .border_1()
                        .border_color(rgba(0xff_ff_ff_33)),
                )
                .child(
                    div()
                        .text_color(rgb(muted))
                        .child(format!("{:.2},{:.2},{:.2}", c[0], c[1], c[2])),
                ),
            MaterialNode::ConstantScalar(v) => {
                div().text_color(rgb(muted)).child(format!("{v:.2}"))
            }
            MaterialNode::CheckerPattern {
                scale,
                color_a,
                color_b,
            } => div()
                .flex()
                .items_center()
                .gap(px(4.0 * zoom))
                .child(
                    div()
                        .size(px(11.0 * zoom))
                        .rounded(px(2.))
                        .bg(rgb(color_f32_to_u32(*color_a))),
                )
                .child(
                    div()
                        .size(px(11.0 * zoom))
                        .rounded(px(2.))
                        .bg(rgb(color_f32_to_u32(*color_b))),
                )
                .child(div().text_color(rgb(muted)).child(format!("{scale:.0}x"))),
            MaterialNode::TextureSample {
                path,
                tiling,
                channel,
                ..
            } => {
                let short = std::path::Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("No texture");
                div().text_color(rgb(muted)).truncate().child(format!(
                    "[{}] {short} · {:.1}x",
                    channel.short_tag(),
                    tiling[0]
                ))
            }
            MaterialNode::NormalMap {
                path,
                source,
                strength,
                ..
            } => {
                let short = if source.is_some_and(|s| s != 0) {
                    "Map RGB"
                } else {
                    std::path::Path::new(path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Flat Nrm")
                };
                div()
                    .text_color(rgb(muted))
                    .truncate()
                    .child(format!("{short} · {strength:.1}x"))
            }
            MaterialNode::UvCoord => div().text_color(rgb(muted)).child("uv.xy"),
            _ => div(),
        }
    }

    /// Interactive node-graph canvas view (handles mouse/scroll events).
    #[allow(clippy::too_many_lines)]
    pub fn material_view(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let wires = self.material_graph.wires();
        let pending = self.material_graph.pending_wire();
        let pan = self.material_graph.pan;
        let zoom = self.material_graph.zoom;
        let has_err = self.material_graph.compile_error.is_some();

        let mut canvas_div = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(0x0c_10_17))
            .when(
                self.material_graph.is_dragging(),
                gpui::Styled::cursor_grabbing,
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                let delta = e.delta.pixel_delta(px(24.));
                let dx = f32::from(delta.x);
                let dy = f32::from(delta.y);
                if e.modifiers.control || e.modifiers.platform {
                    this.material_graph.zoom_by(dy);
                } else {
                    this.material_graph.pan_by(dx, dy);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let pt = this.material_graph_pt(e.position);
                    this.material_graph.press(pt);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.material_graph.cancel_drag();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.material_graph.is_dragging() {
                    let pt = this.material_graph_pt(e.position);
                    let invert_snap = e.modifiers.control || e.modifiers.platform;
                    if this.material_graph.drag_move(pt, invert_snap) {
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, _, cx| {
                    let pt = this.material_graph_pt(e.position);
                    if this.material_graph.release(pt) {
                        if this.material_preview.enabled {
                            this.sync_material_preview();
                        }
                        cx.notify();
                    }
                }),
            );

        if self.material_graph.snap_grid {
            canvas_div = self.draw_material_grid(canvas_div);
        }

        // Paint wires underneath node cards.
        canvas_div = canvas_div.child(Self::render_wire_canvas(wires, pending, pan, zoom));

        // Paint node cards.
        for (&id, node) in &self.material_graph.graph.nodes {
            canvas_div = canvas_div.child(self.render_node_card(id, node));
        }

        // Floating live WGSL / diagnostic status bar along bottom edge.
        let show_hint = self.material_view_size().x >= 680.0;
        let status_strip = div()
            .absolute()
            .left(px(10.))
            .right(px(10.))
            .bottom(px(10.))
            .h(px(28.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(6.))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_between()
            .bg(rgba(if has_err {
                0x3b_14_19_e6
            } else {
                0x12_18_22_e6
            }))
            .border_1()
            .border_color(rgb(if has_err { 0xef_44_44 } else { theme.border }))
            .text_size(px(11.))
            .text_color(rgb(if has_err { 0xfc_a5_a5 } else { 0x94_a3_b8 }))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(self.material_graph.status_text()),
            )
            .when(show_hint, |s| {
                s.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(rgb(theme.muted))
                        .child("Drag out->in · Click in to unlink · Scroll pan"),
                )
            });

        canvas_div.child(status_strip)
    }

    fn material_palette(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div().flex().flex_wrap().gap(px(4.));
        for (idx, kind) in NodeKind::ALL.into_iter().enumerate() {
            let theme = self.workspace.palette;
            bar = bar.child(
                div()
                    .id(("mat-pal", idx))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .bg(rgb(theme.bar))
                    .px(px(7.))
                    .py(px(3.))
                    .text_size(px(11.))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(kind.short_label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let size = this.material_view_size();
                        this.material_graph.add_node_near_center(kind, size);
                        cx.notify();
                    })),
            );
        }
        let theme = self.workspace.palette;
        for (idx, (channel, label)) in [
            (TextureChannel::Roughness, "+ Rough Map"),
            (TextureChannel::Metallic, "+ Metal Map"),
        ]
        .into_iter()
        .enumerate()
        {
            bar = bar.child(
                div()
                    .id(("mat-pal-ch", idx))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .bg(rgb(theme.bar))
                    .px(px(7.))
                    .py(px(3.))
                    .text_size(px(11.))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let size = this.material_view_size();
                        this.material_graph
                            .add_texture_channel_near_center(channel, size);
                        cx.notify();
                    })),
            );
        }
        bar
    }

    fn color_channel_controls(
        &self,
        id: NodeId,
        secondary: bool,
        label: &'static str,
        color: [f32; 3],
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.workspace.palette;
        let mut col = div().flex().flex_col().gap(px(5.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .w(px(22.))
                        .h(px(14.))
                        .rounded(px(3.))
                        .bg(rgb(color_f32_to_u32(color)))
                        .border_1()
                        .border_color(rgb(theme.border)),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme.muted))
                        .child(label),
                ),
        );

        let tag_base: usize = if secondary { 10 } else { 0 };
        for (ch, ch_name) in ["R", "G", "B"].into_iter().enumerate() {
            let val = color[ch];
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.))
                    .child(
                        div()
                            .text_color(rgb(theme.text))
                            .child(format!("{ch_name}: {val:.2}")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(
                                div()
                                    .id(("mat-ch-dec", tag_base + ch))
                                    .cursor_pointer()
                                    .rounded(px(4.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .bg(rgb(theme.bar))
                                    .text_color(rgb(theme.text))
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child("-")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.material_graph
                                            .adjust_color_channel(id, secondary, ch, -0.05);
                                        if this.material_preview.enabled {
                                            this.sync_material_preview();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id(("mat-ch-inc", tag_base + ch))
                                    .cursor_pointer()
                                    .rounded(px(4.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .bg(rgb(theme.bar))
                                    .text_color(rgb(theme.text))
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child("+")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.material_graph
                                            .adjust_color_channel(id, secondary, ch, 0.05);
                                        if this.material_preview.enabled {
                                            this.sync_material_preview();
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        col
    }

    #[allow(clippy::too_many_lines)]
    fn selected_node_inspector(
        &self,
        id: NodeId,
        node: &MaterialNode,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.workspace.palette;
        let kind = NodeKind::of(node);
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgb(0x0e_11_17))
            .border_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text))
                            .child(format!("{} #{id}", kind.label())),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(self.mat_btn("mat-dup", "Dup", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.material_graph.duplicate_selected();
                                    cx.notify();
                                },
                            )))
                            .child(self.mat_btn("mat-del", "Del", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.material_graph.delete_selected();
                                    cx.notify();
                                },
                            ))),
                    ),
            );

        match node {
            MaterialNode::ConstantColor(c) => {
                section =
                    section.child(self.color_channel_controls(id, false, "RGB Color", *c, cx));
            }
            MaterialNode::ConstantScalar(v) => {
                section = section.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.))
                        .child(
                            div()
                                .text_color(rgb(theme.text))
                                .child(format!("Scalar: {v:.2}")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(4.))
                                .child(self.mat_btn("mat-sc-m", "-0.05", false).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.material_graph.adjust_scalar(id, -0.05);
                                        if this.material_preview.enabled {
                                            this.sync_material_preview();
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(self.mat_btn("mat-sc-p", "+0.05", false).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.material_graph.adjust_scalar(id, 0.05);
                                        if this.material_preview.enabled {
                                            this.sync_material_preview();
                                        }
                                        cx.notify();
                                    }),
                                )),
                        ),
                );
            }
            MaterialNode::CheckerPattern {
                scale,
                color_a,
                color_b,
            } => {
                section = section
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.))
                            .child(
                                div()
                                    .text_color(rgb(theme.text))
                                    .child(format!("Scale: {scale:.0}")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .child(self.mat_btn("mat-chk-m", "-1", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.adjust_checker_scale(id, -1.0);
                                            if this.material_preview.enabled {
                                                this.sync_material_preview();
                                            }
                                            cx.notify();
                                        }),
                                    ))
                                    .child(self.mat_btn("mat-chk-p", "+1", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.adjust_checker_scale(id, 1.0);
                                            if this.material_preview.enabled {
                                                this.sync_material_preview();
                                            }
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(self.color_channel_controls(id, false, "Color A", *color_a, cx))
                    .child(self.color_channel_controls(id, true, "Color B", *color_b, cx));
            }
            MaterialNode::UvCoord => {
                section = section.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme.muted))
                        .child("Outputs mesh texture coordinates (uv.x, uv.y, 0.0)."),
                );
            }
            MaterialNode::TextureSample {
                path,
                tiling,
                channel,
                ..
            } => {
                let label = if path.trim().is_empty() {
                    "Pick Project Texture…".to_owned()
                } else {
                    path.clone()
                };
                let mut channel_pills = div().flex().flex_wrap().gap(px(4.));
                for (c_idx, ch) in TextureChannel::ALL.into_iter().enumerate() {
                    let active = *channel == ch;
                    channel_pills = channel_pills.child(
                        div()
                            .id(("mat-tex-ch", c_idx))
                            .cursor_pointer()
                            .rounded(px(4.))
                            .px(px(6.))
                            .py(px(2.))
                            .text_size(px(10.))
                            .border_1()
                            .border_color(rgb(if active { theme.accent } else { theme.border }))
                            .when(active, |s| {
                                s.bg(rgb(0x16_2a_3a)).text_color(rgb(theme.accent))
                            })
                            .when(!active, |s| {
                                s.bg(rgb(theme.bar))
                                    .text_color(rgb(theme.muted))
                                    .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            })
                            .child(ch.label())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.material_graph.set_texture_channel(id, ch)
                                    && this.material_preview.enabled
                                {
                                    this.sync_material_preview();
                                }
                                cx.notify();
                            })),
                    );
                }
                let binding_info = self
                    .material_graph
                    .graph
                    .resolve_texture_bindings()
                    .ok()
                    .and_then(|bindings| {
                        let trimmed = path.trim();
                        bindings.into_iter().find(|b| {
                            !trimmed.is_empty() && b.path == trimmed && b.srgb == channel.is_srgb()
                        })
                    })
                    .map_or_else(
                        || {
                            format!(
                                "Default slot: {} ({})",
                                channel.default_wgsl_name(),
                                if channel.is_srgb() { "sRGB" } else { "linear" }
                            )
                        },
                        |b| {
                            format!(
                                "@binding({}) {} ({})",
                                b.binding,
                                b.wgsl_name,
                                if b.srgb { "sRGB" } else { "linear" }
                            )
                        },
                    );
                section = section
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme.muted))
                                    .child("Channel"),
                            )
                            .child(channel_pills),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(theme.muted))
                            .child(binding_info),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme.muted))
                                    .child("Texture"),
                            )
                            .child(
                                div()
                                    .id(("mat-tex-cycle", id))
                                    .cursor_pointer()
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .bg(rgb(theme.bar))
                                    .border_1()
                                    .border_color(rgb(theme.border))
                                    .text_size(px(10.5))
                                    .text_color(rgb(theme.text))
                                    .truncate()
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cycle_material_node_texture(id);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme.muted))
                                    .child(format!("UV Tiling: {:.2}×", tiling[0])),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(self.mat_btn("mat-tile-dec", "-", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.nudge_texture_tiling(id, -0.5);
                                            this.sync_material_preview();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(self.mat_btn("mat-tile-inc", "+", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.nudge_texture_tiling(id, 0.5);
                                            this.sync_material_preview();
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    );
            }
            MaterialNode::NormalMap {
                path,
                tiling,
                strength,
                ..
            } => {
                let label = if path.trim().is_empty() {
                    "Pick Normal Map…".to_owned()
                } else {
                    path.clone()
                };
                section = section
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme.muted))
                                    .child("Normal Map"),
                            )
                            .child(
                                div()
                                    .id(("mat-nrm-cycle", id))
                                    .cursor_pointer()
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .bg(rgb(theme.bar))
                                    .border_1()
                                    .border_color(rgb(theme.border))
                                    .text_size(px(10.5))
                                    .text_color(rgb(theme.text))
                                    .truncate()
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let textures = this.discover_project_textures();
                                        if textures.is_empty() {
                                            this.controls.notice =
                                                "No .png/.jpg textures found under assets/".into();
                                        } else {
                                            let current =
                                                match this.material_graph.graph.nodes.get(&id) {
                                                    Some(MaterialNode::NormalMap {
                                                        path, ..
                                                    }) => path.as_str(),
                                                    _ => "",
                                                };
                                            let pos = textures.iter().position(|t| t == current);
                                            let next = pos.map_or_else(
                                                || textures[0].clone(),
                                                |i| textures[(i + 1) % textures.len()].clone(),
                                            );
                                            if this
                                                .material_graph
                                                .set_texture_path(id, next.clone())
                                            {
                                                this.controls.notice =
                                                    format!("Normal map -> {next}");
                                                this.sync_material_preview();
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme.muted))
                                    .child(format!("Strength: {strength:.2}")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(self.mat_btn("mat-nrm-dec", "-0.1", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.adjust_normal_strength(id, -0.1);
                                            if this.material_preview.enabled {
                                                this.sync_material_preview();
                                            }
                                            cx.notify();
                                        }),
                                    ))
                                    .child(self.mat_btn("mat-nrm-inc", "+0.1", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.adjust_normal_strength(id, 0.1);
                                            if this.material_preview.enabled {
                                                this.sync_material_preview();
                                            }
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme.muted))
                                    .child(format!("UV Tiling: {:.2}×", tiling[0])),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(self.mat_btn("mat-ntile-dec", "-", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.nudge_texture_tiling(id, -0.5);
                                            this.sync_material_preview();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(self.mat_btn("mat-ntile-inc", "+", false).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.material_graph.nudge_texture_tiling(id, 0.5);
                                            this.sync_material_preview();
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    );
                for (idx, sock) in self
                    .material_graph
                    .input_sockets(id)
                    .into_iter()
                    .enumerate()
                {
                    let slot = sock.slot;
                    let status = sock
                        .connected
                        .map_or_else(|| "Unconnected".to_owned(), |src| format!("<- #{src}"));
                    section = section.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.))
                            .child(
                                div()
                                    .text_color(rgb(theme.text))
                                    .child(format!("{}: {status}", slot.label())),
                            )
                            .when(sock.connected.is_some(), |row| {
                                row.child(
                                    div()
                                        .id(("mat-nrm-unlink", idx))
                                        .cursor_pointer()
                                        .rounded(px(4.))
                                        .px(px(6.))
                                        .py(px(2.))
                                        .bg(rgb(theme.bar))
                                        .text_color(rgb(theme.muted))
                                        .hover(|s| {
                                            s.bg(rgb(theme.border)).text_color(rgb(theme.text))
                                        })
                                        .child("Unlink")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.material_graph.disconnect_input(id, slot);
                                            cx.notify();
                                        })),
                                )
                            }),
                    );
                }
            }
            MaterialNode::MixColor { .. }
            | MaterialNode::MultiplyScalar { .. }
            | MaterialNode::PbrOutput { .. }
            | MaterialNode::PbrSurface { .. } => {
                if matches!(
                    node,
                    MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. }
                ) {
                    let is_active = self.material_graph.graph.output == Some(id);
                    section = section.child(
                        self.mat_btn(
                            "mat-set-out",
                            if is_active {
                                "Active PBR Output"
                            } else {
                                "Set as Active Output"
                            },
                            is_active,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.material_graph.set_active_output(id);
                            cx.notify();
                        })),
                    );
                }

                for (idx, sock) in self
                    .material_graph
                    .input_sockets(id)
                    .into_iter()
                    .enumerate()
                {
                    let slot = sock.slot;
                    let status = sock
                        .connected
                        .map_or_else(|| "Unconnected".to_owned(), |src| format!("<- #{src}"));
                    section = section.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.))
                            .child(
                                div()
                                    .text_color(rgb(theme.text))
                                    .child(format!("{}: {status}", slot.label())),
                            )
                            .when(sock.connected.is_some(), |row| {
                                row.child(
                                    div()
                                        .id(("mat-unlink", idx))
                                        .cursor_pointer()
                                        .rounded(px(4.))
                                        .px(px(6.))
                                        .py(px(2.))
                                        .bg(rgb(theme.bar))
                                        .text_color(rgb(theme.muted))
                                        .hover(|s| {
                                            s.bg(rgb(theme.border)).text_color(rgb(theme.text))
                                        })
                                        .child("Unlink")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.material_graph.disconnect_input(id, slot);
                                            cx.notify();
                                        })),
                                )
                            }),
                    );
                }
            }
        }

        section
    }

    /// Right-hand Material Graph Inspector dock (`w(px(self.right))`).
    #[allow(clippy::too_many_lines)]
    pub fn material_inspector(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let name_display = self.material_graph.draft_name.as_ref().map_or_else(
            || self.material_graph.active_file.clone(),
            |d| format!("{d}▏"),
        );
        let name_active = self.material_graph.draft_name.is_some();

        let mut content = div()
            .id("material-inspector-scroll")
            .overflow_y_scroll()
            .min_h_0()
            .flex_1()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child("Material Name (assets/materials/<name>.mat.ron)"),
                    )
                    .child(
                        div()
                            .id("mat-name-field")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .p(px(6.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .bg(rgb(0x0b_0d_11))
                            .border_1()
                            .border_color(rgb(if name_active {
                                theme.accent
                            } else {
                                theme.border
                            }))
                            .text_size(px(12.))
                            .text_color(rgb(if name_active {
                                theme.accent
                            } else {
                                theme.text
                            }))
                            .child(name_display)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.material_graph.draft_name =
                                    Some(this.material_graph.active_file.clone());
                                cx.notify();
                            })),
                    ),
            );

        if !self.material_graph.available_materials.is_empty() {
            let mut pills = div().flex().flex_wrap().gap(px(4.));
            for (idx, mat_name) in self
                .material_graph
                .available_materials
                .iter()
                .cloned()
                .enumerate()
            {
                let active = mat_name == self.material_graph.active_file;
                let label = mat_name.clone();
                pills = pills.child(
                    div()
                        .id(("mat-file", idx))
                        .cursor_pointer()
                        .rounded(px(4.))
                        .px(px(6.))
                        .py(px(2.))
                        .text_size(px(10.))
                        .when(active, |s| {
                            s.bg(rgb(theme.accent)).text_color(rgb(0xff_ff_ff))
                        })
                        .when(!active, |s| {
                            s.bg(rgb(theme.bar))
                                .text_color(rgb(theme.muted))
                                .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                        })
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let root = this.project_root.clone();
                            match this.material_graph.load_material(&root, &mat_name) {
                                Ok(()) => {
                                    if this.material_preview.enabled {
                                        this.sync_material_preview();
                                    }
                                }
                                Err(err) => {
                                    this.material_graph.notice = err;
                                }
                            }
                            cx.notify();
                        })),
                );
            }
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child("Project Materials"),
                    )
                    .child(pills),
            );
        }

        content = content.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme.muted))
                        .child("Add Node"),
                )
                .child(self.material_palette(cx)),
        );

        if let Some(sel_id) = self.material_graph.selected
            && let Some(node) = self.material_graph.graph.nodes.get(&sel_id)
        {
            content = content.child(self.selected_node_inspector(sel_id, node, cx));
        } else {
            content = content.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Select a node to edit its parameters or sockets."),
            );
        }

        // Live WGSL / Diagnostics panel.
        let (diag_title, diag_body, is_err) = match &self.material_graph.compile_error {
            Some(err) => ("WGSL Compile Error", err.clone(), true),
            None => (
                "Compiled WGSL",
                self.material_graph
                    .compiled_wgsl
                    .lines()
                    .take(18)
                    .collect::<Vec<_>>()
                    .join("\n"),
                false,
            ),
        };
        content = content.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if is_err { 0xf8_71_71 } else { theme.muted }))
                        .child(diag_title),
                )
                .child(
                    div()
                        .rounded(px(6.))
                        .p(px(8.))
                        .min_w_0()
                        .overflow_hidden()
                        .bg(rgb(0x09_0b_10))
                        .border_1()
                        .border_color(rgb(if is_err { 0x99_1b_1b } else { theme.border }))
                        .text_size(px(10.))
                        .text_color(rgb(if is_err { 0xfc_a5_a5 } else { 0x94_a3_b8 }))
                        .child(diag_body),
                ),
        );

        div()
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
                    .justify_between()
                    .h(px(38.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Material Graph"),
                    )
                    .child(
                        self.mat_btn("mat-new", "+ New", false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let idx = this.material_graph.available_materials.len() + 1;
                                this.material_graph.new_material(&format!("material_{idx}"));
                                cx.notify();
                            })),
                    ),
            )
            .child(content)
    }

    /// Keyboard handler while the Material Node-Graph workspace is active.
    pub fn material_key_down(&mut self, event: &KeyDownEvent) -> bool {
        let key = event.keystroke.key.as_str();
        if let Some(mut draft) = self.material_graph.draft_name.take() {
            match key {
                "enter" | "return" => {
                    self.material_graph.set_material_name(&draft);
                    return true;
                }
                "escape" => return true,
                "backspace" => {
                    draft.pop();
                    self.material_graph.draft_name = Some(draft);
                    return true;
                }
                "space" | " " => {
                    draft.push('_');
                    self.material_graph.draft_name = Some(draft);
                    return true;
                }
                _ => {
                    if let Some(ch) = &event.keystroke.key_char
                        && !ch.chars().any(char::is_control)
                    {
                        draft.push_str(ch);
                    }
                    self.material_graph.draft_name = Some(draft);
                    return true;
                }
            }
        }

        let cmd = event.keystroke.modifiers.platform || event.keystroke.modifiers.control;
        match key {
            "escape" if self.material_graph.is_dragging() => {
                self.material_graph.cancel_drag();
                true
            }
            "delete" | "backspace" => self.material_graph.delete_selected(),
            "d" if cmd => self.material_graph.duplicate_selected().is_some(),
            "0" | "f" if !cmd => {
                self.material_graph.reset_view();
                true
            }
            _ => false,
        }
    }
}
