//! Unreal Engine 5-style 3D-projected transform gizmos and viewport tool strip.
use crate::{
    Editor,
    transform::{
        Constraint, GIZMO_PIXELS, Input, PLANE_MAX, PLANE_MIN, ROTATE_RING_RATIO, SCALE_BAND_MAX,
        SCALE_BAND_MIN, Screen, Space, TRACKBALL_RATIO, Tool, gizmo_axes, plane_pair,
        quarter_arc_basis, ring_basis,
    },
};
use ferrix_core::prelude::Vec3;
use glam::Vec2;
use gpui::{
    Bounds, Div, FontWeight, Path, PathBuilder, Pixels, Point, Rgba, canvas, div, point,
    prelude::*, px, rgb, rgba, svg,
};
use std::{
    f32::consts::{FRAC_PI_2, TAU},
    rc::Rc,
};

/// Axis labels and UE5 palette colors (X red, Y green, Z blue) for gizmos and inspector.
pub const AXES: [(&str, u32); 3] = [("X", 0xe8_45_45), ("Y", 0x5c_cc_3d), ("Z", 0x3b_82_f6)];
const AXIS_SHADE: [u32; 3] = [0xb3_26_26, 0x3c_96_24, 0x22_5d_c4];
const YELLOW: u32 = 0xff_d6_33;
const YELLOW_SHADE: u32 = 0xd9_a9_14;
const DIM_COLOR: u32 = 0x6b_72_80;
const HALO: u32 = 0x0d_11_18_96;

macro_rules! svg_tool_icon {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d=""#,
            $path,
            r#"" fill="none" stroke="white" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
        )
        .as_bytes()
    };
}

const MOVE_ICON: &[u8] =
    svg_tool_icon!("M12 2v20M2 12h20M9 5l3-3 3 3M9 19l3 3 3-3M5 9l-3 3 3 3M19 9l3 3-3 3");
const ROTATE_ICON: &[u8] = svg_tool_icon!("M20 12a8 8 0 1 1-2.3-5.6M20 4v5h-5");
const SCALE_ICON: &[u8] = svg_tool_icon!("M4 20 19 5M14 5h5v5M4 14v6h6M14 14h6v6h-6z");
const WORLD_ICON: &[u8] = svg_tool_icon!(
    "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18ZM3.6 9h16.8M3.6 15h16.8M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18"
);
const LOCAL_ICON: &[u8] = svg_tool_icon!("M12 3 4 7.5v9L12 21l8-4.5v-9ZM4 7.5 12 12l8-4.5M12 12v9");
const SNAP_ICON: &[u8] = svg_tool_icon!("M4 8h16M4 16h16M8 4v16M16 4v16");

fn tool_icon(data: &'static [u8], color: u32) -> impl IntoElement {
    svg().data(data).size(px(14.)).text_color(rgb(color))
}

#[derive(Default)]
pub struct GizmoCache {
    key: Option<(Point<Pixels>, DrawState)>,
    paths: Vec<(Path, Rgba)>,
}

#[derive(Clone, Copy, PartialEq)]
struct DrawState {
    screen: Screen,
    origin: Vec3,
    pivot: Vec2,
    scale: f32,
    axes: [Vec3; 3],
    tool: Tool,
    hover: Option<Constraint>,
    active: Option<Constraint>,
    rotate_start: Option<f32>,
    rotate_delta: f32,
    scale_factor: f32,
}

impl DrawState {
    fn is_hot(&self, target: Constraint) -> bool {
        if let Some(active) = self.active {
            active == target
        } else {
            self.hover == Some(target)
        }
    }

    fn is_dim(&self, target: Constraint) -> bool {
        self.active.is_some_and(|active| active != target)
    }

    fn axis_colors(&self, axis: usize) -> (u32, u32) {
        let target = Constraint::Axis(axis);
        let plane_hot = self
            .active
            .or(self.hover)
            .is_some_and(|c| matches!(c, Constraint::Plane(k) if k != axis));
        if self.is_hot(target) || plane_hot {
            (YELLOW, YELLOW_SHADE)
        } else if self.is_dim(target) {
            (DIM_COLOR, 0x4b_52_5e)
        } else {
            (AXES[axis].1, AXIS_SHADE[axis])
        }
    }
}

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

fn circle_points(center: Vec2, radius: f32, segments: usize) -> Vec<Vec2> {
    (0..=segments)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let a = TAU * (i as f32 / segments as f32);
            let (s, c) = a.sin_cos();
            center + Vec2::new(c, s) * radius
        })
        .collect()
}

fn paint_move_planes(state: &DrawState, origin: Point<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    let eye = state.screen.camera.eye();
    let to_cam = (eye - state.origin).normalize_or_zero();
    let mut planes: Vec<(f32, usize)> = (0..3)
        .filter(|&k| state.axes[k].dot(to_cam).abs() >= 0.14)
        .map(|k| {
            let (i, j) = plane_pair(k);
            let mid = state.origin + (state.axes[i] + state.axes[j]) * (state.scale * 0.22);
            (eye.distance_squared(mid), k)
        })
        .collect();
    planes.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (_, k) in planes {
        let (i, j) = plane_pair(k);
        let corners = [
            state.origin + (state.axes[i] * PLANE_MIN + state.axes[j] * PLANE_MIN) * state.scale,
            state.origin + (state.axes[i] * PLANE_MAX + state.axes[j] * PLANE_MIN) * state.scale,
            state.origin + (state.axes[i] * PLANE_MAX + state.axes[j] * PLANE_MAX) * state.scale,
            state.origin + (state.axes[i] * PLANE_MIN + state.axes[j] * PLANE_MAX) * state.scale,
        ];
        if let (Some(c0), Some(c1), Some(c2), Some(c3)) = (
            state.screen.project(corners[0]),
            state.screen.project(corners[1]),
            state.screen.project(corners[2]),
            state.screen.project(corners[3]),
        ) {
            let target = Constraint::Plane(k);
            let hot = state.is_hot(target);
            let dim = state.is_dim(target);
            let fill_col = if hot {
                (YELLOW << 8) | 0x78
            } else if dim {
                (DIM_COLOR << 8) | 0x16
            } else {
                (AXES[k].1 << 8) | 0x38
            };
            let edge_i = if hot {
                (YELLOW << 8) | 0xff
            } else if dim {
                (DIM_COLOR << 8) | 0x55
            } else {
                (AXES[i].1 << 8) | 0xf2
            };
            let edge_j = if hot {
                (YELLOW << 8) | 0xff
            } else if dim {
                (DIM_COLOR << 8) | 0x55
            } else {
                (AXES[j].1 << 8) | 0xf2
            };
            fill_poly(out, origin, &[c0, c1, c2, c3], fill_col);
            let width = if hot { 2.6 } else { 2.0 };
            stroke_line(out, origin, c1, c2, width + 1.4, 0x0d_11_18_66);
            stroke_line(out, origin, c3, c2, width + 1.4, 0x0d_11_18_66);
            stroke_line(out, origin, c1, c2, width, edge_j);
            stroke_line(out, origin, c3, c2, width, edge_i);
        }
    }
}

fn paint_move_gizmo(state: &DrawState, bounds: Bounds<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    let origin = bounds.origin;
    let eye = state.screen.camera.eye();
    let to_cam = (eye - state.origin).normalize_or_zero();

    paint_move_planes(state, origin, out);

    // Axis shafts + two-tone 3D-style cone arrowheads, sorted back-to-front.
    let mut ordered: Vec<(f32, usize)> = (0..3)
        .filter(|&i| state.axes[i].dot(to_cam).abs() <= 0.985)
        .map(|i| {
            let tip = state.origin + state.axes[i] * state.scale;
            (eye.distance_squared(tip), i)
        })
        .collect();
    ordered.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (_, i) in ordered {
        let dir_3d = state.axes[i];
        let start_3d = state.origin + dir_3d * (state.scale * 0.08);
        let base_3d = state.origin + dir_3d * (state.scale * 0.80);
        let tip_3d = state.origin + dir_3d * (state.scale * 1.04);
        let (Some(start), Some(base), Some(tip)) = (
            state.screen.project(start_3d),
            state.screen.project(base_3d),
            state.screen.project(tip_3d),
        ) else {
            continue;
        };
        let (main_rgb, shade_rgb) = state.axis_colors(i);
        let hot = state.is_hot(Constraint::Axis(i));
        let alpha = if state.is_dim(Constraint::Axis(i)) {
            0x66
        } else {
            0xff
        };
        let shaft_w = if hot { 3.4 } else { 2.7 };
        stroke_line(out, origin, start, base, shaft_w + 2.0, HALO);
        stroke_line(out, origin, start, base, shaft_w, (main_rgb << 8) | alpha);

        let dir = (tip - base).normalize_or_zero();
        let perp = Vec2::new(-dir.y, dir.x);
        let half_w = if hot { 6.8 } else { 5.8 };
        let inset = base - dir * 2.0;
        let left = inset + perp * half_w;
        let right = inset - perp * half_w;

        fill_poly(
            out,
            origin,
            &[
                tip + dir * 1.2,
                left + perp * 1.0 - dir * 0.8,
                right - perp * 1.0 - dir * 0.8,
            ],
            HALO,
        );
        fill_poly(out, origin, &[tip, left, base], (main_rgb << 8) | alpha);
        fill_poly(out, origin, &[tip, base, right], (shade_rgb << 8) | alpha);
    }

    // Center free-move sphere.
    let center_hot = state.is_hot(Constraint::Free);
    let ring = circle_points(state.pivot, if center_hot { 7.0 } else { 5.8 }, 18);
    let outer = circle_points(state.pivot, if center_hot { 8.6 } else { 7.4 }, 18);
    fill_poly(out, origin, &outer, 0x10_14_1c_e8);
    fill_poly(
        out,
        origin,
        &ring,
        if center_hot {
            (YELLOW << 8) | 0xff
        } else {
            0xeb_ef_f5_ff
        },
    );
}

fn paint_active_rotate(
    state: &DrawState,
    active: Constraint,
    origin: Point<Pixels>,
    radius: f32,
    out: &mut Vec<(Path, Rgba)>,
) {
    let rot_axis = match active {
        Constraint::Axis(i) | Constraint::Plane(i) => state.axes[i],
        Constraint::Free => -state.screen.ray(state.screen.size * 0.5).1,
    };
    let (basis_u, basis_v) = ring_basis(rot_axis);
    let ring_steps = 72;
    let mut full_ring = Vec::with_capacity(ring_steps + 1);
    for step in 0..=ring_steps {
        #[allow(clippy::cast_precision_loss)]
        let theta = TAU * (step as f32 / ring_steps as f32);
        let (sin, cos) = theta.sin_cos();
        if let Some(pt) = state
            .screen
            .project(state.origin + (basis_u * cos + basis_v * sin) * radius)
        {
            full_ring.push(pt);
        }
    }
    stroke_poly(out, origin, &full_ring, 4.4, HALO);
    stroke_poly(out, origin, &full_ring, 2.4, (YELLOW << 8) | 0xf0);

    // Degree ticks every 15 degrees (longer every 45 degrees).
    for step in 0..24 {
        #[allow(clippy::cast_precision_loss)]
        let theta = TAU * (step as f32 / 24.0);
        let (sin, cos) = theta.sin_cos();
        let dir = basis_u * cos + basis_v * sin;
        let inner_r = if step % 3 == 0 {
            radius * 0.87
        } else {
            radius * 0.93
        };
        if let (Some(a), Some(b)) = (
            state.screen.project(state.origin + dir * inner_r),
            state.screen.project(state.origin + dir * radius),
        ) {
            stroke_line(
                out,
                origin,
                a,
                b,
                if step % 3 == 0 { 1.6 } else { 1.1 },
                0xe8_ee_f7_88,
            );
        }
    }

    // Swept translucent golden-yellow pie wedge.
    let start = state.rotate_start.unwrap_or(0.0);
    let delta = state.rotate_delta;
    let wedge_steps = 32;
    let mut wedge = Vec::with_capacity(wedge_steps + 2);
    wedge.push(state.pivot);
    for step in 0..=wedge_steps {
        #[allow(clippy::cast_precision_loss)]
        let theta = start + delta * (step as f32 / wedge_steps as f32);
        let (sin, cos) = theta.sin_cos();
        if let Some(pt) = state
            .screen
            .project(state.origin + (basis_u * cos + basis_v * sin) * radius)
        {
            wedge.push(pt);
        }
    }
    if delta.abs() > 0.005 {
        fill_poly(out, origin, &wedge, (YELLOW << 8) | 0x48);
    }
    let (sin0, cos0) = start.sin_cos();
    if let Some(p0) = state
        .screen
        .project(state.origin + (basis_u * cos0 + basis_v * sin0) * radius)
    {
        stroke_line(out, origin, state.pivot, p0, 1.8, 0xe8_ee_f7_b0);
    }
    let (sin1, cos1) = (start + delta).sin_cos();
    if let Some(p1) = state
        .screen
        .project(state.origin + (basis_u * cos1 + basis_v * sin1) * radius)
    {
        stroke_line(out, origin, state.pivot, p1, 2.6, (YELLOW << 8) | 0xff);
    }
}

fn paint_rotate_gizmo(state: &DrawState, bounds: Bounds<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    let origin = bounds.origin;
    let eye = state.screen.camera.eye();
    let to_cam = (eye - state.origin).normalize_or_zero();
    let radius = state.scale * ROTATE_RING_RATIO;

    // Outer screen-space trackball ring.
    let outer_r = GIZMO_PIXELS * TRACKBALL_RATIO;
    let track_hot = state.is_hot(Constraint::Free);
    let track_pts = circle_points(state.pivot, outer_r, 64);
    stroke_poly(
        out,
        origin,
        &track_pts,
        if track_hot { 2.8 } else { 1.4 },
        if track_hot {
            (YELLOW << 8) | 0xe8
        } else if state.active.is_some() {
            0x88_94_a6_28
        } else {
            0xc8_d2_e0_48
        },
    );

    if let Some(active) = state.active {
        paint_active_rotate(state, active, origin, radius, out);
        return;
    }

    // Idle / hover: UE5's signature 3 front-facing 90-degree quarter-arcs.
    let mut arcs: Vec<(f32, usize)> = (0..3)
        .map(|i| {
            let (basis_u, basis_v) = quarter_arc_basis(state.axes, i, to_cam);
            let mid = state.origin + (basis_u + basis_v).normalize() * radius;
            (eye.distance_squared(mid), i)
        })
        .collect();
    arcs.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (_, i) in arcs {
        let (basis_u, basis_v) = quarter_arc_basis(state.axes, i, to_cam);
        let steps = 28;
        let mut pts = Vec::with_capacity(steps + 1);
        for step in 0..=steps {
            #[allow(clippy::cast_precision_loss)]
            let theta = FRAC_PI_2 * (step as f32 / steps as f32);
            let (sin, cos) = theta.sin_cos();
            if let Some(pt) = state
                .screen
                .project(state.origin + (basis_u * cos + basis_v * sin) * radius)
            {
                pts.push(pt);
            }
        }
        let hot = state.is_hot(Constraint::Axis(i));
        let (main_rgb, _) = state.axis_colors(i);

        if hot && pts.len() >= 3 {
            let mut sector = Vec::with_capacity(pts.len() + 1);
            sector.push(state.pivot);
            sector.extend_from_slice(&pts);
            fill_poly(out, origin, &sector, (YELLOW << 8) | 0x24);
        }

        for step in [0, 1, 2] {
            #[allow(clippy::cast_precision_loss)]
            let theta = FRAC_PI_2 * (step as f32 * 0.5);
            let (sin, cos) = theta.sin_cos();
            let dir = basis_u * cos + basis_v * sin;
            if let (Some(a), Some(b)) = (
                state.screen.project(state.origin + dir * (radius * 0.90)),
                state.screen.project(state.origin + dir * radius),
            ) {
                stroke_line(out, origin, a, b, 1.5, (main_rgb << 8) | 0xbb);
            }
        }

        let width = if hot { 4.2 } else { 3.2 };
        stroke_poly(out, origin, &pts, width + 2.2, HALO);
        stroke_poly(out, origin, &pts, width, (main_rgb << 8) | 0xff);
    }

    let center = circle_points(state.pivot, 3.8, 14);
    fill_poly(out, origin, &center, 0xe8_ee_f7_cc);
}

fn paint_scale_bands(state: &DrawState, origin: Point<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    let eye = state.screen.camera.eye();
    let to_cam = (eye - state.origin).normalize_or_zero();
    let mut planes: Vec<(f32, usize)> = (0..3)
        .filter(|&k| state.axes[k].dot(to_cam).abs() >= 0.14)
        .map(|k| {
            let (i, j) = plane_pair(k);
            let mid = state.origin + (state.axes[i] + state.axes[j]) * (state.scale * 0.21);
            (eye.distance_squared(mid), k)
        })
        .collect();
    planes.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (_, k) in planes {
        let (i, j) = plane_pair(k);
        let quad = [
            state.origin + state.axes[i] * (SCALE_BAND_MIN * state.scale),
            state.origin + state.axes[i] * (SCALE_BAND_MAX * state.scale),
            state.origin + state.axes[j] * (SCALE_BAND_MAX * state.scale),
            state.origin + state.axes[j] * (SCALE_BAND_MIN * state.scale),
        ];
        if let (Some(c0), Some(c1), Some(c2), Some(c3)) = (
            state.screen.project(quad[0]),
            state.screen.project(quad[1]),
            state.screen.project(quad[2]),
            state.screen.project(quad[3]),
        ) {
            let target = Constraint::Plane(k);
            let hot = state.is_hot(target);
            let dim = state.is_dim(target);
            let fill_col = if hot {
                (YELLOW << 8) | 0x72
            } else if dim {
                (DIM_COLOR << 8) | 0x16
            } else {
                (AXES[k].1 << 8) | 0x30
            };
            let edge_col = if hot {
                (YELLOW << 8) | 0xff
            } else if dim {
                (DIM_COLOR << 8) | 0x55
            } else {
                (AXES[k].1 << 8) | 0xd8
            };
            fill_poly(out, origin, &[c0, c1, c2, c3], fill_col);
            let width = if hot { 2.2 } else { 1.5 };
            stroke_line(out, origin, c1, c2, width, edge_col);
            stroke_line(out, origin, c0, c3, width, edge_col);
        }
    }
}

fn paint_scale_gizmo(state: &DrawState, bounds: Bounds<Pixels>, out: &mut Vec<(Path, Rgba)>) {
    let origin = bounds.origin;
    let eye = state.screen.camera.eye();
    let to_cam = (eye - state.origin).normalize_or_zero();
    let stretch = state.scale_factor.clamp(0.45, 1.9);

    paint_scale_bands(state, origin, out);

    // Axis shafts + solid 3D-shaded cube tips, sorted back-to-front.
    let mut ordered: Vec<(f32, usize)> = (0..3)
        .filter(|&i| state.axes[i].dot(to_cam).abs() <= 0.985)
        .map(|i| {
            let tip = state.origin + state.axes[i] * state.scale;
            (eye.distance_squared(tip), i)
        })
        .collect();
    ordered.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (_, i) in ordered {
        let dir_3d = state.axes[i];
        let active_axis = state.active.is_some_and(|c| c.mask()[i] > 0.0);
        let len = if active_axis {
            state.scale * stretch
        } else {
            state.scale
        };
        let start_3d = state.origin + dir_3d * (state.scale * 0.09);
        let tip_3d = state.origin + dir_3d * len;
        let (Some(start), Some(tip)) =
            (state.screen.project(start_3d), state.screen.project(tip_3d))
        else {
            continue;
        };
        let (main_rgb, shade_rgb) = state.axis_colors(i);
        let hot = state.is_hot(Constraint::Axis(i));
        let alpha = if state.is_dim(Constraint::Axis(i)) {
            0x66
        } else {
            0xff
        };
        let shaft_w = if hot { 3.4 } else { 2.7 };
        stroke_line(out, origin, start, tip, shaft_w + 2.0, HALO);
        stroke_line(out, origin, start, tip, shaft_w, (main_rgb << 8) | alpha);

        let dir = (tip - start).normalize_or_zero();
        let perp = Vec2::new(-dir.y, dir.x);
        let r = if hot { 6.4 } else { 5.4 };
        let c0 = tip + dir * r + perp * r;
        let c1 = tip + dir * r - perp * r;
        let c2 = tip - dir * r - perp * r;
        let c3 = tip - dir * r + perp * r;
        let pad = 1.4;
        fill_poly(
            out,
            origin,
            &[
                tip + dir * (r + pad) + perp * (r + pad),
                tip + dir * (r + pad) - perp * (r + pad),
                tip - dir * (r + pad) - perp * (r + pad),
                tip - dir * (r + pad) + perp * (r + pad),
            ],
            HALO,
        );
        fill_poly(out, origin, &[c0, c1, c3], (main_rgb << 8) | alpha);
        fill_poly(out, origin, &[c1, c2, c3], (shade_rgb << 8) | alpha);
    }

    // Center uniform-scale cube.
    let center_hot = state.is_hot(Constraint::Free);
    let r = if center_hot { 7.0 } else { 5.8 };
    let p = state.pivot;
    let outer = [
        p + Vec2::new(-r - 1.5, -r - 1.5),
        p + Vec2::new(r + 1.5, -r - 1.5),
        p + Vec2::new(r + 1.5, r + 1.5),
        p + Vec2::new(-r - 1.5, r + 1.5),
    ];
    let inner = [
        p + Vec2::new(-r, -r),
        p + Vec2::new(r, -r),
        p + Vec2::new(r, r),
        p + Vec2::new(-r, r),
    ];
    fill_poly(out, origin, &outer, 0x10_14_1c_e8);
    fill_poly(
        out,
        origin,
        &inner,
        if center_hot {
            (YELLOW << 8) | 0xff
        } else {
            0xeb_ef_f5_ff
        },
    );
}

impl Editor {
    fn gizmo_state(&self, screen: Screen) -> Option<(DrawState, Option<String>)> {
        let selected = self.selected()?;
        let pivot = screen.project(selected.translation)?;
        let active_edit = self
            .controls
            .edit
            .as_ref()
            .filter(|e| !matches!(e.input, Input::Field(_)));
        let tool = active_edit.map_or(self.controls.tool, |e| e.tool);
        let axes = active_edit.map_or_else(
            || gizmo_axes(selected, tool, self.controls.space),
            |e| e.axes,
        );
        let active = active_edit.map(|e| e.lock);
        let (rotate_start, rotate_delta) =
            if let Some(edit) = active_edit.filter(|e| e.tool == Tool::Rotate) {
                let rot_axis = edit.rotation_axis(screen);
                let (basis_u, basis_v) = ring_basis(rot_axis);
                let start = screen
                    .intersect_plane(edit.from, edit.before.translation, rot_axis)
                    .map(|hit| {
                        let local = hit - edit.before.translation;
                        local.dot(basis_v).atan2(local.dot(basis_u))
                    });
                (start, edit.rotation_angle(screen).unwrap_or(0.0))
            } else {
                (None, 0.0)
            };
        let scale_factor = active_edit
            .filter(|e| e.tool == Tool::Scale)
            .and_then(|e| e.scale_factor(screen))
            .unwrap_or(1.0);
        let label = active_edit.and_then(|e| e.live_label(screen));
        Some((
            DrawState {
                screen,
                origin: selected.translation,
                pivot,
                scale: screen.gizmo_scale(selected.translation),
                axes,
                tool,
                hover: self.controls.hover,
                active,
                rotate_start,
                rotate_delta,
                scale_factor,
            },
            label,
        ))
    }

    pub fn overlay(&self, mut view: Div) -> Div {
        if self.playing.is_some() {
            return view;
        }
        let screen = self.screen();
        let Some((state, label)) = self.gizmo_state(screen) else {
            return view;
        };
        let pivot = state.pivot;
        let cache = Rc::clone(&self.gizmo_cache);
        let gizmo_canvas = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let mut cache = cache.borrow_mut();
                let key = (bounds.origin, state);
                if cache.key != Some(key) {
                    cache.paths.clear();
                    match state.tool {
                        Tool::Move => paint_move_gizmo(&state, bounds, &mut cache.paths),
                        Tool::Rotate => paint_rotate_gizmo(&state, bounds, &mut cache.paths),
                        Tool::Scale => paint_scale_gizmo(&state, bounds, &mut cache.paths),
                    }
                    cache.key = Some(key);
                }
                for (path, color) in &cache.paths {
                    window.paint_path(path.clone(), *color);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        view = view.child(gizmo_canvas);

        if let Some(label) = label {
            view = view.child(
                div()
                    .absolute()
                    .left(px(
                        (pivot.x + 18.).clamp(12., (self.extent.x - 140.).max(12.))
                    ))
                    .top(px(
                        (pivot.y - 34.).clamp(12., (self.extent.y - 34.).max(12.))
                    ))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .bg(rgba(0x11_15_1d_e6))
                    .border_1()
                    .border_color(rgba((YELLOW << 8) | 0xaa))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(YELLOW))
                    .child(label),
            );
        }
        view
    }

    fn toggle_button(
        &self,
        id: &'static str,
        active: bool,
        fill: u32,
        tint: u32,
        icon_bytes: &'static [u8],
        label: &'static str,
    ) -> gpui::Stateful<Div> {
        let icon_color = if active {
            tint
        } else {
            self.workspace.palette.muted
        };
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(7.))
            .py(px(3.))
            .text_size(px(11.))
            .whitespace_nowrap()
            .when(active, |s| s.bg(rgb(fill)).text_color(rgb(tint)))
            .when(!active, |s| {
                s.text_color(rgb(self.workspace.palette.muted))
                    .hover(|s| s.bg(rgb(self.workspace.palette.border)))
            })
            .child(tool_icon(icon_bytes, icon_color))
            .child(label)
    }

    pub fn tools(&self, cx: &mut Context<Self>) -> Div {
        let mut group = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(7.))
            .bg(rgb(0x0c_0e_12))
            .border_1()
            .border_color(rgb(self.workspace.palette.border));
        let icons = [MOVE_ICON, ROTATE_ICON, SCALE_ICON];
        let accent = self.workspace.palette.accent;
        let short_keys = [
            self.workspace.keys.move_tool.to_ascii_uppercase(),
            self.workspace.keys.rotate.to_ascii_uppercase(),
            self.workspace.keys.scale.to_ascii_uppercase(),
        ];
        for (((tool, id), short), icon_bytes) in Tool::ALL
            .into_iter()
            .zip(["W", "E", "R"])
            .zip(short_keys)
            .zip(icons)
        {
            let active = tool == self.controls.tool;
            let color = if active {
                accent
            } else {
                self.workspace.palette.muted
            };
            group = group.child(
                div()
                    .id(id)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(3.))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_nowrap()
                    .when(active, |s| s.bg(rgb(0x13_26_24)).text_color(rgb(accent)))
                    .when(!active, |s| {
                        s.text_color(rgb(self.workspace.palette.muted))
                            .hover(|s| s.bg(rgb(self.workspace.palette.border)))
                    })
                    .child(tool_icon(icon_bytes, color))
                    .child(short)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_tool(tool);
                        cx.notify();
                    })),
            );
        }

        // Divider + UE5 World/Local coordinate space toggle + Grid/Angle Snap toggle.
        let is_local = self.controls.space == Space::Local;
        let space_btn = self
            .toggle_button(
                "coord-space",
                is_local,
                0x13_26_24,
                accent,
                if is_local { LOCAL_ICON } else { WORLD_ICON },
                self.controls.space.name(),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.controls.space = this.controls.space.toggle();
                cx.notify();
            }));
        let snap_btn = self
            .toggle_button(
                "snap-toggle",
                self.controls.snap,
                0x2d_26_14,
                YELLOW,
                SNAP_ICON,
                "Snap",
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.controls.snap = !this.controls.snap;
                cx.notify();
            }));

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(group)
            .child(space_btn)
            .child(snap_btn)
    }
}
