//! In-engine half-edge boundary representation (B-Rep) mesh modeling,
//! non-destructive modifiers, conformal UV unwrapping, node-based PBR
//! material graphs compiling to WGSL, and round-trip `.usda` interchange.

pub mod glb;
pub mod material;
pub mod modifiers;
pub mod rig;
pub mod sculpt;
pub mod usda;
pub mod uv;

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Vertex in a [`BMesh`] half-edge topology.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// Directed half-edge connecting `origin -> next.origin` around `face`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HalfEdge {
    pub origin: usize,
    pub face: usize,
    pub next: usize,
    pub prev: usize,
    pub twin: Option<usize>,
    pub seam: bool,
}

/// Polygonal face (triangle, quad, or n-gon) referencing its boundary half-edges.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Face {
    pub vertices: Vec<usize>,
    pub first_half_edge: usize,
}

/// Indexed triangle mesh output suitable for GPU upload or cooking.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TriangleMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
}

/// Half-edge boundary representation (B-Rep) polygonal mesh.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BMesh {
    pub vertices: Vec<Vertex>,
    pub faces: Vec<Face>,
    pub half_edges: Vec<HalfEdge>,
}

impl BMesh {
    /// Construct a [`BMesh`] from raw positions and polygonal face vertex lists,
    /// automatically linking half-edges and twins and computing vertex normals.
    #[must_use]
    pub fn from_polygons(positions: &[[f32; 3]], polygons: &[Vec<usize>]) -> Self {
        let vertices = positions
            .iter()
            .map(|&p| Vertex {
                position: p,
                normal: [0.0, 1.0, 0.0],
                uv: [0.0, 0.0],
            })
            .collect();
        let mut mesh = Self {
            vertices,
            faces: Vec::with_capacity(polygons.len()),
            half_edges: Vec::new(),
        };
        for poly in polygons {
            if poly.len() >= 3 {
                mesh.faces.push(Face {
                    vertices: poly.clone(),
                    first_half_edge: 0,
                });
            }
        }
        mesh.rebuild_half_edges();
        mesh.recompute_normals();
        mesh
    }

    /// Construct a unit quad-mesh cube centered at the origin with side length `size`.
    #[must_use]
    pub fn cube(size: f32) -> Self {
        let h = size * 0.5;
        let positions = [
            [-h, -h, -h],
            [h, -h, -h],
            [h, h, -h],
            [-h, h, -h],
            [-h, -h, h],
            [h, -h, h],
            [h, h, h],
            [-h, h, h],
        ];
        let quads = vec![
            vec![4, 5, 6, 7], // +Z
            vec![1, 0, 3, 2], // -Z
            vec![5, 1, 2, 6], // +X
            vec![0, 4, 7, 3], // -X
            vec![7, 6, 2, 3], // +Y
            vec![0, 1, 5, 4], // -Y
        ];
        Self::from_polygons(&positions, &quads)
    }

    /// Construct a centered XZ quad plane.
    #[must_use]
    pub fn plane(width: f32, depth: f32) -> Self {
        let hx = width * 0.5;
        let hz = depth * 0.5;
        let positions = [
            [-hx, 0.0, hz],
            [hx, 0.0, hz],
            [hx, 0.0, -hz],
            [-hx, 0.0, -hz],
        ];
        Self::from_polygons(&positions, &[vec![0, 1, 2, 3]])
    }

    /// Construct a closed cylinder along the Y axis centered at the origin.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn cylinder(radius: f32, height: f32, segments: u32) -> Self {
        let segs = segments.clamp(3, 64) as usize;
        let hy = height * 0.5;
        let mut positions = Vec::with_capacity(segs * 2 + 2);
        for i in 0..segs {
            let a = (i as f32 / segs as f32) * std::f32::consts::TAU;
            let (s, c) = a.sin_cos();
            positions.push([c * radius, -hy, s * radius]);
            positions.push([c * radius, hy, s * radius]);
        }
        let bot_center = positions.len();
        positions.push([0.0, -hy, 0.0]);
        let top_center = positions.len();
        positions.push([0.0, hy, 0.0]);

        let mut polys = Vec::with_capacity(segs * 3);
        for i in 0..segs {
            let next = (i + 1) % segs;
            let b0 = i * 2;
            let t0 = b0 + 1;
            let b1 = next * 2;
            let t1 = b1 + 1;
            polys.push(vec![b0, t0, t1, b1]);
            polys.push(vec![top_center, t1, t0]);
            polys.push(vec![bot_center, b0, b1]);
        }
        Self::from_polygons(&positions, &polys)
    }

    /// Construct a UV sphere centered at the origin.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn sphere(radius: f32, rings: u32, sectors: u32) -> Self {
        let rings = rings.clamp(3, 32) as usize;
        let sectors = sectors.clamp(4, 64) as usize;
        let mut positions = Vec::new();
        positions.push([0.0, radius, 0.0]); // top pole (0)
        for r in 1..rings {
            let phi = (r as f32 / rings as f32) * std::f32::consts::PI;
            let (sp, cp) = phi.sin_cos();
            for s in 0..sectors {
                let theta = (s as f32 / sectors as f32) * std::f32::consts::TAU;
                let (st, ct) = theta.sin_cos();
                positions.push([sp * ct * radius, cp * radius, sp * st * radius]);
            }
        }
        let bot_pole = positions.len();
        positions.push([0.0, -radius, 0.0]);

        let mut polys = Vec::new();
        // Top cap
        for s in 0..sectors {
            let next = (s + 1) % sectors;
            polys.push(vec![0, 1 + next, 1 + s]);
        }
        // Middle quads
        for r in 0..(rings - 2) {
            let row0 = 1 + r * sectors;
            let row1 = 1 + (r + 1) * sectors;
            for s in 0..sectors {
                let next = (s + 1) % sectors;
                polys.push(vec![row0 + s, row0 + next, row1 + next, row1 + s]);
            }
        }
        // Bottom cap
        let last_row = 1 + (rings - 2) * sectors;
        for s in 0..sectors {
            let next = (s + 1) % sectors;
            polys.push(vec![bot_pole, last_row + s, last_row + next]);
        }
        Self::from_polygons(&positions, &polys)
    }

    /// Rebuild half-edge connectivity and twin pointers from `self.faces`.
    pub fn rebuild_half_edges(&mut self) {
        self.half_edges.clear();
        let mut edge_map: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for (fi, face) in self.faces.iter_mut().enumerate() {
            let n = face.vertices.len();
            if n < 3 {
                continue;
            }
            let base = self.half_edges.len();
            face.first_half_edge = base;
            for i in 0..n {
                let origin = face.vertices[i];
                let dest = face.vertices[(i + 1) % n];
                let idx = base + i;
                self.half_edges.push(HalfEdge {
                    origin,
                    face: fi,
                    next: base + (i + 1) % n,
                    prev: base + (i + n - 1) % n,
                    twin: None,
                    seam: false,
                });
                edge_map.insert((origin, dest), idx);
            }
        }
        for (&(u, v), &he_idx) in &edge_map {
            if let Some(&twin_idx) = edge_map.get(&(v, u)) {
                self.half_edges[he_idx].twin = Some(twin_idx);
            }
        }
    }

    /// Compute the unit normal of face `face_idx`.
    #[must_use]
    pub fn face_normal(&self, face_idx: usize) -> Vec3 {
        let Some(face) = self.faces.get(face_idx) else {
            return Vec3::Y;
        };
        if face.vertices.len() < 3 {
            return Vec3::Y;
        }
        let a = Vec3::from_array(self.vertices[face.vertices[0]].position);
        let b = Vec3::from_array(self.vertices[face.vertices[1]].position);
        let c = Vec3::from_array(self.vertices[face.vertices[2]].position);
        (b - a).cross(c - a).normalize_or_zero()
    }

    /// Recompute smooth area-weighted vertex normals.
    pub fn recompute_normals(&mut self) {
        let mut accum = vec![Vec3::ZERO; self.vertices.len()];
        for fi in 0..self.faces.len() {
            let n = self.face_normal(fi);
            for &vi in &self.faces[fi].vertices {
                if let Some(slot) = accum.get_mut(vi) {
                    *slot += n;
                }
            }
        }
        for (v, n) in self.vertices.iter_mut().zip(accum) {
            let norm = n.normalize_or_zero();
            v.normal = if norm.length_squared() > 0.0 {
                norm.to_array()
            } else {
                [0.0, 1.0, 0.0]
            };
        }
    }

    /// Append another [`BMesh`] into `self`, offsetting vertex indices.
    pub fn append(&mut self, other: &Self) {
        let offset = self.vertices.len();
        self.vertices.extend_from_slice(&other.vertices);
        for face in &other.faces {
            let verts = face.vertices.iter().map(|&v| v + offset).collect();
            self.faces.push(Face {
                vertices: verts,
                first_half_edge: 0,
            });
        }
        self.rebuild_half_edges();
    }

    /// Fan-triangulate all polygonal faces into an indexed [`TriangleMesh`].
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn to_triangles(&self) -> TriangleMesh {
        let positions = self.vertices.iter().map(|v| v.position).collect();
        let normals = self.vertices.iter().map(|v| v.normal).collect();
        let uvs = self.vertices.iter().map(|v| v.uv).collect();
        let mut indices = Vec::new();
        for face in &self.faces {
            if face.vertices.len() < 3 {
                continue;
            }
            let v0 = face.vertices[0] as u32;
            for i in 1..(face.vertices.len() - 1) {
                indices.push(v0);
                indices.push(face.vertices[i] as u32);
                indices.push(face.vertices[i + 1] as u32);
            }
        }
        TriangleMesh {
            positions,
            normals,
            uvs,
            indices,
        }
    }

    /// Return the axis-aligned bounding box `(min, max)`.
    #[must_use]
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for v in &self.vertices {
            let p = Vec3::from_array(v.position);
            min = min.min(p);
            max = max.max(p);
        }
        if !min.is_finite() {
            return (Vec3::ZERO, Vec3::ZERO);
        }
        (min, max)
    }

    /// Helper to check whether every UV coordinate lies in `[0, 1]`.
    #[must_use]
    pub fn uvs_normalized(&self) -> bool {
        self.vertices.iter().all(|v| {
            let uv = Vec2::from_array(v.uv);
            uv.is_finite() && uv.x >= -1e-4 && uv.x <= 1.0001 && uv.y >= -1e-4 && uv.y <= 1.0001
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_has_closed_manifold_half_edge_topology() {
        let cube = BMesh::cube(2.0);
        assert_eq!(cube.vertices.len(), 8);
        assert_eq!(cube.faces.len(), 6);
        assert_eq!(cube.half_edges.len(), 24);
        assert!(cube.half_edges.iter().all(|he| he.twin.is_some()));
        let tris = cube.to_triangles();
        assert_eq!(tris.indices.len(), 36);
    }
}
