//! True 3D screen-space UE5 gizmo math, picking, and reversible edits, independent of GPUI.
use super::{Camera, Quat, Transform, Vec3};
use ferrix_core::Entity;
use glam::{EulerRot, Vec2};
use std::f32::consts::FRAC_PI_2;

pub const MOVE_SNAP: f32 = 0.25;
pub const ROTATE_SNAP_DEG: f32 = 15.0;
pub const SCALE_SNAP: f32 = 0.25;
pub const GIZMO_PIXELS: f32 = 114.0;
pub const PLANE_MIN: f32 = 0.0;
pub const PLANE_MAX: f32 = 0.34;
pub const SCALE_BAND_MIN: f32 = 0.34;
pub const SCALE_BAND_MAX: f32 = 0.48;
pub const ROTATE_RING_RATIO: f32 = 0.88;
pub const TRACKBALL_RATIO: f32 = 1.06;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Tool {
    #[default]
    Move,
    Rotate,
    Scale,
}
impl Tool {
    pub const ALL: [Self; 3] = [Self::Move, Self::Rotate, Self::Scale];
    pub fn name(self) -> &'static str {
        match self {
            Self::Move => "Move",
            Self::Rotate => "Rotate",
            Self::Scale => "Scale",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Space {
    #[default]
    World,
    Local,
}
impl Space {
    pub fn toggle(self) -> Self {
        match self {
            Self::World => Self::Local,
            Self::Local => Self::World,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::World => "World",
            Self::Local => "Local",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Constraint {
    Free,
    Axis(usize),
    Plane(usize),
}
impl Constraint {
    pub fn mask(self) -> Vec3 {
        match self {
            Self::Free => Vec3::ONE,
            Self::Axis(i) => Vec3::AXES[i],
            Self::Plane(i) => Vec3::ONE - Vec3::AXES[i],
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Axis(i) => ["X", "Y", "Z"][i],
            Self::Plane(i) => ["YZ", "XZ", "XY"][i],
        }
    }
}

/// Pair of axis indices `(a, b)` spanning the plane perpendicular to axis `normal`.
#[must_use]
pub const fn plane_pair(normal: usize) -> (usize, usize) {
    match normal {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    }
}

/// Returns the orthonormal basis `(u, v)` in the plane perpendicular to `axis`
/// oriented so `u.cross(v) == axis` (right-handed).
#[must_use]
pub fn ring_basis(axis: Vec3) -> (Vec3, Vec3) {
    let fallback = if axis.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = fallback.cross(axis).normalize();
    let v = axis.cross(u).normalize();
    (u, v)
}

/// Returns `(u, v)` spanning the camera-facing quarter-arc for `axis_idx` of `axes`.
#[must_use]
pub fn quarter_arc_basis(axes: [Vec3; 3], axis_idx: usize, to_cam: Vec3) -> (Vec3, Vec3) {
    let (idx_a, idx_b) = plane_pair(axis_idx);
    let u_vec = if axes[idx_a].dot(to_cam) < 0.0 {
        -axes[idx_a]
    } else {
        axes[idx_a]
    };
    let v_vec = if axes[idx_b].dot(to_cam) < 0.0 {
        -axes[idx_b]
    } else {
        axes[idx_b]
    };
    (u_vec, v_vec)
}

#[must_use]
pub fn gizmo_axes(base: Transform, tool: Tool, space: Space) -> [Vec3; 3] {
    let local = tool == Tool::Scale || space == Space::Local;
    Vec3::AXES.map(|a| {
        if local {
            (base.rotation * a).normalize()
        } else {
            a
        }
    })
}

fn snap_value(value: f32, step: f32, enabled: bool) -> f32 {
    if enabled && step > 0.0 {
        (value / step).round() * step
    } else {
        value
    }
}

fn segment_distance(point: Vec2, start: Vec2, end: Vec2) -> f32 {
    let delta = end - start;
    let len_sq = delta.length_squared();
    if len_sq < 1e-6 {
        return point.distance(start);
    }
    let t = ((point - start).dot(delta) / len_sq).clamp(0.0, 1.0);
    point.distance(start + delta * t)
}

fn point_in_quad(point: Vec2, quad: [Vec2; 4]) -> bool {
    let mut pos = false;
    let mut neg = false;
    for i in 0..4 {
        let a = quad[i];
        let b = quad[(i + 1) % 4];
        let cross = (b - a).perp_dot(point - a);
        if cross > 0.0 {
            pos = true;
        } else if cross < 0.0 {
            neg = true;
        }
        if pos && neg {
            return false;
        }
    }
    pos || neg
}

#[derive(Clone, Copy, PartialEq)]
pub struct Screen {
    pub camera: Camera,
    pub size: Vec2,
}
impl Screen {
    pub fn project(self, p: Vec3) -> Option<Vec2> {
        let clip = self.camera.matrix(self.size.x / self.size.y) * p.extend(1.);
        (clip.w > 0.05 && clip.z >= 0. && clip.z < clip.w).then(|| {
            (clip.truncate().truncate() / clip.w * Vec2::new(1., -1.) + Vec2::ONE) * self.size * 0.5
        })
    }

    pub fn ray(self, p: Vec2) -> (Vec3, Vec3) {
        let inverse = self.camera.matrix(self.size.x / self.size.y).inverse();
        let ndc = (p * 2. / self.size - Vec2::ONE) * Vec2::new(1., -1.);
        let start = inverse.project_point3(ndc.extend(0.));
        (
            start,
            (inverse.project_point3(ndc.extend(1.)) - start).normalize(),
        )
    }

    /// World-space length that projects to ~`GIZMO_PIXELS` logical pixels at `origin`.
    pub fn gizmo_scale(self, origin: Vec3) -> f32 {
        let aspect = (self.size.x / self.size.y).max(0.01);
        let half_tan = 0.36 / aspect.min(1.0);
        let dist = self.camera.eye().distance(origin).max(0.1);
        let world_per_px = (2.0 * dist * half_tan) / self.size.y.max(1.0);
        world_per_px * GIZMO_PIXELS
    }

    pub fn hits(self, p: Vec2, model: Transform) -> bool {
        let (origin, dir) = self.ray(p);
        let inv = model.matrix().inverse();
        let local = inv.transform_point3(origin);
        let direction = inv.transform_vector3(dir);
        let a = (Vec3::splat(-0.5) - local) / direction;
        let b = (Vec3::splat(0.5) - local) / direction;
        let near = a.min(b).max_element().max(0.);
        let far = a.max(b).min_element();
        near.is_finite()
            && far.is_finite()
            && near <= far
            && near <= 80.
            && (origin.y < 0. || (origin + near * dir).y >= 0.)
    }

    /// Intersects the screen ray at `p` with the plane `(origin, normal)`.
    pub fn intersect_plane(self, p: Vec2, origin: Vec3, normal: Vec3) -> Option<Vec3> {
        let normal = normal.try_normalize()?;
        let (ray_o, ray_d) = self.ray(p);
        let denom = ray_d.dot(normal);
        if denom.abs() <= 0.001 {
            return None;
        }
        let t = (origin - ray_o).dot(normal) / denom;
        (t > 0.0).then(|| ray_o + ray_d * t)
    }

    /// True 3D UE5 gizmo hit-test for Move, Rotate, and Scale tools.
    pub fn hit_gizmo(
        self,
        pos: Vec2,
        base: Transform,
        tool: Tool,
        space: Space,
    ) -> Option<Constraint> {
        let origin = base.translation;
        let pivot = self.project(origin)?;
        let scale = self.gizmo_scale(origin);
        let axes = gizmo_axes(base, tool, space);
        match tool {
            Tool::Move | Tool::Scale => self.hit_linear(pos, origin, pivot, scale, axes, tool),
            Tool::Rotate => self.hit_rotate(pos, origin, pivot, scale, axes),
        }
    }

    fn hit_linear(
        self,
        pos: Vec2,
        origin: Vec3,
        pivot: Vec2,
        scale: f32,
        axes: [Vec3; 3],
        tool: Tool,
    ) -> Option<Constraint> {
        if pos.distance(pivot) <= 12.0 {
            return Some(Constraint::Free);
        }
        let eye = self.camera.eye();
        let to_cam = (eye - origin).normalize_or_zero();

        let mut planes: Vec<(f32, usize)> = (0..3)
            .filter(|&k| axes[k].dot(to_cam).abs() >= 0.14)
            .map(|k| {
                let (i, j) = plane_pair(k);
                let mid = origin + (axes[i] + axes[j]) * (scale * 0.25);
                (eye.distance_squared(mid), k)
            })
            .collect();
        planes.sort_by(|a, b| a.0.total_cmp(&b.0));

        for (_, k) in planes {
            let (i, j) = plane_pair(k);
            let corners = if tool == Tool::Move {
                [
                    origin + (axes[i] * PLANE_MIN + axes[j] * PLANE_MIN) * scale,
                    origin + (axes[i] * PLANE_MAX + axes[j] * PLANE_MIN) * scale,
                    origin + (axes[i] * PLANE_MAX + axes[j] * PLANE_MAX) * scale,
                    origin + (axes[i] * PLANE_MIN + axes[j] * PLANE_MAX) * scale,
                ]
            } else {
                [
                    origin + axes[i] * (SCALE_BAND_MIN * scale),
                    origin + axes[i] * (SCALE_BAND_MAX * scale),
                    origin + axes[j] * (SCALE_BAND_MAX * scale),
                    origin + axes[j] * (SCALE_BAND_MIN * scale),
                ]
            };
            if let (Some(c0), Some(c1), Some(c2), Some(c3)) = (
                self.project(corners[0]),
                self.project(corners[1]),
                self.project(corners[2]),
                self.project(corners[3]),
            ) {
                if point_in_quad(pos, [c0, c1, c2, c3]) {
                    return Some(Constraint::Plane(k));
                }
            }
        }

        let mut best: Option<(f32, f32, usize)> = None;
        for (i, axis) in axes.into_iter().enumerate() {
            if axis.dot(to_cam).abs() > 0.985 {
                continue;
            }
            let start_3d = origin + axis * (scale * 0.10);
            let tip_3d = origin + axis * (scale * 1.05);
            let (Some(start), Some(tip)) = (self.project(start_3d), self.project(tip_3d)) else {
                continue;
            };
            let dist = segment_distance(pos, start, tip);
            if dist <= 10.5 {
                let depth = eye.distance_squared(tip_3d);
                let better = best.is_none_or(|(best_d, best_depth, _)| {
                    dist < best_d - 2.0 || ((dist - best_d).abs() <= 2.0 && depth < best_depth)
                });
                if better {
                    best = Some((dist, depth, i));
                }
            }
        }
        best.map(|(_, _, i)| Constraint::Axis(i))
    }

    fn hit_rotate(
        self,
        pos: Vec2,
        origin: Vec3,
        pivot: Vec2,
        scale: f32,
        axes: [Vec3; 3],
    ) -> Option<Constraint> {
        let eye = self.camera.eye();
        let to_cam = (eye - origin).normalize_or_zero();
        let radius = scale * ROTATE_RING_RATIO;
        let mut best: Option<(f32, f32, usize)> = None;
        for i in 0..3 {
            let (u, v) = quarter_arc_basis(axes, i, to_cam);
            let steps = 20;
            let mut prev: Option<(Vec2, Vec3)> = None;
            for step in 0..=steps {
                #[allow(clippy::cast_precision_loss)]
                let theta = FRAC_PI_2 * (step as f32 / steps as f32);
                let (sin, cos) = theta.sin_cos();
                let p3 = origin + (u * cos + v * sin) * radius;
                let Some(p2) = self.project(p3) else {
                    prev = None;
                    continue;
                };
                if let Some((a2, a3)) = prev {
                    let dist = segment_distance(pos, a2, p2);
                    if dist <= 10.5 {
                        let depth = eye.distance_squared((a3 + p3) * 0.5);
                        let better = best.is_none_or(|(best_d, best_depth, _)| {
                            dist < best_d - 2.0
                                || ((dist - best_d).abs() <= 2.0 && depth < best_depth)
                        });
                        if better {
                            best = Some((dist, depth, i));
                        }
                    }
                }
                prev = Some((p2, p3));
            }
        }
        if let Some((_, _, i)) = best {
            return Some(Constraint::Axis(i));
        }
        let outer_r = GIZMO_PIXELS * TRACKBALL_RATIO;
        ((pos.distance(pivot) - outer_r).abs() <= 8.0).then_some(Constraint::Free)
    }

    fn displacement(
        self,
        origin: Vec3,
        axes: [Vec3; 3],
        from: Vec2,
        to: Vec2,
        lock: Constraint,
        snap: bool,
    ) -> Vec3 {
        let view = self.ray(self.size * 0.5).1;
        let normal = match lock {
            Constraint::Free => view,
            Constraint::Plane(k) => axes[k],
            Constraint::Axis(i) => view - axes[i] * view.dot(axes[i]),
        };
        let (Some(hit_from), Some(hit_to)) = (
            self.intersect_plane(from, origin, normal),
            self.intersect_plane(to, origin, normal),
        ) else {
            return Vec3::ZERO;
        };
        let delta = hit_to - hit_from;
        match lock {
            Constraint::Axis(i) => {
                let amount = snap_value(delta.dot(axes[i]), MOVE_SNAP, snap);
                axes[i] * amount
            }
            Constraint::Plane(k) => {
                let (idx_i, idx_j) = plane_pair(k);
                let di = snap_value(delta.dot(axes[idx_i]), MOVE_SNAP, snap);
                let dj = snap_value(delta.dot(axes[idx_j]), MOVE_SNAP, snap);
                axes[idx_i] * di + axes[idx_j] * dj
            }
            Constraint::Free => Vec3::new(
                snap_value(delta.x, MOVE_SNAP, snap),
                snap_value(delta.y, MOVE_SNAP, snap),
                snap_value(delta.z, MOVE_SNAP, snap),
            ),
        }
    }
}

pub struct Change {
    pub id: Entity,
    pub before: Transform,
    pub after: Transform,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key,
    Handle,
    Field(usize),
}

pub struct Edit {
    pub id: Entity,
    pub before: Transform,
    pub tool: Tool,
    pub axes: [Vec3; 3],
    pub lock: Constraint,
    pub input: Input,
    pub snap: bool,
    pub number: String,
    pub from: Vec2,
    pub to: Vec2,
}

impl Edit {
    pub fn parsed_number(&self) -> Result<Option<f32>, ()> {
        if self.number.is_empty() {
            return Ok(None);
        }
        let value = self.number.parse::<f32>().map_err(|_| ())?;
        if value.is_finite() && value.abs() <= 10000. {
            Ok(Some(value))
        } else {
            Err(())
        }
    }

    pub fn rotation_axis(&self, screen: Screen) -> Vec3 {
        match self.lock {
            Constraint::Axis(i) | Constraint::Plane(i) => self.axes[i],
            Constraint::Free => -screen.ray(screen.size * 0.5).1,
        }
    }

    /// Computes the live rotation angle in radians for `Tool::Rotate`.
    pub fn rotation_angle(&self, screen: Screen) -> Option<f32> {
        let num = self.parsed_number().ok()?;
        if let Some(deg) = num {
            return Some(deg.to_radians());
        }
        let pivot = screen
            .project(self.before.translation)
            .unwrap_or(screen.size * 0.5);
        let a = self.from - pivot;
        let b = self.to - pivot;
        let delta = self.to - self.from;
        let view = -screen.ray(screen.size * 0.5).1;
        let axis = self.rotation_axis(screen);
        let raw = if a.length() < 4. {
            delta.x * 0.01
        } else {
            let sign = if axis.dot(view) < 0. { -1. } else { 1. };
            -a.perp_dot(b).atan2(a.dot(b)) * sign
        };
        let deg = snap_value(raw.to_degrees(), ROTATE_SNAP_DEG, self.snap);
        Some(deg.to_radians())
    }

    /// Computes the scale multiplier for `Tool::Scale`.
    pub fn scale_factor(&self, screen: Screen) -> Option<f32> {
        let num = self.parsed_number().ok()?;
        if let Some(value) = num {
            return Some(value);
        }
        let origin = self.before.translation;
        let pivot = screen.project(origin).unwrap_or(screen.size * 0.5);
        let scale = screen.gizmo_scale(origin);
        let delta = self.to - self.from;
        let raw = match self.lock {
            Constraint::Axis(i) => {
                let tip = screen
                    .project(origin + self.axes[i] * scale)
                    .unwrap_or(pivot + Vec2::X * GIZMO_PIXELS);
                let dir = tip - pivot;
                let len = dir.length().max(24.0);
                let proj = delta.dot(dir / len) / len;
                1.0 + proj
            }
            Constraint::Plane(k) => {
                let (i, j) = plane_pair(k);
                let mid = screen
                    .project(origin + (self.axes[i] + self.axes[j]) * (scale * 0.42))
                    .unwrap_or(pivot + Vec2::new(60., -60.));
                let dir = mid - pivot;
                let len = dir.length().max(24.0);
                let proj = delta.dot(dir / len) / len;
                1.0 + proj * 0.6
            }
            Constraint::Free => 1.0 + (delta.x - delta.y) / GIZMO_PIXELS,
        };
        let snapped = snap_value(raw, SCALE_SNAP, self.snap);
        Some(snapped.clamp(0.01, 100.0))
    }

    pub fn live_label(&self, screen: Screen) -> Option<String> {
        if matches!(self.input, Input::Field(_)) {
            return None;
        }
        let result = self.result(screen)?;
        Some(match self.tool {
            Tool::Move => {
                let delta = result.translation - self.before.translation;
                match self.lock {
                    Constraint::Axis(i) => {
                        format!("{} {:+.2}", ["X", "Y", "Z"][i], delta.dot(self.axes[i]))
                    }
                    Constraint::Plane(k) => {
                        let (i, j) = plane_pair(k);
                        format!(
                            "{} {:+.2}  {} {:+.2}",
                            ["X", "Y", "Z"][i],
                            delta.dot(self.axes[i]),
                            ["X", "Y", "Z"][j],
                            delta.dot(self.axes[j])
                        )
                    }
                    Constraint::Free => {
                        format!("{:+.2}, {:+.2}, {:+.2}", delta.x, delta.y, delta.z)
                    }
                }
            }
            Tool::Rotate => format!("{:+.1}°", self.rotation_angle(screen)?.to_degrees()),
            Tool::Scale => {
                let factor = self.scale_factor(screen)?;
                match self.lock {
                    Constraint::Axis(i) => format!("{} ×{factor:.2}", ["X", "Y", "Z"][i]),
                    Constraint::Plane(k) => format!("{} ×{factor:.2}", ["YZ", "XZ", "XY"][k]),
                    Constraint::Free => format!("×{factor:.2}"),
                }
            }
        })
    }

    pub fn result(&self, screen: Screen) -> Option<Transform> {
        let mut transform = self.before;
        let num = self.parsed_number().ok()?;
        if let Input::Field(i) = self.input {
            let Some(value) = num else {
                return Some(transform);
            };
            match self.tool {
                Tool::Move => transform.translation[i] = value,
                Tool::Scale => transform.scale[i] = value,
                Tool::Rotate => {
                    let (x, y, z) = transform.rotation.to_euler(EulerRot::XYZ);
                    let mut angles = [x, y, z];
                    angles[i] = value.to_radians();
                    transform.rotation =
                        Quat::from_euler(EulerRot::XYZ, angles[0], angles[1], angles[2])
                            .normalize();
                }
            }
        } else {
            match self.tool {
                Tool::Move => {
                    let offset = if let Some(value) = num {
                        match self.lock {
                            Constraint::Free => self.axes[0] * value,
                            Constraint::Axis(i) => self.axes[i] * value,
                            Constraint::Plane(k) => {
                                let (i, j) = plane_pair(k);
                                (self.axes[i] + self.axes[j]) * value
                            }
                        }
                    } else {
                        screen.displacement(
                            transform.translation,
                            self.axes,
                            self.from,
                            self.to,
                            self.lock,
                            self.snap,
                        )
                    };
                    transform.translation += offset;
                }
                Tool::Rotate => {
                    let axis = self.rotation_axis(screen);
                    let angle = self.rotation_angle(screen)?;
                    transform.rotation =
                        (Quat::from_axis_angle(axis, angle) * transform.rotation).normalize();
                }
                Tool::Scale => {
                    let factor = self.scale_factor(screen)?;
                    let mask = self.lock.mask();
                    transform.scale *= Vec3::ONE + mask * (factor - 1.);
                }
            }
        }
        (transform.scale.min_element() >= 0.001
            && transform.scale.max_element() <= 10000.
            && transform.translation.abs().max_element() <= 10000.
            && transform.rotation.is_normalized())
        .then_some(transform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_core::World;
    use glam::Vec3Swizzles;

    fn screen() -> Screen {
        Screen {
            camera: Camera::default(),
            size: Vec2::new(800., 600.),
        }
    }

    fn edit(id: Entity, before: Transform, tool: Tool, lock: Constraint, input: Input) -> Edit {
        Edit {
            id,
            before,
            tool,
            axes: gizmo_axes(before, tool, Space::World),
            lock,
            input,
            snap: false,
            number: String::new(),
            from: Vec2::ZERO,
            to: Vec2::ZERO,
        }
    }

    #[test]
    fn projection_and_picking_track_moved_cube() {
        let view = screen();
        let cube = Transform {
            translation: Vec3::Y,
            ..Transform::IDENTITY
        };
        let center = view.project(cube.translation).unwrap();
        assert!(view.hits(center, cube));
        assert!(!view.hits(Vec2::new(8., 8.), cube));

        let moved = Transform {
            translation: Vec3::new(2.0, 1.0, -1.0),
            ..cube
        };
        let moved_center = view.project(moved.translation).unwrap();
        assert!(!view.hits(center, moved));
        assert!(view.hits(moved_center, moved));

        let buried = Transform {
            translation: Vec3::new(0.0, -2.0, 0.0),
            ..cube
        };
        let buried_center = view.project(buried.translation).unwrap();
        assert!(!view.hits(buried_center, buried));
    }

    #[test]
    fn ue5_gizmo_hits_center_planes_axes_and_rotation_arcs() {
        let view = screen();
        let base = Transform {
            translation: Vec3::Y,
            ..Transform::IDENTITY
        };
        let pivot = view.project(base.translation).unwrap();
        let scale = view.gizmo_scale(base.translation);
        let axes = gizmo_axes(base, Tool::Move, Space::World);

        // Move center, axis shaft, and XZ plane quad
        assert_eq!(
            view.hit_gizmo(pivot, base, Tool::Move, Space::World),
            Some(Constraint::Free)
        );
        let x_mid = view
            .project(base.translation + axes[0] * (scale * 0.7))
            .unwrap();
        assert_eq!(
            view.hit_gizmo(x_mid, base, Tool::Move, Space::World),
            Some(Constraint::Axis(0))
        );
        let plane_xz_pt = view
            .project(base.translation + (axes[0] + axes[2]) * (scale * 0.22))
            .unwrap();
        assert_eq!(
            view.hit_gizmo(plane_xz_pt, base, Tool::Move, Space::World),
            Some(Constraint::Plane(1))
        );

        // Scale center cube and diagonal band
        assert_eq!(
            view.hit_gizmo(pivot, base, Tool::Scale, Space::World),
            Some(Constraint::Free)
        );
        let scale_band = view
            .project(base.translation + (axes[0] + axes[1]) * (scale * 0.21))
            .unwrap();
        assert_eq!(
            view.hit_gizmo(scale_band, base, Tool::Scale, Space::World),
            Some(Constraint::Plane(2))
        );

        // Rotate quarter-arc and outer trackball ring
        let to_cam = (view.camera.eye() - base.translation).normalize();
        let (u, v) = quarter_arc_basis(axes, 1, to_cam);
        let arc_mid = view
            .project(base.translation + (u + v).normalize() * (scale * ROTATE_RING_RATIO))
            .unwrap();
        assert_eq!(
            view.hit_gizmo(arc_mid, base, Tool::Rotate, Space::World),
            Some(Constraint::Axis(1))
        );
        let trackball = pivot + Vec2::new(GIZMO_PIXELS * TRACKBALL_RATIO, 0.0);
        assert_eq!(
            view.hit_gizmo(trackball, base, Tool::Rotate, Space::World),
            Some(Constraint::Free)
        );
    }

    #[test]
    fn local_space_and_snapping_work_across_tools() {
        let mut world = World::new();
        let id = world.spawn(());
        let view = screen();
        let rotated = Transform {
            translation: Vec3::Y,
            rotation: Quat::from_rotation_y(90.0_f32.to_radians()),
            scale: Vec3::ONE,
        };
        let local_axes = gizmo_axes(rotated, Tool::Move, Space::Local);
        assert!(local_axes[0].abs_diff_eq(Vec3::NEG_Z, 0.0001));

        let mut local_move = Edit {
            id,
            before: rotated,
            tool: Tool::Move,
            axes: local_axes,
            lock: Constraint::Axis(0),
            input: Input::Key,
            snap: false,
            number: "2".into(),
            from: Vec2::ZERO,
            to: Vec2::ZERO,
        };
        let moved = local_move.result(view).unwrap();
        assert!(
            moved
                .translation
                .abs_diff_eq(Vec3::new(0.0, 1.0, -2.0), 0.0001)
        );

        // Planar drag with grid snap keeps Y constant and snaps XZ to 0.25 increments.
        let pivot = view.project(rotated.translation).unwrap();
        local_move.axes = gizmo_axes(rotated, Tool::Move, Space::World);
        local_move.lock = Constraint::Plane(1);
        local_move.number.clear();
        local_move.snap = true;
        local_move.from = pivot;
        local_move.to = pivot + Vec2::new(65., -35.);
        let snapped = local_move.result(view).unwrap();
        assert!((snapped.translation.y - rotated.translation.y).abs() < 0.0001);
        assert!(snapped.translation.xz().length() > 0.0);
        assert!(((snapped.translation.x / MOVE_SNAP).fract()).abs() < 0.0001);
        assert!(((snapped.translation.z / MOVE_SNAP).fract()).abs() < 0.0001);
    }

    #[test]
    fn scale_and_rotation_edits_and_inspector_fields() {
        let mut world = World::new();
        let id = world.spawn(());
        let view = screen();
        let base = Transform {
            translation: Vec3::new(1.0, 2.0, 3.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(1.0, 2.0, 3.0),
        };

        // Direct UE5 axis scale pull outward increases scale along X only.
        let pivot = view.project(base.translation).unwrap();
        let scale_len = view.gizmo_scale(base.translation);
        let tip_x = view
            .project(base.translation + Vec3::X * scale_len)
            .unwrap();
        let dir_x = (tip_x - pivot).normalize();
        let mut drag_scale = edit(id, base, Tool::Scale, Constraint::Axis(0), Input::Handle);
        drag_scale.from = tip_x;
        drag_scale.to = tip_x + dir_x * (tip_x.distance(pivot) * 0.5);
        let scaled = drag_scale.result(view).unwrap();
        assert!((scaled.scale.x - 1.5).abs() < 0.01);
        assert!((scaled.scale.y - 2.0).abs() < 0.0001);

        // Inspector field edits preserve untouched components and reject invalid scale.
        let mut pos_x = edit(id, base, Tool::Move, Constraint::Axis(0), Input::Field(0));
        pos_x.number = "-4.25".into();
        let moved = pos_x.result(view).unwrap();
        assert!(
            moved
                .translation
                .abs_diff_eq(Vec3::new(-4.25, 2.0, 3.0), 0.0001)
        );

        let mut rot_y = edit(id, base, Tool::Rotate, Constraint::Axis(1), Input::Field(1));
        rot_y.number = "30".into();
        let rotated = rot_y.result(view).unwrap();
        assert!(
            rotated
                .rotation
                .abs_diff_eq(Quat::from_rotation_y(30.0_f32.to_radians()), 0.0001)
        );

        let mut scale_z = edit(id, base, Tool::Scale, Constraint::Axis(2), Input::Field(2));
        scale_z.number = "0".into();
        assert!(scale_z.result(view).is_none());
    }

    #[test]
    fn middle_drag_pan_tracks_screen_pixels() {
        let mut view = screen();
        let before = view.project(Vec3::Y).unwrap();
        view.camera.pan(80.0, -50.0, view.size.x, view.size.y);
        let after = view.project(Vec3::Y).unwrap();
        assert!((after.x - before.x - 80.0).abs() < 1.5);
        assert!((after.y - before.y + 50.0).abs() < 1.5);
    }
}
