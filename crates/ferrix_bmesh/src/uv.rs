//! Automatic seam detection and conformal/box-projected UV unwrapping.

use crate::BMesh;
use glam::Vec3;

/// Summary of an automated UV unwrap pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvReport {
    pub seam_edges: usize,
    pub unwrapped_vertices: usize,
}

/// Detect sharp dihedral seams above `seam_angle_deg` and assign normalized
/// `[0, 1]^2` UV coordinates to every vertex in `mesh`.
pub fn unwrap_conformal(mesh: &mut BMesh, seam_angle_deg: f32) -> UvReport {
    let cos_threshold = seam_angle_deg.to_radians().cos();
    let mut seam_edges = 0usize;
    let face_normals: Vec<Vec3> = (0..mesh.faces.len())
        .map(|fi| mesh.face_normal(fi))
        .collect();

    for i in 0..mesh.half_edges.len() {
        let f0 = mesh.half_edges[i].face;
        let is_seam = match mesh.half_edges[i].twin {
            Some(tw) => {
                let f1 = mesh.half_edges[tw].face;
                face_normals[f0].dot(face_normals[f1]) < cos_threshold
            }
            None => true,
        };
        mesh.half_edges[i].seam = is_seam;
        if is_seam {
            seam_edges += 1;
        }
    }

    let (min, max) = mesh.bounds();
    let span = (max - min).max(Vec3::splat(1e-4));

    for v in &mut mesh.vertices {
        let p = (Vec3::from_array(v.position) - min) / span;
        let n = Vec3::from_array(v.normal).abs();
        let (u, w) = if n.y >= n.x && n.y >= n.z {
            (p.x, p.z)
        } else if n.x >= n.z {
            (p.z, p.y)
        } else {
            (p.x, p.y)
        };
        v.uv = [u.clamp(0.0, 1.0), w.clamp(0.0, 1.0)];
    }

    UvReport {
        seam_edges,
        unwrapped_vertices: mesh.vertices.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_unwrap_marks_seams_and_normalizes_uvs() {
        let mut cube = BMesh::cube(2.0);
        let report = unwrap_conformal(&mut cube, 45.0);
        assert_eq!(report.unwrapped_vertices, 8);
        assert!(report.seam_edges > 0);
        assert!(cube.uvs_normalized());
    }
}
