//! M2.1 CPU meshlet cooking and DAG LOD selection for [`Heightfield`] terrain.
//!
//! Cooks terrain grids outside the frame loop using `ferrix_render::geometry::cook`,
//! enforcing the 64-vertex and 124-triangle meshlet limits and preserving acyclic
//! multi-level DAG LOD transitions.

use crate::Heightfield;
use ferrix_bmesh::TriangleMesh;
use ferrix_render::geometry::{self, CookError, CookedMesh, MAX_TRIANGLES, MAX_VERTICES};
use serde::{Deserialize, Serialize};

/// Summary metrics for a cooked terrain meshlet hierarchy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerrainMeshletStats {
    pub meshlet_count: usize,
    pub transition_count: usize,
    pub base_meshlets: usize,
    pub base_triangles: usize,
    pub max_vertices_per_meshlet: usize,
    pub max_triangles_per_meshlet: usize,
}

/// Cooked terrain geometry paired with its source vertex streams and meshlet DAG.
#[derive(Debug)]
pub struct CookedTerrain {
    pub mesh: CookedMesh,
    pub source: TriangleMesh,
}

impl CookedTerrain {
    /// Cook a [`Heightfield`] into a M2.1 meshlet DAG outside the frame loop.
    ///
    /// # Errors
    /// Returns [`CookError`] if the heightfield produces invalid positions or indices.
    pub fn cook(heightfield: &Heightfield) -> Result<Self, CookError> {
        let source = heightfield.to_indexed_triangles();
        let mesh = geometry::cook(&source.positions, &source.indices)?;
        Ok(Self { mesh, source })
    }

    /// Compute summary stats verifying the 64-vertex / 124-triangle meshlet invariants.
    #[must_use]
    pub fn stats(&self) -> TerrainMeshletStats {
        let base_meshlets = self
            .mesh
            .meshlets
            .iter()
            .filter(|m| m.producer.is_none())
            .count();
        let max_v = self
            .mesh
            .meshlets
            .iter()
            .map(|m| m.vertices.len())
            .max()
            .unwrap_or(0);
        let max_t = self
            .mesh
            .meshlets
            .iter()
            .map(|m| m.triangles.len())
            .max()
            .unwrap_or(0);
        debug_assert!(max_v <= MAX_VERTICES);
        debug_assert!(max_t <= MAX_TRIANGLES);
        TerrainMeshletStats {
            meshlet_count: self.mesh.meshlets.len(),
            transition_count: self.mesh.transitions.len(),
            base_meshlets,
            base_triangles: self.source.indices.len() / 3,
            max_vertices_per_meshlet: max_v,
            max_triangles_per_meshlet: max_t,
        }
    }

    /// Count active meshlets and triangles at a given DAG error `tolerance`.
    /// `tolerance == 0.0` always selects full-detail base triangles.
    #[must_use]
    pub fn cut_counts(&self, tolerance: f32) -> (usize, usize) {
        let mut meshlets = 0usize;
        let mut triangles = 0usize;
        for id in self.mesh.select(tolerance) {
            meshlets += 1;
            triangles += self.mesh.meshlets[id].triangles.len();
        }
        (meshlets, triangles)
    }

    /// Return the active meshlet indices for a camera at `distance` meters from the terrain.
    #[must_use]
    pub fn select_for_distance(&self, distance: f32, pixel_error_scale: f32) -> Vec<usize> {
        let tolerance = (distance.max(0.0) * pixel_error_scale.max(0.0)).max(0.0);
        self.mesh.select(tolerance).collect()
    }
}

impl Heightfield {
    /// Cook this heightfield into a M2.1 meshlet DAG (`ferrix_render::geometry::CookedMesh`).
    ///
    /// # Errors
    /// Returns [`CookError`] if cooking fails.
    pub fn cook_meshlets(&self) -> Result<CookedTerrain, CookError> {
        CookedTerrain::cook(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrushKind, Terrain, TerrainBrushOp, TerrainPreset};

    #[test]
    fn terrain_cooks_into_valid_meshlet_dag_with_lod_reduction() {
        let mut spec = Terrain {
            resolution: 33,
            size_x: 32.0,
            size_z: 32.0,
            max_height: 5.0,
            seed: 42,
            preset: TerrainPreset::Island,
            ..Terrain::default()
        };
        spec.edits.push(TerrainBrushOp {
            kind: BrushKind::Raise,
            center: [0.0, 0.0],
            radius: 6.0,
            strength: 2.5,
        });
        let hf = Heightfield::generate(&spec);
        let cooked = hf.cook_meshlets().unwrap();
        let stats = cooked.stats();

        assert!(stats.meshlet_count > stats.base_meshlets);
        assert!(stats.transition_count > 0);
        assert!(stats.max_vertices_per_meshlet <= MAX_VERTICES);
        assert!(stats.max_triangles_per_meshlet <= MAX_TRIANGLES);
        assert_eq!(stats.base_triangles, 32 * 32 * 2);

        // Full detail (tolerance = 0.0) covers every original triangle.
        let (base_m, base_t) = cooked.cut_counts(0.0);
        assert_eq!(base_m, stats.base_meshlets);
        assert_eq!(base_t, stats.base_triangles);

        // Coarse tolerance reduces active triangle count cleanly via DAG transitions.
        let (_, coarse_t) = cooked.cut_counts(1.0);
        assert!(
            coarse_t < base_t,
            "expected coarse LOD ({coarse_t}) < base ({base_t})"
        );
    }
}
