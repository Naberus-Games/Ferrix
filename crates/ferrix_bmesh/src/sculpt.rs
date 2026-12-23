//! Digital sculpting brushes, dynamic topology (dyntopo) spatial subdivision,
//! and multi-resolution voxel remeshing (Surface Nets) for [`BMesh`].

use crate::{BMesh, Face, Vertex};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Sculpting brush modes matching standard DCC brush palettes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SculptBrush {
    Clay,
    Flatten,
    Pinch,
    Grab,
    Smooth,
    Crease,
}

/// Optional mirror symmetry planes for sculpting strokes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SymmetryAxis {
    pub x: bool,
    pub y: bool,
    pub z: bool,
}

/// Parameters for a single sculpting brush stroke.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SculptStroke {
    pub brush: SculptBrush,
    pub center: [f32; 3],
    #[serde(default)]
    pub delta: [f32; 3],
    pub radius: f32,
    pub strength: f32,
    #[serde(default)]
    pub symmetry: SymmetryAxis,
}

/// Result summary of applying a sculpting stroke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SculptReport {
    pub affected_vertices: usize,
    pub max_displacement: f32,
}

/// Result summary of a dynamic topology subdivision pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DyntopoReport {
    pub split_faces: usize,
    pub added_vertices: usize,
    pub total_faces: usize,
}

/// Result summary of a voxel remesh pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemeshReport {
    pub resolution: [u32; 3],
    pub voxel_size: f32,
    pub vertices: usize,
    pub faces: usize,
}

/// Smooth quartic brush falloff in `[0, 1]`.
#[must_use]
pub fn brush_falloff(dist: f32, radius: f32) -> f32 {
    if radius <= 1e-6 || dist >= radius {
        return 0.0;
    }
    let t = (dist / radius).clamp(0.0, 1.0);
    let inv = 1.0 - t * t;
    inv * inv
}

/// Build deterministic 1-ring neighbor lists for every vertex in `mesh`.
#[must_use]
pub fn vertex_neighbors(mesh: &BMesh) -> Vec<Vec<usize>> {
    let mut sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); mesh.vertices.len()];
    for face in &mesh.faces {
        let n = face.vertices.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = face.vertices[i];
            let b = face.vertices[(i + 1) % n];
            if a < sets.len() && b < sets.len() && a != b {
                sets[a].insert(b);
                sets[b].insert(a);
            }
        }
    }
    sets.into_iter().map(|s| s.into_iter().collect()).collect()
}

fn symmetry_mirrors(sym: SymmetryAxis) -> Vec<Vec3> {
    let xs: &[f32] = if sym.x { &[1.0, -1.0] } else { &[1.0] };
    let ys: &[f32] = if sym.y { &[1.0, -1.0] } else { &[1.0] };
    let zs: &[f32] = if sym.z { &[1.0, -1.0] } else { &[1.0] };
    let mut out = Vec::with_capacity(xs.len() * ys.len() * zs.len());
    for &x in xs {
        for &y in ys {
            for &z in zs {
                out.push(Vec3::new(x, y, z));
            }
        }
    }
    out
}

/// Apply a sculpting brush stroke (with optional X/Y/Z symmetry) to `mesh`.
///
/// Recomputes smooth vertex normals after displacement.
#[allow(clippy::too_many_lines, clippy::similar_names)]
pub fn apply_stroke(mesh: &mut BMesh, stroke: &SculptStroke) -> SculptReport {
    if mesh.vertices.is_empty() || stroke.radius <= 1e-6 || stroke.strength.abs() <= 1e-6 {
        return SculptReport::default();
    }

    let neighbors = if matches!(stroke.brush, SculptBrush::Smooth) {
        Some(vertex_neighbors(mesh))
    } else {
        None
    };

    let mirrors = symmetry_mirrors(stroke.symmetry);
    let base_center = Vec3::from_array(stroke.center);
    let base_delta = Vec3::from_array(stroke.delta);
    let radius = stroke.radius;
    let strength = stroke.strength.clamp(-4.0, 4.0);

    let mut total_affected = 0usize;
    let mut max_disp = 0.0_f32;

    for sign in mirrors {
        let center = base_center * sign;
        let delta = base_delta * sign;

        let orig_positions: Vec<Vec3> = mesh
            .vertices
            .iter()
            .map(|v| Vec3::from_array(v.position))
            .collect();
        let orig_normals: Vec<Vec3> = mesh
            .vertices
            .iter()
            .map(|v| Vec3::from_array(v.normal).normalize_or_zero())
            .collect();

        // Compute weighted area plane (average position & normal) inside brush sphere.
        let mut avg_pos = Vec3::ZERO;
        let mut avg_norm = Vec3::ZERO;
        let mut weight_sum = 0.0_f32;
        for (p, n) in orig_positions.iter().zip(&orig_normals) {
            let d = (*p - center).length();
            let w = brush_falloff(d, radius);
            if w > 0.0 {
                avg_pos += *p * w;
                avg_norm += *n * w;
                weight_sum += w;
            }
        }
        if weight_sum <= 1e-6 {
            continue;
        }
        avg_pos /= weight_sum;
        let area_normal = if avg_norm.length_squared() > 1e-8 {
            avg_norm.normalize()
        } else {
            Vec3::Y
        };

        for (vi, v) in mesh.vertices.iter_mut().enumerate() {
            let p = orig_positions[vi];
            let dist = (p - center).length();
            let w = brush_falloff(dist, radius);
            if w <= 0.0 {
                continue;
            }

            let disp = match stroke.brush {
                SculptBrush::Clay => {
                    // Build up along area normal with gentle plateau toward clay plane.
                    let target_plane = avg_pos + area_normal * (radius * 0.25 * strength);
                    let to_plane = (target_plane - p).dot(area_normal);
                    area_normal
                        * (to_plane * w * strength.abs().min(1.0) * 0.65
                            + area_normal.length() * 0.0)
                        + area_normal * (radius * 0.12 * strength * w)
                }
                SculptBrush::Flatten => {
                    // Pull vertex onto the local average plane.
                    let signed_dist = (p - avg_pos).dot(area_normal);
                    -area_normal * (signed_dist * w * strength.clamp(0.0, 1.0))
                }
                SculptBrush::Pinch => {
                    // Pull vertices radially toward brush center.
                    (center - p) * (w * strength.clamp(-1.0, 1.0) * 0.5)
                }
                SculptBrush::Grab => {
                    // Translate vertices along stroke delta with falloff.
                    delta * (w * strength.clamp(0.0, 2.0))
                }
                SculptBrush::Smooth => {
                    // Umbrella Laplacian smoothing toward 1-ring centroid.
                    let nbrs = neighbors
                        .as_ref()
                        .and_then(|all| all.get(vi))
                        .map_or(&[][..], Vec::as_slice);
                    if nbrs.is_empty() {
                        Vec3::ZERO
                    } else {
                        let mut sum = Vec3::ZERO;
                        for &ni in nbrs {
                            sum += orig_positions[ni];
                        }
                        #[allow(clippy::cast_precision_loss)]
                        let centroid = sum / (nbrs.len() as f32);
                        (centroid - p) * (w * strength.clamp(0.0, 1.0) * 0.75)
                    }
                }
                SculptBrush::Crease => {
                    // Pinch inward AND carve/ridge along area normal.
                    let pinch = (center - p) * (w * strength.abs().min(1.0) * 0.35);
                    let carve = -area_normal * (radius * 0.2 * strength * w);
                    pinch + carve
                }
            };

            let len = disp.length();
            if len > 1e-7 {
                v.position = (p + disp).to_array();
                total_affected += 1;
                max_disp = max_disp.max(len);
            }
        }
    }

    mesh.recompute_normals();
    SculptReport {
        affected_vertices: total_affected,
        max_displacement: max_disp,
    }
}

/// Dynamic topology spatial subdivision around `center` within `radius`.
///
/// Splits any face intersecting the brush sphere whose longest edge exceeds
/// `max_edge_length`, sharing edge midpoints across adjacent faces so the
/// resulting mesh stays crack-free and manifold.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub fn subdivide_region(
    mesh: &mut BMesh,
    center: [f32; 3],
    radius: f32,
    max_edge_length: f32,
) -> DyntopoReport {
    if mesh.faces.is_empty() || radius <= 1e-6 || max_edge_length <= 1e-5 {
        return DyntopoReport {
            split_faces: 0,
            added_vertices: 0,
            total_faces: mesh.faces.len(),
        };
    }

    let c = Vec3::from_array(center);
    let r2 = radius * radius;
    let max_e2 = max_edge_length * max_edge_length;

    // Step 1: Identify faces to split and mark their edges for midpoint insertion.
    let mut split_face_flags = vec![false; mesh.faces.len()];
    let mut edge_midpoints: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let initial_verts = mesh.vertices.len();

    for (fi, face) in mesh.faces.iter().enumerate() {
        let n = face.vertices.len();
        if n < 3 {
            continue;
        }
        let mut centroid = Vec3::ZERO;
        let mut longest_e2 = 0.0_f32;
        let mut within = false;
        for i in 0..n {
            let va = face.vertices[i];
            let vb = face.vertices[(i + 1) % n];
            let pa = Vec3::from_array(mesh.vertices[va].position);
            let pb = Vec3::from_array(mesh.vertices[vb].position);
            centroid += pa;
            if pa.distance_squared(c) <= r2 {
                within = true;
            }
            longest_e2 = longest_e2.max(pa.distance_squared(pb));
        }
        centroid /= n as f32;
        if centroid.distance_squared(c) <= r2 {
            within = true;
        }
        if within && longest_e2 > max_e2 {
            split_face_flags[fi] = true;
            for i in 0..n {
                let va = face.vertices[i];
                let vb = face.vertices[(i + 1) % n];
                let key = if va < vb { (va, vb) } else { (vb, va) };
                edge_midpoints.entry(key).or_insert_with(|| {
                    let pa = Vec3::from_array(mesh.vertices[va].position);
                    let pb = Vec3::from_array(mesh.vertices[vb].position);
                    let na = Vec3::from_array(mesh.vertices[va].normal);
                    let nb = Vec3::from_array(mesh.vertices[vb].normal);
                    let uva = mesh.vertices[va].uv;
                    let uvb = mesh.vertices[vb].uv;
                    let idx = mesh.vertices.len();
                    mesh.vertices.push(Vertex {
                        position: ((pa + pb) * 0.5).to_array(),
                        normal: (na + nb).normalize_or_zero().to_array(),
                        uv: [f32::midpoint(uva[0], uvb[0]), f32::midpoint(uva[1], uvb[1])],
                    });
                    idx
                });
            }
        }
    }

    let split_faces = split_face_flags.iter().filter(|&&f| f).count();
    if split_faces == 0 {
        return DyntopoReport {
            split_faces: 0,
            added_vertices: 0,
            total_faces: mesh.faces.len(),
        };
    }

    // Step 2: Rebuild faces. Split faces get a centroid vertex + sub-quads;
    // unsplit neighbor faces sharing a split edge insert the midpoint into their
    // boundary ring so there are no T-junction cracks.
    let old_faces = std::mem::take(&mut mesh.faces);
    for (fi, face) in old_faces.into_iter().enumerate() {
        let n = face.vertices.len();
        if n < 3 {
            continue;
        }
        if split_face_flags[fi] {
            let mut pos_sum = Vec3::ZERO;
            let mut norm_sum = Vec3::ZERO;
            let mut uv_sum = [0.0_f32; 2];
            for &vi in &face.vertices {
                pos_sum += Vec3::from_array(mesh.vertices[vi].position);
                norm_sum += Vec3::from_array(mesh.vertices[vi].normal);
                uv_sum[0] += mesh.vertices[vi].uv[0];
                uv_sum[1] += mesh.vertices[vi].uv[1];
            }
            let center_idx = mesh.vertices.len();
            mesh.vertices.push(Vertex {
                position: (pos_sum / n as f32).to_array(),
                normal: norm_sum.normalize_or_zero().to_array(),
                uv: [uv_sum[0] / n as f32, uv_sum[1] / n as f32],
            });

            for i in 0..n {
                let curr = face.vertices[i];
                let next = face.vertices[(i + 1) % n];
                let prev = face.vertices[(i + n - 1) % n];
                let k_next = if curr < next {
                    (curr, next)
                } else {
                    (next, curr)
                };
                let k_prev = if prev < curr {
                    (prev, curr)
                } else {
                    (curr, prev)
                };
                let m_next = edge_midpoints[&k_next];
                let m_prev = edge_midpoints[&k_prev];
                mesh.faces.push(Face {
                    vertices: vec![curr, m_next, center_idx, m_prev],
                    first_half_edge: 0,
                });
            }
        } else {
            let mut ring = Vec::with_capacity(n * 2);
            for i in 0..n {
                let va = face.vertices[i];
                let vb = face.vertices[(i + 1) % n];
                ring.push(va);
                let key = if va < vb { (va, vb) } else { (vb, va) };
                if let Some(&mid) = edge_midpoints.get(&key) {
                    ring.push(mid);
                }
            }
            if ring.len() == n {
                mesh.faces.push(Face {
                    vertices: ring,
                    first_half_edge: 0,
                });
            } else {
                // Triangulate transition n-gon cleanly.
                let v0 = ring[0];
                for i in 1..(ring.len() - 1) {
                    mesh.faces.push(Face {
                        vertices: vec![v0, ring[i], ring[i + 1]],
                        first_half_edge: 0,
                    });
                }
            }
        }
    }

    mesh.rebuild_half_edges();
    mesh.recompute_normals();
    DyntopoReport {
        split_faces,
        added_vertices: mesh.vertices.len().saturating_sub(initial_verts),
        total_faces: mesh.faces.len(),
    }
}

/// Closest point distance from `p` to triangle `(a, b, c)` and outward sign via normal.
#[allow(clippy::many_single_char_names)]
fn point_triangle_dist_sq(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (f32, Vec3) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (p.distance_squared(a), a);
    }

    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (p.distance_squared(b), b);
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        let q = a + ab * v;
        return (p.distance_squared(q), q);
    }

    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (p.distance_squared(c), c);
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        let q = a + ac * w;
        return (p.distance_squared(q), q);
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        let q = b + (c - b) * w;
        return (p.distance_squared(q), q);
    }

    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let q = a + ab * v + ac * w;
    (p.distance_squared(q), q)
}

const CUBE_EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

const CORNERS: [(usize, usize, usize); 8] = [
    (0, 0, 0),
    (1, 0, 0),
    (0, 1, 0),
    (1, 1, 0),
    (0, 0, 1),
    (1, 0, 1),
    (0, 1, 1),
    (1, 1, 1),
];

/// Multi-resolution voxel remeshing using dual Surface Nets.
///
/// Evaluates the signed distance field of `mesh` on a uniform voxel grid of
/// spacing `voxel_size` (auto-clamped so each axis stays in `[4, 40]` for
/// interactive headless speed) and reconstructs a clean, uniform quad mesh.
///
/// # Errors
/// Returns an error if `mesh` is empty or `voxel_size` is non-positive/non-finite.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::similar_names
)]
pub fn voxel_remesh(mesh: &BMesh, voxel_size: f32) -> Result<(BMesh, RemeshReport), String> {
    if !voxel_size.is_finite() || voxel_size <= 0.0 {
        return Err("voxel_size must be a finite positive number".into());
    }
    let tris = mesh.to_triangles();
    if tris.positions.is_empty() || tris.indices.len() < 3 {
        return Err("cannot voxel-remesh an empty mesh".into());
    }

    let (min, max) = mesh.bounds();
    let span = (max - min).max(Vec3::splat(1e-3));
    let max_dim = span.max_element();
    // Clamp resolution per axis to [6, 36] so remeshing stays fast and deterministic.
    let min_voxel = max_dim / 32.0;
    let h = voxel_size.max(min_voxel);
    let origin = min - Vec3::splat(h * 2.0);
    let nx = ((span.x / h).ceil() as usize + 5).clamp(6, 40);
    let ny = ((span.y / h).ceil() as usize + 5).clamp(6, 40);
    let nz = ((span.z / h).ceil() as usize + 5).clamp(6, 40);

    // Precompute triangle tuples + pseudo-normals for signed distance.
    let tri_count = tris.indices.len() / 3;
    let mut tri_data = Vec::with_capacity(tri_count);
    for t in 0..tri_count {
        let a = Vec3::from_array(tris.positions[tris.indices[t * 3] as usize]);
        let b = Vec3::from_array(tris.positions[tris.indices[t * 3 + 1] as usize]);
        let c = Vec3::from_array(tris.positions[tris.indices[t * 3 + 2] as usize]);
        let n = (b - a).cross(c - a).normalize_or_zero();
        tri_data.push((a, b, c, n));
    }

    let idx3 = |x: usize, y: usize, z: usize| -> usize { (z * ny + y) * nx + x };
    let mut sdf = vec![0.0_f32; nx * ny * nz];

    // Evaluate signed distance at each grid sample using closest triangle + ray parity along +X.
    for z in 0..nz {
        for y in 0..ny {
            for x in 0..nx {
                let p = origin + Vec3::new(x as f32 * h, y as f32 * h, z as f32 * h);
                let mut best_d2 = f32::INFINITY;
                let mut inside_crossings = 0u32;
                for &(a, b, c, _) in &tri_data {
                    let (d2, _) = point_triangle_dist_sq(p, a, b, c);
                    if d2 < best_d2 {
                        best_d2 = d2;
                    }
                    // +X ray-triangle intersection (Möller–Trumbore) for robust inside/outside sign.
                    let e1 = b - a;
                    let e2 = c - a;
                    let dir = Vec3::X;
                    let hvec = dir.cross(e2);
                    let det = e1.dot(hvec);
                    if det.abs() > 1e-7 {
                        let inv_det = 1.0 / det;
                        let s = p - a;
                        let u = inv_det * s.dot(hvec);
                        if (0.0..=1.0).contains(&u) {
                            let q = s.cross(e1);
                            let v = inv_det * dir.dot(q);
                            if v >= 0.0 && u + v <= 1.0 {
                                let t_ray = inv_det * e2.dot(q);
                                if t_ray > 1e-6 {
                                    inside_crossings += 1;
                                }
                            }
                        }
                    }
                }
                let sign = if inside_crossings % 2 == 1 { -1.0 } else { 1.0 };
                sdf[idx3(x, y, z)] = sign * best_d2.sqrt();
            }
        }
    }

    // Surface Nets step 1: emit one vertex per sign-changing cell.
    let cx_n = nx - 1;
    let cy_n = ny - 1;
    let cz_n = nz - 1;
    let cell_idx = |x: usize, y: usize, z: usize| -> usize { (z * cy_n + y) * cx_n + x };
    let mut cell_vert: Vec<Option<usize>> = vec![None; cx_n * cy_n * cz_n];
    let mut out_positions: Vec<[f32; 3]> = Vec::new();

    for z in 0..cz_n {
        for y in 0..cy_n {
            for x in 0..cx_n {
                let mut vals = [0.0_f32; 8];
                let mut mask = 0u8;
                for (ci, &(dx, dy, dz)) in CORNERS.iter().enumerate() {
                    let v = sdf[idx3(x + dx, y + dy, z + dz)];
                    vals[ci] = v;
                    if v < 0.0 {
                        mask |= 1 << ci;
                    }
                }
                if mask == 0 || mask == 0xFF {
                    continue;
                }
                let mut sum = Vec3::ZERO;
                let mut count = 0u32;
                for &(e0, e1) in &CUBE_EDGES {
                    let v0 = vals[e0];
                    let v1 = vals[e1];
                    if (v0 < 0.0) != (v1 < 0.0) {
                        let t = (v0 / (v0 - v1)).clamp(0.0, 1.0);
                        let c0 = CORNERS[e0];
                        let c1 = CORNERS[e1];
                        let p0 = origin
                            + Vec3::new(
                                (x + c0.0) as f32 * h,
                                (y + c0.1) as f32 * h,
                                (z + c0.2) as f32 * h,
                            );
                        let p1 = origin
                            + Vec3::new(
                                (x + c1.0) as f32 * h,
                                (y + c1.1) as f32 * h,
                                (z + c1.2) as f32 * h,
                            );
                        sum += p0.lerp(p1, t);
                        count += 1;
                    }
                }
                if count > 0 {
                    let vi = out_positions.len();
                    out_positions.push((sum / count as f32).to_array());
                    cell_vert[cell_idx(x, y, z)] = Some(vi);
                }
            }
        }
    }

    // Surface Nets step 2: emit one quad per interior sign-changing grid edge.
    let mut out_faces: Vec<Vec<usize>> = Vec::new();
    for z in 1..cz_n {
        for y in 1..cy_n {
            for x in 1..cx_n {
                let s0 = sdf[idx3(x, y, z)] < 0.0;
                // X-aligned edge (x,y,z) -> (x+1,y,z)
                if x + 1 < nx {
                    let sx = sdf[idx3(x + 1, y, z)] < 0.0;
                    if s0 != sx {
                        if let (Some(a), Some(b), Some(c), Some(d)) = (
                            cell_vert[cell_idx(x, y - 1, z - 1)],
                            cell_vert[cell_idx(x, y, z - 1)],
                            cell_vert[cell_idx(x, y, z)],
                            cell_vert[cell_idx(x, y - 1, z)],
                        ) {
                            if s0 {
                                out_faces.push(vec![a, b, c, d]);
                            } else {
                                out_faces.push(vec![d, c, b, a]);
                            }
                        }
                    }
                }
                // Y-aligned edge (x,y,z) -> (x,y+1,z)
                if y + 1 < ny {
                    let sy = sdf[idx3(x, y + 1, z)] < 0.0;
                    if s0 != sy {
                        if let (Some(a), Some(b), Some(c), Some(d)) = (
                            cell_vert[cell_idx(x - 1, y, z - 1)],
                            cell_vert[cell_idx(x - 1, y, z)],
                            cell_vert[cell_idx(x, y, z)],
                            cell_vert[cell_idx(x, y, z - 1)],
                        ) {
                            if s0 {
                                out_faces.push(vec![a, b, c, d]);
                            } else {
                                out_faces.push(vec![d, c, b, a]);
                            }
                        }
                    }
                }
                // Z-aligned edge (x,y,z) -> (x,y,z+1)
                if z + 1 < nz {
                    let sz = sdf[idx3(x, y, z + 1)] < 0.0;
                    if s0 != sz {
                        if let (Some(a), Some(b), Some(c), Some(d)) = (
                            cell_vert[cell_idx(x - 1, y - 1, z)],
                            cell_vert[cell_idx(x, y - 1, z)],
                            cell_vert[cell_idx(x, y, z)],
                            cell_vert[cell_idx(x - 1, y, z)],
                        ) {
                            if s0 {
                                out_faces.push(vec![a, b, c, d]);
                            } else {
                                out_faces.push(vec![d, c, b, a]);
                            }
                        }
                    }
                }
            }
        }
    }

    if out_positions.is_empty() || out_faces.is_empty() {
        return Err("voxel remesh produced no surface (mesh may be open or degenerate)".into());
    }

    let remeshed = BMesh::from_polygons(&out_positions, &out_faces);
    let report = RemeshReport {
        resolution: [nx as u32, ny as u32, nz as u32],
        voxel_size: h,
        vertices: remeshed.vertices.len(),
        faces: remeshed.faces.len(),
    };
    Ok((remeshed, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sculpt_brushes_displace_vertices_and_respect_symmetry() {
        let mut sphere = BMesh::sphere(1.0, 10, 16);
        let before = sphere.vertices.clone();

        let rep = apply_stroke(
            &mut sphere,
            &SculptStroke {
                brush: SculptBrush::Clay,
                center: [0.8, 0.2, 0.0],
                delta: [0.0; 3],
                radius: 0.6,
                strength: 0.8,
                symmetry: SymmetryAxis {
                    x: true,
                    y: false,
                    z: false,
                },
            },
        );
        assert!(rep.affected_vertices > 0);
        assert!(rep.max_displacement > 0.01);

        // Verify both +X and -X sides moved.
        let pos_x_moved = sphere.vertices.iter().zip(&before).any(|(a, b)| {
            b.position[0] > 0.5
                && Vec3::from_array(a.position).distance(Vec3::from_array(b.position)) > 1e-4
        });
        let neg_x_moved = sphere.vertices.iter().zip(&before).any(|(a, b)| {
            b.position[0] < -0.5
                && Vec3::from_array(a.position).distance(Vec3::from_array(b.position)) > 1e-4
        });
        assert!(pos_x_moved && neg_x_moved);

        // Exercise remaining brushes.
        for brush in [
            SculptBrush::Flatten,
            SculptBrush::Pinch,
            SculptBrush::Grab,
            SculptBrush::Smooth,
            SculptBrush::Crease,
        ] {
            let r = apply_stroke(
                &mut sphere,
                &SculptStroke {
                    brush,
                    center: [0.0, 1.0, 0.0],
                    delta: [0.0, 0.15, 0.0],
                    radius: 0.7,
                    strength: 0.5,
                    symmetry: SymmetryAxis::default(),
                },
            );
            assert!(r.affected_vertices > 0, "brush {brush:?} had no effect");
        }
    }

    #[test]
    fn dyntopo_subdivides_local_region_without_cracks() {
        let mut cube = BMesh::cube(2.0);
        let rep = subdivide_region(&mut cube, [0.0, 1.0, 0.0], 1.6, 0.5);
        assert!(rep.split_faces >= 1);
        assert!(rep.added_vertices >= 5);
        assert!(cube.faces.len() > 6);
        assert!(cube.half_edges.iter().all(|he| he.twin.is_some()));
    }

    #[test]
    fn voxel_remesh_reconstructs_closed_quad_surface() {
        let sphere = BMesh::sphere(1.0, 8, 12);
        let (remeshed, rep) = voxel_remesh(&sphere, 0.35).unwrap();
        assert!(rep.vertices >= 24);
        assert!(rep.faces >= 24);
        let (min, max) = remeshed.bounds();
        assert!(max.x > 0.7 && min.x < -0.7);
        assert!(max.y > 0.7 && min.y < -0.7);
    }
}
