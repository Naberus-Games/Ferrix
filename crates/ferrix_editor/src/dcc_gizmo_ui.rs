//! GPUI 0.3 viewport overlays, floating tool strips, and inspector controls
//! for interactive 3D sculpting, skeletal rigging, weight painting, and IK posing.
#![cfg(feature = "editor")]

use crate::{
    Editor,
    dcc_gizmo::{
        BoneHandle, IkHandle, IkSolverKind, ProjectedBone, ProjectedIkGizmo, SCULPT_BRUSHES,
        ViewportDccMode, WEIGHT_BRUSH_OPS, WeightHeatmapDot, project_brush_ring,
        sculpt_brush_label, weight_op_label,
    },
};
use ferrix_core::prelude::Vec3;
use glam::Vec2;
use gpui::{
    Context, Div, FontWeight, MouseButton, Path, PathBuilder, Pixels, Point, Rgba, canvas, div,
    point, prelude::*, px, rgb, rgba,
};
use std::f32::consts::TAU;

const HALO: u32 = 0x0d_11_18_a8;
const GOLD: u32 = 0xff_d6_33;
const CYAN: u32 = 0x38_bd_f8;
const ORANGE: u32 = 0x00f9_7316;
const MAGENTA: u32 = 0xd9_46_ef;
const GREEN: u32 = 0x22_c5_5e;
const RED: u32 = 0xef_44_44;

fn to_pt(origin: Point<Pixels>, p: Vec2) -> Point<Pixels> {
    origin + point(px(p.x), px(p.y))
}

fn stroke_line(
    out: &mut Vec<(Path, Rgba)>,
    origin: Point<Pixels>,
    a: Vec2,
    b: Vec2,
    width: f32,
    col: u32,
) {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(to_pt(origin, a));
    path.line_to(to_pt(origin, b));
    if let Ok(built) = path.build() {
        out.push((built, rgba(col)));
    }
}

fn stroke_poly(
    out: &mut Vec<(Path, Rgba)>,
    origin: Point<Pixels>,
    pts: &[Vec2],
    width: f32,
    col: u32,
) {
    if pts.len() < 2 {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(to_pt(origin, pts[0]));
    for p in &pts[1..] {
        path.line_to(to_pt(origin, *p));
    }
    if let Ok(built) = path.build() {
        out.push((built, rgba(col)));
    }
}

fn fill_poly(out: &mut Vec<(Path, Rgba)>, origin: Point<Pixels>, pts: &[Vec2], col: u32) {
    if pts.len() < 3 {
        return;
    }
    let mut path = PathBuilder::fill();
    path.move_to(to_pt(origin, pts[0]));
    for p in &pts[1..] {
        path.line_to(to_pt(origin, *p));
    }
    path.close();
    if let Ok(built) = path.build() {
        out.push((built, rgba(col)));
    }
}

fn circle_pts(center: Vec2, radius: f32, segments: usize) -> Vec<Vec2> {
    (0..=segments)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let a = TAU * (i as f32 / segments as f32);
            let (s, c) = a.sin_cos();
            center + Vec2::new(c, s) * radius
        })
        .collect()
}

fn diamond_pts(center: Vec2, radius: f32) -> [Vec2; 4] {
    [
        center + Vec2::new(0.0, -radius),
        center + Vec2::new(radius, 0.0),
        center + Vec2::new(0.0, radius),
        center + Vec2::new(-radius, 0.0),
    ]
}

#[derive(Clone)]
struct OverlaySnapshot {
    mode: ViewportDccMode,
    brush_rings: Vec<(Vec<Vec2>, bool)>,
    normal_tick: Option<(Vec2, Vec2)>,
    bones: Vec<ProjectedBone>,
    heatmap: Vec<WeightHeatmapDot>,
    ik: Option<ProjectedIkGizmo>,
}

fn paint_bones(
    bones: &[ProjectedBone],
    dimmed: bool,
    origin: Point<Pixels>,
    out: &mut Vec<(Path, Rgba)>,
) {
    let alpha_fill: u32 = if dimmed { 0x44 } else { 0x72 };
    let alpha_edge: u32 = if dimmed { 0x88 } else { 0xf0 };

    for bone in bones {
        let a = bone.head_2d;
        let b = bone.tail_2d;
        let delta = b - a;
        let len = delta.length();
        let hovered_head = matches!(bone.hover, Some(BoneHandle::Head(_)));
        let hovered_tail = matches!(bone.hover, Some(BoneHandle::Tail(_)));
        let hovered_segment = matches!(bone.hover, Some(BoneHandle::Segment(_)));
        let color_rgb = if bone.selected || hovered_segment {
            GOLD
        } else {
            CYAN
        };

        if len > 4.0 {
            let dir = delta / len;
            let perp = Vec2::new(-dir.y, dir.x);
            let shoulder = a + dir * (len * 0.22);
            let half_w = (len * 0.10).clamp(4.0, 11.0);
            let left = shoulder + perp * half_w;
            let right = shoulder - perp * half_w;

            // Octahedral bone wedge
            fill_poly(
                out,
                origin,
                &[a, left, b, right],
                (color_rgb << 8) | alpha_fill,
            );
            let w = if bone.selected { 2.4 } else { 1.7 };
            stroke_poly(out, origin, &[a, left, b, right, a], w + 1.5, HALO);
            stroke_poly(
                out,
                origin,
                &[a, left, b, right, a],
                w,
                (color_rgb << 8) | alpha_edge,
            );
        } else {
            stroke_line(out, origin, a, b, 2.2, (color_rgb << 8) | alpha_edge);
        }

        // Head & tail joint circles
        let head_r = if hovered_head { 7.0 } else { 5.0 };
        let tail_r = if hovered_tail { 6.5 } else { 4.4 };
        let head_col = if hovered_head {
            (GOLD << 8) | 0xff
        } else if bone.selected {
            0xff_f5_cc_ff
        } else {
            (CYAN << 8) | alpha_edge
        };
        let tail_col = if hovered_tail {
            (GOLD << 8) | 0xff
        } else if bone.selected {
            (ORANGE << 8) | 0xff
        } else {
            0xe2_e8_f0_ee
        };

        fill_poly(out, origin, &circle_pts(a, head_r + 1.4, 14), HALO);
        fill_poly(out, origin, &circle_pts(a, head_r, 14), head_col);
        fill_poly(out, origin, &circle_pts(b, tail_r + 1.4, 14), HALO);
        fill_poly(out, origin, &circle_pts(b, tail_r, 14), tail_col);
    }
}

fn paint_ik(ik: &ProjectedIkGizmo, origin: Point<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    // Solved IK chain polyline
    if ik.chain_2d.len() >= 2 {
        let chain_col = if ik.reached {
            (GREEN << 8) | 0xee
        } else {
            (ORANGE << 8) | 0xee
        };
        stroke_poly(out, origin, &ik.chain_2d, 4.4, HALO);
        stroke_poly(out, origin, &ik.chain_2d, 2.5, chain_col);
    }

    // Pole vector guide line from mid joint to pole handle
    if let (Some(mid), Some(pole)) = (ik.chain_2d.get(1).copied(), ik.pole_2d) {
        stroke_line(out, origin, mid, pole, 2.2, HALO);
        stroke_line(out, origin, mid, pole, 1.3, (MAGENTA << 8) | 0xbb);
    }

    // Pole handle diamond
    if let Some(pole) = ik.pole_2d {
        let hot = ik.active == Some(IkHandle::Pole) || ik.hovered == Some(IkHandle::Pole);
        let r = if hot { 10.5 } else { 8.5 };
        let col = if hot {
            (GOLD << 8) | 0xff
        } else {
            (MAGENTA << 8) | 0xee
        };
        fill_poly(out, origin, &diamond_pts(pole, r + 2.0), HALO);
        fill_poly(out, origin, &diamond_pts(pole, r), col);
        stroke_poly(
            out,
            origin,
            &[
                pole + Vec2::new(0.0, -r),
                pole + Vec2::new(r, 0.0),
                pole + Vec2::new(0.0, r),
                pole + Vec2::new(-r, 0.0),
                pole + Vec2::new(0.0, -r),
            ],
            1.6,
            0xff_ff_ff_ee,
        );
    }

    // Target handle diamond + crosshair
    if let Some(target) = ik.target_2d {
        let hot = ik.active == Some(IkHandle::Target) || ik.hovered == Some(IkHandle::Target);
        let r = if hot { 12.0 } else { 9.5 };
        let col = if hot {
            (GOLD << 8) | 0xff
        } else {
            (ORANGE << 8) | 0xf2
        };
        fill_poly(out, origin, &diamond_pts(target, r + 2.2), HALO);
        fill_poly(out, origin, &diamond_pts(target, r), col);
        let arm = r + 5.0;
        stroke_line(
            out,
            origin,
            target - Vec2::X * arm,
            target + Vec2::X * arm,
            1.6,
            0xff_ff_ff_cc,
        );
        stroke_line(
            out,
            origin,
            target - Vec2::Y * arm,
            target + Vec2::Y * arm,
            1.6,
            0xff_ff_ff_cc,
        );
    }
}

fn paint_overlay(snap: &OverlaySnapshot, origin: Point<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    // 1. Weight-paint heatmap dots (behind bones & brush cursor)
    if snap.mode == ViewportDccMode::WeightPaint {
        for dot in &snap.heatmap {
            let r = if dot.weight > 0.05 { 3.6 } else { 2.4 };
            fill_poly(out, origin, &diamond_pts(dot.pos_2d, r + 0.9), HALO);
            fill_poly(out, origin, &diamond_pts(dot.pos_2d, r), dot.color_rgba);
        }
    }

    // 2. Projected skeleton bones
    if matches!(
        snap.mode,
        ViewportDccMode::Rig | ViewportDccMode::WeightPaint | ViewportDccMode::IkPose
    ) {
        let dimmed = snap.mode != ViewportDccMode::Rig;
        paint_bones(&snap.bones, dimmed, origin, out);
    }

    // 3. IK handles & solved chain
    if let Some(ik) = &snap.ik {
        paint_ik(ik, origin, out);
    }

    // 4. Sculpt / WeightPaint 3D tangent-plane brush rings
    for (ring, is_primary) in &snap.brush_rings {
        let (width, col) = if *is_primary {
            let main_rgb = if snap.mode == ViewportDccMode::WeightPaint {
                ORANGE
            } else {
                CYAN
            };
            (2.2, (main_rgb << 8) | 0xf2)
        } else {
            (1.4, (CYAN << 8) | 0x77)
        };
        stroke_poly(out, origin, ring, width + 1.8, HALO);
        stroke_poly(out, origin, ring, width, col);
    }
    if let Some((a, b)) = snap.normal_tick {
        stroke_line(out, origin, a, b, 3.2, HALO);
        stroke_line(out, origin, a, b, 1.8, (GOLD << 8) | 0xf0);
    }
}

impl Editor {
    fn build_dcc_overlay_snapshot(&self) -> OverlaySnapshot {
        let screen = self.screen();
        let mode = self.dcc.mode;
        let mut brush_rings = Vec::new();
        let mut normal_tick = None;

        if matches!(mode, ViewportDccMode::Sculpt | ViewportDccMode::WeightPaint)
            && let Some(hit) = self.dcc.hover_hit
        {
            let radius = if mode == ViewportDccMode::WeightPaint {
                self.dcc.weight_paint.radius
            } else {
                self.dcc.sculpt.radius
            };
            let world_scale = self.dcc.mesh_transform.scale.max_element().max(0.01);
            let r_world = radius * world_scale;
            let primary = project_brush_ring(screen, hit.world_pos, hit.world_normal, r_world, 36);
            if primary.len() >= 3 {
                brush_rings.push((primary, true));
            }
            let inner =
                project_brush_ring(screen, hit.world_pos, hit.world_normal, r_world * 0.45, 24);
            if inner.len() >= 3 {
                brush_rings.push((inner, false));
            }
            if let (Some(a), Some(b)) = (
                screen.project(hit.world_pos),
                screen.project(hit.world_pos + hit.world_normal * (r_world * 0.45)),
            ) {
                normal_tick = Some((a, b));
            }

            // Mirror symmetry cursor previews in Sculpt mode
            if mode == ViewportDccMode::Sculpt {
                let sym = self.dcc.sculpt.symmetry;
                let xs: &[f32] = if sym.x { &[1.0, -1.0] } else { &[1.0] };
                let ys: &[f32] = if sym.y { &[1.0, -1.0] } else { &[1.0] };
                let zs: &[f32] = if sym.z { &[1.0, -1.0] } else { &[1.0] };
                for &sx in xs {
                    for &sy in ys {
                        for &sz in zs {
                            if (sx - 1.0).abs() < 1e-3
                                && (sy - 1.0).abs() < 1e-3
                                && (sz - 1.0).abs() < 1e-3
                            {
                                continue;
                            }
                            let sign = Vec3::new(sx, sy, sz);
                            let mir_world = self.dcc.local_to_world(hit.local_pos * sign);
                            let mir_norm = (hit.local_normal * sign).normalize_or_zero();
                            let ring = project_brush_ring(screen, mir_world, mir_norm, r_world, 24);
                            if ring.len() >= 3 {
                                brush_rings.push((ring, false));
                            }
                        }
                    }
                }
            }
        }

        let bones = if matches!(
            mode,
            ViewportDccMode::Rig | ViewportDccMode::WeightPaint | ViewportDccMode::IkPose
        ) {
            self.dcc.project_bones(screen)
        } else {
            Vec::new()
        };

        let heatmap = if mode == ViewportDccMode::WeightPaint {
            self.dcc.project_weight_heatmap(screen)
        } else {
            Vec::new()
        };

        let ik = if mode == ViewportDccMode::IkPose {
            Some(self.dcc.project_ik_gizmo(screen))
        } else {
            None
        };

        OverlaySnapshot {
            mode,
            brush_rings,
            normal_tick,
            bones,
            heatmap,
            ik,
        }
    }

    /// Compact mode toggle strip (`Obj | Sculpt | Rig | Weight | IK`) for `viewport_header`.
    pub fn dcc_mode_strip(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut strip = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(6.))
            .bg(rgb(0x0c_0e_12))
            .border_1()
            .border_color(rgb(theme.border));

        for mode in ViewportDccMode::ALL {
            let active = self.dcc.mode == mode;
            let (id, label) = match mode {
                ViewportDccMode::Object => ("dcc-mode-object", "Obj"),
                ViewportDccMode::Sculpt => ("dcc-mode-sculpt", "Sculpt"),
                ViewportDccMode::Rig => ("dcc-mode-rig", "Rig"),
                ViewportDccMode::WeightPaint => ("dcc-mode-weight", "Weight"),
                ViewportDccMode::IkPose => ("dcc-mode-ik", "IK"),
            };
            strip = strip.child(
                div()
                    .id(id)
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .px(px(5.))
                    .py(px(2.))
                    .text_size(px(10.5))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .when(active, |s| {
                        s.bg(rgb(0x1f_2b_3d)).text_color(rgb(theme.accent))
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dcc.set_mode(mode);
                        this.controls.notice = this.dcc.status_text();
                        cx.notify();
                    })),
            );
        }
        strip
    }

    /// 3D viewport overlay rendering brush rings, bone chains, weight heatmap dots,
    /// IK target/pole diamond handles, and a compact floating tool strip.
    pub fn dcc_overlay(&self, mut view: Div, cx: &mut Context<Self>) -> Div {
        if self.playing.is_some() || !self.dcc.is_active() {
            return view;
        }
        let snap = self.build_dcc_overlay_snapshot();
        let draw_canvas = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let mut paths = Vec::new();
                paint_overlay(&snap, bounds.origin, &mut paths);
                for (path, color) in paths {
                    window.paint_path(path, color);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        view = view.child(draw_canvas);

        let mut bottom_stack = div()
            .absolute()
            .left(px(10.))
            .right(px(10.))
            .bottom(px(10.))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.));

        if self.dcc.mode == ViewportDccMode::WeightPaint {
            bottom_stack = bottom_stack.child(self.dcc_weight_legend(cx));
        }
        bottom_stack = bottom_stack.child(self.dcc_floating_strip(cx));

        view.child(bottom_stack)
    }

    fn dcc_weight_legend(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let stops: [(&str, u32); 5] = [
            ("0.0", 0x14_40_ff),
            ("0.25", 0x14_ff_ff),
            ("0.5", 0x14_ff_14),
            ("0.75", 0xff_ff_0d),
            ("1.0", 0xff_26_0d),
        ];
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(rgba(0x11_15_1d_dd))
            .border_1()
            .border_color(rgb(theme.border))
            .text_size(px(10.))
            .text_color(rgb(theme.muted))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child("Weight:");
        for (lbl, col) in stops {
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .child(div().size(px(8.)).rounded(px(2.)).bg(rgb(col)))
                    .child(lbl),
            );
        }
        row
    }

    #[allow(clippy::too_many_lines)]
    fn dcc_floating_strip(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .max_w_full()
            .gap(px(4.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(rgba(0x10_14_1c_e8))
            .border_1()
            .border_color(rgb(theme.border))
            .text_size(px(10.5))
            .text_color(rgb(theme.text))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            );

        match self.dcc.mode {
            ViewportDccMode::Sculpt => {
                for (bi, brush) in SCULPT_BRUSHES.into_iter().enumerate() {
                    let active = self.dcc.sculpt.brush == brush;
                    let label = sculpt_brush_label(brush);
                    bar = bar.child(
                        div()
                            .id(("dcc-brush", bi))
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .when(active, |s| s.bg(rgb(0x1e_3a_5f)).text_color(rgb(CYAN)))
                            .when(!active, |s| {
                                s.text_color(rgb(theme.muted))
                                    .hover(|s| s.bg(rgb(theme.border)))
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dcc.sculpt.brush = brush;
                                cx.notify();
                            })),
                    );
                }
                bar = bar
                    .child(
                        div()
                            .text_color(rgb(theme.muted))
                            .child(format!("R {:.2}", self.dcc.sculpt.radius)),
                    )
                    .child(
                        div()
                            .text_color(rgb(theme.muted))
                            .child(format!("S {:.2}", self.dcc.sculpt.strength)),
                    )
                    .child(
                        self.dcc_sym_chip(0, "X", self.dcc.sculpt.symmetry.x, cx, |s| {
                            s.symmetry.x = !s.symmetry.x;
                        }),
                    )
                    .child(
                        self.dcc_sym_chip(1, "Y", self.dcc.sculpt.symmetry.y, cx, |s| {
                            s.symmetry.y = !s.symmetry.y;
                        }),
                    )
                    .child(
                        self.dcc_sym_chip(2, "Z", self.dcc.sculpt.symmetry.z, cx, |s| {
                            s.symmetry.z = !s.symmetry.z;
                        }),
                    )
                    .child(
                        div()
                            .id("dcc-strip-dyntopo")
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x1b_26_36))
                            .text_color(rgb(CYAN))
                            .child("Dyntopo")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dcc.trigger_dyntopo_subdivide(None);
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("dcc-strip-remesh")
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x1b_26_36))
                            .text_color(rgb(CYAN))
                            .child("Remesh")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Err(err) = this.dcc.trigger_voxel_remesh() {
                                    this.dcc.status = err;
                                }
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    );
            }
            ViewportDccMode::Rig => {
                bar = bar
                    .child(
                        div()
                            .id("dcc-strip-add-bone")
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x1b_2e_2a))
                            .text_color(rgb(GREEN))
                            .child("+ Child Bone")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Err(err) = this.dcc.add_child_bone(None) {
                                    this.dcc.status = err;
                                }
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("dcc-strip-del-bone")
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x32_1a_1d))
                            .text_color(rgb(RED))
                            .child("Del Bone")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Err(err) = this.dcc.delete_selected_bone() {
                                    this.dcc.status = err;
                                }
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("dcc-strip-autoweight")
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x1e_2c_42))
                            .text_color(rgb(CYAN))
                            .child("Auto-Weight")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let iters = this.dcc.weight_paint.auto_weight_iterations;
                                if let Err(err) = this.dcc.auto_weight(iters) {
                                    this.dcc.status = err;
                                }
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    );
            }
            ViewportDccMode::WeightPaint => {
                for (oi, op) in WEIGHT_BRUSH_OPS.into_iter().enumerate() {
                    let active = self.dcc.weight_paint.op == op;
                    let label = weight_op_label(op);
                    bar = bar.child(
                        div()
                            .id(("dcc-wop", oi))
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .when(active, |s| s.bg(rgb(0x3a_24_14)).text_color(rgb(ORANGE)))
                            .when(!active, |s| {
                                s.text_color(rgb(theme.muted))
                                    .hover(|s| s.bg(rgb(theme.border)))
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dcc.weight_paint.op = op;
                                cx.notify();
                            })),
                    );
                }
                bar = bar
                    .child(div().text_color(rgb(theme.muted)).child(format!(
                        "R {:.2}  W {:.2}",
                        self.dcc.weight_paint.radius, self.dcc.weight_paint.value
                    )))
                    .child(
                        div()
                            .id("dcc-strip-wp-auto")
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x1e_2c_42))
                            .text_color(rgb(CYAN))
                            .child("Heat Auto-Weight")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let iters = this.dcc.weight_paint.auto_weight_iterations;
                                if let Err(err) = this.dcc.auto_weight(iters) {
                                    this.dcc.status = err;
                                }
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    );
            }
            ViewportDccMode::IkPose => {
                for (si, solver) in IkSolverKind::ALL.into_iter().enumerate() {
                    let active = self.dcc.ik_solver == solver;
                    let label = solver.label();
                    bar = bar.child(
                        div()
                            .id(("dcc-ik-solver", si))
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .when(active, |s| s.bg(rgb(0x38_1f_3d)).text_color(rgb(MAGENTA)))
                            .when(!active, |s| {
                                s.text_color(rgb(theme.muted))
                                    .hover(|s| s.bg(rgb(theme.border)))
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dcc.ik_solver = solver;
                                this.dcc.solve_ik();
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    );
                }
                bar = bar
                    .child(
                        div()
                            .id("dcc-strip-ik-solve")
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x1b_2e_2a))
                            .text_color(rgb(GREEN))
                            .child("Solve")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dcc.solve_ik();
                                this.controls.notice = this.dcc.status_text();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("dcc-strip-ik-reset")
                            .cursor_pointer()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x22_25_2e))
                            .text_color(rgb(theme.muted))
                            .child("Sync Handles")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dcc.sync_ik_handles_from_chain();
                                cx.notify();
                            })),
                    );
            }
            ViewportDccMode::Object => {}
        }

        // Common Save GLB button at right end of strip
        bar.child(
            div()
                .id("dcc-strip-save-glb")
                .cursor_pointer()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(4.))
                .bg(rgb(0x1f_2b_3d))
                .text_color(rgb(theme.accent))
                .child("Save GLB")
                .on_click(cx.listener(|this, _, _, cx| {
                    let root = this.project_root.clone();
                    match this.dcc.save_glb(&root) {
                        Ok(path) => {
                            this.controls.notice = format!("Exported {}", path.display());
                        }
                        Err(err) => {
                            this.controls.notice = format!("GLB export failed: {err}");
                        }
                    }
                    cx.notify();
                })),
        )
    }

    fn dcc_sym_chip(
        &self,
        axis_idx: usize,
        axis: &'static str,
        active: bool,
        cx: &mut Context<Self>,
        toggle: fn(&mut crate::dcc_gizmo::SculptSettings),
    ) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        div()
            .id(("dcc-sym", axis_idx))
            .cursor_pointer()
            .px(px(5.))
            .py(px(2.))
            .rounded(px(4.))
            .when(active, |s| s.bg(rgb(0x3a_33_19)).text_color(rgb(GOLD)))
            .when(!active, |s| {
                s.text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.border)))
            })
            .child(axis)
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(&mut this.dcc.sculpt);
                cx.notify();
            }))
    }

    fn dcc_stepper(
        &self,
        id: &'static str,
        label: &'static str,
        value_text: String,
        cx: &mut Context<Self>,
        on_dec: fn(&mut crate::dcc_gizmo::DccViewportState),
        on_inc: fn(&mut crate::dcc_gizmo::DccViewportState),
    ) -> Div {
        let theme = self.workspace.palette;
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .min_w_0()
            .text_size(px(11.))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(theme.muted))
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .id((id, 0usize))
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_color(rgb(theme.text))
                            .child("-")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                on_dec(&mut this.dcc);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .text_center()
                            .text_color(rgb(theme.text))
                            .child(value_text),
                    )
                    .child(
                        div()
                            .id((id, 1usize))
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_color(rgb(theme.text))
                            .child("+")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                on_inc(&mut this.dcc);
                                cx.notify();
                            })),
                    ),
            )
    }

    /// Inspector panel section displayed in the right dock whenever a DCC mode is active.
    #[allow(clippy::too_many_lines)]
    pub fn dcc_inspector_section(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut col = div()
            .flex()
            .flex_col()
            .min_w_0()
            .overflow_hidden()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgb(theme.panel))
            .border_1()
            .border_color(rgb(theme.border));

        // Header + Undo/Redo
        col = col.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme.text))
                        .child(format!("DCC · {}", self.dcc.mode.label())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .id("dcc-insp-undo")
                                .cursor_pointer()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(rgb(theme.bar))
                                .text_size(px(10.))
                                .text_color(rgb(if self.dcc.can_undo() {
                                    theme.text
                                } else {
                                    theme.muted
                                }))
                                .child("Undo")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.dcc.undo() {
                                        this.controls.notice = this.dcc.status_text();
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            div()
                                .id("dcc-insp-redo")
                                .cursor_pointer()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(rgb(theme.bar))
                                .text_size(px(10.))
                                .text_color(rgb(if self.dcc.can_redo() {
                                    theme.text
                                } else {
                                    theme.muted
                                }))
                                .child("Redo")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.dcc.redo() {
                                        this.controls.notice = this.dcc.status_text();
                                        cx.notify();
                                    }
                                })),
                        ),
                ),
        );

        // Mesh/Rig stats
        col = col.child(
            div()
                .text_size(px(10.))
                .text_color(rgb(theme.muted))
                .child(format!(
                    "{} verts · {} faces · {} bones",
                    self.dcc.mesh.vertices.len(),
                    self.dcc.mesh.faces.len(),
                    self.dcc.skeleton.bones.len()
                )),
        );

        match self.dcc.mode {
            ViewportDccMode::Sculpt => {
                col = col
                    .child(self.dcc_stepper(
                        "dcc-sculpt-rad",
                        "Radius",
                        format!("{:.2}", self.dcc.sculpt.radius),
                        cx,
                        |d| d.sculpt.radius = (d.sculpt.radius - 0.05).clamp(0.05, 4.0),
                        |d| d.sculpt.radius = (d.sculpt.radius + 0.05).clamp(0.05, 4.0),
                    ))
                    .child(self.dcc_stepper(
                        "dcc-sculpt-str",
                        "Strength",
                        format!("{:.2}", self.dcc.sculpt.strength),
                        cx,
                        |d| d.sculpt.strength = (d.sculpt.strength - 0.1).clamp(-2.0, 2.0),
                        |d| d.sculpt.strength = (d.sculpt.strength + 0.1).clamp(-2.0, 2.0),
                    ))
                    .child(self.dcc_stepper(
                        "dcc-sculpt-fall",
                        "Falloff",
                        format!("{:.2}", self.dcc.sculpt.falloff),
                        cx,
                        |d| d.sculpt.falloff = (d.sculpt.falloff - 0.1).clamp(0.25, 2.0),
                        |d| d.sculpt.falloff = (d.sculpt.falloff + 0.1).clamp(0.25, 2.0),
                    ))
                    .child(self.dcc_stepper(
                        "dcc-sculpt-edge",
                        "Dyntopo Edge",
                        format!("{:.2}", self.dcc.sculpt.dyntopo_max_edge),
                        cx,
                        |d| {
                            d.sculpt.dyntopo_max_edge =
                                (d.sculpt.dyntopo_max_edge - 0.05).clamp(0.05, 2.0);
                        },
                        |d| {
                            d.sculpt.dyntopo_max_edge =
                                (d.sculpt.dyntopo_max_edge + 0.05).clamp(0.05, 2.0);
                        },
                    ))
                    .child(self.dcc_stepper(
                        "dcc-sculpt-vox",
                        "Voxel Size",
                        format!("{:.2}", self.dcc.sculpt.voxel_size),
                        cx,
                        |d| d.sculpt.voxel_size = (d.sculpt.voxel_size - 0.05).clamp(0.08, 1.5),
                        |d| d.sculpt.voxel_size = (d.sculpt.voxel_size + 0.05).clamp(0.08, 1.5),
                    ));
            }
            ViewportDccMode::Rig | ViewportDccMode::WeightPaint => {
                // Bone list selector
                let mut bones_box = div()
                    .id("dcc-bones-scroll")
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .max_h(px(160.))
                    .overflow_y_scroll();
                for (i, bone) in self.dcc.skeleton.bones.iter().enumerate() {
                    let selected = self.dcc.selected_bone == Some(i);
                    let label = format!("{} ({:.2}m)", bone.name, bone.length());
                    bones_box = bones_box.child(
                        div()
                            .id(("dcc-bone-row", i))
                            .flex_none()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(3.))
                            .rounded(px(4.))
                            .text_size(px(11.))
                            .when(selected, |s| s.bg(rgb(0x1f_2b_3d)).text_color(rgb(GOLD)))
                            .when(!selected, |s| {
                                s.bg(rgb(theme.bar))
                                    .text_color(rgb(theme.text))
                                    .hover(|s| s.bg(rgb(theme.border)))
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dcc.select_bone(Some(i));
                                cx.notify();
                            })),
                    );
                }
                col = col.child(bones_box);

                if self.dcc.mode == ViewportDccMode::WeightPaint {
                    col = col
                        .child(self.dcc_stepper(
                            "dcc-wp-rad",
                            "Brush Radius",
                            format!("{:.2}", self.dcc.weight_paint.radius),
                            cx,
                            |d| {
                                d.weight_paint.radius =
                                    (d.weight_paint.radius - 0.05).clamp(0.05, 4.0);
                            },
                            |d| {
                                d.weight_paint.radius =
                                    (d.weight_paint.radius + 0.05).clamp(0.05, 4.0);
                            },
                        ))
                        .child(self.dcc_stepper(
                            "dcc-wp-str",
                            "Strength",
                            format!("{:.2}", self.dcc.weight_paint.strength),
                            cx,
                            |d| {
                                d.weight_paint.strength =
                                    (d.weight_paint.strength - 0.1).clamp(0.05, 1.0);
                            },
                            |d| {
                                d.weight_paint.strength =
                                    (d.weight_paint.strength + 0.1).clamp(0.05, 1.0);
                            },
                        ))
                        .child(self.dcc_stepper(
                            "dcc-wp-val",
                            "Target Weight",
                            format!("{:.2}", self.dcc.weight_paint.value),
                            cx,
                            |d| d.weight_paint.value = (d.weight_paint.value - 0.1).clamp(0.0, 1.0),
                            |d| d.weight_paint.value = (d.weight_paint.value + 0.1).clamp(0.0, 1.0),
                        ));
                }
            }
            ViewportDccMode::IkPose => {
                let t = self.dcc.ik_target;
                let p = self.dcc.ik_pole;
                col = col
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(ORANGE))
                            .child(format!("Target: ({:.2}, {:.2}, {:.2})", t.x, t.y, t.z)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MAGENTA))
                            .child(format!("Pole:   ({:.2}, {:.2}, {:.2})", p.x, p.y, p.z)),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(if self.dcc.ik_reached { GREEN } else { ORANGE }))
                            .child(format!(
                                "Chain: {} bones · {}",
                                self.dcc.ik_chain.len(),
                                if self.dcc.ik_reached {
                                    "Target reached"
                                } else {
                                    "Out of reach (clamped)"
                                }
                            )),
                    );
            }
            ViewportDccMode::Object => {}
        }

        col.child(
            div()
                .text_size(px(10.))
                .text_color(rgb(theme.muted))
                .child(self.dcc.status_text()),
        )
    }

    /// Keyboard shortcuts when a DCC viewport mode is active.
    /// Returns `true` if the key press was consumed.
    pub fn dcc_key_down(&mut self, key: &str, shift: bool) -> bool {
        if !self.dcc.is_active() {
            return false;
        }
        let step = if shift { 0.15 } else { 0.05 };
        match key {
            "escape" => {
                if self.dcc.has_active_drag() {
                    self.dcc.cancel_interaction();
                } else {
                    self.dcc.set_mode(ViewportDccMode::Object);
                }
                self.controls.notice = self.dcc.status_text();
                return true;
            }
            "[" | "]" => {
                let delta = if key == "]" { step } else { -step };
                match self.dcc.mode {
                    ViewportDccMode::Sculpt => {
                        self.dcc.sculpt.radius = (self.dcc.sculpt.radius + delta).clamp(0.05, 4.0);
                        return true;
                    }
                    ViewportDccMode::WeightPaint => {
                        self.dcc.weight_paint.radius =
                            (self.dcc.weight_paint.radius + delta).clamp(0.05, 4.0);
                        return true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }

        let digit = key
            .as_bytes()
            .first()
            .filter(|&&b| key.len() == 1 && b.is_ascii_digit() && b >= b'1')
            .map(|&b| usize::from(b - b'1'));

        match self.dcc.mode {
            ViewportDccMode::Sculpt => {
                if let Some(idx) = digit.filter(|&i| i < SCULPT_BRUSHES.len()) {
                    self.dcc.sculpt.brush = SCULPT_BRUSHES[idx];
                    return true;
                }
                match key {
                    "x" => self.dcc.sculpt.symmetry.x = !self.dcc.sculpt.symmetry.x,
                    "y" => self.dcc.sculpt.symmetry.y = !self.dcc.sculpt.symmetry.y,
                    "z" => self.dcc.sculpt.symmetry.z = !self.dcc.sculpt.symmetry.z,
                    _ => return false,
                }
                true
            }
            ViewportDccMode::Rig => match key {
                "a" => {
                    let _ = self.dcc.add_child_bone(None);
                    self.controls.notice = self.dcc.status_text();
                    true
                }
                "backspace" | "delete" => {
                    let _ = self.dcc.delete_selected_bone();
                    self.controls.notice = self.dcc.status_text();
                    true
                }
                _ => false,
            },
            ViewportDccMode::WeightPaint => {
                if let Some(idx) = digit.filter(|&i| i < WEIGHT_BRUSH_OPS.len()) {
                    self.dcc.weight_paint.op = WEIGHT_BRUSH_OPS[idx];
                    return true;
                }
                false
            }
            ViewportDccMode::IkPose => {
                if let Some(idx) = digit.filter(|&i| i < IkSolverKind::ALL.len()) {
                    self.dcc.ik_solver = IkSolverKind::ALL[idx];
                    self.dcc.solve_ik();
                    return true;
                }
                false
            }
            ViewportDccMode::Object => false,
        }
    }
}
