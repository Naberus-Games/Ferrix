//! Spatial interest management (`InterestGrid`) for per-client relevance culling and
//! priority-ordered bandwidth budgeting.

use crate::codec::{EntityState, WorldSnapshot};
use crate::component::{ClientId, Replicated};
use crate::error::NetError;
use ferrix_core::prelude::{SceneId, Vec3};
use std::collections::HashMap;

/// Per-client observer position, relevance radius, and optional entity cap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientInterest {
    pub client_id: ClientId,
    /// Observer world position used to measure entity distance.
    pub focus: Vec3,
    /// Default relevance radius in world units (entities beyond this are culled unless
    /// `always_relevant` or a larger per-entity `relevance_radius` applies).
    pub radius: f32,
    /// Optional cap on simultaneous replicated entities for this client.
    pub max_entities: Option<usize>,
}

impl ClientInterest {
    /// Create a new client interest volume.
    #[must_use]
    pub const fn new(client_id: ClientId, focus: Vec3, radius: f32) -> Self {
        Self {
            client_id,
            focus,
            radius,
            max_entities: None,
        }
    }

    /// Set a maximum entity budget cap for this client.
    #[must_use]
    pub const fn with_max_entities(mut self, max_entities: usize) -> Self {
        self.max_entities = Some(max_entities);
        self
    }

    /// Validate that focus coordinates are finite and radius is finite and non-negative.
    ///
    /// # Errors
    /// Returns [`NetError::InvalidConfig`] if focus or radius is invalid.
    pub fn validate(&self) -> Result<(), NetError> {
        if !self.focus.is_finite() {
            return Err(NetError::InvalidConfig("interest focus must be finite"));
        }
        if !self.radius.is_finite() || self.radius < 0.0 {
            return Err(NetError::InvalidConfig(
                "interest radius must be finite and >= 0",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct GridEntry {
    id: SceneId,
    position: Vec3,
    replicated: Replicated,
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    id: SceneId,
    always_relevant: bool,
    priority: u8,
    dist_sq: f32,
}

/// Uniform 3D spatial hash grid for deterministic per-client relevance culling.
///
/// Reuses internal cell vectors across [`InterestGrid::clear`] calls to avoid per-tick
/// heap churn in steady-state server ticks.
#[derive(Clone, Debug)]
pub struct InterestGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: HashMap<(i32, i32, i32), Vec<GridEntry>>,
    always_relevant: Vec<GridEntry>,
    custom_radius: Vec<GridEntry>,
}

impl Default for InterestGrid {
    fn default() -> Self {
        Self::new(16.0)
    }
}

impl InterestGrid {
    /// Construct an empty grid with the given cell size in world units (clamped to `>= 0.25`).
    #[must_use]
    pub fn new(cell_size: f32) -> Self {
        let cell_size = if cell_size.is_finite() && cell_size >= 0.25 {
            cell_size
        } else {
            16.0
        };
        Self {
            cell_size,
            inv_cell_size: 1.0 / cell_size,
            cells: HashMap::new(),
            always_relevant: Vec::new(),
            custom_radius: Vec::new(),
        }
    }

    /// Return the configured spatial cell size in world units.
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Clear all entities while preserving bucket allocations for the next tick.
    pub fn clear(&mut self) {
        self.always_relevant.clear();
        self.custom_radius.clear();
        for bucket in self.cells.values_mut() {
            bucket.clear();
        }
    }

    /// Insert a replicated entity into the spatial grid. Non-finite positions are ignored.
    pub fn insert(&mut self, id: SceneId, position: Vec3, replicated: Replicated) {
        if !position.is_finite() {
            return;
        }
        let entry = GridEntry {
            id,
            position,
            replicated,
        };
        if replicated.always_relevant {
            self.always_relevant.push(entry);
        } else if replicated.relevance_radius.is_some() {
            self.custom_radius.push(entry);
        } else {
            let key = self.cell_coords(position);
            self.cells.entry(key).or_default().push(entry);
        }
    }

    /// Clear and repopulate the grid from a [`WorldSnapshot`].
    pub fn rebuild_from_snapshot(&mut self, snapshot: &WorldSnapshot) {
        self.clear();
        for (&id, entity) in &snapshot.entities {
            self.insert(id, entity.transform.translation, entity.replicated);
        }
    }

    /// Query all relevant [`SceneId`]s for `interest` into `out` (cleared first), sorted in
    /// ascending deterministic [`SceneId`] order.
    pub fn query_relevant(&self, interest: &ClientInterest, out: &mut Vec<SceneId>) {
        out.clear();
        if !interest.focus.is_finite() || !interest.radius.is_finite() || interest.radius < 0.0 {
            return;
        }

        let mut candidates = Vec::new();
        let default_r_sq = interest.radius * interest.radius;

        for entry in &self.always_relevant {
            let dist_sq = entry.position.distance_squared(interest.focus);
            candidates.push(Candidate {
                id: entry.id,
                always_relevant: true,
                priority: entry.replicated.priority,
                dist_sq,
            });
        }

        for entry in &self.custom_radius {
            let radius = entry.replicated.relevance_radius.unwrap_or(interest.radius);
            if !radius.is_finite() || radius < 0.0 {
                continue;
            }
            let dist_sq = entry.position.distance_squared(interest.focus);
            if dist_sq <= radius * radius {
                candidates.push(Candidate {
                    id: entry.id,
                    always_relevant: false,
                    priority: entry.replicated.priority,
                    dist_sq,
                });
            }
        }

        let min_cell = self.cell_coords(interest.focus - Vec3::splat(interest.radius));
        let max_cell = self.cell_coords(interest.focus + Vec3::splat(interest.radius));

        // If the query box is small relative to occupied buckets, iterate grid cells;
        // otherwise iterate occupied buckets directly to avoid huge empty scans.
        let cell_span_x = i64::from(max_cell.0) - i64::from(min_cell.0) + 1;
        let cell_span_y = i64::from(max_cell.1) - i64::from(min_cell.1) + 1;
        let cell_span_z = i64::from(max_cell.2) - i64::from(min_cell.2) + 1;
        let box_cells = cell_span_x
            .saturating_mul(cell_span_y)
            .saturating_mul(cell_span_z);

        if usize::try_from(box_cells).is_ok_and(|n| n <= self.cells.len()) {
            for cx in min_cell.0..=max_cell.0 {
                for cy in min_cell.1..=max_cell.1 {
                    for cz in min_cell.2..=max_cell.2 {
                        if let Some(bucket) = self.cells.get(&(cx, cy, cz)) {
                            push_matching(bucket, interest.focus, default_r_sq, &mut candidates);
                        }
                    }
                }
            }
        } else {
            for (&(cx, cy, cz), bucket) in &self.cells {
                if bucket.is_empty()
                    || cx < min_cell.0
                    || cx > max_cell.0
                    || cy < min_cell.1
                    || cy > max_cell.1
                    || cz < min_cell.2
                    || cz > max_cell.2
                {
                    continue;
                }
                push_matching(bucket, interest.focus, default_r_sq, &mut candidates);
            }
        }

        if let Some(limit) = interest.max_entities {
            if candidates.len() > limit {
                candidates.sort_by(|a, b| {
                    b.always_relevant
                        .cmp(&a.always_relevant)
                        .then_with(|| b.priority.cmp(&a.priority))
                        .then_with(|| a.dist_sq.total_cmp(&b.dist_sq))
                        .then_with(|| a.id.cmp(&b.id))
                });
                candidates.truncate(limit);
            }
        }

        out.extend(candidates.into_iter().map(|c| c.id));
        out.sort_unstable();
        out.dedup();
    }

    /// Build a client-scoped [`WorldSnapshot`] containing only entities relevant to `interest`.
    #[must_use]
    pub fn filter_snapshot(
        &self,
        snapshot: &WorldSnapshot,
        interest: &ClientInterest,
    ) -> WorldSnapshot {
        let mut ids = Vec::new();
        self.query_relevant(interest, &mut ids);
        let mut filtered = WorldSnapshot::new(snapshot.tick);
        for id in ids {
            if let Some(entity) = snapshot.entities.get(&id) {
                let cloned: EntityState = entity.clone();
                filtered.entities.insert(id, cloned);
            }
        }
        filtered
    }

    #[allow(clippy::cast_possible_truncation)]
    fn cell_coords(&self, p: Vec3) -> (i32, i32, i32) {
        let inv = f64::from(self.inv_cell_size);
        let lo = f64::from(i32::MIN);
        let hi = f64::from(i32::MAX);
        let cx = (f64::from(p.x) * inv).floor().clamp(lo, hi) as i32;
        let cy = (f64::from(p.y) * inv).floor().clamp(lo, hi) as i32;
        let cz = (f64::from(p.z) * inv).floor().clamp(lo, hi) as i32;
        (cx, cy, cz)
    }
}

fn push_matching(
    bucket: &[GridEntry],
    focus: Vec3,
    default_r_sq: f32,
    candidates: &mut Vec<Candidate>,
) {
    for entry in bucket {
        let dist_sq = entry.position.distance_squared(focus);
        if dist_sq <= default_r_sq {
            candidates.push(Candidate {
                id: entry.id,
                always_relevant: false,
                priority: entry.replicated.priority,
                dist_sq,
            });
        }
    }
}
