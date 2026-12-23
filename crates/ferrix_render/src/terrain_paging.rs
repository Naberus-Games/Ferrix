//! Pooled GPU terrain page cache (`TerrainGpuPager`) with fixed-budget vertex, index,
//! instance, and indirect draw buffer slots, zero per-frame heap allocations in steady state,
//! LRU out-of-range eviction, and frustum-culled indexed/indirect draw list generation.

use crate::cull::extract_frustum_planes;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use thiserror::Error;
use wgpu::{Device, Queue};

/// Byte stride of one [`DrawIndexedIndirectArgs`] record in the GPU indirect buffer.
pub const INDIRECT_DRAW_STRIDE: u64 = 20;

/// GPU vertex format for paged terrain chunks (32 bytes, tightly packed).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct TerrainGpuVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

impl TerrainGpuVertex {
    /// Vertex buffer attributes for slot 0 (`position`, `normal`, `uv`).
    pub const ATTRIBS: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
        0 => Float32x3,
        1 => Float32x3,
        2 => Float32x2
    ];

    /// Standard `wgpu` vertex buffer layout matching [`TerrainGpuVertex`].
    #[must_use]
    pub const fn buffer_layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }
}

/// Unique identifier for a paged terrain chunk resident in the GPU pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TerrainPageId {
    pub cx: i32,
    pub cz: i32,
    pub lod: u8,
}

impl TerrainPageId {
    /// Construct a page identifier from chunk coordinates and LOD level.
    #[must_use]
    pub const fn new(cx: i32, cz: i32, lod: u8) -> Self {
        Self { cx, cz, lod }
    }
}

/// Axis-aligned world-space bounds for a terrain page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TerrainPageBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl TerrainPageBounds {
    /// Center of the bounding box.
    #[must_use]
    pub fn center(self) -> Vec3 {
        (Vec3::from_array(self.min) + Vec3::from_array(self.max)) * 0.5
    }
}

/// Per-page GPU instance metadata stored in the pooled instance buffer (64 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct TerrainPageInstance {
    /// World AABB min (`xyz`) and chunk world size (`w`).
    pub aabb_min_and_size: [f32; 4],
    /// World AABB max (`xyz`) and skirt depth (`w`).
    pub aabb_max_and_skirt: [f32; 4],
    /// `(cx, cz, lod, slot_index)`.
    pub page_meta: [i32; 4],
    /// `(vertex_count, index_count, first_vertex, first_index)`.
    pub draw_meta: [u32; 4],
}

/// Indirect indexed draw command matching `wgpu::RenderPass::draw_indexed_indirect` (20 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct DrawIndexedIndirectArgs {
    pub index_count: u32,
    pub instance_count: u32,
    pub first_index: u32,
    pub base_vertex: i32,
    pub first_instance: u32,
}

/// Borrowed staged chunk payload for zero-copy upload into [`TerrainGpuPager`].
#[derive(Clone, Copy, Debug)]
pub struct TerrainPageUpload<'a> {
    pub page_id: TerrainPageId,
    pub vertices: &'a [TerrainGpuVertex],
    pub indices: &'a [u32],
    pub bounds: TerrainPageBounds,
    pub chunk_size: f32,
    pub skirt_depth: f32,
}

/// Fixed-budget configuration for [`TerrainPagePool`] and [`TerrainGpuPager`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerrainGpuPagerConfig {
    /// Fixed number of pooled GPU buffer slots.
    pub max_slots: u32,
    /// Fixed vertex capacity per slot (sized for LOD 0 + skirts).
    pub max_vertices_per_slot: u32,
    /// Fixed index capacity per slot (sized for LOD 0 + skirts).
    pub max_indices_per_slot: u32,
    /// Maximum staged page uploads allowed per frame.
    pub max_uploads_per_frame: u32,
    /// Default horizontal distance beyond which pages are eligible for out-of-range LRU eviction.
    pub evict_distance: f32,
}

impl Default for TerrainGpuPagerConfig {
    fn default() -> Self {
        // Default sized for 32x32 quad chunks with 4-edge skirts:
        // vertices = 33*33 + 4*33 = 1221, indices = (32*32 + 4*32) * 6 = 6912.
        Self {
            max_slots: 128,
            max_vertices_per_slot: 1221,
            max_indices_per_slot: 6912,
            max_uploads_per_frame: 8,
            evict_distance: 184.0,
        }
    }
}

impl TerrainGpuPagerConfig {
    /// Total GPU buffer bytes allocated across vertex, index, instance, and indirect buffers.
    #[must_use]
    pub const fn total_buffer_bytes(self) -> u64 {
        self.vertex_buffer_bytes()
            + self.index_buffer_bytes()
            + self.instance_buffer_bytes()
            + self.indirect_buffer_bytes()
    }

    /// Total bytes of the pooled vertex buffer.
    #[must_use]
    pub const fn vertex_buffer_bytes(self) -> u64 {
        (self.max_slots as u64)
            * (self.max_vertices_per_slot as u64)
            * (size_of::<TerrainGpuVertex>() as u64)
    }

    /// Total bytes of the pooled index buffer.
    #[must_use]
    pub const fn index_buffer_bytes(self) -> u64 {
        (self.max_slots as u64) * (self.max_indices_per_slot as u64) * (size_of::<u32>() as u64)
    }

    /// Total bytes of the pooled instance metadata buffer.
    #[must_use]
    pub const fn instance_buffer_bytes(self) -> u64 {
        (self.max_slots as u64) * (size_of::<TerrainPageInstance>() as u64)
    }

    /// Total bytes of the indirect draw command buffer.
    #[must_use]
    pub const fn indirect_buffer_bytes(self) -> u64 {
        (self.max_slots as u64) * INDIRECT_DRAW_STRIDE
    }

    const fn sanitized(mut self) -> Self {
        if self.max_slots == 0 {
            self.max_slots = 1;
        }
        if self.max_vertices_per_slot == 0 {
            self.max_vertices_per_slot = 1;
        }
        if self.max_indices_per_slot == 0 {
            self.max_indices_per_slot = 1;
        }
        if !self.evict_distance.is_finite() || self.evict_distance < 0.0 {
            self.evict_distance = 0.0;
        }
        self
    }
}

/// Errors returned by terrain page staging and upload validation.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum TerrainPagingError {
    #[error("page vertex count ({actual}) exceeds fixed slot budget ({max})")]
    VertexBudgetExceeded { actual: usize, max: u32 },
    #[error("page index count ({actual}) exceeds fixed slot budget ({max})")]
    IndexBudgetExceeded { actual: usize, max: u32 },
    #[error("per-frame upload budget ({max}) exhausted")]
    UploadBudgetExceeded { max: u32 },
    #[error("page pool has no evictable slots available")]
    PoolExhausted,
}

/// Cumulative and per-frame diagnostics for [`TerrainPagePool`] / [`TerrainGpuPager`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerrainPagingStats {
    pub frame: u64,
    pub resident_pages: u32,
    pub free_slots: u32,
    pub visible_draws: u32,
    pub culled_pages: u32,
    pub uploads_this_frame: u32,
    pub total_uploads: u64,
    pub total_evictions: u64,
    pub slot_reuses: u64,
}

/// Concrete byte offsets and instance payload computed by [`TerrainPagePool::stage_upload`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotUploadPlan {
    pub slot: u32,
    pub vertex_byte_offset: u64,
    pub index_byte_offset: u64,
    pub instance_byte_offset: u64,
    pub instance: TerrainPageInstance,
    pub evicted: Option<TerrainPageId>,
    pub reused_slot: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct PageSlot {
    resident: Option<TerrainPageId>,
    bounds: TerrainPageBounds,
    vertex_count: u32,
    index_count: u32,
    last_used_frame: u64,
    ever_used: bool,
}

/// Window- and GPU-independent fixed-capacity slot pool, LRU evictor, and frustum-culled
/// draw command builder with zero per-frame heap allocations in steady state.
#[derive(Debug)]
pub struct TerrainPagePool {
    config: TerrainGpuPagerConfig,
    slots: Vec<PageSlot>,
    free_slots: Vec<u32>,
    /// Sorted by [`TerrainPageId`] inside fixed capacity `max_slots` for O(log N) lookup
    /// with zero heap allocation in steady state.
    resident_index: Vec<(TerrainPageId, u32)>,
    draw_commands: Vec<DrawIndexedIndirectArgs>,
    visible_slots: Vec<u32>,
    evicted_this_frame: Vec<TerrainPageId>,
    eviction_scratch: Vec<(u64, f32, TerrainPageId, u32)>,
    stats: TerrainPagingStats,
}

impl TerrainPagePool {
    /// Allocate all fixed-budget pool vectors once up front.
    #[must_use]
    pub fn new(config: TerrainGpuPagerConfig) -> Self {
        let config = config.sanitized();
        let cap = config.max_slots as usize;
        let slots = vec![PageSlot::default(); cap];
        let mut free_slots = Vec::with_capacity(cap);
        for s in (0..config.max_slots).rev() {
            free_slots.push(s);
        }
        Self {
            config,
            slots,
            free_slots,
            resident_index: Vec::with_capacity(cap),
            draw_commands: Vec::with_capacity(cap),
            visible_slots: Vec::with_capacity(cap),
            evicted_this_frame: Vec::with_capacity(cap),
            eviction_scratch: Vec::with_capacity(cap),
            stats: TerrainPagingStats {
                free_slots: config.max_slots,
                ..TerrainPagingStats::default()
            },
        }
    }

    /// Pool configuration.
    #[must_use]
    pub const fn config(&self) -> TerrainGpuPagerConfig {
        self.config
    }

    /// Latest pool statistics.
    #[must_use]
    pub const fn stats(&self) -> TerrainPagingStats {
        self.stats
    }

    /// Number of currently resident pages.
    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.resident_index.len()
    }

    /// Number of currently free slots.
    #[must_use]
    pub fn free_slot_count(&self) -> usize {
        self.free_slots.len()
    }

    /// Look up the GPU slot index currently holding `page_id`, if resident.
    #[must_use]
    pub fn slot_of(&self, page_id: TerrainPageId) -> Option<u32> {
        self.resident_index
            .binary_search_by_key(&page_id, |(id, _)| *id)
            .ok()
            .map(|idx| self.resident_index[idx].1)
    }

    /// Check whether `page_id` is currently resident.
    #[must_use]
    pub fn contains(&self, page_id: TerrainPageId) -> bool {
        self.slot_of(page_id).is_some()
    }

    /// Advance to the next frame without heap allocations.
    pub fn begin_frame(&mut self) {
        self.stats.frame += 1;
        self.stats.uploads_this_frame = 0;
        self.evicted_this_frame.clear();
    }

    /// Mark a resident page as touched on the current frame to keep it hot in LRU order.
    pub fn touch(&mut self, page_id: TerrainPageId) -> bool {
        if let Some(slot) = self.slot_of(page_id) {
            self.slots[slot as usize].last_used_frame = self.stats.frame;
            true
        } else {
            false
        }
    }

    /// Pages evicted during the current frame.
    #[must_use]
    pub fn evicted_this_frame(&self) -> &[TerrainPageId] {
        &self.evicted_this_frame
    }

    /// Compacted indirect draw commands built by the latest [`Self::build_draw_list`].
    #[must_use]
    pub fn draw_commands(&self) -> &[DrawIndexedIndirectArgs] {
        &self.draw_commands
    }

    /// Slot indices corresponding 1:1 with [`Self::draw_commands`].
    #[must_use]
    pub fn visible_slots(&self) -> &[u32] {
        &self.visible_slots
    }

    /// Explicitly evict `page_id`, returning its freed slot index to the pool.
    pub fn evict_page(&mut self, page_id: TerrainPageId) -> Option<u32> {
        let pos = self
            .resident_index
            .binary_search_by_key(&page_id, |(id, _)| *id)
            .ok()?;
        let (_, slot_idx) = self.resident_index.remove(pos);
        let slot = &mut self.slots[slot_idx as usize];
        slot.resident = None;
        slot.vertex_count = 0;
        slot.index_count = 0;
        self.free_slots.push(slot_idx);
        if self.evicted_this_frame.len() < self.evicted_this_frame.capacity() {
            self.evicted_this_frame.push(page_id);
        }
        self.stats.total_evictions += 1;
        self.sync_counts();
        Some(slot_idx)
    }

    /// Evict up to `max_evictions` resident pages whose horizontal XZ distance from `camera_pos`
    /// exceeds `max_distance`, ordered least-recently-used first (then farthest, then page id).
    pub fn evict_out_of_range(
        &mut self,
        camera_pos: Vec3,
        max_distance: f32,
        max_evictions: usize,
    ) -> &[TerrainPageId] {
        let start_len = self.evicted_this_frame.len();
        if max_evictions == 0 {
            return &self.evicted_this_frame[start_len..];
        }
        let limit = max_distance.max(0.0);
        self.eviction_scratch.clear();
        for &(page_id, slot_idx) in &self.resident_index {
            let slot = &self.slots[slot_idx as usize];
            let center = slot.bounds.center();
            let dist = (center.x - camera_pos.x).hypot(center.z - camera_pos.z);
            if dist > limit {
                self.eviction_scratch
                    .push((slot.last_used_frame, dist, page_id, slot_idx));
            }
        }
        self.eviction_scratch.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let to_evict = self.eviction_scratch.len().min(max_evictions);
        for i in 0..to_evict {
            let (_, _, page_id, _) = self.eviction_scratch[i];
            let _ = self.evict_page(page_id);
        }
        &self.evicted_this_frame[start_len..]
    }

    /// Reserve or reuse a fixed GPU slot for `upload` and compute exact buffer byte offsets.
    ///
    /// If the pool is full, the least-recently-used resident page is evicted and its slot is
    /// immediately reused with zero heap allocations.
    ///
    /// # Errors
    /// Returns [`TerrainPagingError`] if vertex/index budgets or the per-frame upload budget
    /// are exceeded.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    pub fn stage_upload(
        &mut self,
        upload: &TerrainPageUpload<'_>,
    ) -> Result<SlotUploadPlan, TerrainPagingError> {
        if upload.vertices.len() > self.config.max_vertices_per_slot as usize {
            return Err(TerrainPagingError::VertexBudgetExceeded {
                actual: upload.vertices.len(),
                max: self.config.max_vertices_per_slot,
            });
        }
        if upload.indices.len() > self.config.max_indices_per_slot as usize {
            return Err(TerrainPagingError::IndexBudgetExceeded {
                actual: upload.indices.len(),
                max: self.config.max_indices_per_slot,
            });
        }
        if self.stats.uploads_this_frame >= self.config.max_uploads_per_frame {
            return Err(TerrainPagingError::UploadBudgetExceeded {
                max: self.config.max_uploads_per_frame,
            });
        }

        let (slot_idx, evicted, reused_slot) = self.acquire_slot_for(upload.page_id)?;

        let is_new_entry = self.slots[slot_idx as usize].resident != Some(upload.page_id);
        if is_new_entry {
            let insert_pos = match self
                .resident_index
                .binary_search_by_key(&upload.page_id, |(id, _)| *id)
            {
                Ok(i) | Err(i) => i,
            };
            self.resident_index
                .insert(insert_pos, (upload.page_id, slot_idx));
        }

        let vertex_count = upload.vertices.len() as u32;
        let index_count = upload.indices.len() as u32;
        let slot = &mut self.slots[slot_idx as usize];
        slot.resident = Some(upload.page_id);
        slot.bounds = upload.bounds;
        slot.vertex_count = vertex_count;
        slot.index_count = index_count;
        slot.last_used_frame = self.stats.frame;
        slot.ever_used = true;

        if reused_slot {
            self.stats.slot_reuses += 1;
        }
        self.stats.uploads_this_frame += 1;
        self.stats.total_uploads += 1;
        self.sync_counts();

        Ok(self.make_upload_plan(slot_idx, upload, evicted, reused_slot))
    }

    fn acquire_slot_for(
        &mut self,
        page_id: TerrainPageId,
    ) -> Result<(u32, Option<TerrainPageId>, bool), TerrainPagingError> {
        if let Some(existing_slot) = self.slot_of(page_id) {
            return Ok((existing_slot, None, true));
        }
        if let Some(free_slot) = self.free_slots.pop() {
            let reused = self.slots[free_slot as usize].ever_used;
            return Ok((free_slot, None, reused));
        }
        let victim = self
            .resident_index
            .iter()
            .copied()
            .min_by(|(id_a, slot_a), (id_b, slot_b)| {
                self.slots[*slot_a as usize]
                    .last_used_frame
                    .cmp(&self.slots[*slot_b as usize].last_used_frame)
                    .then_with(|| id_a.cmp(id_b))
            })
            .ok_or(TerrainPagingError::PoolExhausted)?;
        let (victim_id, victim_slot) = victim;
        let _ = self.evict_page(victim_id);
        let popped = self
            .free_slots
            .pop()
            .ok_or(TerrainPagingError::PoolExhausted)?;
        debug_assert_eq!(popped, victim_slot);
        Ok((popped, Some(victim_id), true))
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    fn make_upload_plan(
        &self,
        slot_idx: u32,
        upload: &TerrainPageUpload<'_>,
        evicted: Option<TerrainPageId>,
        reused_slot: bool,
    ) -> SlotUploadPlan {
        let vertex_count = upload.vertices.len() as u32;
        let index_count = upload.indices.len() as u32;
        let first_vertex = slot_idx * self.config.max_vertices_per_slot;
        let first_index = slot_idx * self.config.max_indices_per_slot;
        let instance = TerrainPageInstance {
            aabb_min_and_size: [
                upload.bounds.min[0],
                upload.bounds.min[1],
                upload.bounds.min[2],
                upload.chunk_size,
            ],
            aabb_max_and_skirt: [
                upload.bounds.max[0],
                upload.bounds.max[1],
                upload.bounds.max[2],
                upload.skirt_depth,
            ],
            page_meta: [
                upload.page_id.cx,
                upload.page_id.cz,
                i32::from(upload.page_id.lod),
                slot_idx as i32,
            ],
            draw_meta: [vertex_count, index_count, first_vertex, first_index],
        };

        SlotUploadPlan {
            slot: slot_idx,
            vertex_byte_offset: u64::from(first_vertex) * (size_of::<TerrainGpuVertex>() as u64),
            index_byte_offset: u64::from(first_index) * (size_of::<u32>() as u64),
            instance_byte_offset: u64::from(slot_idx) * (size_of::<TerrainPageInstance>() as u64),
            instance,
            evicted,
            reused_slot,
        }
    }

    /// Build the compacted indirect draw command list for all resident pages that pass
    /// optional frustum culling (and optional `max_draw_distance` around `camera_pos`).
    ///
    /// Performs zero heap allocations in steady state and updates LRU timestamps for
    /// every visible page.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    pub fn build_draw_list(
        &mut self,
        view_proj: Option<Mat4>,
        camera_pos: Option<Vec3>,
    ) -> &[DrawIndexedIndirectArgs] {
        let planes = view_proj.map(extract_frustum_planes);
        let frame = self.stats.frame;
        self.draw_commands.clear();
        self.visible_slots.clear();
        let mut culled = 0u32;

        for i in 0..self.resident_index.len() {
            let (_, slot_idx) = self.resident_index[i];
            let slot = &mut self.slots[slot_idx as usize];
            if slot.index_count == 0 {
                continue;
            }
            let visible = match planes {
                Some(ref p) => aabb_in_frustum(p, slot.bounds),
                None => true,
            };
            let within_range = match camera_pos {
                Some(cam) if self.config.evict_distance > 0.0 => {
                    let c = slot.bounds.center();
                    (c.x - cam.x).hypot(c.z - cam.z) <= self.config.evict_distance
                }
                _ => true,
            };
            if visible && within_range {
                slot.last_used_frame = frame;
                self.visible_slots.push(slot_idx);
                self.draw_commands.push(DrawIndexedIndirectArgs {
                    index_count: slot.index_count,
                    instance_count: 1,
                    first_index: slot_idx * self.config.max_indices_per_slot,
                    base_vertex: (slot_idx * self.config.max_vertices_per_slot) as i32,
                    first_instance: slot_idx,
                });
            } else {
                culled += 1;
            }
        }

        self.stats.visible_draws = self.draw_commands.len() as u32;
        self.stats.culled_pages = culled;
        &self.draw_commands
    }

    #[allow(clippy::cast_possible_truncation)]
    fn sync_counts(&mut self) {
        self.stats.resident_pages = self.resident_index.len() as u32;
        self.stats.free_slots = self.free_slots.len() as u32;
    }
}

fn aabb_in_frustum(planes: &[[f32; 4]; 6], bounds: TerrainPageBounds) -> bool {
    for p in planes {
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

/// Pooled GPU terrain page cache owning fixed-budget vertex, index, instance, and indirect
/// draw buffers on a `wgpu::Device`.
pub struct TerrainGpuPager {
    pool: TerrainPagePool,
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    indirect_buffer: wgpu::Buffer,
}

impl TerrainGpuPager {
    /// Allocate fixed-budget pooled GPU buffers on `device`.
    #[must_use]
    pub fn new(device: &Device, config: TerrainGpuPagerConfig) -> Self {
        let pool = TerrainPagePool::new(config);
        let cfg = pool.config();
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Terrain page vertex pool"),
            size: cfg.vertex_buffer_bytes(),
            usage: wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Terrain page index pool"),
            size: cfg.index_buffer_bytes(),
            usage: wgpu::BufferUsages::INDEX
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Terrain page instance pool"),
            size: cfg.instance_buffer_bytes(),
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let indirect_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Terrain page indirect draws"),
            size: cfg.indirect_buffer_bytes(),
            usage: wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self {
            pool,
            vertex_buffer,
            index_buffer,
            instance_buffer,
            indirect_buffer,
        }
    }

    /// Start a new frame (resets per-frame upload counter and eviction log with zero allocations).
    pub fn begin_frame(&mut self) {
        self.pool.begin_frame();
    }

    /// Stage and upload a terrain page into its pooled GPU vertex/index/instance buffer slots.
    ///
    /// # Errors
    /// Returns [`TerrainPagingError`] if the page exceeds slot vertex/index limits or the
    /// per-frame upload budget.
    pub fn upload_page(
        &mut self,
        queue: &Queue,
        upload: &TerrainPageUpload<'_>,
    ) -> Result<SlotUploadPlan, TerrainPagingError> {
        let plan = self.pool.stage_upload(upload)?;
        if !upload.vertices.is_empty() {
            queue.write_buffer(
                &self.vertex_buffer,
                plan.vertex_byte_offset,
                bytemuck::cast_slice(upload.vertices),
            );
        }
        if !upload.indices.is_empty() {
            queue.write_buffer(
                &self.index_buffer,
                plan.index_byte_offset,
                bytemuck::cast_slice(upload.indices),
            );
        }
        queue.write_buffer(
            &self.instance_buffer,
            plan.instance_byte_offset,
            bytemuck::bytes_of(&plan.instance),
        );
        Ok(plan)
    }

    /// Explicitly evict a resident page and return its slot to the free list.
    pub fn evict_page(&mut self, page_id: TerrainPageId) -> Option<u32> {
        self.pool.evict_page(page_id)
    }

    /// Evict up to `max_evictions` LRU pages farther than `max_distance` from `camera_pos`.
    pub fn evict_out_of_range(
        &mut self,
        camera_pos: Vec3,
        max_distance: f32,
        max_evictions: usize,
    ) -> &[TerrainPageId] {
        self.pool
            .evict_out_of_range(camera_pos, max_distance, max_evictions)
    }

    /// Cull resident pages against optional `view_proj` / `camera_pos`, write the compacted
    /// indirect draw commands to [`Self::indirect_buffer`], and return the visible draw count.
    #[allow(clippy::cast_possible_truncation)]
    pub fn prepare_draws(
        &mut self,
        queue: &Queue,
        view_proj: Option<Mat4>,
        camera_pos: Option<Vec3>,
    ) -> u32 {
        let cmds = self.pool.build_draw_list(view_proj, camera_pos);
        if !cmds.is_empty() {
            queue.write_buffer(&self.indirect_buffer, 0, bytemuck::cast_slice(cmds));
        }
        cmds.len() as u32
    }

    /// Bind pooled vertex/index buffers and issue portable indexed draws for every visible page.
    pub fn record_draw_indexed<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let cmds = self.pool.draw_commands();
        if cmds.is_empty() {
            return;
        }
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        for cmd in cmds {
            pass.draw_indexed(
                cmd.first_index..(cmd.first_index + cmd.index_count),
                cmd.base_vertex,
                cmd.first_instance..(cmd.first_instance + cmd.instance_count),
            );
        }
    }

    /// Bind pooled vertex/index buffers and issue `draw_indexed_indirect` calls from
    /// [`Self::indirect_buffer`] for every visible page prepared by [`Self::prepare_draws`].
    pub fn record_draw_indexed_indirect<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let count = self.pool.draw_commands().len();
        if count == 0 {
            return;
        }
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        for i in 0..count {
            pass.draw_indexed_indirect(&self.indirect_buffer, (i as u64) * INDIRECT_DRAW_STRIDE);
        }
    }

    /// Read-only access to the underlying CPU slot pool.
    #[must_use]
    pub const fn pool(&self) -> &TerrainPagePool {
        &self.pool
    }

    /// Active pager configuration.
    #[must_use]
    pub const fn config(&self) -> TerrainGpuPagerConfig {
        self.pool.config()
    }

    /// Latest paging statistics.
    #[must_use]
    pub const fn stats(&self) -> TerrainPagingStats {
        self.pool.stats()
    }

    /// Compacted indirect draw commands prepared on the latest frame.
    #[must_use]
    pub fn draw_commands(&self) -> &[DrawIndexedIndirectArgs] {
        self.pool.draw_commands()
    }

    /// Pooled GPU vertex buffer.
    #[must_use]
    pub const fn vertex_buffer(&self) -> &wgpu::Buffer {
        &self.vertex_buffer
    }

    /// Pooled GPU index buffer (`Uint32`).
    #[must_use]
    pub const fn index_buffer(&self) -> &wgpu::Buffer {
        &self.index_buffer
    }

    /// Pooled GPU per-page instance metadata buffer.
    #[must_use]
    pub const fn instance_buffer(&self) -> &wgpu::Buffer {
        &self.instance_buffer
    }

    /// Compacted GPU indirect draw command buffer (`DrawIndexedIndirectArgs` array).
    #[must_use]
    pub const fn indirect_buffer(&self) -> &wgpu::Buffer {
        &self.indirect_buffer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_quad_page(
        cx: i32,
        cz: i32,
        lod: u8,
        chunk_size: f32,
    ) -> (Vec<TerrainGpuVertex>, Vec<u32>, TerrainPageBounds) {
        #[allow(clippy::cast_precision_loss)]
        let x0 = cx as f32 * chunk_size;
        #[allow(clippy::cast_precision_loss)]
        let z0 = cz as f32 * chunk_size;
        let x1 = x0 + chunk_size;
        let z1 = z0 + chunk_size;
        let y = f32::from(lod);
        let verts = vec![
            TerrainGpuVertex {
                position: [x0, y, z0],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0, 0.0],
            },
            TerrainGpuVertex {
                position: [x1, y, z0],
                normal: [0.0, 1.0, 0.0],
                uv: [1.0, 0.0],
            },
            TerrainGpuVertex {
                position: [x1, y, z1],
                normal: [0.0, 1.0, 0.0],
                uv: [1.0, 1.0],
            },
            TerrainGpuVertex {
                position: [x0, y, z1],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0, 1.0],
            },
        ];
        let indices = vec![0, 3, 2, 0, 2, 1];
        let bounds = TerrainPageBounds {
            min: [x0, y - 2.0, z0],
            max: [x1, y + 2.0, z1],
        };
        (verts, indices, bounds)
    }

    #[test]
    fn gpu_struct_layouts_match_wgsl_and_indirect_spec() {
        assert_eq!(size_of::<TerrainGpuVertex>(), 32);
        assert_eq!(size_of::<TerrainPageInstance>(), 64);
        assert_eq!(size_of::<DrawIndexedIndirectArgs>(), 20);
        assert_eq!(
            u64::try_from(size_of::<DrawIndexedIndirectArgs>()).unwrap(),
            INDIRECT_DRAW_STRIDE
        );

        let cfg = TerrainGpuPagerConfig {
            max_slots: 16,
            max_vertices_per_slot: 64,
            max_indices_per_slot: 128,
            max_uploads_per_frame: 4,
            evict_distance: 100.0,
        };
        assert_eq!(cfg.vertex_buffer_bytes(), 16 * 64 * 32);
        assert_eq!(cfg.index_buffer_bytes(), 16 * 128 * 4);
        assert_eq!(cfg.instance_buffer_bytes(), 16 * 64);
        assert_eq!(cfg.indirect_buffer_bytes(), 16 * 20);
    }

    #[test]
    fn pool_reuses_freed_slots_and_evicts_lru_without_reallocating() {
        let cfg = TerrainGpuPagerConfig {
            max_slots: 3,
            max_vertices_per_slot: 16,
            max_indices_per_slot: 24,
            max_uploads_per_frame: 4,
            evict_distance: 200.0,
        };
        let mut pool = TerrainPagePool::new(cfg);

        // Capture internal buffer pointers & capacities to prove zero heap allocations in steady state.
        let free_ptr = pool.free_slots.as_ptr();
        let res_ptr = pool.resident_index.as_ptr();
        let draw_ptr = pool.draw_commands.as_ptr();
        let vis_ptr = pool.visible_slots.as_ptr();
        let evict_ptr = pool.evicted_this_frame.as_ptr();
        let scratch_ptr = pool.eviction_scratch.as_ptr();

        // Fill all 3 slots across frames 1..=3.
        for i in 0..3 {
            pool.begin_frame();
            let (verts, idx, bounds) = sample_quad_page(i, 0, 0, 16.0);
            let plan = pool
                .stage_upload(&TerrainPageUpload {
                    page_id: TerrainPageId::new(i, 0, 0),
                    vertices: &verts,
                    indices: &idx,
                    bounds,
                    chunk_size: 16.0,
                    skirt_depth: 2.0,
                })
                .unwrap();
            assert_eq!(plan.slot, u32::try_from(i).unwrap());
            assert_eq!(plan.evicted, None);
            assert!(!plan.reused_slot);
        }
        assert_eq!(pool.resident_count(), 3);
        assert_eq!(pool.free_slot_count(), 0);

        // Touch page (0, 0, 0) on frame 4 so page (1, 0, 0) becomes the oldest LRU entry.
        pool.begin_frame();
        assert!(pool.touch(TerrainPageId::new(0, 0, 0)));

        // Upload page (3, 0, 0): must evict LRU page (1, 0, 0) and reuse its exact slot (slot 1)!
        let (verts, idx, bounds) = sample_quad_page(3, 0, 0, 16.0);
        let plan = pool
            .stage_upload(&TerrainPageUpload {
                page_id: TerrainPageId::new(3, 0, 0),
                vertices: &verts,
                indices: &idx,
                bounds,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            })
            .unwrap();
        assert_eq!(plan.evicted, Some(TerrainPageId::new(1, 0, 0)));
        assert_eq!(plan.slot, 1);
        assert!(plan.reused_slot);
        assert!(!pool.contains(TerrainPageId::new(1, 0, 0)));
        assert!(pool.contains(TerrainPageId::new(3, 0, 0)));
        assert_eq!(pool.stats().slot_reuses, 1);
        assert_eq!(pool.stats().total_evictions, 1);

        // Explicitly evict page (2, 0, 0) and verify next upload reuses slot 2.
        assert_eq!(pool.evict_page(TerrainPageId::new(2, 0, 0)), Some(2));
        let (verts4, idx4, bounds4) = sample_quad_page(4, 0, 1, 16.0);
        let plan4 = pool
            .stage_upload(&TerrainPageUpload {
                page_id: TerrainPageId::new(4, 0, 1),
                vertices: &verts4,
                indices: &idx4,
                bounds: bounds4,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            })
            .unwrap();
        assert_eq!(plan4.slot, 2);
        assert!(plan4.reused_slot);

        // Run 200 churn frames of out-of-range eviction, upload, and draw list building.
        for step in 0..200 {
            pool.begin_frame();
            let _ = pool.evict_out_of_range(Vec3::new(10_000.0, 0.0, 0.0), 50.0, 1);
            let (v, ix, b) = sample_quad_page(10 + step, 0, 0, 16.0);
            let _ = pool
                .stage_upload(&TerrainPageUpload {
                    page_id: TerrainPageId::new(10 + step, 0, 0),
                    vertices: &v,
                    indices: &ix,
                    bounds: b,
                    chunk_size: 16.0,
                    skirt_depth: 2.0,
                })
                .unwrap();
            let _ = pool.build_draw_list(None, None);
        }

        // Prove ZERO reallocations across all preallocated steady-state buffers!
        assert_eq!(pool.free_slots.as_ptr(), free_ptr);
        assert_eq!(pool.resident_index.as_ptr(), res_ptr);
        assert_eq!(pool.draw_commands.as_ptr(), draw_ptr);
        assert_eq!(pool.visible_slots.as_ptr(), vis_ptr);
        assert_eq!(pool.evicted_this_frame.as_ptr(), evict_ptr);
        assert_eq!(pool.eviction_scratch.as_ptr(), scratch_ptr);
    }

    #[test]
    fn pool_enforces_vertex_index_and_upload_budgets() {
        let mut pool = TerrainPagePool::new(TerrainGpuPagerConfig {
            max_slots: 4,
            max_vertices_per_slot: 4,
            max_indices_per_slot: 6,
            max_uploads_per_frame: 1,
            evict_distance: 100.0,
        });
        pool.begin_frame();
        let (mut verts, mut idx, bounds) = sample_quad_page(0, 0, 0, 16.0);
        verts.push(TerrainGpuVertex::default());
        assert_eq!(
            pool.stage_upload(&TerrainPageUpload {
                page_id: TerrainPageId::new(0, 0, 0),
                vertices: &verts,
                indices: &idx,
                bounds,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            }),
            Err(TerrainPagingError::VertexBudgetExceeded { actual: 5, max: 4 })
        );
        verts.pop();
        idx.push(0);
        assert_eq!(
            pool.stage_upload(&TerrainPageUpload {
                page_id: TerrainPageId::new(0, 0, 0),
                vertices: &verts,
                indices: &idx,
                bounds,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            }),
            Err(TerrainPagingError::IndexBudgetExceeded { actual: 7, max: 6 })
        );
        idx.pop();

        // First upload succeeds; second upload in the same frame hits the per-frame budget.
        assert!(
            pool.stage_upload(&TerrainPageUpload {
                page_id: TerrainPageId::new(0, 0, 0),
                vertices: &verts,
                indices: &idx,
                bounds,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            })
            .is_ok()
        );
        assert_eq!(
            pool.stage_upload(&TerrainPageUpload {
                page_id: TerrainPageId::new(1, 0, 0),
                vertices: &verts,
                indices: &idx,
                bounds,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            }),
            Err(TerrainPagingError::UploadBudgetExceeded { max: 1 })
        );
    }

    #[test]
    fn pool_frustum_culling_and_indirect_draw_offsets_are_exact() {
        let cfg = TerrainGpuPagerConfig {
            max_slots: 8,
            max_vertices_per_slot: 32,
            max_indices_per_slot: 48,
            max_uploads_per_frame: 8,
            evict_distance: 200.0,
        };
        let mut pool = TerrainPagePool::new(cfg);
        pool.begin_frame();

        // Upload one page in front of camera (-Z) and one behind camera (+Z).
        let front_id = TerrainPageId::new(0, -2, 0);
        let back_id = TerrainPageId::new(0, 2, 0);
        let (vf, if_, bf) = sample_quad_page(0, -2, 0, 16.0);
        let (vb, ib, bb) = sample_quad_page(0, 2, 0, 16.0);

        let plan_front = pool
            .stage_upload(&TerrainPageUpload {
                page_id: front_id,
                vertices: &vf,
                indices: &if_,
                bounds: bf,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            })
            .unwrap();
        let _plan_back = pool
            .stage_upload(&TerrainPageUpload {
                page_id: back_id,
                vertices: &vb,
                indices: &ib,
                bounds: bb,
                chunk_size: 16.0,
                skirt_depth: 2.0,
            })
            .unwrap();

        let eye = Vec3::new(8.0, 10.0, 0.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::new(8.0, 0.0, -40.0), Vec3::Y);
        let proj = glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.5,
            200.0,
        );
        let vp = proj * view;

        let draws = pool.build_draw_list(Some(vp), Some(eye));
        assert_eq!(draws.len(), 1);
        let first_draw = draws[0];
        assert_eq!(pool.stats().culled_pages, 1);
        assert_eq!(
            first_draw,
            DrawIndexedIndirectArgs {
                index_count: 6,
                instance_count: 1,
                first_index: plan_front.slot * cfg.max_indices_per_slot,
                base_vertex: i32::try_from(plan_front.slot * cfg.max_vertices_per_slot).unwrap(),
                first_instance: plan_front.slot,
            }
        );

        // Out-of-range LRU eviction removes pages beyond threshold.
        pool.begin_frame();
        let evicted = pool.evict_out_of_range(Vec3::new(8.0, 0.0, -24.0), 30.0, 4);
        assert_eq!(evicted, &[back_id]);
        assert!(pool.contains(front_id));
        assert!(!pool.contains(back_id));
    }

    fn readback_indirect_cmds(
        device: &Device,
        queue: &Queue,
        src: &wgpu::Buffer,
        size: u64,
    ) -> Vec<DrawIndexedIndirectArgs> {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Terrain indirect readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(src, 0, &staging, 0, size);
        queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let out = bytemuck::cast_slice::<u8, DrawIndexedIndirectArgs>(&data).to_vec();
        drop(data);
        staging.unmap();
        out
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn gpu_terrain_pager_uploads_reuses_slots_and_prepares_indirect_draws() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();

        let cfg = TerrainGpuPagerConfig {
            max_slots: 2,
            max_vertices_per_slot: 16,
            max_indices_per_slot: 24,
            max_uploads_per_frame: 4,
            evict_distance: 200.0,
        };
        let mut pager = TerrainGpuPager::new(&device, cfg);

        pager.begin_frame();
        let p0 = TerrainPageId::new(0, -2, 0);
        let p1 = TerrainPageId::new(1, -2, 0);
        let (v0, i0, b0) = sample_quad_page(0, -2, 0, 16.0);
        let (v1, i1, b1) = sample_quad_page(1, -2, 0, 16.0);
        let plan0 = pager
            .upload_page(
                &queue,
                &TerrainPageUpload {
                    page_id: p0,
                    vertices: &v0,
                    indices: &i0,
                    bounds: b0,
                    chunk_size: 16.0,
                    skirt_depth: 2.0,
                },
            )
            .unwrap();
        let plan1 = pager
            .upload_page(
                &queue,
                &TerrainPageUpload {
                    page_id: p1,
                    vertices: &v1,
                    indices: &i1,
                    bounds: b1,
                    chunk_size: 16.0,
                    skirt_depth: 2.0,
                },
            )
            .unwrap();
        assert_eq!(plan0.slot, 0);
        assert_eq!(plan1.slot, 1);

        pager.begin_frame();
        let eye = Vec3::new(16.0, 12.0, 8.0);
        let view_front =
            glam::camera::rh::view::look_at_mat4(eye, Vec3::new(16.0, 0.0, -32.0), Vec3::Y);
        let proj = glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.5,
            200.0,
        );
        assert_eq!(
            pager.prepare_draws(&queue, Some(proj * view_front), Some(eye)),
            2
        );

        // Evict p0 and upload p2 into reused slot 0 on the GPU.
        pager.begin_frame();
        assert_eq!(pager.evict_page(p0), Some(0));
        let p2 = TerrainPageId::new(-1, -2, 1);
        let (v2, i2, b2) = sample_quad_page(-1, -2, 1, 16.0);
        let plan2 = pager
            .upload_page(
                &queue,
                &TerrainPageUpload {
                    page_id: p2,
                    vertices: &v2,
                    indices: &i2,
                    bounds: b2,
                    chunk_size: 16.0,
                    skirt_depth: 2.0,
                },
            )
            .unwrap();
        assert_eq!(plan2.slot, 0);
        assert!(plan2.reused_slot);
        assert_eq!(
            pager.prepare_draws(&queue, Some(proj * view_front), Some(eye)),
            2
        );

        let gpu_cmds = readback_indirect_cmds(
            &device,
            &queue,
            pager.indirect_buffer(),
            cfg.indirect_buffer_bytes(),
        );
        assert_eq!(gpu_cmds.as_slice(), pager.draw_commands());
        assert_eq!(gpu_cmds[0].index_count, 6);
        assert_eq!(gpu_cmds[0].instance_count, 1);

        // Turn camera 180 degrees away -> 0 visible draws!
        let view_away =
            glam::camera::rh::view::look_at_mat4(eye, Vec3::new(16.0, 0.0, 64.0), Vec3::Y);
        assert_eq!(
            pager.prepare_draws(&queue, Some(proj * view_away), Some(eye)),
            0
        );
    }
}
