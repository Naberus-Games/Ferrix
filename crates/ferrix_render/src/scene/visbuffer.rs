//! Multi-instance 64-bit `Rg32Uint` Visibility Buffer + 1-bounce temporal/spatial `ReSTIR` diffuse GI
//! pass for [`super::SceneRenderer`] when [`super::SceneRenderMode::RtOnly`] is active.

use super::{
    MeshRange, PrimitiveShape, SceneEnvironment, SceneLight, SceneObject, Vertex,
    device_supports_hardware_ray_query,
};
use crate::{DEPTH, FRAME_SLOTS, MAX_SCENE_ENTITIES, geometry};
use bytemuck::{Pod, Zeroable};
use ferrix_core::prelude::{Mat4, Vec3};
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};
use wgpu::{Device, Queue, TextureFormat, TextureView, util::DeviceExt as _};

/// `Rg32Uint` format storing 64-bit `(lo, hi)` visibility IDs.
const VIS_ID_FORMAT: TextureFormat = TextureFormat::Rg32Uint;
/// High-word clear sentinel encoding `local_triangle = 255` (background), matching `crate::visibility::decode`.
pub(crate) const VIS_BACKGROUND_HI: u32 = 255 << 16;

const INITIAL_INSTANCE_CAPACITY: usize = 256;
const MAX_ANALYTIC_OCCLUDERS: u32 = 256;
const SHAPE_BOX_OR_GLB: f32 = 0.0;
const SHAPE_PLANE: f32 = 1.0;
const SHAPE_CYLINDER: f32 = 2.0;
const SHAPE_SPHERE: f32 = 3.0;
const SHAPE_GRID: f32 = 4.0;

const MAT_SLOT_PRIMITIVE: u8 = 0;
const MAT_SLOT_GRID: u8 = 1;
const MAT_SLOT_GLB: u8 = 2;

static NEXT_VIS_MESH_UID: AtomicU64 = AtomicU64::new(1);

const VISBUFFER_BASE_WGSL: &str = include_str!("visbuffer.wgsl");

const HARDWARE_RAY_QUERY_BACKEND_WGSL: &str = r"
@group(1) @binding(3) var scene_tlas: acceleration_structure;

fn trace_shadow(origin: vec3f, dir: vec3f, max_dist: f32, skip_instance: u32) -> f32 {
    var query: ray_query;
    rayQueryInitialize(&query, scene_tlas, RayDesc(5u, 0x01u, 0.01, max_dist, origin, dir));
    while rayQueryProceed(&query) {}
    let hit = rayQueryGetCommittedIntersection(&query);
    if hit.kind != 0u && hit.t < max_dist && hit.instance_custom_data != skip_instance {
        return 0.0;
    }
    return 1.0;
}

fn trace_bounce(origin: vec3f, dir: vec3f, max_dist: f32, skip_instance: u32) -> BounceHit {
    var query: ray_query;
    rayQueryInitialize(&query, scene_tlas, RayDesc(1u, 0x02u, 0.01, max_dist, origin, dir));
    while rayQueryProceed(&query) {}
    let hit = rayQueryGetCommittedIntersection(&query);
    if hit.kind == 0u || hit.instance_custom_data == skip_instance {
        return BounceHit(false, -1.0, vec3f(0.0), vec3f(0.0, 1.0, 0.0), vec3f(0.0), 0.0, 0u);
    }
    let hit_inst_id = min(hit.instance_custom_data, max(frame.counts.x, 1u) - 1u);
    let hit_inst = instances[hit_inst_id];
    let global_tri = hit_inst.tags.w + hit.primitive_index;
    let tri = vis_triangles[global_tri];
    let cluster = vis_clusters[tri.y];
    let v0 = vis_vertices[cluster.vertex_base + (tri.x & 255u)];
    let v1 = vis_vertices[cluster.vertex_base + ((tri.x >> 8u) & 255u)];
    let v2 = vis_vertices[cluster.vertex_base + ((tri.x >> 16u) & 255u)];
    let b1 = hit.barycentrics.x;
    let b2 = hit.barycentrics.y;
    let b0 = 1.0 - b1 - b2;
    let local_n = v0.norm_v.xyz * b0 + v1.norm_v.xyz * b1 + v2.norm_v.xyz * b2;
    let transformed_n = (hit_inst.normal_matrix * vec4f(local_n, 0.0)).xyz;
    let world_n = select(
        vec3f(0.0, 1.0, 0.0),
        normalize(transformed_n),
        dot(transformed_n, transformed_n) > 1e-10,
    );
    let oriented_n = select(-world_n, world_n, dot(world_n, -dir) >= 0.0);
    let hit_pos = origin + dir * hit.t;
    return BounceHit(
        true,
        hit.t,
        hit_pos,
        oriented_n,
        hit_inst.color_roughness.xyz,
        hit_inst.emissive_flags.x,
        hit_inst_id,
    );
}
";

/// Compose the WGSL source for either the portable analytic traversal backend (`hardware == false`)
/// or the `enable wgpu_ray_query;` hardware `TLAS`/`BLAS` backend (`hardware == true`).
#[must_use]
pub(crate) fn shader_source(hardware: bool) -> String {
    let base = VISBUFFER_BASE_WGSL.replace("\r\n", "\n");
    if !hardware {
        return base;
    }
    let begin = base
        .find("// TRACE_BACKEND_BEGIN")
        .expect("visbuffer.wgsl missing TRACE_BACKEND_BEGIN marker");
    let end_marker = "// TRACE_BACKEND_END";
    let end = base
        .find(end_marker)
        .expect("visbuffer.wgsl missing TRACE_BACKEND_END marker")
        + end_marker.len();
    format!(
        "enable wgpu_ray_query;\n{}{}{}",
        &base[..begin],
        HARDWARE_RAY_QUERY_BACKEND_WGSL,
        &base[end..]
    )
}

/// Pack a 64-bit `(lo, hi)` visibility buffer texel matching [`crate::visibility::decode`].
#[cfg(test)]
#[must_use]
pub(crate) const fn pack_vis_id(
    instance_id: u32,
    meshlet_slot: u32,
    local_triangle: u8,
    material_slot: u8,
) -> [u32; 2] {
    let lo = (instance_id & 0x00ff_ffff) | ((meshlet_slot & 0xff) << 24);
    let hi = ((meshlet_slot >> 8) & 0xffff)
        | ((local_triangle as u32) << 16)
        | ((material_slot as u32) << 24);
    [lo, hi]
}

/// Frame statistics reported by the multi-instance Visibility Buffer + `ReSTIR` GI path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisBufferStats {
    /// Number of active scene instances rasterized into the 64-bit visibility buffer.
    pub instances: usize,
    /// Total cooked meshlets referenced across active instances.
    pub meshlets: usize,
    /// Total triangles rasterized across active instances.
    pub triangles: usize,
    /// `true` when hardware `wgpu_ray_query` `TLAS`/`BLAS` traversal is active; `false` for analytic traversal.
    pub hardware_ray_query: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct VisLight {
    pos_range: [f32; 4],
    color_intensity: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct VisFrameUniforms {
    view_projection: [f32; 16],
    previous_vp: [f32; 16],
    camera_pos: [f32; 4],
    prev_camera_pos: [f32; 4],
    fog_color_density: [f32; 4],
    ambient_sun: [f32; 4],
    spot_pos_range: [f32; 4],
    spot_dir_inner: [f32; 4],
    spot_color_intensity: [f32; 4],
    spot_outer_exposure: [f32; 4],
    counts: [u32; 4],
    lights: [VisLight; super::MAX_SCENE_LIGHTS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(super) struct VisVertex {
    pos_u: [f32; 4],
    norm_v: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct VisCluster {
    vertex_base: u32,
    triangle_base: u32,
    triangle_count: u32,
    mesh_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct VisInstance {
    model: [f32; 16],
    inv_model: [f32; 16],
    normal_matrix: [f32; 16],
    color_roughness: [f32; 4],
    emissive_flags: [f32; 4],
    local_min_shape: [f32; 4],
    local_max_flags: [f32; 4],
    world_min: [f32; 4],
    world_max: [f32; 4],
    tags: [u32; 4],
}

/// Pre-cooked full-detail meshlets for a primitive shape or `GLB` `Part`, ready to append
/// into [`SceneVisBuffer`]'s shared storage geometry pool.
#[derive(Clone, Debug)]
pub(super) struct CookedVisMesh {
    pub uid: u64,
    vertices: Vec<VisVertex>,
    /// `[packed_abc, relative_cluster_idx]`
    triangles: Vec<[u32; 2]>,
    /// `[rel_vertex_base, rel_triangle_base, triangle_count, 0]`
    clusters: Vec<[u32; 4]>,
    pub local_min: [f32; 3],
    pub local_max: [f32; 3],
    pub base_color: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
}

impl CookedVisMesh {
    /// Cook an indexed triangle list via [`crate::geometry::full_detail`] into full-detail meshlets
    /// (`<= 64` vertices, `<= 124` triangles per cluster) while preserving normals and UVs.
    pub(super) fn cook(
        vertices: &[Vertex],
        indices: &[u32],
        base_color: [f32; 3],
        roughness: f32,
        metallic: f32,
    ) -> Option<Self> {
        let positions: Vec<[f32; 3]> = vertices.iter().map(|v| v.position).collect();
        let cooked = geometry::full_detail(&positions, indices).ok()?;
        Self::from_cooked(vertices, &cooked, base_color, roughness, metallic)
    }

    /// Build from an already-cooked [`geometry::CookedMesh`] (avoids duplicate meshlet cooking).
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn from_cooked(
        vertices: &[Vertex],
        cooked: &geometry::CookedMesh,
        base_color: [f32; 3],
        roughness: f32,
        metallic: f32,
    ) -> Option<Self> {
        let mut vis_verts = Vec::new();
        let mut vis_tris = Vec::new();
        let mut vis_clusters = Vec::new();
        let mut min_p = [f32::INFINITY; 3];
        let mut max_p = [f32::NEG_INFINITY; 3];

        for id in cooked.select(0.0) {
            let m = &cooked.meshlets[id];
            let v_base = vis_verts.len() as u32;
            let t_base = vis_tris.len() as u32;
            let rel_cluster = vis_clusters.len() as u32;

            for &vi in &cooked.vertices[m.vertices.clone()] {
                let v = vertices[vi as usize];
                for axis in 0..3 {
                    min_p[axis] = min_p[axis].min(v.position[axis]);
                    max_p[axis] = max_p[axis].max(v.position[axis]);
                }
                vis_verts.push(VisVertex {
                    pos_u: [v.position[0], v.position[1], v.position[2], v.uv[0]],
                    norm_v: [v.normal[0], v.normal[1], v.normal[2], v.uv[1]],
                });
            }

            let tri_slice = &cooked.triangles[m.triangles.clone()];
            for &[a, b, c] in tri_slice {
                vis_tris.push([u32::from_le_bytes([a, b, c, 0]), rel_cluster]);
            }
            vis_clusters.push([v_base, t_base, tri_slice.len() as u32, 0]);
        }

        if vis_clusters.is_empty() || vis_tris.is_empty() {
            return None;
        }
        // Keep thin planes/quads intersection-safe with a tiny slab thickness.
        for axis in 0..3 {
            if !min_p[axis].is_finite() || !max_p[axis].is_finite() {
                min_p[axis] = -0.5;
                max_p[axis] = 0.5;
            } else if (max_p[axis] - min_p[axis]).abs() < 0.01 {
                let mid = f32::midpoint(min_p[axis], max_p[axis]);
                min_p[axis] = mid - 0.005;
                max_p[axis] = mid + 0.005;
            }
        }
        Some(Self {
            uid: NEXT_VIS_MESH_UID.fetch_add(1, Ordering::Relaxed),
            vertices: vis_verts,
            triangles: vis_tris,
            clusters: vis_clusters,
            local_min: min_p,
            local_max: max_p,
            base_color,
            roughness: roughness.clamp(0.04, 1.0),
            metallic: metallic.clamp(0.0, 1.0),
        })
    }

    #[allow(clippy::cast_possible_truncation)]
    fn cook_primitive(vertices: &[Vertex], indices: &[u16], range: MeshRange) -> Self {
        let start = range.index_start as usize;
        let end = start + range.index_count as usize;
        let mut remap = HashMap::<u16, u32>::new();
        let mut local_verts = Vec::new();
        let mut local_indices = Vec::with_capacity(range.index_count as usize);
        for &idx in &indices[start..end] {
            let mapped = *remap.entry(idx).or_insert_with(|| {
                let next = local_verts.len() as u32;
                local_verts.push(vertices[usize::from(idx)]);
                next
            });
            local_indices.push(mapped);
        }
        Self::cook(&local_verts, &local_indices, [1.0; 3], 1.0, 0.05)
            .expect("built-in primitive cooks into meshlets")
    }
}

#[derive(Clone, Copy, Debug)]
struct MeshAllocation {
    cluster_count: u32,
    tri_start: u32,
    tri_count: u32,
    local_min: [f32; 3],
    local_max: [f32; 3],
    shape_kind: f32,
    base_color: [f32; 3],
    roughness: f32,
    metallic: f32,
    material_slot: u8,
}

/// Pure-CPU multi-mesh packed meshlet storage (shared by `MeshPool` and unit tests).
#[derive(Default)]
struct PackedMeshBatch {
    vertices: Vec<VisVertex>,
    triangles: Vec<[u32; 2]>,
    clusters: Vec<VisCluster>,
    allocations: Vec<MeshAllocation>,
    uid_to_mesh: HashMap<u64, usize>,
}

impl PackedMeshBatch {
    #[allow(clippy::cast_possible_truncation)]
    fn append(&mut self, cooked: &CookedVisMesh, shape_kind: f32, material_slot: u8) -> usize {
        if let Some(&existing) = self.uid_to_mesh.get(&cooked.uid) {
            return existing;
        }
        let mesh_id = self.allocations.len();
        let vertex_base = self.vertices.len() as u32;
        let tri_start = self.triangles.len() as u32;
        let cluster_start = self.clusters.len() as u32;

        self.vertices.extend_from_slice(&cooked.vertices);
        for &[packed_abc, rel_cluster] in &cooked.triangles {
            let global_cluster = cluster_start + rel_cluster;
            assert!(
                global_cluster < (1 << 24),
                "visbuffer meshlet slot exceeds 24-bit budget"
            );
            self.triangles.push([packed_abc, global_cluster]);
        }
        for &[rel_v_base, rel_t_base, tri_count, _] in &cooked.clusters {
            assert!(
                tri_count <= geometry::MAX_TRIANGLES as u32 && tri_count < 255,
                "cluster triangle count exceeds 8-bit non-sentinel budget"
            );
            self.clusters.push(VisCluster {
                vertex_base: vertex_base + rel_v_base,
                triangle_base: tri_start + rel_t_base,
                triangle_count: tri_count,
                mesh_id: mesh_id as u32,
            });
        }
        let alloc = MeshAllocation {
            cluster_count: cooked.clusters.len() as u32,
            tri_start,
            tri_count: cooked.triangles.len() as u32,
            local_min: cooked.local_min,
            local_max: cooked.local_max,
            shape_kind,
            base_color: cooked.base_color,
            roughness: cooked.roughness,
            metallic: cooked.metallic,
            material_slot,
        };
        self.allocations.push(alloc);
        self.uid_to_mesh.insert(cooked.uid, mesh_id);
        mesh_id
    }

    fn triangle_positions(&self, mesh_id: usize) -> Vec<[f32; 3]> {
        let alloc = self.allocations[mesh_id];
        let start = alloc.tri_start as usize;
        let end = start + alloc.tri_count as usize;
        let mut pts = Vec::with_capacity(alloc.tri_count as usize * 3);
        for &[packed, cluster_slot] in &self.triangles[start..end] {
            let cluster = self.clusters[cluster_slot as usize];
            let [a, b, c, _] = packed.to_le_bytes();
            for corner in [a, b, c] {
                let v = self.vertices[cluster.vertex_base as usize + usize::from(corner)];
                pts.push([v.pos_u[0], v.pos_u[1], v.pos_u[2]]);
            }
        }
        pts
    }
}

struct MeshPool {
    batch: PackedMeshBatch,
    vertex_buf: wgpu::Buffer,
    triangle_buf: wgpu::Buffer,
    cluster_buf: wgpu::Buffer,
    blases: Vec<wgpu::Blas>,
    generation: u64,
    dirty: bool,
}

impl MeshPool {
    fn new(
        device: &Device,
        queue: &Queue,
        prim_verts: &[Vertex],
        prim_indices: &[u16],
        prim_meshes: &[MeshRange; 5],
        hardware_rt: bool,
    ) -> Self {
        let mut batch = PackedMeshBatch::default();
        let specs = [
            (prim_meshes[0], SHAPE_BOX_OR_GLB, MAT_SLOT_PRIMITIVE),
            (prim_meshes[1], SHAPE_PLANE, MAT_SLOT_PRIMITIVE),
            (prim_meshes[2], SHAPE_CYLINDER, MAT_SLOT_PRIMITIVE),
            (prim_meshes[3], SHAPE_SPHERE, MAT_SLOT_PRIMITIVE),
            (prim_meshes[4], SHAPE_GRID, MAT_SLOT_GRID),
        ];
        for (range, shape_kind, mat_slot) in specs {
            let cooked = CookedVisMesh::cook_primitive(prim_verts, prim_indices, range);
            batch.append(&cooked, shape_kind, mat_slot);
        }

        let (vertex_buf, triangle_buf, cluster_buf) = upload_batch_buffers(device, &batch);
        let mut blases = Vec::new();
        if hardware_rt {
            for mesh_id in 0..batch.allocations.len() {
                blases.push(build_mesh_blas(device, queue, &batch, mesh_id));
            }
        }

        Self {
            batch,
            vertex_buf,
            triangle_buf,
            cluster_buf,
            blases,
            generation: 1,
            dirty: false,
        }
    }

    fn ensure_glb_mesh(
        &mut self,
        device: &Device,
        queue: &Queue,
        cooked: &CookedVisMesh,
        hardware_rt: bool,
    ) -> usize {
        if let Some(&id) = self.batch.uid_to_mesh.get(&cooked.uid) {
            return id;
        }
        let id = self.batch.append(cooked, SHAPE_BOX_OR_GLB, MAT_SLOT_GLB);
        if hardware_rt {
            self.blases
                .push(build_mesh_blas(device, queue, &self.batch, id));
        }
        self.dirty = true;
        id
    }

    fn sync_gpu(&mut self, device: &Device) {
        if !self.dirty {
            return;
        }
        let (v, t, c) = upload_batch_buffers(device, &self.batch);
        self.vertex_buf = v;
        self.triangle_buf = t;
        self.cluster_buf = c;
        self.generation = self.generation.wrapping_add(1);
        self.dirty = false;
    }
}

fn upload_batch_buffers(
    device: &Device,
    batch: &PackedMeshBatch,
) -> (wgpu::Buffer, wgpu::Buffer, wgpu::Buffer) {
    let v = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("VisBuffer vertices"),
        contents: bytemuck::cast_slice(&batch.vertices),
        usage: wgpu::BufferUsages::STORAGE,
    });
    let t = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("VisBuffer triangles"),
        contents: bytemuck::cast_slice(&batch.triangles),
        usage: wgpu::BufferUsages::STORAGE,
    });
    let c = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("VisBuffer clusters"),
        contents: bytemuck::cast_slice(&batch.clusters),
        usage: wgpu::BufferUsages::STORAGE,
    });
    (v, t, c)
}

fn build_mesh_blas(
    device: &Device,
    queue: &Queue,
    batch: &PackedMeshBatch,
    mesh_id: usize,
) -> wgpu::Blas {
    let points = batch.triangle_positions(mesh_id);
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("VisBuffer BLAS geometry"),
        contents: bytemuck::cast_slice(&points),
        usage: wgpu::BufferUsages::BLAS_INPUT,
    });
    let size = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: u32::try_from(points.len()).expect("BLAS vertex count fits u32"),
        index_format: None,
        index_count: None,
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    let flags = wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE;
    let update_mode = wgpu::AccelerationStructureUpdateMode::Build;
    let blas = device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("VisBuffer BLAS"),
            flags,
            update_mode,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![size.clone()],
        },
    );
    let entry = wgpu::BlasBuildEntry {
        blas: &blas,
        geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
            size: &size,
            vertex_buffer: &buffer,
            first_vertex: 0,
            vertex_stride: 12,
            index_buffer: None,
            first_index: None,
            transform_buffer: None,
            transform_buffer_offset: None,
        }]),
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.build_acceleration_structures([&entry], []);
    queue.submit([encoder.finish()]);
    blas
}

/// Tracks double-buffered `Rgba32Uint` `ReSTIR` reservoir history, resetting cleanly on
/// viewport resize or camera cuts (large translation teleport or abrupt rotation snap).
#[derive(Clone, Debug)]
struct HistoryState {
    frame_index: u32,
    ping: usize,
    prev_vp: Mat4,
    prev_camera_pos: Option<Vec3>,
    prev_camera_fwd: Vec3,
    reset_pending: bool,
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            frame_index: 0,
            ping: 0,
            prev_vp: Mat4::IDENTITY,
            prev_camera_pos: None,
            prev_camera_fwd: Vec3::NEG_Z,
            reset_pending: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct HistoryStep {
    prev_vp: Mat4,
    prev_camera_pos: Vec3,
    history_valid: bool,
    frame_index: u32,
    ping: usize,
}

impl HistoryState {
    const CAMERA_CUT_DIST: f32 = 2.5;
    const CAMERA_CUT_COS: f32 = 0.5;

    fn reset(&mut self) {
        self.frame_index = 0;
        self.prev_camera_pos = None;
        self.reset_pending = true;
    }

    fn advance(&mut self, camera_pos: Vec3, view_projection: Mat4) -> HistoryStep {
        let curr_fwd = view_projection.row(2).truncate().normalize_or_zero();
        let is_cut = self.reset_pending
            || self.prev_camera_pos.is_none_or(|prev_pos| {
                let moved = camera_pos.distance(prev_pos);
                let dot = self.prev_camera_fwd.dot(curr_fwd);
                !moved.is_finite()
                    || moved > Self::CAMERA_CUT_DIST
                    || (curr_fwd.length_squared() > 0.5
                        && self.prev_camera_fwd.length_squared() > 0.5
                        && dot < Self::CAMERA_CUT_COS)
            });

        let step = if is_cut {
            self.frame_index = 0;
            HistoryStep {
                prev_vp: view_projection,
                prev_camera_pos: camera_pos,
                history_valid: false,
                frame_index: 0,
                ping: self.ping,
            }
        } else {
            self.frame_index = self.frame_index.saturating_add(1);
            HistoryStep {
                prev_vp: self.prev_vp,
                prev_camera_pos: self.prev_camera_pos.unwrap_or(camera_pos),
                history_valid: true,
                frame_index: self.frame_index,
                ping: self.ping,
            }
        };

        self.prev_vp = view_projection;
        self.prev_camera_pos = Some(camera_pos);
        self.prev_camera_fwd = if curr_fwd.length_squared() > 0.5 {
            curr_fwd
        } else {
            Vec3::NEG_Z
        };
        self.reset_pending = false;
        self.ping = 1 - self.ping;
        step
    }
}

struct VisTargets {
    ids_view: TextureView,
    depth_view: TextureView,
    history_views: [TextureView; 2],
    resolve_groups: [wgpu::BindGroup; 2],
    width: u32,
    height: u32,
}

impl VisTargets {
    fn new(
        device: &Device,
        group1_layout: &wgpu::BindGroupLayout,
        tlas: Option<&wgpu::Tlas>,
        width: u32,
        height: u32,
    ) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let ids_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Scene VisBuffer IDs"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: VIS_ID_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
            .create_view(&wgpu::TextureViewDescriptor::default());

        let depth_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Scene VisBuffer depth"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
            .create_view(&wgpu::TextureViewDescriptor::default());

        let history_views: [TextureView; 2] = std::array::from_fn(|i| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(if i == 0 {
                        "Scene ReSTIR GI history A"
                    } else {
                        "Scene ReSTIR GI history B"
                    }),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: TextureFormat::Rgba32Uint,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::STORAGE_BINDING,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        });

        let resolve_groups =
            build_resolve_groups(device, group1_layout, &ids_view, &history_views, tlas);

        Self {
            ids_view,
            depth_view,
            history_views,
            resolve_groups,
            width: w,
            height: h,
        }
    }

    fn rebuild_groups(
        &mut self,
        device: &Device,
        group1_layout: &wgpu::BindGroupLayout,
        tlas: Option<&wgpu::Tlas>,
    ) {
        self.resolve_groups = build_resolve_groups(
            device,
            group1_layout,
            &self.ids_view,
            &self.history_views,
            tlas,
        );
    }
}

fn build_resolve_groups(
    device: &Device,
    layout: &wgpu::BindGroupLayout,
    ids_view: &TextureView,
    history_views: &[TextureView; 2],
    tlas: Option<&wgpu::Tlas>,
) -> [wgpu::BindGroup; 2] {
    std::array::from_fn(|ping| {
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(ids_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&history_views[ping]),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&history_views[1 - ping]),
            },
        ];
        if let Some(accel) = tlas {
            entries.push(wgpu::BindGroupEntry {
                binding: 3,
                resource: accel.as_binding(),
            });
        }
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Scene VisBuffer resolve group"),
            layout,
            entries: &entries,
        })
    })
}

fn device_supports_visbuffer(device: &Device) -> bool {
    let limits = device.limits();
    limits.max_storage_buffers_per_shader_stage >= 4
        && limits.max_storage_textures_per_shader_stage >= 1
}

fn world_aabb(model: Mat4, local_min: [f32; 3], local_max: [f32; 3]) -> ([f32; 4], [f32; 4]) {
    let mut wmin = Vec3::splat(f32::INFINITY);
    let mut wmax = Vec3::splat(f32::NEG_INFINITY);
    for xi in 0..2 {
        let x = if xi == 0 { local_min[0] } else { local_max[0] };
        for yi in 0..2 {
            let y = if yi == 0 { local_min[1] } else { local_max[1] };
            for zi in 0..2 {
                let z = if zi == 0 { local_min[2] } else { local_max[2] };
                let p = model.transform_point3(Vec3::new(x, y, z));
                wmin = wmin.min(p);
                wmax = wmax.max(p);
            }
        }
    }
    let eps = Vec3::splat(1e-3);
    let lo = wmin - eps;
    let hi = wmax + eps;
    ([lo.x, lo.y, lo.z, 0.0], [hi.x, hi.y, hi.z, 0.0])
}

fn mat4_to_affine3x4(model: Mat4) -> [f32; 12] {
    let c = model.to_cols_array();
    [
        c[0], c[4], c[8], c[12], c[1], c[5], c[9], c[13], c[2], c[6], c[10], c[14],
    ]
}

#[derive(Clone, Copy)]
struct InstanceParams {
    model: Mat4,
    color: [f32; 3],
    roughness: f32,
    emissive: f32,
    is_grid: bool,
    selected: bool,
    shadow_occluder: bool,
}

fn build_instance_entry(params: InstanceParams, alloc: MeshAllocation) -> VisInstance {
    let model = params.model;
    let inv_model = if model.determinant().abs() > 1e-10 {
        model.inverse()
    } else {
        Mat4::IDENTITY
    };
    let normal_matrix = inv_model.transpose();
    let (wmin, wmax) = world_aabb(model, alloc.local_min, alloc.local_max);
    VisInstance {
        model: model.to_cols_array(),
        inv_model: inv_model.to_cols_array(),
        normal_matrix: normal_matrix.to_cols_array(),
        color_roughness: [
            params.color[0] * alloc.base_color[0],
            params.color[1] * alloc.base_color[1],
            params.color[2] * alloc.base_color[2],
            (params.roughness * alloc.roughness).clamp(0.04, 0.98),
        ],
        emissive_flags: [
            params.emissive,
            if params.is_grid { 1.0 } else { 0.0 },
            if params.selected { 1.0 } else { 0.0 },
            alloc.metallic,
        ],
        local_min_shape: [
            alloc.local_min[0],
            alloc.local_min[1],
            alloc.local_min[2],
            alloc.shape_kind,
        ],
        local_max_flags: [
            alloc.local_max[0],
            alloc.local_max[1],
            alloc.local_max[2],
            0.0,
        ],
        world_min: wmin,
        world_max: wmax,
        tags: [
            u32::from(alloc.material_slot),
            u32::from(params.shadow_occluder),
            1, // bounce receiver
            alloc.tri_start,
        ],
    }
}

/// Multi-instance 64-bit `Rg32Uint` Visibility Buffer + 1-bounce `ReSTIR` diffuse GI renderer.
pub(super) struct SceneVisBuffer {
    hardware_ray_query: bool,
    group0_layout: wgpu::BindGroupLayout,
    group1_layout: wgpu::BindGroupLayout,
    raster_pipeline: wgpu::RenderPipeline,
    resolve_pipeline: wgpu::RenderPipeline,
    frame_buffers: [wgpu::Buffer; FRAME_SLOTS],
    instance_buffers: [wgpu::Buffer; FRAME_SLOTS],
    instance_capacities: [usize; FRAME_SLOTS],
    group0_bind_groups: [wgpu::BindGroup; FRAME_SLOTS],
    group0_mesh_gen: [u64; FRAME_SLOTS],
    mesh_pool: MeshPool,
    tlas: Option<wgpu::Tlas>,
    tlas_capacity: usize,
    targets: VisTargets,
    history: HistoryState,
    slot: usize,
    stats: VisBufferStats,
    /// Reusable scratch storage for instanced batch packing.
    buckets: BTreeMap<usize, Vec<VisInstance>>,
    cpu_instances: Vec<VisInstance>,
    draw_batches: Vec<(usize, Range<u32>)>,
}

impl SceneVisBuffer {
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) fn new(
        device: &Device,
        queue: &Queue,
        format: TextureFormat,
        width: u32,
        height: u32,
        prim_verts: &[Vertex],
        prim_indices: &[u16],
        prim_meshes: &[MeshRange; 5],
    ) -> Option<Self> {
        if !device_supports_visbuffer(device) {
            return None;
        }
        let hardware_ray_query = device_supports_hardware_ray_query(device);
        let src = shader_source(hardware_ray_query);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene/visbuffer.wgsl"),
            source: wgpu::ShaderSource::Wgsl(src.into()),
        });

        let group0_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene VisBuffer group 0"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<VisFrameUniforms>() as u64,
                        ),
                    },
                    count: None,
                },
                readonly_storage_entry(1, wgpu::ShaderStages::VERTEX_FRAGMENT),
                readonly_storage_entry(2, wgpu::ShaderStages::VERTEX_FRAGMENT),
                readonly_storage_entry(3, wgpu::ShaderStages::VERTEX_FRAGMENT),
                readonly_storage_entry(4, wgpu::ShaderStages::VERTEX_FRAGMENT),
            ],
        });

        let mut group1_entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: TextureFormat::Rgba32Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
        ];
        if hardware_ray_query {
            group1_entries.push(wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::AccelerationStructure {
                    vertex_return: false,
                },
                count: None,
            });
        }
        let group1_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Scene VisBuffer group 1"),
            entries: &group1_entries,
        });

        let raster_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene VisBuffer raster layout"),
            bind_group_layouts: &[Some(&group0_layout)],
            immediate_size: 0,
        });
        let resolve_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Scene VisBuffer resolve layout"),
            bind_group_layouts: &[Some(&group0_layout), Some(&group1_layout)],
            immediate_size: 0,
        });

        let raster_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Scene VisBuffer raster"),
            layout: Some(&raster_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_raster"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_vis"),
                targets: &[Some(VIS_ID_FORMAT.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let resolve_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Scene VisBuffer ReSTIR GI resolve"),
            layout: Some(&resolve_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fullscreen"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_resolve"),
                targets: &[Some(format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let mesh_pool = MeshPool::new(
            device,
            queue,
            prim_verts,
            prim_indices,
            prim_meshes,
            hardware_ray_query,
        );

        let frame_buffers: [wgpu::Buffer; FRAME_SLOTS] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Scene VisBuffer frame uniform"),
                size: std::mem::size_of::<VisFrameUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let instance_buffers: [wgpu::Buffer; FRAME_SLOTS] =
            std::array::from_fn(|_| create_instance_buffer(device, INITIAL_INSTANCE_CAPACITY));
        let group0_bind_groups = std::array::from_fn(|i| {
            build_group0(
                device,
                &group0_layout,
                &frame_buffers[i],
                &mesh_pool,
                &instance_buffers[i],
            )
        });

        let (tlas, tlas_capacity) = if hardware_ray_query {
            let cap = INITIAL_INSTANCE_CAPACITY.min(
                usize::try_from(device.limits().max_tlas_instance_count)
                    .unwrap_or(INITIAL_INSTANCE_CAPACITY)
                    .max(1),
            );
            let accel = create_scene_tlas(device, cap);
            // Build an initial empty TLAS so binding it before the first geometry frame is valid.
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.build_acceleration_structures([], [&accel]);
            queue.submit([enc.finish()]);
            (Some(accel), cap)
        } else {
            (None, 0)
        };

        let targets = VisTargets::new(device, &group1_layout, tlas.as_ref(), width, height);

        Some(Self {
            hardware_ray_query,
            group0_layout,
            group1_layout,
            raster_pipeline,
            resolve_pipeline,
            frame_buffers,
            instance_buffers,
            instance_capacities: [INITIAL_INSTANCE_CAPACITY; FRAME_SLOTS],
            group0_bind_groups,
            group0_mesh_gen: [mesh_pool.generation; FRAME_SLOTS],
            mesh_pool,
            tlas,
            tlas_capacity,
            targets,
            history: HistoryState::default(),
            slot: 0,
            stats: VisBufferStats {
                instances: 0,
                meshlets: 0,
                triangles: 0,
                hardware_ray_query,
            },
            buckets: BTreeMap::new(),
            cpu_instances: Vec::with_capacity(INITIAL_INSTANCE_CAPACITY),
            draw_batches: Vec::with_capacity(16),
        })
    }

    /// Rebuild size-dependent `Rg32Uint` visibility ID, depth, and `Rgba32Uint` GI history targets
    /// cleanly and reset temporal reservoir history.
    pub(super) fn resize(&mut self, device: &Device, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.targets.width == width && self.targets.height == height {
            return;
        }
        self.targets = VisTargets::new(
            device,
            &self.group1_layout,
            self.tlas.as_ref(),
            width,
            height,
        );
        self.history.reset();
    }

    /// Discard temporal `ReSTIR` reservoir history (e.g. when switching back into `RtOnly`).
    pub(super) fn reset_history(&mut self) {
        self.history.reset();
    }

    #[must_use]
    pub(super) const fn stats(&self) -> VisBufferStats {
        self.stats
    }

    #[must_use]
    pub(super) const fn depth_view(&self) -> &TextureView {
        &self.targets.depth_view
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn ids_texture(&self) -> &wgpu::Texture {
        self.targets.ids_view.texture()
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::too_many_arguments,
        clippy::too_many_lines
    )]
    pub(super) fn encode(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &TextureView,
        assets: &super::assets::Assets,
        objects: &[SceneObject],
        lights: &[SceneLight],
        env: SceneEnvironment,
        camera_pos: Vec3,
        view_projection: Mat4,
        exposure: f32,
        volumetric_scattering: f32,
    ) {
        let slot = self.slot;
        self.slot = (slot + 1) % FRAME_SLOTS;

        for bucket in self.buckets.values_mut() {
            bucket.clear();
        }
        self.cpu_instances.clear();
        self.draw_batches.clear();

        let point_origins: Vec<Vec3> = lights
            .iter()
            .take(super::MAX_SCENE_LIGHTS)
            .map(|l| Vec3::from(l.position))
            .collect();

        if env.show_grid {
            let alloc = self.mesh_pool.batch.allocations[4];
            let grid_inst = build_instance_entry(
                InstanceParams {
                    model: Mat4::from_translation(Vec3::new(0.0, -0.005, 0.0)),
                    color: [0.05, 0.06, 0.08],
                    roughness: 0.95,
                    emissive: 0.0,
                    is_grid: true,
                    selected: false,
                    shadow_occluder: false,
                },
                alloc,
            );
            self.buckets.entry(4).or_default().push(grid_inst);
        }

        let max_objects = objects.len().min(MAX_SCENE_ENTITIES);
        for obj in &objects[..max_objects] {
            let is_light_bulb = obj.emissive > 0.0
                && point_origins
                    .iter()
                    .any(|&orig| orig.distance_squared(obj.model.w_axis.truncate()) < 1e-4);
            let shadow_occluder = !is_light_bulb;
            let params = InstanceParams {
                model: obj.model,
                color: obj.color,
                roughness: obj.roughness,
                emissive: obj.emissive,
                is_grid: false,
                selected: obj.selected,
                shadow_occluder,
            };

            if let Some(parts) = obj.mesh.as_ref().and_then(|key| assets.get(key)) {
                let mut drew_glb = false;
                for part in parts {
                    if let Some(cooked) = &part.vis_mesh {
                        let mesh_id = self.mesh_pool.ensure_glb_mesh(
                            device,
                            queue,
                            cooked,
                            self.hardware_ray_query,
                        );
                        let alloc = self.mesh_pool.batch.allocations[mesh_id];
                        let inst = build_instance_entry(params, alloc);
                        self.buckets.entry(mesh_id).or_default().push(inst);
                        drew_glb = true;
                    }
                }
                if drew_glb {
                    continue;
                }
            }
            if obj.mesh.is_some() {
                continue;
            }

            let mesh_id = match obj.shape {
                PrimitiveShape::Box => 0,
                PrimitiveShape::Plane => 1,
                PrimitiveShape::Cylinder => 2,
                PrimitiveShape::Sphere => 3,
            };
            let alloc = self.mesh_pool.batch.allocations[mesh_id];
            let inst = build_instance_entry(params, alloc);
            self.buckets.entry(mesh_id).or_default().push(inst);
        }

        self.mesh_pool.sync_gpu(device);

        let mut total_meshlets = 0usize;
        let mut total_triangles = 0usize;
        for (&mesh_id, list) in &self.buckets {
            if list.is_empty() {
                continue;
            }
            let start = self.cpu_instances.len() as u32;
            let count = list.len();
            self.cpu_instances.extend_from_slice(list);
            let end = self.cpu_instances.len() as u32;
            self.draw_batches.push((mesh_id, start..end));
            let alloc = self.mesh_pool.batch.allocations[mesh_id];
            total_meshlets = total_meshlets.saturating_add(count * alloc.cluster_count as usize);
            total_triangles = total_triangles.saturating_add(count * alloc.tri_count as usize);
        }

        let active_instances = self.cpu_instances.len();
        self.stats = VisBufferStats {
            instances: active_instances,
            meshlets: total_meshlets,
            triangles: total_triangles,
            hardware_ray_query: self.hardware_ray_query,
        };

        // Ensure dynamic instance storage buffer capacity and refresh Group 0 if buffers changed.
        let required_cap = active_instances.max(1);
        let mut rebind_group0 = self.group0_mesh_gen[slot] != self.mesh_pool.generation;
        if required_cap > self.instance_capacities[slot] {
            let new_cap = required_cap.next_power_of_two().min(MAX_SCENE_ENTITIES + 1);
            self.instance_buffers[slot] = create_instance_buffer(device, new_cap);
            self.instance_capacities[slot] = new_cap;
            rebind_group0 = true;
        }
        if rebind_group0 {
            self.group0_bind_groups[slot] = build_group0(
                device,
                &self.group0_layout,
                &self.frame_buffers[slot],
                &self.mesh_pool,
                &self.instance_buffers[slot],
            );
            self.group0_mesh_gen[slot] = self.mesh_pool.generation;
        }

        if active_instances > 0 {
            queue.write_buffer(
                &self.instance_buffers[slot],
                0,
                bytemuck::cast_slice(&self.cpu_instances),
            );
        }

        // Update hardware TLAS when hardware ray query is enabled.
        if self.hardware_ray_query {
            let max_hw = usize::try_from(device.limits().max_tlas_instance_count)
                .unwrap_or(INITIAL_INSTANCE_CAPACITY)
                .max(1);
            let desired = active_instances.min(max_hw).max(1);
            if desired > self.tlas_capacity {
                let new_cap = desired.next_power_of_two().min(max_hw);
                self.tlas = Some(create_scene_tlas(device, new_cap));
                self.tlas_capacity = new_cap;
                self.targets
                    .rebuild_groups(device, &self.group1_layout, self.tlas.as_ref());
            }
            if let Some(tlas) = &mut self.tlas {
                let mut cursor = 0usize;
                for &(mesh_id, ref inst_range) in &self.draw_batches {
                    let blas = &self.mesh_pool.blases[mesh_id];
                    for inst_id in inst_range.start..inst_range.end {
                        if cursor >= self.tlas_capacity {
                            break;
                        }
                        let inst = &self.cpu_instances[inst_id as usize];
                        let model = Mat4::from_cols_array(&inst.model);
                        let mask = u8::from(inst.tags[1] != 0) | (u8::from(inst.tags[2] != 0) << 1);
                        tlas[cursor] = Some(wgpu::TlasInstance::new(
                            blas,
                            mat4_to_affine3x4(model),
                            inst_id & 0x00ff_ffff,
                            mask,
                            0,
                            wgpu::AccelerationStructureInstanceFlags::empty(),
                        ));
                        cursor += 1;
                    }
                }
                for slot_idx in cursor..self.tlas_capacity {
                    tlas[slot_idx] = None;
                }
                encoder.build_acceleration_structures([], [&*tlas]);
            }
        }

        let step = self.history.advance(camera_pos, view_projection);
        let mut gpu_lights = [VisLight::zeroed(); super::MAX_SCENE_LIGHTS];
        let light_count = lights.len().min(super::MAX_SCENE_LIGHTS);
        for (dst, src) in gpu_lights.iter_mut().zip(lights.iter().take(light_count)) {
            dst.pos_range = [src.position[0], src.position[1], src.position[2], src.range];
            dst.color_intensity = [src.color[0], src.color[1], src.color[2], src.intensity];
        }
        let (spot_pos_range, spot_dir_inner, spot_color_intensity, spot_outer_exposure) =
            if let Some(sp) = env.spotlight {
                (
                    [sp.position[0], sp.position[1], sp.position[2], sp.range],
                    [
                        sp.direction[0],
                        sp.direction[1],
                        sp.direction[2],
                        sp.inner_cos,
                    ],
                    [sp.color[0], sp.color[1], sp.color[2], sp.intensity],
                    [sp.outer_cos, exposure, volumetric_scattering, 0.0],
                )
            } else {
                (
                    [0.0; 4],
                    [0.0, 0.0, -1.0, 1.0],
                    [0.0; 4],
                    [1.0, exposure, volumetric_scattering, 0.0],
                )
            };

        let frame_uniforms = VisFrameUniforms {
            view_projection: view_projection.to_cols_array(),
            previous_vp: step.prev_vp.to_cols_array(),
            camera_pos: [camera_pos.x, camera_pos.y, camera_pos.z, 1.0],
            prev_camera_pos: [
                step.prev_camera_pos.x,
                step.prev_camera_pos.y,
                step.prev_camera_pos.z,
                if step.history_valid { 1.0 } else { 0.0 },
            ],
            fog_color_density: [
                env.fog_color[0],
                env.fog_color[1],
                env.fog_color[2],
                env.fog_density,
            ],
            ambient_sun: [
                env.ambient_color[0],
                env.ambient_color[1],
                env.ambient_color[2],
                env.sun_intensity,
            ],
            spot_pos_range,
            spot_dir_inner,
            spot_color_intensity,
            spot_outer_exposure,
            counts: [
                active_instances as u32,
                MAX_ANALYTIC_OCCLUDERS,
                light_count as u32,
                step.frame_index,
            ],
            lights: gpu_lights,
        };
        queue.write_buffer(
            &self.frame_buffers[slot],
            0,
            bytemuck::bytes_of(&frame_uniforms),
        );

        // Pass 1: Depth-tested 64-bit Rg32Uint Visibility Buffer rasterization.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Scene VisBuffer raster"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.ids_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: f64::from(VIS_BACKGROUND_HI),
                            b: 0.0,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.raster_pipeline);
            pass.set_bind_group(0, &self.group0_bind_groups[slot], &[]);
            for &(mesh_id, ref inst_range) in &self.draw_batches {
                let alloc = self.mesh_pool.batch.allocations[mesh_id];
                let v_start = alloc.tri_start * 3;
                let v_end = v_start + alloc.tri_count * 3;
                pass.draw(v_start..v_end, inst_range.clone());
            }
        }

        // Pass 2: Full-screen PBR + 1-bounce temporal/spatial ReSTIR GI resolve.
        {
            let clear = wgpu::Color {
                r: f64::from(env.fog_color[0]),
                g: f64::from(env.fog_color[1]),
                b: f64::from(env.fog_color[2]),
                a: 1.0,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Scene VisBuffer ReSTIR GI resolve"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.resolve_pipeline);
            pass.set_bind_group(0, &self.group0_bind_groups[slot], &[]);
            pass.set_bind_group(1, &self.targets.resolve_groups[step.ping], &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

const fn readonly_storage_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn create_instance_buffer(device: &Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Scene VisBuffer instances"),
        size: (capacity.max(1) * std::mem::size_of::<VisInstance>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_scene_tlas(device: &Device, max_instances: usize) -> wgpu::Tlas {
    device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("Scene VisBuffer TLAS"),
        max_instances: u32::try_from(max_instances.max(1)).expect("TLAS capacity fits u32"),
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    })
}

fn build_group0(
    device: &Device,
    layout: &wgpu::BindGroupLayout,
    frame_buf: &wgpu::Buffer,
    pool: &MeshPool,
    instance_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Scene VisBuffer group 0"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: pool.vertex_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: pool.triangle_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: pool.cluster_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: instance_buf.as_entire_binding(),
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::build_primitives;

    fn validate_wgsl(source: &str) {
        let module = wgpu::naga::front::wgsl::parse_str(source).unwrap_or_else(|err| {
            panic!(
                "VisBuffer WGSL parse failed:\n{}",
                err.emit_to_string(source)
            );
        });
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator.validate(&module).unwrap_or_else(|err| {
            panic!(
                "VisBuffer WGSL validation failed:\n{}",
                err.emit_to_string(source)
            );
        });
    }

    #[test]
    fn visbuffer_analytic_and_hardware_ray_query_shaders_validate_with_naga() {
        let analytic = shader_source(false);
        assert!(!analytic.contains("enable wgpu_ray_query;"));
        validate_wgsl(&analytic);

        let hardware = shader_source(true);
        assert!(hardware.starts_with("enable wgpu_ray_query;\n"));
        assert!(hardware.contains("var scene_tlas: acceleration_structure;"));
        assert!(hardware.contains("rayQueryInitialize"));
        validate_wgsl(&hardware);

        // Verify host-side uniform/storage struct sizes stay 16-byte aligned.
        assert_eq!(std::mem::size_of::<VisFrameUniforms>() % 16, 0);
        assert_eq!(std::mem::size_of::<VisVertex>(), 32);
        assert_eq!(std::mem::size_of::<VisCluster>(), 16);
        assert_eq!(std::mem::size_of::<VisInstance>() % 16, 0);
    }

    #[test]
    fn multi_instance_meshlet_batch_packing_and_visibility_decode_round_trip() {
        let (verts, indices, ranges) = build_primitives();
        let mut batch = PackedMeshBatch::default();
        let shape_specs = [
            (0usize, SHAPE_BOX_OR_GLB, MAT_SLOT_PRIMITIVE),
            (1usize, SHAPE_PLANE, MAT_SLOT_PRIMITIVE),
            (2usize, SHAPE_CYLINDER, MAT_SLOT_PRIMITIVE),
            (3usize, SHAPE_SPHERE, MAT_SLOT_PRIMITIVE),
        ];
        for (idx, shape_kind, mat_slot) in shape_specs {
            let cooked = CookedVisMesh::cook_primitive(&verts, &indices, ranges[idx]);
            let mesh_id = batch.append(&cooked, shape_kind, mat_slot);
            assert_eq!(mesh_id, idx);
        }

        // Background sentinel decodes to None.
        assert_eq!(crate::visibility::decode([0, VIS_BACKGROUND_HI]), None);

        // Verify every cooked meshlet triangle across Box, Plane, Cylinder, and Sphere across
        // multiple instances round-trips bit-for-bit through crate::visibility::decode.
        for instance_id in [0u32, 1, 7, 42, 16_383] {
            for (mesh_id, alloc) in batch.allocations.iter().enumerate() {
                assert!(alloc.cluster_count > 0);
                assert!(alloc.tri_count > 0);
                for global_tri in alloc.tri_start..alloc.tri_start + alloc.tri_count {
                    let [packed_abc, meshlet_slot] = batch.triangles[global_tri as usize];
                    let cluster = batch.clusters[meshlet_slot as usize];
                    assert_eq!(cluster.mesh_id as usize, mesh_id);
                    let local_tri_u32 = global_tri - cluster.triangle_base;
                    assert!((local_tri_u32 as usize) < geometry::MAX_TRIANGLES);
                    assert!(local_tri_u32 < 255);
                    let local_tri = u8::try_from(local_tri_u32).unwrap();

                    // Verify packed vertex corner indices stay in bounds of the batch vertex buffer.
                    let [a, b, c, _] = packed_abc.to_le_bytes();
                    for corner in [a, b, c] {
                        let vi = cluster.vertex_base as usize + usize::from(corner);
                        assert!(vi < batch.vertices.len());
                    }

                    let encoded =
                        pack_vis_id(instance_id, meshlet_slot, local_tri, alloc.material_slot);
                    let decoded = crate::visibility::decode(encoded);
                    assert_eq!(
                        decoded,
                        Some((instance_id, meshlet_slot, local_tri, alloc.material_slot))
                    );
                }
            }
        }

        // Also cook a multi-meshlet grid (>124 triangles) simulating a loaded GLB Part and verify
        // multi-cluster meshlet slots and visibility::decode round-trip.
        let mut glb_verts = Vec::new();
        let mut glb_indices = Vec::new();
        let grid_n = 16u32;
        for z in 0..=grid_n {
            for x in 0..=grid_n {
                #[allow(clippy::cast_precision_loss)]
                let fx = x as f32 * 0.25;
                #[allow(clippy::cast_precision_loss)]
                let fz = z as f32 * 0.25;
                glb_verts.push(Vertex {
                    position: [fx, 0.0, fz],
                    normal: [0.0, 1.0, 0.0],
                    uv: [fx * 0.25, fz * 0.25],
                });
            }
        }
        let stride = grid_n + 1;
        for z in 0..grid_n {
            for x in 0..grid_n {
                let a = z * stride + x;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                glb_indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let glb_cooked =
            CookedVisMesh::cook(&glb_verts, &glb_indices, [0.9, 0.8, 0.7], 0.4, 0.1).unwrap();
        assert!(glb_cooked.clusters.len() >= 4);
        let glb_mesh_id = batch.append(&glb_cooked, SHAPE_BOX_OR_GLB, MAT_SLOT_GLB);
        let glb_alloc = batch.allocations[glb_mesh_id];
        assert_eq!(glb_alloc.tri_count, grid_n * grid_n * 2);
        for global_tri in glb_alloc.tri_start..glb_alloc.tri_start + glb_alloc.tri_count {
            let [_, meshlet_slot] = batch.triangles[global_tri as usize];
            let cluster = batch.clusters[meshlet_slot as usize];
            let local_tri = u8::try_from(global_tri - cluster.triangle_base).unwrap();
            let encoded = pack_vis_id(99, meshlet_slot, local_tri, MAT_SLOT_GLB);
            assert_eq!(
                crate::visibility::decode(encoded),
                Some((99, meshlet_slot, local_tri, MAT_SLOT_GLB))
            );
        }
    }

    #[test]
    fn reservoir_history_resets_cleanly_on_resize_and_camera_cut() {
        let mut history = HistoryState::default();
        let eye_a = Vec3::new(0.0, 1.5, 4.0);
        let proj =
            glam::camera::rh::proj::directx::perspective(45.0_f32.to_radians(), 1.0, 0.1, 40.0);
        let vp_a = proj * glam::camera::rh::view::look_at_mat4(eye_a, Vec3::ZERO, Vec3::Y);

        // Frame 0 starts with invalid history so fresh reservoirs seed cleanly.
        let s0 = history.advance(eye_a, vp_a);
        assert!(!s0.history_valid);
        assert_eq!(s0.frame_index, 0);
        assert_eq!(s0.ping, 0);

        // Smooth camera step keeps temporal history valid and toggles ping-pong target.
        let eye_b = eye_a + Vec3::new(0.05, 0.0, -0.05);
        let vp_b = proj * glam::camera::rh::view::look_at_mat4(eye_b, Vec3::ZERO, Vec3::Y);
        let s1 = history.advance(eye_b, vp_b);
        assert!(s1.history_valid);
        assert_eq!(s1.frame_index, 1);
        assert_eq!(s1.ping, 1);
        assert_eq!(s1.prev_camera_pos, eye_a);
        assert_eq!(s1.prev_vp, vp_a);

        // Camera teleport cut (> 2.5 m) invalidates history cleanly.
        let eye_cut = Vec3::new(12.0, 1.5, 4.0);
        let vp_cut = proj
            * glam::camera::rh::view::look_at_mat4(eye_cut, Vec3::new(12.0, 0.0, 0.0), Vec3::Y);
        let s2 = history.advance(eye_cut, vp_cut);
        assert!(!s2.history_valid);
        assert_eq!(s2.frame_index, 0);
        assert_eq!(s2.ping, 0);

        // Subsequent smooth frame re-enables temporal reuse.
        let s3 = history.advance(eye_cut + Vec3::new(0.02, 0.0, 0.0), vp_cut);
        assert!(s3.history_valid);
        assert_eq!(s3.frame_index, 1);

        // 180-degree camera snap rotation invalidates history cleanly.
        let vp_snap = proj
            * glam::camera::rh::view::look_at_mat4(eye_cut, Vec3::new(12.0, 0.0, 20.0), Vec3::Y);
        let s4 = history.advance(eye_cut, vp_snap);
        assert!(!s4.history_valid);
        assert_eq!(s4.frame_index, 0);

        // Explicit resize / mode-switch reset invalidates history on next frame.
        let s5 = history.advance(eye_cut, vp_snap);
        assert!(s5.history_valid);
        history.reset();
        let s6 = history.advance(eye_cut, vp_snap);
        assert!(!s6.history_valid);
        assert_eq!(s6.frame_index, 0);
    }
}
