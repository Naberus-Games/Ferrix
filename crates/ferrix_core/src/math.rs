//! Right-handed coordinates, +Y up and -Z forward.
pub use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use wide::f32x4;

/// Local scale, then rotation, then translation. Keep rotation normalized.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    #[must_use]
    pub const fn from_xyz(x: f32, y: f32, z: f32) -> Self {
        Self {
            translation: Vec3::new(x, y, z),
            ..Self::IDENTITY
        }
    }

    #[must_use]
    pub fn matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }

    #[must_use]
    pub fn transform_point(self, point: Vec3) -> Vec3 {
        self.transform_vector(point) + self.translation
    }

    #[must_use]
    pub fn transform_vector(self, vector: Vec3) -> Vec3 {
        self.rotation * (self.scale * vector)
    }

    /// Compose a parent transform with a local child transform (`parent * child`).
    #[must_use]
    pub fn mul_transform(self, child: Self) -> Self {
        let translation = self.transform_point(child.translation);
        let rotation = (self.rotation * child.rotation).normalize();
        let scale = self.scale * child.scale;
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// Convert a desired `world` transform into local space relative to `parent_world`.
    /// Near-zero parent scale axes are clamped to avoid non-finite values.
    #[must_use]
    pub fn local_from_world(parent_world: Self, world: Self) -> Self {
        let inv_rot = parent_world.rotation.conjugate();
        let safe_inv_scale = Vec3::new(
            if parent_world.scale.x.abs() > 1e-6 {
                1.0 / parent_world.scale.x
            } else {
                0.0
            },
            if parent_world.scale.y.abs() > 1e-6 {
                1.0 / parent_world.scale.y
            } else {
                0.0
            },
            if parent_world.scale.z.abs() > 1e-6 {
                1.0 / parent_world.scale.z
            } else {
                0.0
            },
        );
        let delta = world.translation - parent_world.translation;
        let translation = (inv_rot * delta) * safe_inv_scale;
        let rotation = (inv_rot * world.rotation).normalize();
        let scale = world.scale * safe_inv_scale;
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// Transform four independent points in parallel, one per SIMD lane.
    #[must_use]
    pub fn transform_points4(self, points: [Vec3; 4]) -> [Vec3; 4] {
        let m = self.matrix();
        let x = f32x4::from(points.map(|p| p.x));
        let y = f32x4::from(points.map(|p| p.y));
        let z = f32x4::from(points.map(|p| p.z));
        let apply =
            |row: Vec4| (x * row.x + y * row.y + z * row.z + f32x4::splat(row.w)).to_array();
        let xs = apply(m.row(0));
        let ys = apply(m.row(1));
        let zs = apply(m.row(2));
        std::array::from_fn(|i| Vec3::new(xs[i], ys[i], zs[i]))
    }
}
