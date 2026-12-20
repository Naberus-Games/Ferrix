//! Interactive right-handed 3D orbit/WASD camera with instant preset cuts.
use ferrix_core::prelude::{Mat4, Vec3};

#[derive(Clone, Copy)]
struct Preset {
    name: &'static str,
    target: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
}

const PRESETS: [Preset; 4] = [
    Preset {
        name: "HERO",
        target: Vec3::new(0.0, 1.0, 0.0),
        yaw: 0.601,
        pitch: 0.371,
        distance: 4.55,
    },
    Preset {
        name: "SHADOW",
        target: Vec3::new(0.15, 0.45, 0.0),
        yaw: -0.65,
        pitch: 0.24,
        distance: 3.15,
    },
    Preset {
        name: "TOP GI",
        target: Vec3::new(0.0, 0.5, 0.0),
        yaw: 0.35,
        pitch: 1.08,
        distance: 5.8,
    },
    Preset {
        name: "WIDE ARENA",
        target: Vec3::new(0.0, 0.85, 0.0),
        yaw: 0.85,
        pitch: 0.46,
        distance: 9.2,
    },
];

pub struct Camera {
    preset: usize,
    target: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
}

impl Default for Camera {
    fn default() -> Self {
        let p = PRESETS[0];
        Self {
            preset: 0,
            target: p.target,
            yaw: p.yaw,
            pitch: p.pitch,
            distance: p.distance,
        }
    }
}

impl Camera {
    pub fn next_preset(&mut self) -> &'static str {
        self.preset = (self.preset + 1) % PRESETS.len();
        self.apply_preset(self.preset)
    }

    pub fn select_preset(&mut self, index: usize) -> &'static str {
        self.preset = index % PRESETS.len();
        self.apply_preset(self.preset)
    }

    fn apply_preset(&mut self, index: usize) -> &'static str {
        let p = PRESETS[index];
        self.target = p.target;
        self.yaw = p.yaw;
        self.pitch = p.pitch;
        self.distance = p.distance;
        p.name
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw -= dx * 0.0055;
        self.pitch = (self.pitch + dy * 0.0055).clamp(0.08, 1.48);
    }

    pub fn zoom(&mut self, delta: f32) {
        self.distance = (self.distance * (1.0 - delta * 0.10)).clamp(1.75, 22.0);
    }

    pub fn pan_local(&mut self, forward: f32, right: f32, up: f32, dt: f32) {
        let speed = 4.5 * dt;
        let fwd = Vec3::new(-self.yaw.sin(), 0.0, -self.yaw.cos());
        let rgt = Vec3::new(self.yaw.cos(), 0.0, -self.yaw.sin());
        self.target += (fwd * forward + rgt * right + Vec3::Y * up) * speed;
        self.target.x = self.target.x.clamp(-14.0, 14.0);
        self.target.y = self.target.y.clamp(0.15, 8.0);
        self.target.z = self.target.z.clamp(-14.0, 14.0);
    }

    #[must_use]
    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        let cp = self.pitch.cos();
        let eye = self.target
            + Vec3::new(self.yaw.sin() * cp, self.pitch.sin(), self.yaw.cos() * cp) * self.distance;
        let view = glam::camera::rh::view::look_at_mat4(eye, self.target, Vec3::Y);
        let fov = 2.0 * (0.36 / aspect.min(1.0)).atan();
        glam::camera::rh::proj::directx::perspective(fov, aspect.max(0.01), 0.05, 120.0) * view
    }
}

#[test]
fn camera_presets_produce_finite_matrices() {
    let mut cam = Camera::default();
    for _ in 0..PRESETS.len() {
        let vp = cam.view_projection(16.0 / 9.0);
        assert!(vp.is_finite());
        cam.next_preset();
    }
}
