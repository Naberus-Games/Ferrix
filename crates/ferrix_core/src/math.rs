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
