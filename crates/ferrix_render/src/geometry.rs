//! CPU meshlet cooking. Keep the source vertex buffer alongside the cooked mesh.
use meshopt::{SimplifyOptions, VertexDataAdapter};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

pub const MAX_VERTICES: usize = 64;
pub const MAX_TRIANGLES: usize = 124;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CookError {
    #[error("expected a nonempty triangle list")]
    InvalidTriangles,
    #[error("vertex or index buffer exceeds 32-bit addressing")]
    TooLarge,
    #[error("invalid position at vertex {0}")]
    InvalidPosition(usize),
    #[error("vertex index {0} is out of bounds")]
    InvalidIndex(u32),
}

/// Ranges index the two packed streams in the owning mesh.
#[derive(Debug, PartialEq)]
pub struct Meshlet {
    pub vertices: Range<usize>,
    pub triangles: Range<usize>,
    pub center: [f32; 3],
    pub radius: f32,
    /// Transition that created this meshlet, absent for original geometry.
    pub producer: Option<usize>,
    /// Transition replacing this meshlet, absent for roots.
    pub consumer: Option<usize>,
}

/// All fine meshlets switch to the coarse set together. Coarse meshlets
/// can subsequently participate in different transitions, forming a DAG.
#[derive(Debug, PartialEq)]
pub struct Transition {
    pub fine: Vec<usize>,
    pub coarse: Range<usize>,
    /// Accumulated meshoptimizer error estimate in object units.
    pub error: f32,
}

#[derive(Debug, Default, PartialEq)]
pub struct CookedMesh {
    pub meshlets: Vec<Meshlet>,
    pub vertices: Vec<u32>,
    /// Each byte indexes the owning meshlet's slice of `vertices`.
    pub triangles: Vec<[u8; 3]>,
    pub transitions: Vec<Transition>,
}

impl CookedMesh {
    /// Allocation-free reference cut. Zero always selects the original triangles.
    pub fn select(&self, tolerance: f32) -> impl Iterator<Item = usize> + '_ {
        let tolerance = tolerance.max(0.0);
        self.meshlets.iter().enumerate().filter_map(move |(id, m)| {
            let active = |i: usize| tolerance > 0.0 && self.transitions[i].error <= tolerance;
            (!m.consumer.is_some_and(active) && m.producer.is_none_or(active)).then_some(id)
        })
    }

    pub(crate) fn indices(&self, id: usize) -> impl Iterator<Item = u32> + '_ {
        let m = &self.meshlets[id];
        let vertices = &self.vertices[m.vertices.clone()];
        self.triangles[m.triangles.clone()]
            .iter()
            .flatten()
            .map(|&i| vertices[i as usize])
    }

    fn append(
        &mut self,
        data: &VertexDataAdapter<'_>,
        indices: &[u32],
        remap: Option<&[u32]>,
    ) -> Range<usize> {
        let start = self.meshlets.len();
        let clusters = meshopt::build_meshlets(indices, data, MAX_VERTICES, MAX_TRIANGLES, 0.0);
        for cluster in clusters.iter() {
            let bounds = meshopt::compute_meshlet_bounds(cluster, data);
            let v = self.vertices.len();
            let t = self.triangles.len();
            self.vertices.extend(
                cluster
                    .vertices
                    .iter()
                    .map(|&i| remap.map_or(i, |map| map[i as usize])),
            );
            self.triangles.extend(
                cluster
                    .triangles
                    .chunks_exact(3)
                    .map(|tri| [tri[0], tri[1], tri[2]]),
            );
            self.meshlets.push(Meshlet {
                vertices: v..self.vertices.len(),
                triangles: t..self.triangles.len(),
                center: bounds.center,
                radius: bounds.radius,
                producer: remap.map(|_| self.transitions.len()),
                consumer: None,
            });
        }
        start..self.meshlets.len()
    }

    // Weight adjacency by shared edges. Sorted rows give stable partition input.
    fn groups(&self, level: Range<usize>) -> Vec<Vec<usize>> {
        let count = level.len().div_ceil(4);
        if count == 1 {
            return vec![level.collect()];
        }
        let mut owners = HashMap::new();
        let mut rows = vec![BTreeMap::<usize, i64>::new(); level.len()];
        for (local, id) in level.clone().enumerate() {
            let meshlet = &self.meshlets[id];
            let vertices = &self.vertices[meshlet.vertices.clone()];
            for tri in &self.triangles[meshlet.triangles.clone()] {
                let [a, b, c] = tri.map(|i| vertices[i as usize]);
                for (x, y) in [(a, b), (b, c), (c, a)] {
                    let other = *owners.entry((x.min(y), x.max(y))).or_insert(local);
                    if other != local {
                        *rows[local].entry(other).or_default() += 1;
                        *rows[other].entry(local).or_default() += 1;
                    }
                }
            }
        }
        let mut offsets = vec![0];
        let mut neighbors = Vec::new();
        let mut weights = Vec::new();
        for row in rows {
            for (id, weight) in row {
                neighbors.push(id);
                weights.push(weight);
            }
            offsets.push(neighbors.len());
        }
        let graph = metis_rs::Graph::new(level.len(), offsets, neighbors).with_adjwgt(weights);
        let (_, parts) = metis_rs::partition(&graph, count);
        let mut groups = vec![Vec::new(); count];
        for (id, part) in level.zip(parts) {
            groups[part].push(id);
        }
        groups
    }

    fn reduce(&mut self, positions: &[[f32; 3]], fine: Vec<usize>) {
        // Compact before clustering so each group only needs local scratch space.
        let mut lookup = HashMap::new();
        let mut remap = Vec::new();
        let mut local = Vec::new();
        let mut indices = Vec::new();
        let mut inherited = 0.0_f32;
        for &id in &fine {
            if let Some(i) = self.meshlets[id].producer {
                inherited = inherited.max(self.transitions[i].error);
            }
            for index in self.indices(id) {
                indices.push(*lookup.entry(index).or_insert_with(|| {
                    let next = u32::try_from(local.len()).expect("validated vertex count");
                    local.push(positions[index as usize]);
                    remap.push(index);
                    next
                }));
            }
        }
        let data = adapter(&local);
        let mut error = 0.0;
        let reduced = meshopt::simplify(
            &indices,
            &data,
            indices.len() / 6 * 3,
            f32::MAX,
            SimplifyOptions::LockBorder | SimplifyOptions::ErrorAbsolute,
            Some(&mut error),
        );
        // Leave irreducible regions as roots. Require meaningful progress even
        // for meshes with many locked borders.
        if reduced.is_empty()
            || reduced.len() > indices.len() - indices.len().div_ceil(8)
            || !error.is_finite()
        {
            return;
        }
        let coarse = self.append(&data, &reduced, Some(&remap));
        for &id in &fine {
            self.meshlets[id].consumer = Some(self.transitions.len());
        }
        self.transitions.push(Transition {
            fine,
            coarse,
            error: inherited + error,
        });
    }
}

fn adapter(positions: &[[f32; 3]]) -> VertexDataAdapter<'_> {
    VertexDataAdapter::new(bytemuck::cast_slice(positions), size_of::<[f32; 3]>(), 0)
        .expect("packed float3 positions")
}

/// Cook one indexed triangle list per material, outside the frame loop.
///
/// # Errors
/// Rejects incomplete or empty lists, invalid indices, non-finite or extreme
/// coordinates (to keep squared distances finite), and oversized buffers.
pub fn cook(positions: &[[f32; 3]], indices: &[u32]) -> Result<CookedMesh, CookError> {
    let mut mesh = full_detail(positions, indices)?;
    let mut level = 0..mesh.meshlets.len();
    while level.len() > 1 {
        let start = mesh.meshlets.len();
        for group in mesh.groups(level) {
            if !group.is_empty() {
                mesh.reduce(positions, group);
            }
        }
        level = start..mesh.meshlets.len();
    }
    Ok(mesh)
}

// Animated previews use only the exact cut. Avoid building the simplification DAG.
pub(crate) fn full_detail(
    positions: &[[f32; 3]],
    indices: &[u32],
) -> Result<CookedMesh, CookError> {
    if indices.is_empty() || !indices.len().is_multiple_of(3) {
        return Err(CookError::InvalidTriangles);
    }
    if positions.len() > u32::MAX as usize || indices.len() > u32::MAX as usize {
        return Err(CookError::TooLarge);
    }
    if let Some(i) = positions
        .iter()
        .position(|p| p.iter().any(|x| !x.is_finite() || x.abs() > 1e15))
    {
        return Err(CookError::InvalidPosition(i));
    }
    if let Some(&i) = indices.iter().find(|&&i| i as usize >= positions.len()) {
        return Err(CookError::InvalidIndex(i));
    }
    let mut mesh = CookedMesh::default();
    mesh.append(&adapter(positions), indices, None);
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_input() {
        let points = [[0.; 3]; 3];
        for list in [&[][..], &[0, 1]] {
            assert_eq!(cook(&points, list), Err(CookError::InvalidTriangles));
        }
        assert_eq!(cook(&points, &[0, 1, 3]), Err(CookError::InvalidIndex(3)));
        assert_eq!(
            cook(&[[f32::NAN; 3]], &[0; 3]),
            Err(CookError::InvalidPosition(0))
        );
    }

    #[test]
    fn isolated_triangles_stay_at_full_detail() {
        let mut points = Vec::new();
        for i in 0..180_u16 {
            let x = 2.0 * f32::from(i);
            points.extend([[x, 0., 0.], [x + 1., 0., 0.], [x, 1., 0.]]);
        }
        let indices: Vec<_> = (0..540).collect();
        let mesh = cook(&points, &indices).unwrap();
        assert!(mesh.meshlets.len() > 4);
        assert_eq!(mesh.transitions, []);
        assert_eq!(mesh.select(f32::INFINITY).count(), mesh.meshlets.len());
    }

    fn grid() -> (Vec<[f32; 3]>, Vec<u32>) {
        let mut points = Vec::new();
        let mut indices = Vec::new();
        for y in 0..=40_u16 {
            for x in 0..=40_u16 {
                points.push([x.into(), y.into(), (f32::from(x * y) * 0.01).sin()]);
                let i = u32::from(y * 41 + x);
                if x < 40 && y < 40 {
                    indices.extend([i, i + 1, i + 41, i + 41, i + 1, i + 42]);
                }
            }
        }
        (points, indices)
    }

    fn triangles(list: &[u32]) -> Vec<[u32; 3]> {
        let mut result = Vec::new();
        for t in list.chunks_exact(3) {
            result.push(
                [t[0], t[1], t[2]]
                    .min([t[1], t[2], t[0]])
                    .min([t[2], t[0], t[1]]),
            );
        }
        result.sort_unstable();
        result
    }

    #[test]
    fn packed_meshlets_preserve_winding_and_coverage() {
        let (points, indices) = grid();
        let mesh = cook(&points, &indices).unwrap();
        assert_eq!(mesh, cook(&points, &indices).unwrap());
        for m in &mesh.meshlets {
            assert!((1..=MAX_VERTICES).contains(&m.vertices.len()));
            assert!((1..=MAX_TRIANGLES).contains(&m.triangles.len()));
            for &i in &mesh.vertices[m.vertices.clone()] {
                let delta = glam::Vec3::from(points[i as usize]) - glam::Vec3::from(m.center);
                assert!(delta.length() <= m.radius + 1e-4);
            }
        }
        let original: Vec<_> = mesh.select(0.).flat_map(|id| mesh.indices(id)).collect();
        assert_eq!(triangles(&original), triangles(&indices));
    }

    fn boundary(indices: &[u32]) -> BTreeMap<(u32, u32), usize> {
        let mut edges = BTreeMap::new();
        for t in indices.chunks_exact(3) {
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                *edges.entry((a.min(b), a.max(b))).or_default() += 1;
            }
        }
        edges.retain(|_, n| *n != 2);
        edges
    }

    #[test]
    fn transitions_are_acyclic_and_preserve_boundaries() {
        let (points, indices) = grid();
        let mesh = cook(&points, &indices).unwrap();
        assert!(mesh.transitions.iter().any(|t| {
            t.fine
                .iter()
                .any(|&id| mesh.meshlets[id].producer.is_some())
        }));
        for (i, t) in mesh.transitions.iter().enumerate() {
            for &id in &t.fine {
                assert!(id < t.coarse.start);
                assert_eq!(mesh.meshlets[id].consumer, Some(i));
                if let Some(prev) = mesh.meshlets[id].producer {
                    assert!(prev < i && mesh.transitions[prev].error <= t.error);
                }
            }
            for id in t.coarse.clone() {
                assert_eq!(mesh.meshlets[id].producer, Some(i));
            }
            let before: Vec<_> = t.fine.iter().flat_map(|&id| mesh.indices(id)).collect();
            let after: Vec<_> = t.coarse.clone().flat_map(|id| mesh.indices(id)).collect();
            assert!(after.len() < before.len());
            assert_eq!(boundary(&before), boundary(&after));
        }
        for tolerance in [mesh.transitions[0].error, f32::INFINITY] {
            let cut: Vec<_> = mesh
                .select(tolerance)
                .flat_map(|id| mesh.indices(id))
                .collect();
            assert!(cut.len() < indices.len());
            assert_eq!(boundary(&cut), boundary(&indices));
        }
    }
}
