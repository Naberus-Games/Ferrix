//! Streaming Virtual Texturing (SVT): indirection page table, LRU physical tile
//! atlas cache, mip fallback propagation, and GPU feedback-buffer tile requests.

use bytemuck::{Pod, Zeroable};
use std::collections::BTreeMap;
use wgpu::{Device, Queue};

/// Identifies one virtual texture tile at `(x, y)` in mip level `mip`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageId {
    pub x: u16,
    pub y: u16,
    pub mip: u8,
}

impl PageId {
    /// Pack into the 32-bit GPU feedback format (`x:12 | y:12 | mip:8`).
    #[must_use]
    pub fn pack(self) -> u32 {
        (u32::from(self.x) & 0xFFF)
            | ((u32::from(self.y) & 0xFFF) << 12)
            | (u32::from(self.mip) << 24)
    }

    /// Unpack from the 32-bit GPU feedback format.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub const fn unpack(word: u32) -> Self {
        Self {
            x: (word & 0xFFF) as u16,
            y: ((word >> 12) & 0xFFF) as u16,
            mip: (word >> 24) as u8,
        }
    }
}

/// Configuration for a streaming virtual texture and its physical GPU tile cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualTexConfig {
    /// Tile width & height in texels (e.g. `64` or `128`).
    pub tile_size: u32,
    /// Number of virtual pages along X at mip 0 (power of two).
    pub virtual_pages_x: u32,
    /// Number of virtual pages along Y at mip 0 (power of two).
    pub virtual_pages_y: u32,
    /// Physical atlas capacity in tiles along X.
    pub physical_tiles_x: u32,
    /// Physical atlas capacity in tiles along Y.
    pub physical_tiles_y: u32,
    /// Maximum feedback requests recorded per frame.
    pub max_feedback: u32,
}

impl Default for VirtualTexConfig {
    fn default() -> Self {
        Self {
            tile_size: 128,
            virtual_pages_x: 128,
            virtual_pages_y: 128,
            physical_tiles_x: 16,
            physical_tiles_y: 16,
            max_feedback: 256,
        }
    }
}

impl VirtualTexConfig {
    /// Number of mip levels in the virtual page table (down to 1x1 root page).
    #[must_use]
    pub fn mip_count(self) -> u32 {
        self.virtual_pages_x
            .max(self.virtual_pages_y)
            .max(1)
            .ilog2()
            + 1
    }

    #[must_use]
    pub fn pages_at_mip(self, mip: u32) -> (u32, u32) {
        (
            (self.virtual_pages_x >> mip).max(1),
            (self.virtual_pages_y >> mip).max(1),
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct PhysicalSlot {
    x: u16,
    y: u16,
    resident: Option<PageId>,
    last_used_frame: u64,
    pinned: bool,
}

/// CPU-side LRU physical tile allocator & page-table builder (window/GPU independent).
#[derive(Debug)]
pub struct PageCache {
    config: VirtualTexConfig,
    slots: Vec<PhysicalSlot>,
    page_to_slot: BTreeMap<PageId, usize>,
    frame: u64,
}

impl PageCache {
    /// Construct an empty physical tile cache for `config`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn new(config: VirtualTexConfig) -> Self {
        let mut slots =
            Vec::with_capacity((config.physical_tiles_x * config.physical_tiles_y) as usize);
        for y in 0..config.physical_tiles_y {
            for x in 0..config.physical_tiles_x {
                slots.push(PhysicalSlot {
                    x: x as u16,
                    y: y as u16,
                    resident: None,
                    last_used_frame: 0,
                    pinned: false,
                });
            }
        }
        Self {
            config,
            slots,
            page_to_slot: BTreeMap::new(),
            frame: 0,
        }
    }

    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// Number of currently resident pages in the physical tile cache.
    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.page_to_slot.len()
    }

    /// Check whether `page` is currently resident in the physical cache.
    #[must_use]
    pub fn contains(&self, page: PageId) -> bool {
        self.page_to_slot.contains_key(&page)
    }

    /// Allocate or touch a physical tile slot `(phys_x, phys_y)` for `page`, evicting the
    /// least-recently-used non-pinned tile if the cache is full. Returns `(phys_x, phys_y, newly_allocated)`.
    ///
    /// # Errors
    /// Returns an error if all slots are pinned and the cache is full.
    pub fn allocate(&mut self, page: PageId, pinned: bool) -> Result<(u16, u16, bool), String> {
        if let Some(&idx) = self.page_to_slot.get(&page) {
            self.slots[idx].last_used_frame = self.frame;
            self.slots[idx].pinned |= pinned;
            return Ok((self.slots[idx].x, self.slots[idx].y, false));
        }

        let target_idx = self
            .slots
            .iter()
            .position(|s| s.resident.is_none())
            .or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.pinned)
                    .min_by_key(|(_, s)| s.last_used_frame)
                    .map(|(i, _)| i)
            })
            .ok_or("physical tile cache is full of pinned tiles")?;

        if let Some(evicted) = self.slots[target_idx].resident.take() {
            self.page_to_slot.remove(&evicted);
        }
        self.slots[target_idx].resident = Some(page);
        self.slots[target_idx].last_used_frame = self.frame;
        self.slots[target_idx].pinned = pinned;
        self.page_to_slot.insert(page, target_idx);
        Ok((self.slots[target_idx].x, self.slots[target_idx].y, true))
    }

    /// Build the indirection page table entries for mip level `mip`, automatically falling
    /// back to the finest resident ancestor mip so sampling never reads an invalid tile.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn build_page_table_mip(&self, mip: u32) -> Vec<u32> {
        let mips = self.config.mip_count();
        let (w, h) = self.config.pages_at_mip(mip);
        let mut out = vec![0u32; (w * h) as usize];
        for py in 0..h {
            for px in 0..w {
                let mut cur_x = px;
                let mut cur_y = py;
                let mut entry = 0u32;
                for m in mip..mips {
                    let pid = PageId {
                        x: cur_x as u16,
                        y: cur_y as u16,
                        mip: m as u8,
                    };
                    if let Some(&slot_idx) = self.page_to_slot.get(&pid) {
                        let slot = self.slots[slot_idx];
                        entry = (u32::from(slot.x) & 0xFFF)
                            | ((u32::from(slot.y) & 0xFFF) << 12)
                            | ((m & 0x7F) << 24)
                            | (1u32 << 31);
                        break;
                    }
                    cur_x >>= 1;
                    cur_y >>= 1;
                }
                out[(py * w + px) as usize] = entry;
            }
        }
        out
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct VtUniforms {
    virtual_info: [u32; 4],
    physical_info: [u32; 4],
    sample_uv: [f32; 4],
}

/// GPU Streaming Virtual Texture system owning the indirection page table, physical tile
/// atlas, LRU page cache, and GPU feedback request buffer.
pub struct VirtualTextureSystem {
    config: VirtualTexConfig,
    cache: PageCache,
    page_table: wgpu::Texture,
    page_table_view: wgpu::TextureView,
    physical_atlas: wgpu::Texture,
    physical_atlas_view: wgpu::TextureView,
    feedback_buf: wgpu::Buffer,
    uniforms: wgpu::Buffer,
    probe_out: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    bind_group: wgpu::BindGroup,
}

impl VirtualTextureSystem {
    /// Allocate GPU page table, physical tile atlas, and feedback compute pipeline.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn new(device: &Device, config: VirtualTexConfig) -> Self {
        let mips = config.mip_count();
        let page_table = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SVT page table"),
            size: wgpu::Extent3d {
                width: config.virtual_pages_x.max(1),
                height: config.virtual_pages_y.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let page_table_view = page_table.create_view(&wgpu::TextureViewDescriptor::default());

        let physical_atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SVT physical tile atlas"),
            size: wgpu::Extent3d {
                width: (config.physical_tiles_x * config.tile_size).max(1),
                height: (config.physical_tiles_y * config.tile_size).max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let physical_atlas_view =
            physical_atlas.create_view(&wgpu::TextureViewDescriptor::default());

        let feedback_bytes = u64::from(1 + config.max_feedback) * 4;
        let feedback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("SVT feedback buffer"),
            size: feedback_bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("SVT uniforms"),
            size: std::mem::size_of::<VtUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let probe_out = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("SVT probe output"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let shader = device.create_shader_module(wgpu::include_wgsl!("vtex.wgsl"));
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("SVT layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("SVT pipeline layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("SVT probe"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("resolve_probe"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("SVT bind group"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&page_table_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&physical_atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: feedback_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: probe_out.as_entire_binding(),
                },
            ],
        });

        Self {
            config,
            cache: PageCache::new(config),
            page_table,
            page_table_view,
            physical_atlas,
            physical_atlas_view,
            feedback_buf,
            uniforms,
            probe_out,
            pipeline,
            bind_group,
        }
    }

    /// Stream one `tile_size x tile_size` RGBA8 tile into the physical atlas and update
    /// the GPU indirection page table (including fallback propagation).
    ///
    /// # Errors
    /// Returns an error if `rgba` does not match `tile_size * tile_size * 4` or the cache is full of pinned tiles.
    pub fn upload_tile(
        &mut self,
        queue: &Queue,
        page: PageId,
        rgba: &[u8],
        pinned: bool,
    ) -> Result<(u16, u16), String> {
        let expected = (self.config.tile_size * self.config.tile_size * 4) as usize;
        if rgba.len() != expected {
            return Err(format!(
                "expected {expected} RGBA bytes, got {}",
                rgba.len()
            ));
        }
        let (px, py, _) = self.cache.allocate(page, pinned)?;
        let ts = self.config.tile_size;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.physical_atlas,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: u32::from(px) * ts,
                    y: u32::from(py) * ts,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ts * 4),
                rows_per_image: Some(ts),
            },
            wgpu::Extent3d {
                width: ts,
                height: ts,
                depth_or_array_layers: 1,
            },
        );
        self.sync_page_table(queue);
        Ok((px, py))
    }

    /// Upload all indirection page table mip levels to the GPU.
    pub fn sync_page_table(&self, queue: &Queue) {
        for mip in 0..self.config.mip_count() {
            let (w, h) = self.config.pages_at_mip(mip);
            let data = self.cache.build_page_table_mip(mip);
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.page_table,
                    mip_level: mip,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&data),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    /// Sample the virtual texture on the GPU at `uv` and `requested_mip`, returning
    /// `(sampled_rgba, requested_missing_pages)` for tests and verification.
    ///
    /// # Errors
    /// Returns GPU polling or readback errors.
    pub fn probe_and_read_feedback(
        &mut self,
        device: &Device,
        queue: &Queue,
        uv: [f32; 2],
        requested_mip: u32,
    ) -> Result<([f32; 4], Vec<PageId>), String> {
        self.cache.begin_frame();
        let u = VtUniforms {
            virtual_info: [
                self.config.virtual_pages_x,
                self.config.virtual_pages_y,
                self.config.tile_size,
                self.config.mip_count(),
            ],
            physical_info: [
                self.config.physical_tiles_x,
                self.config.physical_tiles_y,
                self.config.max_feedback,
                requested_mip,
            ],
            sample_uv: [uv[0], uv[1], 0.0, 0.0],
        };
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        queue.write_buffer(&self.feedback_buf, 0, bytemuck::bytes_of(&0u32));

        let fb_size = u64::from(1 + self.config.max_feedback) * 4;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("SVT probe readback"),
            size: 16 + fb_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("SVT probe"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        enc.copy_buffer_to_buffer(&self.probe_out, 0, &staging, 0, 16);
        enc.copy_buffer_to_buffer(&self.feedback_buf, 0, &staging, 16, fb_size);
        queue.submit([enc.finish()]);

        let (tx, rx) = std::sync::mpsc::channel();
        staging.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let data = staging
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let color: [f32; 4] = *bytemuck::from_bytes(&data[..16]);
        let words: &[u32] = bytemuck::cast_slice(&data[16..]);
        let count = words[0].min(self.config.max_feedback) as usize;
        let requests = words[1..=count]
            .iter()
            .map(|&w| PageId::unpack(w))
            .collect();
        drop(data);
        staging.unmap();
        Ok((color, requests))
    }

    #[must_use]
    pub fn page_table_view(&self) -> &wgpu::TextureView {
        &self.page_table_view
    }

    #[must_use]
    pub fn physical_atlas_view(&self) -> &wgpu::TextureView {
        &self.physical_atlas_view
    }

    #[must_use]
    pub const fn cache(&self) -> &PageCache {
        &self.cache
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_cache_evicts_oldest_non_pinned_and_propagates_fallback() {
        let cfg = VirtualTexConfig {
            tile_size: 32,
            virtual_pages_x: 8,
            virtual_pages_y: 8,
            physical_tiles_x: 2,
            physical_tiles_y: 1, // only 2 physical slots
            max_feedback: 16,
        };
        let mut cache = PageCache::new(cfg);
        let root = PageId { x: 0, y: 0, mip: 3 };
        cache.begin_frame();
        cache.allocate(root, true).unwrap();

        let p1 = PageId { x: 1, y: 0, mip: 0 };
        let p2 = PageId { x: 2, y: 0, mip: 0 };
        cache.begin_frame();
        cache.allocate(p1, false).unwrap();
        cache.begin_frame();
        cache.allocate(p2, false).unwrap();

        // Root stays pinned; p1 was evicted to make room for p2.
        assert!(cache.contains(root));
        assert!(!cache.contains(p1));
        assert!(cache.contains(p2));

        // Mip 0 page table falls back to root (mip 3) for non-resident p1, and exact mip 0 for p2.
        let mip0 = cache.build_page_table_mip(0);
        assert_eq!((mip0[1] >> 24) & 0x7F, 3);
        assert_eq!((mip0[2] >> 24) & 0x7F, 0);
    }

    #[test]
    #[ignore = "requires compute and a GPU adapter"]
    fn gpu_virtual_texture_feedback_streams_and_samples_tiles() {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (_, device, queue) =
            pollster::block_on(crate::adapter::connect(&instance, None)).unwrap();

        let cfg = VirtualTexConfig {
            tile_size: 32,
            virtual_pages_x: 8,
            virtual_pages_y: 8,
            physical_tiles_x: 4,
            physical_tiles_y: 4,
            max_feedback: 32,
        };
        let mut vt = VirtualTextureSystem::new(&device, cfg);

        // Pin coarsest fallback mip (mip 3, 1x1 page) with solid blue.
        let blue_tile: Vec<u8> = [0u8, 0, 255, 255].repeat((32 * 32) as usize);
        vt.upload_tile(&queue, PageId { x: 0, y: 0, mip: 3 }, &blue_tile, true)
            .unwrap();

        // Frame 1: sample UV (0.3125, 0.3125) -> page (2, 2, mip 0) is not resident yet.
        // Shader returns blue fallback AND emits feedback request for PageId(2, 2, 0)!
        let (c1, reqs1) = vt
            .probe_and_read_feedback(&device, &queue, [0.3125, 0.3125], 0)
            .unwrap();
        assert!(
            c1[2] > 0.9 && c1[1] < 0.1,
            "expected blue fallback, got {c1:?}"
        );
        assert_eq!(reqs1, vec![PageId { x: 2, y: 2, mip: 0 }]);

        // Stream requested tile (solid green) into the physical atlas.
        let green_tile: Vec<u8> = [0u8, 255, 0, 255].repeat((32 * 32) as usize);
        vt.upload_tile(&queue, reqs1[0], &green_tile, false)
            .unwrap();

        // Frame 2: exact same UV now resolves the resident green tile with zero missing-page feedback!
        let (c2, reqs2) = vt
            .probe_and_read_feedback(&device, &queue, [0.3125, 0.3125], 0)
            .unwrap();
        assert!(
            c2[1] > 0.9 && c2[2] < 0.1,
            "expected streamed green tile, got {c2:?}"
        );
        assert!(
            reqs2.is_empty(),
            "expected zero feedback after streaming, got {reqs2:?}"
        );
    }
}
