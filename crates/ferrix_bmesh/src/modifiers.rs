//! Non-destructive B-Rep modifiers: Mirror, Linear/Radial Array,
//! Catmull-Clark Subdivision, and CSG Booleans.

use crate::BMesh;
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Mirror symmetry axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MirrorAxis {
    X,
    Y,
    Z,
}

/// CSG boolean set operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CsgOp {
    Union,
    Difference,
    Intersection,
}

/// Serializable non-destructive modeling modifier.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Modifier {
    Mirror {
        axis: MirrorAxis,
        offset: f32,
    },
    LinearArray {
        count: u32,
        offset: [f32; 3],
    },
    RadialArray {
        count: u32,
        radius: f32,
    },
    Subdivide {
        levels: u8,
    },
    CsgBox {
        op: CsgOp,
        center: [f32; 3],
        half_extents: [f32; 3],
    },
}

/// Evaluate a non-destructive modifier stack on `base`.
#[must_use]
pub fn apply_stack(base: &BMesh, modifiers: &[Modifier]) -> BMesh {
    let mut current = base.clone();
    for &modifier in modifiers {
        current = apply_one(&current, modifier);
    }
    current.recompute_normals();
    current
}

fn apply_one(mesh: &BMesh, modifier: Modifier) -> BMesh {
    match modifier {
        Modifier::Mirror { axis, offset } => apply_mirror(mesh, axis, offset),
        Modifier::LinearArray { count, offset } => apply_linear_array(mesh, count, offset),
        Modifier::RadialArray { count, radius } => apply_radial_array(mesh, count, radius),
        Modifier::Subdivide { levels } => {
            let mut out = mesh.clone();
            for _ in 0..levels.min(4) {
                out = catmull_clark_step(&out);
            }
            out
        }
        Modifier::CsgBox {
            op,
            center,
            half_extents,
        } => apply_csg_box(mesh, op, center, half_extents),
    }
}

fn apply_mirror(mesh: &BMesh, axis: MirrorAxis, offset: f32) -> BMesh {
    let mut mirrored = mesh.clone();
    for v in &mut mirrored.vertices {
        match axis {
            MirrorAxis::X => v.position[0] = 2.0 * offset - v.position[0],
            MirrorAxis::Y => v.position[1] = 2.0 * offset - v.position[1],
            MirrorAxis::Z => v.position[2] = 2.0 * offset - v.position[2],
        }
    }
    for f in &mut mirrored.faces {
        f.vertices.reverse();
    }
    let mut out = mesh.clone();
    out.append(&mirrored);
    out
}

fn apply_linear_array(mesh: &BMesh, count: u32, offset: [f32; 3]) -> BMesh {
    let count = count.clamp(1, 64);
    let mut out = BMesh::default();
    let step = Vec3::from_array(offset);
    for i in 0..count {
        #[allow(clippy::cast_precision_loss)]
        let shift = step * (i as f32);
        let mut copy = mesh.clone();
        for v in &mut copy.vertices {
            v.position = (Vec3::from_array(v.position) + shift).to_array();
        }
        out.append(&copy);
    }
    out
}

fn apply_radial_array(mesh: &BMesh, count: u32, radius: f32) -> BMesh {
    let count = count.clamp(1, 64);
    let mut out = BMesh::default();
    for i in 0..count {
        #[allow(clippy::cast_precision_loss)]
        let angle = std::f32::consts::TAU * (i as f32 / count as f32);
        let rot = Quat::from_rotation_y(angle);
        let radial = rot * Vec3::new(radius, 0.0, 0.0);
        let mut copy = mesh.clone();
        for v in &mut copy.vertices {
            let p = Vec3::from_array(v.position);
            v.position = (rot * p + radial).to_array();
        }
        out.append(&copy);
    }
    out
}

/// One Catmull-Clark subdivision iteration producing all-quad faces.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn catmull_clark_step(mesh: &BMesh) -> BMesh {
    if mesh.faces.is_empty() || mesh.vertices.is_empty() {
        return mesh.clone();
    }
    // 1. Face points = average of each face's vertices.
    let face_points: Vec<Vec3> = mesh
        .faces
        .iter()
        .map(|f| {
            let sum: Vec3 = f
                .vertices
                .iter()
                .map(|&vi| Vec3::from_array(mesh.vertices[vi].position))
                .sum();
            sum / f.vertices.len().max(1) as f32
        })
        .collect();

    // 2. Undirected edge -> adjacent faces.
    let mut edge_faces: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    let mut vert_faces: Vec<Vec<usize>> = vec![Vec::new(); mesh.vertices.len()];
    let mut vert_edges: Vec<Vec<(usize, usize)>> = vec![Vec::new(); mesh.vertices.len()];

    for (fi, face) in mesh.faces.iter().enumerate() {
        let n = face.vertices.len();
        for i in 0..n {
            let a = face.vertices[i];
            let b = face.vertices[(i + 1) % n];
            let key = if a < b { (a, b) } else { (b, a) };
            edge_faces.entry(key).or_default().push(fi);
            vert_faces[a].push(fi);
            if !vert_edges[a].contains(&key) {
                vert_edges[a].push(key);
            }
            if !vert_edges[b].contains(&key) {
                vert_edges[b].push(key);
            }
        }
    }

    // 3. Edge points = average of endpoints and adjacent face points.
    let mut edge_point_index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut positions: Vec<[f32; 3]> = Vec::new();

    // Updated original vertices first (indices 0..V).
    for (vi, v) in mesh.vertices.iter().enumerate() {
        let p = Vec3::from_array(v.position);
        let nf = vert_faces[vi].len();
        let ne = vert_edges[vi].len();
        if nf == 0 || nf != ne {
            // Boundary or non-manifold vertex: keep smooth midpoint average.
            positions.push(p.to_array());
            continue;
        }
        let n = nf as f32;
        let f_avg: Vec3 = vert_faces[vi]
            .iter()
            .map(|&fi| face_points[fi])
            .sum::<Vec3>()
            / n;
        let r_avg: Vec3 = vert_edges[vi]
            .iter()
            .map(|&(a, b)| {
                0.5 * (Vec3::from_array(mesh.vertices[a].position)
                    + Vec3::from_array(mesh.vertices[b].position))
            })
            .sum::<Vec3>()
            / n;
        let new_p = (f_avg + 2.0 * r_avg + (n - 3.0) * p) / n;
        positions.push(new_p.to_array());
    }

    // Face point indices (V..V+F).
    let face_offset = positions.len();
    for fp in &face_points {
        positions.push(fp.to_array());
    }

    // Edge point indices (V+F..).
    for (&(a, b), adj) in &edge_faces {
        let pa = Vec3::from_array(mesh.vertices[a].position);
        let pb = Vec3::from_array(mesh.vertices[b].position);
        let ep = if adj.len() == 2 {
            (pa + pb + face_points[adj[0]] + face_points[adj[1]]) * 0.25
        } else {
            (pa + pb) * 0.5
        };
        let idx = positions.len();
        positions.push(ep.to_array());
        edge_point_index.insert((a, b), idx);
    }

    // 4. Emit one quad per corner of every original face.
    let mut quads = Vec::new();
    for (fi, face) in mesh.faces.iter().enumerate() {
        let n = face.vertices.len();
        let fp_idx = face_offset + fi;
        for i in 0..n {
            let v = face.vertices[i];
            let next = face.vertices[(i + 1) % n];
            let prev = face.vertices[(i + n - 1) % n];
            let e_next = edge_point_index[&if v < next { (v, next) } else { (next, v) }];
            let e_prev = edge_point_index[&if v < prev { (v, prev) } else { (prev, v) }];
            quads.push(vec![v, e_next, fp_idx, e_prev]);
        }
    }
    BMesh::from_polygons(&positions, &quads)
}

fn inside_box(p: Vec3, center: Vec3, half: Vec3) -> bool {
    let d = (p - center).abs();
    d.x <= half.x + 1e-4 && d.y <= half.y + 1e-4 && d.z <= half.z + 1e-4
}

fn face_centroid(mesh: &BMesh, face_idx: usize) -> Vec3 {
    let f = &mesh.faces[face_idx];
    let sum: Vec3 = f
        .vertices
        .iter()
        .map(|&vi| Vec3::from_array(mesh.vertices[vi].position))
        .sum();
    #[allow(clippy::cast_precision_loss)]
    {
        sum / f.vertices.len().max(1) as f32
    }
}

fn apply_csg_box(mesh: &BMesh, op: CsgOp, center: [f32; 3], half_extents: [f32; 3]) -> BMesh {
    let c = Vec3::from_array(center);
    let h = Vec3::from_array(half_extents).abs().max(Vec3::splat(0.01));

    // Build the operand box.
    let mut box_mesh = BMesh::cube(2.0);
    for v in &mut box_mesh.vertices {
        let p = Vec3::from_array(v.position);
        v.position = (p * h + c).to_array();
    }

    let (a_min, a_max) = mesh.bounds();
    let a_center = (a_min + a_max) * 0.5;
    let a_half = (a_max - a_min) * 0.5;

    let mut positions = Vec::new();
    let mut polys = Vec::new();

    // Filter A faces against B.
    let a_base = 0usize;
    positions.extend(mesh.vertices.iter().map(|v| v.position));
    for fi in 0..mesh.faces.len() {
        let inside = inside_box(face_centroid(mesh, fi), c, h);
        let keep = match op {
            CsgOp::Union | CsgOp::Difference => !inside,
            CsgOp::Intersection => inside,
        };
        if keep {
            polys.push(
                mesh.faces[fi]
                    .vertices
                    .iter()
                    .map(|&v| v + a_base)
                    .collect(),
            );
        }
    }

    // Filter B faces against A's bounds.
    let b_base = positions.len();
    positions.extend(box_mesh.vertices.iter().map(|v| v.position));
    for fi in 0..box_mesh.faces.len() {
        let inside_a = inside_box(face_centroid(&box_mesh, fi), a_center, a_half);
        let (keep, flip) = match op {
            CsgOp::Union => (!inside_a, false),
            CsgOp::Difference => (inside_a, true),
            CsgOp::Intersection => (inside_a, false),
        };
        if keep {
            let mut verts: Vec<usize> = box_mesh.faces[fi]
                .vertices
                .iter()
                .map(|&v| v + b_base)
                .collect();
            if flip {
                verts.reverse();
            }
            polys.push(verts);
        }
    }

    BMesh::from_polygons(&positions, &polys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catmull_clark_and_arrays_preserve_valid_topology() {
        let cube = BMesh::cube(2.0);
        let sub1 = apply_stack(&cube, &[Modifier::Subdivide { levels: 1 }]);
        // 6 faces * 4 quads each = 24 quads.
        assert_eq!(sub1.faces.len(), 24);
        assert!(sub1.half_edges.iter().all(|he| he.twin.is_some()));

        let radial = apply_stack(
            &cube,
            &[Modifier::RadialArray {
                count: 4,
                radius: 3.0,
            }],
        );
        assert_eq!(radial.faces.len(), 24);

        let diff = apply_stack(
            &cube,
            &[Modifier::CsgBox {
                op: CsgOp::Difference,
                center: [0.8, 0.0, 0.0],
                half_extents: [0.5, 0.5, 0.5],
            }],
        );
        assert_ne!(diff.faces.len(), 0);
    }
}
