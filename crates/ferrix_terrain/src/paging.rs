//! Deterministic chunked terrain paging, camera-distance LOD selection with hysteresis,
//! frustum and radius culling, bounded per-frame upload/eviction budgets, and crack-free
//! chunk mesh + skirt generation.

use crate::{BrushKind, Heightfield, Terrain, TerrainPreset, streaming::ChunkCoord};
use glam::{Mat4, Vec3, Vec4};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum supported LOD level index (`0` = finest detail).
pub const MAX_TERRAIN_LOD: u8 = 5;

/// Discrete terrain chunk level-of-detail (`0` = finest, higher values = coarser).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[repr(transparent)]
pub struct TerrainLod(pub u8);

impl TerrainLod {
    /// Finest detail level.
    pub const LOD0: Self = Self(0);
    /// First reduced detail level.
    pub const LOD1: Self = Self(1);
    /// Second reduced detail level.
    pub const LOD2: Self = Self(2);
    /// Third reduced detail level.
    pub const LOD3: Self = Self(3);

    /// Construct a clamped LOD level in `0..=MAX_TERRAIN_LOD`.
    #[must_use]
    pub const fn new(level: u8) -> Self {
        if level > MAX_TERRAIN_LOD {
            Self(MAX_TERRAIN_LOD)
        } else {
            Self(level)
        }
    }

    /// Raw LOD index (`0` = finest).
    #[must_use]
    pub const fn level(self) -> u8 {
        self.0
    }

    /// Raw LOD index as `usize`.
    #[must_use]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }

    /// Grid cell subsampling stride (`1 << level`).
    #[must_use]
    pub const fn stride(self) -> u32 {
        1u32 << (self.0 as u32)
    }

    /// Number of quad cells along one chunk side for a given LOD 0 `base_cells`.
    /// Always returns at least `2` so every chunk has a valid interior and perimeter.
    #[must_use]
    pub const fn cells_for_base(self, base_cells: u32) -> u32 {
        let clamped_base = if base_cells < 2 { 2 } else { base_cells };
        let shifted = clamped_base >> (self.0 as u32);
        if shifted < 2 { 2 } else { shifted }
    }
}

/// Unique deterministic identifier for a paged terrain chunk at a specific LOD.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct TerrainPageKey {
    pub cx: i32,
    pub cz: i32,
    pub lod: TerrainLod,
}

impl TerrainPageKey {
    /// Create a new page key from chunk coordinates and LOD.
    #[must_use]
    pub const fn new(cx: i32, cz: i32, lod: TerrainLod) -> Self {
        Self { cx, cz, lod }
    }

    /// Return the 2D chunk coordinate without LOD.
    #[must_use]
    pub const fn coord(self) -> ChunkCoord {
        ChunkCoord {
            cx: self.cx,
            cz: self.cz,
        }
    }

    /// Return a copy of this page key at a different LOD.
    #[must_use]
    pub const fn with_lod(self, lod: TerrainLod) -> Self {
        Self {
            cx: self.cx,
            cz: self.cz,
            lod,
        }
    }
}

/// Axis-aligned world-space bounding box for a terrain page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PageBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl PageBounds {
    /// Center point of the bounding box.
    #[must_use]
    pub fn center(self) -> Vec3 {
        (Vec3::from_array(self.min) + Vec3::from_array(self.max)) * 0.5
    }

    /// Half-extents of the bounding box.
    #[must_use]
    pub fn half_extents(self) -> Vec3 {
        (Vec3::from_array(self.max) - Vec3::from_array(self.min)) * 0.5
    }

    /// Bounding sphere radius around [`Self::center`].
    #[must_use]
    pub fn radius(self) -> f32 {
        self.half_extents().length()
    }
}

/// Six inward-pointing normalized frustum planes (`ax + by + cz + d >= 0` inside)
/// extracted from a right-handed `[0, 1]` Z (wgpu/DirectX) view-projection matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerrainFrustum {
    pub planes: [[f32; 4]; 6],
}

impl TerrainFrustum {
    /// Extract normalized Gribb-Hartmann frustum planes from a RH `[0, 1]` Z `view_proj`.
    #[must_use]
    pub fn from_view_proj(view_proj: Mat4) -> Self {
        let r0 = view_proj.row(0);
        let r1 = view_proj.row(1);
        let r2 = view_proj.row(2);
        let r3 = view_proj.row(3);
        let raw = [
            r3 + r0, // left
            r3 - r0, // right
            r3 + r1, // bottom
            r3 - r1, // top
            r2,      // near (z >= 0)
            r3 - r2, // far  (z <= w)
        ];
        let planes = raw.map(|p: Vec4| {
            let len = p.truncate().length().max(1e-6);
            (p / len).to_array()
        });
        Self { planes }
    }

    /// Test whether an axis-aligned bounding box intersects or lies inside the frustum.
    #[must_use]
    pub fn intersects_aabb(&self, bounds: PageBounds) -> bool {
        for p in &self.planes {
            let px = if p[0] >= 0.0 {
                bounds.max[0]
            } else {
                bounds.min[0]
            };
            let py = if p[1] >= 0.0 {
                bounds.max[1]
            } else {
                bounds.min[1]
            };
            let pz = if p[2] >= 0.0 {
                bounds.max[2]
            } else {
                bounds.min[2]
            };
            if p[0] * px + p[1] * py + p[2] * pz + p[3] < 0.0 {
                return false;
            }
        }
        true
    }

    /// Test whether a sphere intersects or lies inside the frustum.
    #[must_use]
    pub fn intersects_sphere(&self, center: [f32; 3], radius: f32) -> bool {
        for p in &self.planes {
            let dist = p[0] * center[0] + p[1] * center[1] + p[2] * center[2] + p[3];
            if dist < -radius {
                return false;
            }
        }
        true
    }
}

/// Configuration for [`TerrainPager`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerrainPagerConfig {
    /// Side length of one square terrain chunk in world meters.
    pub chunk_size: f32,
    /// Number of quad cells per chunk side at LOD 0 (power of two recommended, e.g. `32`).
    pub base_cells: u32,
    /// Horizontal camera distance (meters) within which chunks are eligible to load.
    pub load_radius: f32,
    /// Horizontal camera distance (meters) beyond which resident chunks are evicted.
    /// Clamped to at least `load_radius`.
    pub unload_radius: f32,
    /// Ascending distance thresholds (meters) for transitioning from LOD `i` to `i + 1`.
    pub lod_distances: Vec<f32>,
    /// Hysteresis deadband (meters) around each LOD transition threshold to prevent oscillation.
    pub hysteresis: f32,
    /// Maximum number of chunks scheduled for upload in a single frame.
    pub max_uploads_per_frame: usize,
    /// Maximum number of out-of-range or LRU chunks evicted in a single frame.
    pub max_evictions_per_frame: usize,
    /// Hard upper bound on simultaneously resident chunks.
    pub max_resident_pages: usize,
    /// Downward skirt depth (meters) added to all 4 chunk edges to seal LOD cracks.
    pub skirt_depth: f32,
    /// Conservative `[min_y, max_y]` vertical bounds used before exact chunk bounds are recorded.
    pub default_height_bounds: [f32; 2],
    /// When `true`, new loads outside the supplied frustum (beyond `always_load_radius`) are skipped.
    pub frustum_cull: bool,
    /// Horizontal distance around the camera that is kept loaded even behind the frustum.
    pub always_load_radius: f32,
}

impl Default for TerrainPagerConfig {
    fn default() -> Self {
        Self {
            chunk_size: 32.0,
            base_cells: 32,
            load_radius: 160.0,
            unload_radius: 184.0,
            lod_distances: vec![48.0, 96.0, 144.0],
            hysteresis: 6.0,
            max_uploads_per_frame: 4,
            max_evictions_per_frame: 4,
            max_resident_pages: 128,
            skirt_depth: 2.0,
            default_height_bounds: [-16.0, 64.0],
            frustum_cull: true,
            always_load_radius: 32.0,
        }
    }
}

impl TerrainPagerConfig {
    /// Maximum LOD index enabled by [`Self::lod_distances`].
    #[must_use]
    pub fn max_lod(&self) -> TerrainLod {
        let len = self.lod_distances.len().min(usize::from(MAX_TERRAIN_LOD));
        #[allow(clippy::cast_possible_truncation)]
        TerrainLod::new(len as u8)
    }

    /// Maximum vertex count for any chunk produced with this config (at LOD 0, including skirts).
    #[must_use]
    pub fn max_vertices_per_chunk(&self) -> usize {
        chunk_vertex_count(self.base_cells.clamp(2, 128), self.skirt_depth > 0.0)
    }

    /// Maximum index count for any chunk produced with this config (at LOD 0, including skirts).
    #[must_use]
    pub fn max_indices_per_chunk(&self) -> usize {
        chunk_index_count(self.base_cells.clamp(2, 128), self.skirt_depth > 0.0)
    }

    fn sanitized(mut self) -> Self {
        self.chunk_size = if self.chunk_size.is_finite() {
            self.chunk_size.max(1.0)
        } else {
            32.0
        };
        self.base_cells = self.base_cells.clamp(2, 128);
        self.load_radius = if self.load_radius.is_finite() {
            self.load_radius.max(self.chunk_size * 0.5)
        } else {
            160.0
        };
        self.unload_radius = if self.unload_radius.is_finite() {
            self.unload_radius.max(self.load_radius)
        } else {
            self.load_radius
        };
        self.hysteresis = if self.hysteresis.is_finite() {
            self.hysteresis.max(0.0)
        } else {
            0.0
        };
        self.skirt_depth = if self.skirt_depth.is_finite() {
            self.skirt_depth.max(0.0)
        } else {
            0.0
        };
        self.always_load_radius = if self.always_load_radius.is_finite() {
            self.always_load_radius.max(0.0)
        } else {
            0.0
        };
        if self.default_height_bounds[0] > self.default_height_bounds[1] {
            self.default_height_bounds.swap(0, 1);
        }
        self.lod_distances.retain(|d| d.is_finite() && *d >= 0.0);
        self.lod_distances.sort_by(f32::total_cmp);
        self.lod_distances.truncate(usize::from(MAX_TERRAIN_LOD));
        self
    }
}

/// Deterministic per-frame paging delta returned by [`TerrainPager::update`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageUpdate {
    /// New or replacement pages to build and upload this frame (`<= max_uploads_per_frame`).
    pub uploads: Vec<TerrainPageKey>,
    /// Out-of-range or LRU-evicted pages removed this frame (`<= max_evictions_per_frame`).
    pub evictions: Vec<TerrainPageKey>,
    /// Atomic LOD replacements `(old_key, new_key)` where `new_key` is also present in `uploads`.
    pub lod_transitions: Vec<(TerrainPageKey, TerrainPageKey)>,
    /// Resident pages visible to the current frustum (or all resident pages if no frustum given).
    pub visible: Vec<TerrainPageKey>,
    /// Number of resident pages culled by the frustum this frame.
    pub culled_count: usize,
    /// Number of additional desired pages deferred to later frames due to the upload budget.
    pub pending_uploads: usize,
}

impl PageUpdate {
    /// Iterate over every page key retired this frame (`evictions` plus replaced old-LOD keys).
    pub fn retired_keys(&self) -> impl Iterator<Item = TerrainPageKey> + '_ {
        self.evictions
            .iter()
            .copied()
            .chain(self.lod_transitions.iter().map(|(old, _)| *old))
    }
}

#[derive(Clone, Copy, Debug)]
struct ResidentEntry {
    key: TerrainPageKey,
    last_touched_frame: u64,
    last_distance: f32,
    bounds: PageBounds,
}

#[derive(Clone, Copy, Debug)]
struct UploadCandidate {
    distance: f32,
    coord: ChunkCoord,
    target_lod: TerrainLod,
    replacing: Option<TerrainPageKey>,
}

/// Deterministic chunked terrain pager with distance LOD hysteresis, frustum + radius culling,
/// and bounded per-frame upload/eviction budgets.
#[derive(Clone, Debug)]
pub struct TerrainPager {
    config: TerrainPagerConfig,
    resident: BTreeMap<ChunkCoord, ResidentEntry>,
    frame: u64,
}

impl TerrainPager {
    /// Create a new [`TerrainPager`] with sanitized configuration.
    #[must_use]
    pub fn new(config: TerrainPagerConfig) -> Self {
        Self {
            config: config.sanitized(),
            resident: BTreeMap::new(),
            frame: 0,
        }
    }

    /// Access the active pager configuration.
    #[must_use]
    pub const fn config(&self) -> &TerrainPagerConfig {
        &self.config
    }

    /// Current frame counter incremented on every [`Self::update`].
    #[must_use]
    pub const fn frame(&self) -> u64 {
        self.frame
    }

    /// Number of currently resident terrain pages.
    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.resident.len()
    }

    /// Check whether `key` is currently resident.
    #[must_use]
    pub fn is_resident(&self, key: TerrainPageKey) -> bool {
        self.resident
            .get(&key.coord())
            .is_some_and(|entry| entry.key == key)
    }

    /// Return the resident LOD for `coord`, if loaded.
    #[must_use]
    pub fn resident_lod(&self, coord: ChunkCoord) -> Option<TerrainLod> {
        self.resident.get(&coord).map(|entry| entry.key.lod)
    }

    /// Iterate over all currently resident page keys in deterministic coordinate order.
    pub fn resident_keys(&self) -> impl Iterator<Item = TerrainPageKey> + '_ {
        self.resident.values().map(|entry| entry.key)
    }

    /// Update the stored world-space AABB for a resident chunk after mesh generation so
    /// subsequent frustum culling uses tight vertical bounds.
    pub fn record_chunk_bounds(&mut self, coord: ChunkCoord, bounds: PageBounds) {
        if let Some(entry) = self.resident.get_mut(&coord) {
            entry.bounds = bounds;
        }
    }

    /// Map world `(x, z)` to its integer [`ChunkCoord`].
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn world_to_chunk(&self, x: f32, z: f32) -> ChunkCoord {
        let size = self.config.chunk_size;
        ChunkCoord {
            cx: (x / size).floor() as i32,
            cz: (z / size).floor() as i32,
        }
    }

    /// Compute the world-space XZ center `(x, z)` of `coord`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn chunk_center_xz(&self, coord: ChunkCoord) -> [f32; 2] {
        let size = self.config.chunk_size;
        [
            (coord.cx as f32 + 0.5) * size,
            (coord.cz as f32 + 0.5) * size,
        ]
    }

    /// Compute the horizontal XZ distance from `camera_pos` to the center of `coord`.
    #[must_use]
    pub fn chunk_distance(&self, camera_pos: Vec3, coord: ChunkCoord) -> f32 {
        let [cx, cz] = self.chunk_center_xz(coord);
        (cx - camera_pos.x).hypot(cz - camera_pos.z)
    }

    /// Compute conservative or recorded [`PageBounds`] for `coord`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn chunk_bounds(&self, coord: ChunkCoord) -> PageBounds {
        if let Some(entry) = self.resident.get(&coord) {
            return entry.bounds;
        }
        let size = self.config.chunk_size;
        let min_x = coord.cx as f32 * size;
        let min_z = coord.cz as f32 * size;
        let [min_y, max_y] = self.config.default_height_bounds;
        PageBounds {
            min: [min_x, min_y - self.config.skirt_depth, min_z],
            max: [min_x + size, max_y, min_z + size],
        }
    }

    /// Select the deterministic [`TerrainLod`] for `distance`, applying hysteresis when
    /// `current_lod` is `Some`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn select_lod(&self, distance: f32, current_lod: Option<TerrainLod>) -> TerrainLod {
        let thresholds = &self.config.lod_distances;
        let max_lod = thresholds.len();
        if max_lod == 0 {
            return TerrainLod::LOD0;
        }
        let d = distance.max(0.0);
        match current_lod {
            None => {
                for (idx, &threshold) in thresholds.iter().enumerate() {
                    if d <= threshold {
                        return TerrainLod::new(idx as u8);
                    }
                }
                TerrainLod::new(max_lod as u8)
            }
            Some(cur) => {
                let mut lod = cur.as_usize().min(max_lod);
                let h = self.config.hysteresis;
                while lod < max_lod && d > thresholds[lod] + h {
                    lod += 1;
                }
                while lod > 0 && d < (thresholds[lod - 1] - h).max(0.0) {
                    lod -= 1;
                }
                TerrainLod::new(lod as u8)
            }
        }
    }

    /// Advance the pager by one frame for `camera_pos` and optional `frustum`.
    ///
    /// Enforces `max_uploads_per_frame`, `max_evictions_per_frame`, and `max_resident_pages`,
    /// returning a completely deterministic [`PageUpdate`].
    #[allow(clippy::cast_possible_truncation)]
    pub fn update(&mut self, camera_pos: Vec3, frustum: Option<&TerrainFrustum>) -> PageUpdate {
        self.frame += 1;
        let frame = self.frame;
        let center = self.world_to_chunk(camera_pos.x, camera_pos.z);
        let chunk_radius = (self.config.load_radius / self.config.chunk_size).ceil() as i32 + 1;

        let mut candidates: Vec<UploadCandidate> = Vec::new();
        for dz in -chunk_radius..=chunk_radius {
            for dx in -chunk_radius..=chunk_radius {
                let coord = ChunkCoord {
                    cx: center.cx + dx,
                    cz: center.cz + dz,
                };
                let dist = self.chunk_distance(camera_pos, coord);
                if dist > self.config.load_radius {
                    continue;
                }
                let bounds = self.chunk_bounds(coord);
                let in_frustum = match frustum {
                    Some(f) if self.config.frustum_cull => f.intersects_aabb(bounds),
                    _ => true,
                };
                if !in_frustum && dist > self.config.always_load_radius {
                    continue;
                }
                let existing = self.resident.get(&coord).map(|e| e.key);
                let desired_lod = self.select_lod(dist, existing.map(|k| k.lod));
                match existing {
                    Some(existing_key) if existing_key.lod == desired_lod => {
                        if let Some(entry) = self.resident.get_mut(&coord) {
                            entry.last_touched_frame = frame;
                            entry.last_distance = dist;
                        }
                    }
                    Some(existing_key) => {
                        if let Some(entry) = self.resident.get_mut(&coord) {
                            entry.last_touched_frame = frame;
                            entry.last_distance = dist;
                        }
                        candidates.push(UploadCandidate {
                            distance: dist,
                            coord,
                            target_lod: desired_lod,
                            replacing: Some(existing_key),
                        });
                    }
                    None => {
                        candidates.push(UploadCandidate {
                            distance: dist,
                            coord,
                            target_lod: desired_lod,
                            replacing: None,
                        });
                    }
                }
            }
        }

        // Refresh distances for untouched resident chunks so eviction ordering is exact.
        for (&coord, entry) in &mut self.resident {
            if entry.last_touched_frame != frame {
                entry.last_distance = {
                    let size = self.config.chunk_size;
                    #[allow(clippy::cast_precision_loss)]
                    let cx = (coord.cx as f32 + 0.5) * size;
                    #[allow(clippy::cast_precision_loss)]
                    let cz = (coord.cz as f32 + 0.5) * size;
                    (cx - camera_pos.x).hypot(cz - camera_pos.z)
                };
            }
        }

        let mut delta = PageUpdate::default();
        self.evict_for_frame(frame, &candidates, &mut delta);
        self.upload_for_frame(frame, &mut candidates, &mut delta);
        self.collect_visible(frustum, &mut delta);
        delta
    }

    fn evict_for_frame(
        &mut self,
        frame: u64,
        candidates: &[UploadCandidate],
        delta: &mut PageUpdate,
    ) {
        let budget = self.config.max_evictions_per_frame;
        if budget == 0 {
            return;
        }

        // 1. Out-of-range evictions (farthest first, then oldest LRU, then coord).
        let mut out_of_range: Vec<(f32, u64, ChunkCoord, TerrainPageKey)> = self
            .resident
            .iter()
            .filter(|(_, entry)| entry.last_distance > self.config.unload_radius)
            .map(|(&coord, entry)| {
                (
                    entry.last_distance,
                    entry.last_touched_frame,
                    coord,
                    entry.key,
                )
            })
            .collect();
        out_of_range.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        for (_, _, coord, key) in out_of_range {
            if delta.evictions.len() >= budget {
                break;
            }
            self.resident.remove(&coord);
            delta.evictions.push(key);
        }

        // 2. Capacity pressure: evict least-recently-used untouched pages if new uploads need room.
        let new_uploads_wanted = candidates
            .iter()
            .filter(|c| c.replacing.is_none())
            .count()
            .min(self.config.max_uploads_per_frame);
        let needed_total = self.resident.len() + new_uploads_wanted;
        if needed_total <= self.config.max_resident_pages || delta.evictions.len() >= budget {
            return;
        }
        let excess = needed_total - self.config.max_resident_pages;
        let remaining_budget = (budget - delta.evictions.len()).min(excess);
        let mut lru_candidates: Vec<(u64, f32, ChunkCoord, TerrainPageKey)> = self
            .resident
            .iter()
            .filter(|(_, entry)| entry.last_touched_frame < frame)
            .map(|(&coord, entry)| {
                (
                    entry.last_touched_frame,
                    entry.last_distance,
                    coord,
                    entry.key,
                )
            })
            .collect();
        lru_candidates.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (_, _, coord, key) in lru_candidates.into_iter().take(remaining_budget) {
            self.resident.remove(&coord);
            delta.evictions.push(key);
        }
    }

    fn upload_for_frame(
        &mut self,
        frame: u64,
        candidates: &mut [UploadCandidate],
        delta: &mut PageUpdate,
    ) {
        candidates.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then_with(|| a.target_lod.cmp(&b.target_lod))
                .then_with(|| a.coord.cmp(&b.coord))
        });

        let mut uploaded = 0usize;
        let mut deferred = 0usize;
        for cand in candidates.iter() {
            if uploaded >= self.config.max_uploads_per_frame {
                deferred += 1;
                continue;
            }
            let is_new = cand.replacing.is_none();
            if is_new && self.resident.len() >= self.config.max_resident_pages {
                deferred += 1;
                continue;
            }
            let new_key = TerrainPageKey::new(cand.coord.cx, cand.coord.cz, cand.target_lod);
            let bounds = self.chunk_bounds(cand.coord);
            self.resident.insert(
                cand.coord,
                ResidentEntry {
                    key: new_key,
                    last_touched_frame: frame,
                    last_distance: cand.distance,
                    bounds,
                },
            );
            delta.uploads.push(new_key);
            if let Some(old_key) = cand.replacing {
                delta.lod_transitions.push((old_key, new_key));
            }
            uploaded += 1;
        }
        delta.pending_uploads = deferred;
    }

    fn collect_visible(&self, frustum: Option<&TerrainFrustum>, delta: &mut PageUpdate) {
        for entry in self.resident.values() {
            let is_visible = match frustum {
                Some(f) => f.intersects_aabb(entry.bounds),
                None => true,
            };
            if is_visible {
                delta.visible.push(entry.key);
            } else {
                delta.culled_count += 1;
            }
        }
    }
}

/// Deterministic height sampling interface for paged chunk mesh generation.
pub trait HeightSource {
    /// Sample world-space terrain elevation at `(world_x, world_z)` in meters.
    fn sample_height(&self, world_x: f32, world_z: f32) -> f32;

    /// Estimate the unit surface normal at `(world_x, world_z)` using central differences.
    fn sample_normal(&self, world_x: f32, world_z: f32, eps: f32) -> [f32; 3] {
        let step = eps.max(0.05);
        let hl = self.sample_height(world_x - step, world_z);
        let hr = self.sample_height(world_x + step, world_z);
        let hd = self.sample_height(world_x, world_z - step);
        let hu = self.sample_height(world_x, world_z + step);
        Vec3::new(hl - hr, 2.0 * step, hd - hu)
            .normalize_or_zero()
            .to_array()
    }
}

impl<F> HeightSource for F
where
    F: Fn(f32, f32) -> f32,
{
    fn sample_height(&self, world_x: f32, world_z: f32) -> f32 {
        (self)(world_x, world_z)
    }
}

impl HeightSource for Heightfield {
    fn sample_height(&self, world_x: f32, world_z: f32) -> f32 {
        let half_x = self.size_x * 0.5;
        let half_z = self.size_z * 0.5;
        let cx = world_x.clamp(-half_x, half_x);
        let cz = world_z.clamp(-half_z, half_z);
        self.sample_height(cx, cz).unwrap_or(0.0)
    }
}

impl HeightSource for Terrain {
    fn sample_height(&self, world_x: f32, world_z: f32) -> f32 {
        let size_x = self.size_x.max(1.0);
        let size_z = self.size_z.max(1.0);
        let max_h = if self.max_height.is_finite() {
            self.max_height.max(0.0)
        } else {
            4.0
        };
        let u = (world_x + size_x * 0.5) / size_x;
        let v = (world_z + size_z * 0.5) / size_z;
        let nx = u * 2.0 - 1.0;
        let nz = v * 2.0 - 1.0;
        let noise = crate::fbm(u, v, self.octaves, self.frequency, self.seed);
        let mut height = match self.preset {
            TerrainPreset::Flat => 0.0,
            TerrainPreset::RollingHills => noise * max_h,
            TerrainPreset::Canyon => {
                let wall = (nx.abs() * 1.4).min(1.0).powf(2.0);
                (wall * 0.8 + noise * 0.35) * max_h
            }
            TerrainPreset::Island => {
                let dist = nx.hypot(nz);
                let falloff = (1.0 - dist * dist).clamp(0.0, 1.0);
                falloff * (0.35 + 0.65 * noise) * max_h
            }
            TerrainPreset::Crater => {
                let radius = nx.hypot(nz);
                let rim = (-((radius - 0.55) * 4.2).powi(2)).exp();
                let bowl = (1.0 - (radius / 0.55).min(1.0).powi(2)) * 0.35;
                ((rim - bowl + 0.35 + noise * 0.2).max(0.0)) * max_h
            }
        };
        for edit in &self.edits {
            if !edit.radius.is_finite() || edit.radius <= 0.0 || !edit.strength.is_finite() {
                continue;
            }
            let dist = (world_x - edit.center[0]).hypot(world_z - edit.center[1]);
            if dist >= edit.radius {
                continue;
            }
            let norm = 1.0 - dist / edit.radius;
            let falloff = norm * norm * (3.0 - 2.0 * norm);
            match edit.kind {
                BrushKind::Raise => height += edit.strength * falloff,
                BrushKind::Lower => height -= edit.strength * falloff,
                BrushKind::Flatten => height += (edit.strength - height) * falloff,
                BrushKind::Smooth => {}
            }
        }
        height
    }
}

/// Vertex layout for a generated terrain chunk mesh (32 bytes, matches `ferrix_render`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TerrainVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// Exact vertex count for a chunk with `cells` quads per side and optional perimeter skirts.
#[must_use]
pub const fn chunk_vertex_count(cells: u32, with_skirts: bool) -> usize {
    let n = (cells + 1) as usize;
    if with_skirts { n * n + 4 * n } else { n * n }
}

/// Exact index count for a chunk with `cells` quads per side and optional perimeter skirts.
#[must_use]
pub const fn chunk_index_count(cells: u32, with_skirts: bool) -> usize {
    let c = cells as usize;
    if with_skirts {
        (c * c + 4 * c) * 6
    } else {
        c * c * 6
    }
}

/// Generated chunk geometry with surface triangles, downward crack-free perimeter skirts,
/// and exact world-space bounding box.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TerrainChunkMesh {
    pub key: TerrainPageKey,
    pub cells: u32,
    pub chunk_size: f32,
    pub skirt_depth: f32,
    pub bounds: PageBounds,
    pub surface_vertex_count: usize,
    pub skirt_vertex_count: usize,
    pub surface_index_count: usize,
    pub skirt_index_count: usize,
    pub vertices: Vec<TerrainVertex>,
    pub indices: Vec<u32>,
}

impl TerrainChunkMesh {
    /// Generate a deterministic chunk mesh with crack-free perimeter skirts.
    #[must_use]
    pub fn generate<H: HeightSource + ?Sized>(
        key: TerrainPageKey,
        chunk_size: f32,
        base_cells: u32,
        skirt_depth: f32,
        source: &H,
    ) -> Self {
        let mut mesh = Self::default();
        mesh.generate_into(key, chunk_size, base_cells, skirt_depth, source);
        mesh
    }

    /// Generate chunk geometry into `self`, reusing existing vertex/index allocations.
    #[allow(clippy::cast_precision_loss)]
    pub fn generate_into<H: HeightSource + ?Sized>(
        &mut self,
        key: TerrainPageKey,
        chunk_size: f32,
        base_cells: u32,
        skirt_depth: f32,
        source: &H,
    ) {
        let size = if chunk_size.is_finite() {
            chunk_size.max(1.0)
        } else {
            32.0
        };
        let skirt = if skirt_depth.is_finite() {
            skirt_depth.max(0.0)
        } else {
            0.0
        };
        let clamped_base = base_cells.clamp(2, 128);
        let cells = key.lod.cells_for_base(clamped_base);
        let verts_per_side = cells + 1;
        let has_skirts = skirt > 0.0;

        self.vertices.clear();
        self.indices.clear();
        self.vertices.reserve(chunk_vertex_count(cells, has_skirts));
        self.indices.reserve(chunk_index_count(cells, has_skirts));

        let x0 = key.cx as f32 * size;
        let x1 = (key.cx + 1) as f32 * size;
        let z0 = key.cz as f32 * size;
        let z1 = (key.cz + 1) as f32 * size;
        // Fixed world-space normal step derived from LOD 0 cell size so normals stay
        // consistent across chunk borders and LOD transitions.
        let normal_eps = (size / clamped_base as f32).max(0.05);
        let denom = cells as f32;

        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for gz in 0..=cells {
            let uv_v = gz as f32 / denom;
            let wz = if gz == 0 {
                z0
            } else if gz == cells {
                z1
            } else {
                z0 + uv_v * size
            };
            for gx in 0..=cells {
                let uv_u = gx as f32 / denom;
                let wx = if gx == 0 {
                    x0
                } else if gx == cells {
                    x1
                } else {
                    x0 + uv_u * size
                };
                let wy = source.sample_height(wx, wz);
                min_y = min_y.min(wy);
                max_y = max_y.max(wy);
                let normal = source.sample_normal(wx, wz, normal_eps);
                self.vertices.push(TerrainVertex {
                    position: [wx, wy, wz],
                    normal,
                    uv: [uv_u, uv_v],
                });
            }
        }
        let surface_vertex_count = self.vertices.len();

        for gz in 0..cells {
            for gx in 0..cells {
                let i00 = gz * verts_per_side + gx;
                let i10 = i00 + 1;
                let i11 = i00 + verts_per_side + 1;
                let i01 = i00 + verts_per_side;
                // Counter-clockwise when viewed from +Y.
                self.indices
                    .extend_from_slice(&[i00, i01, i11, i00, i11, i10]);
            }
        }
        let surface_index_count = self.indices.len();

        if has_skirts {
            self.append_skirts(cells, verts_per_side, skirt);
            min_y -= skirt;
        }

        let skirt_vertex_count = self.vertices.len() - surface_vertex_count;
        let skirt_index_count = self.indices.len() - surface_index_count;

        self.key = key;
        self.cells = cells;
        self.chunk_size = size;
        self.skirt_depth = skirt;
        self.bounds = PageBounds {
            min: [x0, min_y, z0],
            max: [x1, max_y, z1],
        };
        self.surface_vertex_count = surface_vertex_count;
        self.skirt_vertex_count = skirt_vertex_count;
        self.surface_index_count = surface_index_count;
        self.skirt_index_count = skirt_index_count;
    }

    #[allow(clippy::cast_possible_truncation)]
    fn append_skirts(&mut self, cells: u32, n: u32, skirt: f32) {
        // 1. North edge (gz = 0, outward normal -Z): CCW triangles [t0, t1, b1], [t0, b1, b0].
        let north_base = self.vertices.len() as u32;
        for gx in 0..=cells {
            let mut v = self.vertices[gx as usize];
            v.position[1] -= skirt;
            self.vertices.push(v);
        }
        for gx in 0..cells {
            let t0 = gx;
            let t1 = gx + 1;
            let b0 = north_base + gx;
            let b1 = north_base + gx + 1;
            self.indices.extend_from_slice(&[t0, t1, b1, t0, b1, b0]);
        }

        // 2. South edge (gz = cells, outward normal +Z): CCW triangles [t0, b0, b1], [t0, b1, t1].
        let south_base = self.vertices.len() as u32;
        let south_row = cells * n;
        for gx in 0..=cells {
            let mut v = self.vertices[(south_row + gx) as usize];
            v.position[1] -= skirt;
            self.vertices.push(v);
        }
        for gx in 0..cells {
            let t0 = south_row + gx;
            let t1 = t0 + 1;
            let b0 = south_base + gx;
            let b1 = south_base + gx + 1;
            self.indices.extend_from_slice(&[t0, b0, b1, t0, b1, t1]);
        }

        // 3. West edge (gx = 0, outward normal -X): CCW triangles [t0, b0, b1], [t0, b1, t1].
        let west_base = self.vertices.len() as u32;
        for gz in 0..=cells {
            let mut v = self.vertices[(gz * n) as usize];
            v.position[1] -= skirt;
            self.vertices.push(v);
        }
        for gz in 0..cells {
            let t0 = gz * n;
            let t1 = (gz + 1) * n;
            let b0 = west_base + gz;
            let b1 = west_base + gz + 1;
            self.indices.extend_from_slice(&[t0, b0, b1, t0, b1, t1]);
        }

        // 4. East edge (gx = cells, outward normal +X): CCW triangles [t0, t1, b1], [t0, b1, b0].
        let east_base = self.vertices.len() as u32;
        for gz in 0..=cells {
            let mut v = self.vertices[(gz * n + cells) as usize];
            v.position[1] -= skirt;
            self.vertices.push(v);
        }
        for gz in 0..cells {
            let t0 = gz * n + cells;
            let t1 = (gz + 1) * n + cells;
            let b0 = east_base + gz;
            let b1 = east_base + gz + 1;
            self.indices.extend_from_slice(&[t0, t1, b1, t0, b1, b0]);
        }
    }

    /// Convert to `ferrix_render::terrain_paging` GPU page identifier.
    #[cfg(feature = "meshlets")]
    #[must_use]
    pub const fn gpu_page_id(&self) -> ferrix_render::terrain_paging::TerrainPageId {
        ferrix_render::terrain_paging::TerrainPageId {
            cx: self.key.cx,
            cz: self.key.cz,
            lod: self.key.lod.level(),
        }
    }

    /// Convert bounds to `ferrix_render::terrain_paging::TerrainPageBounds`.
    #[cfg(feature = "meshlets")]
    #[must_use]
    pub const fn gpu_bounds(&self) -> ferrix_render::terrain_paging::TerrainPageBounds {
        ferrix_render::terrain_paging::TerrainPageBounds {
            min: self.bounds.min,
            max: self.bounds.max,
        }
    }

    /// Copy vertices into `out` as `ferrix_render::terrain_paging::TerrainGpuVertex` without
    /// reallocating `out` once it has capacity for LOD 0.
    #[cfg(feature = "meshlets")]
    pub fn write_gpu_vertices(
        &self,
        out: &mut Vec<ferrix_render::terrain_paging::TerrainGpuVertex>,
    ) {
        out.clear();
        out.extend(
            self.vertices
                .iter()
                .map(|v| ferrix_render::terrain_paging::TerrainGpuVertex {
                    position: v.position,
                    normal: v.normal,
                    uv: v.uv,
                }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Terrain;

    fn test_frustum(eye: Vec3, target: Vec3) -> TerrainFrustum {
        let view = glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Y);
        let proj = glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.5,
            300.0,
        );
        TerrainFrustum::from_view_proj(proj * view)
    }

    #[test]
    fn lod_selection_transitions_and_hysteresis_prevent_oscillation() {
        let pager = TerrainPager::new(TerrainPagerConfig {
            lod_distances: vec![50.0, 100.0, 150.0],
            hysteresis: 5.0,
            ..TerrainPagerConfig::default()
        });

        // Initial selection without history uses exact thresholds.
        assert_eq!(pager.select_lod(10.0, None), TerrainLod::LOD0);
        assert_eq!(pager.select_lod(50.0, None), TerrainLod::LOD0);
        assert_eq!(pager.select_lod(50.1, None), TerrainLod::LOD1);
        assert_eq!(pager.select_lod(100.0, None), TerrainLod::LOD1);
        assert_eq!(pager.select_lod(100.1, None), TerrainLod::LOD2);
        assert_eq!(pager.select_lod(180.0, None), TerrainLod::LOD3);

        // Inside deadband [45, 55]: LOD 0 stays LOD 0 until > 55.0.
        assert_eq!(
            pager.select_lod(52.0, Some(TerrainLod::LOD0)),
            TerrainLod::LOD0
        );
        assert_eq!(
            pager.select_lod(55.0, Some(TerrainLod::LOD0)),
            TerrainLod::LOD0
        );
        assert_eq!(
            pager.select_lod(55.1, Some(TerrainLod::LOD0)),
            TerrainLod::LOD1
        );

        // Moving back across 50.0 stays LOD 1 until < 45.0.
        assert_eq!(
            pager.select_lod(52.0, Some(TerrainLod::LOD1)),
            TerrainLod::LOD1
        );
        assert_eq!(
            pager.select_lod(48.0, Some(TerrainLod::LOD1)),
            TerrainLod::LOD1
        );
        assert_eq!(
            pager.select_lod(45.0, Some(TerrainLod::LOD1)),
            TerrainLod::LOD1
        );
        assert_eq!(
            pager.select_lod(44.9, Some(TerrainLod::LOD1)),
            TerrainLod::LOD0
        );

        // Large jump crosses multiple LOD rings in one update.
        assert_eq!(
            pager.select_lod(200.0, Some(TerrainLod::LOD0)),
            TerrainLod::LOD3
        );
        assert_eq!(
            pager.select_lod(5.0, Some(TerrainLod::LOD3)),
            TerrainLod::LOD0
        );
    }

    #[test]
    fn pager_enforces_per_frame_upload_and_eviction_budgets() {
        let cfg = TerrainPagerConfig {
            chunk_size: 16.0,
            base_cells: 16,
            load_radius: 40.0,
            unload_radius: 48.0,
            lod_distances: vec![20.0, 35.0],
            hysteresis: 2.0,
            max_uploads_per_frame: 3,
            max_evictions_per_frame: 2,
            max_resident_pages: 64,
            frustum_cull: false,
            always_load_radius: 0.0,
            ..TerrainPagerConfig::default()
        };
        let mut pager = TerrainPager::new(cfg);

        // Stream in around origin across multiple frames: each frame uploads <= 3.
        let mut total_uploaded = 0usize;
        for _ in 0..20 {
            let delta = pager.update(Vec3::new(8.0, 5.0, 8.0), None);
            assert!(delta.uploads.len() <= 3);
            assert_eq!(delta.evictions.len(), 0);
            total_uploaded += delta.uploads.len();
            if delta.pending_uploads == 0 && delta.uploads.is_empty() {
                break;
            }
        }
        assert!(total_uploaded > 9);
        assert_eq!(pager.resident_count(), total_uploaded);

        // Teleport far away: evictions are capped at 2 per frame, uploads at 3 per frame.
        let far_pos = Vec3::new(500.0, 5.0, 500.0);
        let d_jump = pager.update(far_pos, None);
        assert_eq!(d_jump.evictions.len(), 2);
        assert_eq!(d_jump.uploads.len(), 3);

        // Verify farthest-first eviction determinism by running two identical pagers.
        let mut pager_a = TerrainPager::new(pager.config().clone());
        let mut pager_b = TerrainPager::new(pager.config().clone());
        for _ in 0..10 {
            let da = pager_a.update(Vec3::new(8.0, 5.0, 8.0), None);
            let db = pager_b.update(Vec3::new(8.0, 5.0, 8.0), None);
            assert_eq!(da, db);
        }
        let ea = pager_a.update(far_pos, None);
        let eb = pager_b.update(far_pos, None);
        assert_eq!(ea, eb);

        // Verify evicted pages in ea are farther from far_pos than any remaining old chunk near origin.
        let min_evicted_dist = ea
            .evictions
            .iter()
            .map(|k| pager_a.chunk_distance(far_pos, k.coord()))
            .fold(f32::INFINITY, f32::min);
        for key in pager_a.resident_keys() {
            let dist = pager_a.chunk_distance(far_pos, key.coord());
            if dist > pager_a.config().unload_radius {
                assert!(
                    dist <= min_evicted_dist + 1e-3,
                    "expected farthest-first eviction: remaining dist {dist} > evicted {min_evicted_dist}"
                );
            }
        }
    }

    #[test]
    fn pager_evicts_lru_pages_under_capacity_pressure() {
        let mut pager = TerrainPager::new(TerrainPagerConfig {
            chunk_size: 16.0,
            load_radius: 24.0,
            unload_radius: 100.0, // Keep unload_radius huge so only capacity triggers eviction.
            lod_distances: vec![32.0],
            hysteresis: 2.0,
            max_uploads_per_frame: 4,
            max_evictions_per_frame: 4,
            max_resident_pages: 4,
            frustum_cull: false,
            always_load_radius: 0.0,
            ..TerrainPagerConfig::default()
        });

        // Frame 1: load up to capacity (4 pages around origin).
        let d1 = pager.update(Vec3::new(8.0, 0.0, 8.0), None);
        assert_eq!(d1.uploads.len(), 4);
        assert_eq!(pager.resident_count(), 4);

        // Frame 2: shift camera slightly so (0, 0) stays touched while other chunks become older.
        let _ = pager.update(Vec3::new(8.0, 0.0, 8.0), None);

        // Frame 3: move to a new spot still inside unload_radius=100; untouched pages must evict
        // to stay within max_resident_pages=4.
        let d3 = pager.update(Vec3::new(56.0, 0.0, 56.0), None);
        assert_ne!(d3.evictions.len(), 0);
        assert_ne!(d3.uploads.len(), 0);
        assert!(pager.resident_count() <= 4);
    }

    #[test]
    fn pager_frustum_culling_filters_loads_and_visible_set() {
        let mut pager = TerrainPager::new(TerrainPagerConfig {
            chunk_size: 16.0,
            load_radius: 64.0,
            unload_radius: 80.0,
            lod_distances: vec![32.0, 64.0],
            hysteresis: 2.0,
            max_uploads_per_frame: 64,
            max_evictions_per_frame: 64,
            max_resident_pages: 128,
            default_height_bounds: [-2.0, 10.0],
            frustum_cull: true,
            always_load_radius: 0.0,
            ..TerrainPagerConfig::default()
        });

        // Camera at origin looking horizontally down -Z (near plane at z = -0.5):
        // chunks at cz < 0 are in front; chunks at cz >= 0 lie strictly behind the near plane.
        let eye = Vec3::new(0.0, 10.0, 0.0);
        let frustum_neg_z = test_frustum(eye, Vec3::new(0.0, 10.0, -50.0));
        let d1 = pager.update(eye, Some(&frustum_neg_z));
        assert_ne!(d1.uploads.len(), 0);
        assert_eq!(d1.visible.len(), d1.uploads.len());
        assert!(
            d1.uploads.iter().all(|k| k.cz < 0),
            "expected only -Z chunks loaded when looking -Z, got {:?}",
            d1.uploads
        );

        // Spin camera 180 degrees to look down +Z: previously loaded -Z chunks are culled!
        let frustum_pos_z = test_frustum(eye, Vec3::new(0.0, 10.0, 50.0));
        let d2 = pager.update(eye, Some(&frustum_pos_z));
        assert!(d2.culled_count >= d1.uploads.len());
        assert!(
            d2.visible.iter().all(|k| k.cz >= 0),
            "expected no -Z chunks visible when looking +Z, got {:?}",
            d2.visible
        );
    }

    #[test]
    fn pager_lod_transitions_replace_resident_chunks_with_hysteresis() {
        let mut pager = TerrainPager::new(TerrainPagerConfig {
            chunk_size: 16.0,
            load_radius: 80.0,
            unload_radius: 100.0,
            lod_distances: vec![30.0, 60.0],
            hysteresis: 5.0,
            max_uploads_per_frame: 64,
            max_evictions_per_frame: 64,
            max_resident_pages: 128,
            frustum_cull: false,
            always_load_radius: 0.0,
            ..TerrainPagerConfig::default()
        });

        // Chunk (0, 0) center is at (8, 8). Camera at (8, 0, 8) -> dist = 0 -> LOD 0.
        let _ = pager.update(Vec3::new(8.0, 0.0, 8.0), None);
        assert_eq!(
            pager.resident_lod(ChunkCoord { cx: 0, cz: 0 }),
            Some(TerrainLod::LOD0)
        );

        // Move to dist = 33 (inside hysteresis band 30+5=35): chunk (0, 0) stays LOD 0!
        let d_mid = pager.update(Vec3::new(41.0, 0.0, 8.0), None);
        assert_eq!(
            pager.resident_lod(ChunkCoord { cx: 0, cz: 0 }),
            Some(TerrainLod::LOD0)
        );
        assert!(
            !d_mid
                .lod_transitions
                .iter()
                .any(|(old, _)| old.coord() == ChunkCoord { cx: 0, cz: 0 })
        );

        // Move to dist = 36 (> 35): chunk (0, 0) transitions atomically from LOD 0 -> LOD 1!
        let d_coarse = pager.update(Vec3::new(44.0, 0.0, 8.0), None);
        assert_eq!(
            pager.resident_lod(ChunkCoord { cx: 0, cz: 0 }),
            Some(TerrainLod::LOD1)
        );
        assert!(d_coarse.lod_transitions.contains(&(
            TerrainPageKey::new(0, 0, TerrainLod::LOD0),
            TerrainPageKey::new(0, 0, TerrainLod::LOD1),
        )));

        // Move back to dist = 28 (inside hysteresis band 30-5=25): stays LOD 1!
        let _ = pager.update(Vec3::new(36.0, 0.0, 8.0), None);
        assert_eq!(
            pager.resident_lod(ChunkCoord { cx: 0, cz: 0 }),
            Some(TerrainLod::LOD1)
        );

        // Move back to dist = 24 (< 25): refines back to LOD 0!
        let d_fine = pager.update(Vec3::new(32.0, 0.0, 8.0), None);
        assert_eq!(
            pager.resident_lod(ChunkCoord { cx: 0, cz: 0 }),
            Some(TerrainLod::LOD0)
        );
        assert!(d_fine.lod_transitions.contains(&(
            TerrainPageKey::new(0, 0, TerrainLod::LOD1),
            TerrainPageKey::new(0, 0, TerrainLod::LOD0),
        )));
    }

    #[test]
    fn chunk_mesh_is_deterministic_with_crack_free_skirts_and_outward_winding() {
        let terrain = Terrain {
            resolution: 33,
            size_x: 32.0,
            size_z: 32.0,
            max_height: 6.0,
            seed: 99,
            preset: TerrainPreset::RollingHills,
            ..Terrain::default()
        };

        // Adjacent chunks: (0, 0) at LOD 0 (16 cells) and (1, 0) at LOD 1 (8 cells).
        let left_a = TerrainChunkMesh::generate(
            TerrainPageKey::new(0, 0, TerrainLod::LOD0),
            32.0,
            16,
            2.5,
            &terrain,
        );
        let left_b = TerrainChunkMesh::generate(
            TerrainPageKey::new(0, 0, TerrainLod::LOD0),
            32.0,
            16,
            2.5,
            &terrain,
        );
        assert_eq!(left_a, left_b);

        let right = TerrainChunkMesh::generate(
            TerrainPageKey::new(1, 0, TerrainLod::LOD1),
            32.0,
            16,
            2.5,
            &terrain,
        );

        // Exact expected vertex/index counts with skirts.
        assert_eq!(left_a.surface_vertex_count, 17 * 17);
        assert_eq!(left_a.skirt_vertex_count, 4 * 17);
        assert_eq!(left_a.surface_index_count, 16 * 16 * 6);
        assert_eq!(left_a.skirt_index_count, 4 * 16 * 6);
        assert_eq!(right.surface_vertex_count, 9 * 9);
        assert_eq!(right.skirt_vertex_count, 4 * 9);

        // All indices are valid.
        for &idx in &left_a.indices {
            assert!((idx as usize) < left_a.vertices.len());
        }
        for &idx in &right.indices {
            assert!((idx as usize) < right.vertices.len());
        }

        // Shared boundary at x = 32.0: every coarse vertex on right's west edge (gx = 0)
        // matches the corresponding even vertex on left's east edge (gx = 16) bit-identically!
        let n_left = left_a.cells + 1;
        let n_right = right.cells + 1;
        for gz_coarse in 0..=right.cells {
            let v_right = right.vertices[(gz_coarse * n_right) as usize];
            let v_left = left_a.vertices[((gz_coarse * 2) * n_left + left_a.cells) as usize];
            assert_eq!(v_left.position, v_right.position);
            assert_eq!(v_left.normal, v_right.normal);
        }

        // Verify skirt triangles drop strictly downward by skirt_depth and have outward normals.
        let skirt_tris = &left_a.indices[left_a.surface_index_count..];
        let edge_tris = (left_a.cells * 2) as usize; // 2 triangles per cell per edge
        let expected_dirs = [
            Vec3::NEG_Z, // North
            Vec3::Z,     // South
            Vec3::NEG_X, // West
            Vec3::X,     // East
        ];
        for (edge_idx, expected_dir) in expected_dirs.iter().enumerate() {
            for tri in 0..edge_tris {
                let base = (edge_idx * edge_tris + tri) * 3;
                let p0 = Vec3::from_array(left_a.vertices[skirt_tris[base] as usize].position);
                let p1 = Vec3::from_array(left_a.vertices[skirt_tris[base + 1] as usize].position);
                let p2 = Vec3::from_array(left_a.vertices[skirt_tris[base + 2] as usize].position);
                let cross = (p1 - p0).cross(p2 - p0);
                assert!(
                    cross.length() > 1e-4,
                    "degenerate skirt triangle on edge {edge_idx}"
                );
                let dot = cross.normalize().dot(*expected_dir);
                assert!(
                    dot > 0.99,
                    "expected outward skirt normal {expected_dir:?} on edge {edge_idx}, got {:?}",
                    cross.normalize()
                );
            }
        }
    }

    #[test]
    fn generate_into_reuses_buffers_across_lods() {
        let flat = |x: f32, z: f32| (x * 0.1).sin() + (z * 0.1).cos();
        let mut scratch = TerrainChunkMesh::generate(
            TerrainPageKey::new(0, 0, TerrainLod::LOD0),
            32.0,
            16,
            2.0,
            &flat,
        );
        let v_cap = scratch.vertices.capacity();
        let i_cap = scratch.indices.capacity();

        // Generating coarser LODs reuses the existing allocations without growing.
        scratch.generate_into(
            TerrainPageKey::new(1, -2, TerrainLod::LOD2),
            32.0,
            16,
            2.0,
            &flat,
        );
        assert_eq!(scratch.vertices.capacity(), v_cap);
        assert_eq!(scratch.indices.capacity(), i_cap);
        assert_eq!(scratch.cells, 4);
    }

    #[cfg(feature = "meshlets")]
    #[test]
    fn pager_and_gpu_pool_integrate_end_to_end_across_camera_movement() {
        use ferrix_render::terrain_paging::{
            TerrainGpuPagerConfig, TerrainPagePool, TerrainPageUpload,
        };

        let terrain = Terrain::default();
        let pager_cfg = TerrainPagerConfig {
            chunk_size: 16.0,
            base_cells: 16,
            load_radius: 40.0,
            unload_radius: 48.0,
            lod_distances: vec![20.0, 36.0],
            hysteresis: 3.0,
            max_uploads_per_frame: 4,
            max_evictions_per_frame: 4,
            max_resident_pages: 32,
            skirt_depth: 2.0,
            frustum_cull: true,
            always_load_radius: 16.0,
            ..TerrainPagerConfig::default()
        };
        let mut pager = TerrainPager::new(pager_cfg.clone());
        #[allow(clippy::cast_possible_truncation)]
        let mut pool = TerrainPagePool::new(TerrainGpuPagerConfig {
            max_slots: 32,
            max_vertices_per_slot: pager_cfg.max_vertices_per_chunk() as u32,
            max_indices_per_slot: pager_cfg.max_indices_per_chunk() as u32,
            max_uploads_per_frame: 4,
            evict_distance: pager_cfg.unload_radius,
        });

        let mut scratch_mesh = TerrainChunkMesh::default();
        let mut scratch_verts = Vec::with_capacity(pager_cfg.max_vertices_per_chunk());

        for step in 0..12 {
            #[allow(clippy::cast_precision_loss)]
            let cam_x = step as f32 * 8.0;
            let eye = Vec3::new(cam_x, 12.0, 8.0);
            let target = Vec3::new(cam_x + 40.0, 0.0, 8.0);
            let view = glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Y);
            let proj = glam::camera::rh::proj::directx::perspective(
                60.0_f32.to_radians(),
                16.0 / 9.0,
                0.5,
                250.0,
            );
            let vp = proj * view;
            let frustum = TerrainFrustum::from_view_proj(vp);

            pool.begin_frame();
            let update = pager.update(eye, Some(&frustum));

            for retired in update.retired_keys() {
                let _ = pool.evict_page(ferrix_render::terrain_paging::TerrainPageId::new(
                    retired.cx,
                    retired.cz,
                    retired.lod.level(),
                ));
            }
            for key in update.uploads {
                scratch_mesh.generate_into(
                    key,
                    pager_cfg.chunk_size,
                    pager_cfg.base_cells,
                    pager_cfg.skirt_depth,
                    &terrain,
                );
                pager.record_chunk_bounds(key.coord(), scratch_mesh.bounds);
                scratch_mesh.write_gpu_vertices(&mut scratch_verts);
                pool.stage_upload(&TerrainPageUpload {
                    page_id: scratch_mesh.gpu_page_id(),
                    vertices: &scratch_verts,
                    indices: &scratch_mesh.indices,
                    bounds: scratch_mesh.gpu_bounds(),
                    chunk_size: scratch_mesh.chunk_size,
                    skirt_depth: scratch_mesh.skirt_depth,
                })
                .unwrap();
            }

            let draws = pool.build_draw_list(Some(vp), Some(eye));
            assert_ne!(draws.len(), 0);
            assert_eq!(pool.resident_count(), pager.resident_count());
        }
    }
}
