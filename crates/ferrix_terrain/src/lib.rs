//! Headless procedural heightfield terrain, non-destructive sculpt brushes,
//! chunked LOD streaming, and `.glb` mesh baking for Ferrix.

#[cfg(feature = "meshlets")]
pub mod meshlets;
pub mod paging;
pub mod streaming;

pub use paging::{
    HeightSource, MAX_TERRAIN_LOD, PageBounds, PageUpdate, TerrainChunkMesh, TerrainFrustum,
    TerrainLod, TerrainPageKey, TerrainPager, TerrainPagerConfig, TerrainVertex,
};

use ferrix_bmesh::{
    BMesh,
    glb::{GlbMaterial, write_glb},
};
use ferrix_core::prelude::SceneRegistry;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Component key for [`Terrain`] in [`SceneRegistry`].
pub const TERRAIN_KEY: &str = "ferrix.terrain";

/// Built-in procedural terrain shaping presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TerrainPreset {
    Flat,
    #[default]
    RollingHills,
    Canyon,
    Island,
    Crater,
}

impl TerrainPreset {
    /// Parse a CLI/MCP preset string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "flat" => Some(Self::Flat),
            "hills" | "rolling" | "rolling_hills" | "rolling-hills" => Some(Self::RollingHills),
            "canyon" | "valley" => Some(Self::Canyon),
            "island" => Some(Self::Island),
            "crater" => Some(Self::Crater),
            _ => None,
        }
    }
}

/// Non-destructive terrain brush kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrushKind {
    Raise,
    Lower,
    Flatten,
    Smooth,
}

impl BrushKind {
    /// Parse a CLI/MCP brush string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "raise" => Some(Self::Raise),
            "lower" => Some(Self::Lower),
            "flatten" => Some(Self::Flatten),
            "smooth" => Some(Self::Smooth),
            _ => None,
        }
    }
}

/// One deterministic sculpt stroke persisted inside [`Terrain`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerrainBrushOp {
    pub kind: BrushKind,
    /// World-space XZ center relative to terrain origin.
    pub center: [f32; 2],
    /// Brush radius in meters.
    pub radius: f32,
    /// Height delta in meters (or target height for `Flatten`, blend factor for `Smooth`).
    pub strength: f32,
}

/// Persistent terrain component (`"ferrix.terrain"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Terrain {
    /// Grid resolution along X and Z (clamped to `4..=129`).
    pub resolution: u32,
    /// Total terrain width along X in meters.
    pub size_x: f32,
    /// Total terrain depth along Z in meters.
    pub size_z: f32,
    /// Peak height scale in meters.
    pub max_height: f32,
    /// Deterministic PRNG seed.
    pub seed: u64,
    /// Base procedural shape.
    pub preset: TerrainPreset,
    /// Fractal Brownian motion octaves (`1..=6`).
    #[serde(default = "default_octaves")]
    pub octaves: u8,
    /// Base noise frequency.
    #[serde(default = "default_frequency")]
    pub frequency: f32,
    /// Non-destructive sculpt operations applied on top of the procedural base.
    #[serde(default)]
    pub edits: Vec<TerrainBrushOp>,
}

const fn default_octaves() -> u8 {
    4
}

const fn default_frequency() -> f32 {
    2.5
}

impl Default for Terrain {
    fn default() -> Self {
        Self {
            resolution: 33,
            size_x: 32.0,
            size_z: 32.0,
            max_height: 4.5,
            seed: 42,
            preset: TerrainPreset::RollingHills,
            octaves: 4,
            frequency: 2.5,
            edits: Vec::new(),
        }
    }
}

/// Register [`Terrain`] (`"ferrix.terrain"`) in a [`SceneRegistry`].
///
/// # Errors
/// Returns a string error on conflicting component registration.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<Terrain>(TERRAIN_KEY)
        .map_err(|e| e.to_string())
}

/// Evaluated heightfield grid ready for physics queries, streaming, and mesh baking.
#[derive(Clone, Debug)]
pub struct Heightfield {
    pub resolution: u32,
    pub size_x: f32,
    pub size_z: f32,
    pub heights: Vec<f32>,
}

fn hash2(ix: i32, iz: i32, seed: u64) -> f32 {
    let mut h = seed
        ^ (u64::from(ix.cast_unsigned()).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        ^ (u64::from(iz.cast_unsigned()).wrapping_mul(0xBF58_476D_1CE4_E5B9));
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    #[allow(clippy::cast_precision_loss)]
    let unit = ((h >> 40) as f32) / ((1u32 << 24) as f32);
    unit
}

fn value_noise(x: f32, z: f32, seed: u64) -> f32 {
    let fx = x.floor();
    let fz = z.floor();
    #[allow(clippy::cast_possible_truncation)]
    let ix = fx as i32;
    #[allow(clippy::cast_possible_truncation)]
    let iz = fz as i32;
    let tx = x - fx;
    let tz = z - fz;
    let ux = tx * tx * (3.0 - 2.0 * tx);
    let uz = tz * tz * (3.0 - 2.0 * tz);

    let h00 = hash2(ix, iz, seed);
    let h10 = hash2(ix + 1, iz, seed);
    let h01 = hash2(ix, iz + 1, seed);
    let h11 = hash2(ix + 1, iz + 1, seed);
    let top = h00 + (h10 - h00) * ux;
    let bot = h01 + (h11 - h01) * ux;
    top + (bot - top) * uz
}

pub(crate) fn fbm(u: f32, v: f32, octaves: u8, freq: f32, seed: u64) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let mut f = freq.max(0.1);
    for oct in 0..octaves.clamp(1, 6) {
        sum += amp * value_noise(u * f, v * f, seed.wrapping_add(u64::from(oct) * 1013));
        norm += amp;
        amp *= 0.5;
        f *= 2.0;
    }
    if norm > 0.0 { sum / norm } else { 0.0 }
}

impl Heightfield {
    /// Deterministically generate a [`Heightfield`] from a [`Terrain`] specification.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn generate(spec: &Terrain) -> Self {
        let res = spec.resolution.clamp(4, 129);
        let size_x = spec.size_x.max(1.0);
        let size_z = spec.size_z.max(1.0);
        let max_h = if spec.max_height.is_finite() {
            spec.max_height.max(0.0)
        } else {
            4.0
        };
        let mut heights = vec![0.0; (res * res) as usize];
        let denom = (res - 1) as f32;

        for gz in 0..res {
            let v = gz as f32 / denom;
            let nz = v * 2.0 - 1.0;
            for gx in 0..res {
                let u = gx as f32 / denom;
                let nx = u * 2.0 - 1.0;
                let n = fbm(u, v, spec.octaves, spec.frequency, spec.seed);
                let h = match spec.preset {
                    TerrainPreset::Flat => 0.0,
                    TerrainPreset::RollingHills => n * max_h,
                    TerrainPreset::Canyon => {
                        let wall = (nx.abs() * 1.4).min(1.0).powf(2.0);
                        (wall * 0.8 + n * 0.35) * max_h
                    }
                    TerrainPreset::Island => {
                        let dist = nx.hypot(nz);
                        let falloff = (1.0 - dist * dist).clamp(0.0, 1.0);
                        falloff * (0.35 + 0.65 * n) * max_h
                    }
                    TerrainPreset::Crater => {
                        let r = nx.hypot(nz);
                        let rim = (-((r - 0.55) * 4.2).powi(2)).exp();
                        let bowl = (1.0 - (r / 0.55).min(1.0).powi(2)) * 0.35;
                        ((rim - bowl + 0.35 + n * 0.2).max(0.0)) * max_h
                    }
                };
                heights[(gz * res + gx) as usize] = h;
            }
        }

        let mut hf = Self {
            resolution: res,
            size_x,
            size_z,
            heights,
        };
        for &edit in &spec.edits {
            hf.apply_brush(edit);
        }
        hf
    }

    /// Apply one deterministic sculpt brush stroke in-place.
    #[allow(clippy::cast_precision_loss)]
    pub fn apply_brush(&mut self, op: TerrainBrushOp) {
        if !op.radius.is_finite() || op.radius <= 0.0 || !op.strength.is_finite() {
            return;
        }
        let res = self.resolution;
        let denom = (res - 1) as f32;
        let half_x = self.size_x * 0.5;
        let half_z = self.size_z * 0.5;
        let snapshot = if op.kind == BrushKind::Smooth {
            Some(self.heights.clone())
        } else {
            None
        };

        for gz in 0..res {
            let wz = (gz as f32 / denom) * self.size_z - half_z;
            for gx in 0..res {
                let wx = (gx as f32 / denom) * self.size_x - half_x;
                let dist = (wx - op.center[0]).hypot(wz - op.center[1]);
                if dist >= op.radius {
                    continue;
                }
                let t = 1.0 - dist / op.radius;
                let falloff = t * t * (3.0 - 2.0 * t);
                let idx = (gz * res + gx) as usize;
                match op.kind {
                    BrushKind::Raise => self.heights[idx] += op.strength * falloff,
                    BrushKind::Lower => self.heights[idx] -= op.strength * falloff,
                    BrushKind::Flatten => {
                        self.heights[idx] += (op.strength - self.heights[idx]) * falloff;
                    }
                    BrushKind::Smooth => {
                        if let Some(ref src) = snapshot {
                            let mut sum = 0.0_f32;
                            let mut count = 0.0_f32;
                            for dz in -1i32..=1 {
                                for dx in -1i32..=1 {
                                    let sx = gx.cast_signed() + dx;
                                    let sz = gz.cast_signed() + dz;
                                    if sx >= 0
                                        && sz >= 0
                                        && sx < res.cast_signed()
                                        && sz < res.cast_signed()
                                    {
                                        sum += src[(sz.cast_unsigned() * res + sx.cast_unsigned())
                                            as usize];
                                        count += 1.0;
                                    }
                                }
                            }
                            let avg = sum / count.max(1.0);
                            let blend = (op.strength.clamp(0.0, 1.0)) * falloff;
                            self.heights[idx] = src[idx] + (avg - src[idx]) * blend;
                        }
                    }
                }
            }
        }
    }

    /// Bilinearly sample terrain height at local XZ coordinates `(x, z)` in meters.
    /// Returns `None` if `(x, z)` lies outside the terrain bounds.
    #[must_use]
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn sample_height(&self, x: f32, z: f32) -> Option<f32> {
        let half_x = self.size_x * 0.5;
        let half_z = self.size_z * 0.5;
        if x < -half_x || x > half_x || z < -half_z || z > half_z {
            return None;
        }
        let res = self.resolution;
        let max_idx = res - 1;
        let fx = ((x + half_x) / self.size_x).clamp(0.0, 1.0) * (max_idx as f32);
        let fz = ((z + half_z) / self.size_z).clamp(0.0, 1.0) * (max_idx as f32);
        let x0 = (fx.floor() as u32).min(max_idx);
        let z0 = (fz.floor() as u32).min(max_idx);
        let x1 = (x0 + 1).min(max_idx);
        let z1 = (z0 + 1).min(max_idx);
        let tx = fx - x0 as f32;
        let tz = fz - z0 as f32;

        let h00 = self.heights[(z0 * res + x0) as usize];
        let h10 = self.heights[(z0 * res + x1) as usize];
        let h01 = self.heights[(z1 * res + x0) as usize];
        let h11 = self.heights[(z1 * res + x1) as usize];
        let top = h00 + (h10 - h00) * tx;
        let bot = h01 + (h11 - h01) * tx;
        Some(top + (bot - top) * tz)
    }

    /// Estimate the unit surface normal at local `(x, z)` using central differences.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn sample_normal(&self, x: f32, z: f32) -> [f32; 3] {
        let eps = (self.size_x / (self.resolution - 1) as f32).max(0.05);
        let hl = self
            .sample_height(x - eps, z)
            .unwrap_or_else(|| self.sample_height(x, z).unwrap_or(0.0));
        let hr = self
            .sample_height(x + eps, z)
            .unwrap_or_else(|| self.sample_height(x, z).unwrap_or(0.0));
        let hd = self
            .sample_height(x, z - eps)
            .unwrap_or_else(|| self.sample_height(x, z).unwrap_or(0.0));
        let hu = self
            .sample_height(x, z + eps)
            .unwrap_or_else(|| self.sample_height(x, z).unwrap_or(0.0));
        glam::Vec3::new(hl - hr, 2.0 * eps, hd - hu)
            .normalize_or_zero()
            .to_array()
    }

    /// Directly triangulate the heightfield grid into an indexed [`ferrix_bmesh::TriangleMesh`]
    /// with smooth normals and UVs (suitable for GPU upload or M2.1 meshlet cooking).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn to_indexed_triangles(&self) -> ferrix_bmesh::TriangleMesh {
        let res = self.resolution;
        let denom = (res - 1) as f32;
        let half_x = self.size_x * 0.5;
        let half_z = self.size_z * 0.5;
        let vert_count = (res * res) as usize;
        let mut positions = Vec::with_capacity(vert_count);
        let mut normals = Vec::with_capacity(vert_count);
        let mut uvs = Vec::with_capacity(vert_count);
        for gz in 0..res {
            let v = gz as f32 / denom;
            let wz = v * self.size_z - half_z;
            for gx in 0..res {
                let u = gx as f32 / denom;
                let wx = u * self.size_x - half_x;
                let wy = self.heights[(gz * res + gx) as usize];
                positions.push([wx, wy, wz]);
                normals.push(self.sample_normal(wx, wz));
                uvs.push([u, v]);
            }
        }
        let mut indices = Vec::with_capacity(((res - 1) * (res - 1) * 6) as usize);
        for gz in 0..(res - 1) {
            for gx in 0..(res - 1) {
                let a = gz * res + gx;
                let b = a + 1;
                let c = a + res + 1;
                let d = a + res;
                // Counter-clockwise when viewed from +Y.
                indices.extend_from_slice(&[a, d, c, a, c, b]);
            }
        }
        ferrix_bmesh::TriangleMesh {
            positions,
            normals,
            uvs,
            indices,
        }
    }

    /// Convert the heightfield into a quad [`BMesh`] with UVs and smooth vertex normals.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn to_bmesh(&self) -> BMesh {
        let res = self.resolution;
        let denom = (res - 1) as f32;
        let half_x = self.size_x * 0.5;
        let half_z = self.size_z * 0.5;
        let mut positions = Vec::with_capacity((res * res) as usize);
        for gz in 0..res {
            let v = gz as f32 / denom;
            let wz = v * self.size_z - half_z;
            for gx in 0..res {
                let u = gx as f32 / denom;
                let wx = u * self.size_x - half_x;
                let wy = self.heights[(gz * res + gx) as usize];
                positions.push([wx, wy, wz]);
            }
        }
        let mut quads = Vec::with_capacity(((res - 1) * (res - 1)) as usize);
        for gz in 0..(res - 1) {
            for gx in 0..(res - 1) {
                let a = (gz * res + gx) as usize;
                let b = a + 1;
                let c = a + res as usize + 1;
                let d = a + res as usize;
                // Counter-clockwise when viewed from +Y.
                quads.push(vec![a, d, c, b]);
            }
        }
        let mut mesh = BMesh::from_polygons(&positions, &quads);
        for gz in 0..res {
            let v = gz as f32 / denom;
            for gx in 0..res {
                let u = gx as f32 / denom;
                mesh.vertices[(gz * res + gx) as usize].uv = [u, v];
            }
        }
        mesh
    }

    /// Bake this heightfield into a standard `.glb` file readable by `ferrix_render::scene::MeshAsset` and `horror_kit`.
    ///
    /// # Errors
    /// Returns GLB encoding or filesystem errors.
    pub fn export_glb(&self, color: [f32; 3], roughness: f32, path: &Path) -> Result<(), String> {
        let mesh = self.to_bmesh();
        let mat = GlbMaterial {
            base_color: [color[0], color[1], color[2], 1.0],
            roughness,
            metallic: 0.0,
        };
        write_glb(&mesh, mat, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_terrain_is_deterministic_and_sculptable() {
        let spec = Terrain {
            resolution: 17,
            size_x: 16.0,
            size_z: 16.0,
            max_height: 4.0,
            seed: 7,
            preset: TerrainPreset::Island,
            ..Terrain::default()
        };
        let a = Heightfield::generate(&spec);
        let b = Heightfield::generate(&spec);
        assert_eq!(a.heights, b.heights);
        let center_before = a.sample_height(0.0, 0.0).unwrap();
        assert!(center_before > a.sample_height(7.9, 7.9).unwrap());

        let mut sculpted = a;
        sculpted.apply_brush(TerrainBrushOp {
            kind: BrushKind::Raise,
            center: [0.0, 0.0],
            radius: 3.0,
            strength: 2.0,
        });
        assert!(sculpted.sample_height(0.0, 0.0).unwrap() > center_before + 1.5);

        let mesh = sculpted.to_bmesh();
        assert_eq!(mesh.vertices.len(), 17 * 17);
        assert_eq!(mesh.faces.len(), 16 * 16);
    }
}
