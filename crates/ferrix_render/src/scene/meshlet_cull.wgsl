// SceneRenderer 2-pass GPU-driven meshlet DAG LOD, 6-plane frustum culling,
// and conservative Hi-Z (HZB) occlusion culling -> draw_indexed_indirect.
//
// Pass 1 (`cull_pass1`): tests LOD + frustum + previous-frame HZB (`prev_view_proj`).
//   - Visible clusters emit indices into Pass 1's indirect draw buffer.
//   - Clusters occluded in prev-frame HZB set `retest_mask[retest_idx] = 1` for Pass 2.
// Pass 2 (`cull_pass2`): runs ONLY on `retest_mask == 1` clusters after building the
//   current frame's HZB from Pass 1's depth buffer, testing with current `view_proj`.
//   - Truly occluded clusters stay culled (`culled_hzb++`).
//   - Newly disoccluded clusters emit indices into Pass 2 on the exact same frame (zero pop-in).

struct SceneCullUniform {
    model: mat4x4<f32>,
    // Pass 1: previous-frame view_proj (for prev-frame HZB); Pass 2: current view_proj.
    hzb_view_proj: mat4x4<f32>,
    planes: array<vec4<f32>, 6>,
    // xyz = camera world pos, w = projection scale (height / (2 * tan(fov/2)))
    camera_proj: vec4<f32>,
    // x = hzb width, y = hzb height, z = hzb mip count, w = error_threshold (f32)
    hzb_info: vec4<f32>,
    // x = cluster_count, y = arg_slot, z = dst_index_base, w = cluster_retest_offset
    params: vec4<u32>,
    // x = enable_hzb (0|1), y = reserved, z = reserved, w = reserved
    flags: vec4<u32>,
}

struct SceneCluster {
    // xyz = local bounding sphere center, w = local radius
    bounds: vec4<f32>,
    // Shared transition group bounding spheres for crack-free DAG cut evaluation
    prod_bounds: vec4<f32>,
    cons_bounds: vec4<f32>,
    // x = src_index_start, y = index_count, z = unused, w = unused
    range: vec4<u32>,
    // x = producer_error (< 0 for base), y = consumer_error (>= 1e19 for root)
    lod: vec4<f32>,
}

struct DrawIndexedIndirect {
    index_count: atomic<u32>,
    instance_count: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
}

struct SceneCullStats {
    visible_pass1: atomic<u32>,
    visible_pass2: atomic<u32>,
    culled_frustum: atomic<u32>,
    culled_hzb: atomic<u32>,
}

@group(0) @binding(0) var<uniform> cu: SceneCullUniform;
@group(0) @binding(1) var<storage, read> clusters: array<SceneCluster>;
@group(0) @binding(2) var<storage, read> src_indices: array<u32>;
@group(0) @binding(3) var<storage, read_write> dst_indices: array<u32>;
@group(0) @binding(4) var<storage, read_write> draw_args: array<DrawIndexedIndirect>;
@group(0) @binding(5) var<storage, read_write> retest_mask: array<u32>;
@group(0) @binding(6) var<storage, read_write> stats: SceneCullStats;
@group(0) @binding(7) var hzb_tex: texture_2d<f32>;

fn sphere_in_frustum(center: vec3<f32>, radius: f32) -> bool {
    for (var i = 0u; i < 6u; i = i + 1u) {
        let p = cu.planes[i];
        if (dot(p.xyz, center) + p.w < -radius) {
            return false;
        }
    }
    return true;
}

fn sphere_hzb_occluded(center: vec3<f32>, radius: f32) -> bool {
    let hzb_w = cu.hzb_info.x;
    let hzb_h = cu.hzb_info.y;
    let mip_count = cu.hzb_info.z;
    if (hzb_w < 1.0 || hzb_h < 1.0 || mip_count < 1.0) {
        return false;
    }

    var min_uv = vec2<f32>(1.0e9, 1.0e9);
    var max_uv = vec2<f32>(-1.0e9, -1.0e9);
    var min_z = 1.0;

    for (var corner = 0u; corner < 8u; corner = corner + 1u) {
        let sx = select(-radius, radius, (corner & 1u) != 0u);
        let sy = select(-radius, radius, (corner & 2u) != 0u);
        let sz = select(-radius, radius, (corner & 4u) != 0u);
        let clip = cu.hzb_view_proj * vec4<f32>(center + vec3<f32>(sx, sy, sz), 1.0);
        // Any corner behind or touching near plane -> conservatively visible.
        if (clip.w <= 0.0001) {
            return false;
        }
        let ndc = clip.xyz / clip.w;
        let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        min_uv = min(min_uv, uv);
        max_uv = max(max_uv, uv);
        min_z = min(min_z, ndc.z);
    }

    // If any corner projects outside the HZB viewport (e.g. entered view after camera turn)
    // or crosses the near plane, conservatively keep visible in Pass 1 (zero turn pop-in).
    if (min_z <= 0.0 || min_uv.x < 0.0 || max_uv.x > 1.0 || min_uv.y < 0.0 || max_uv.y > 1.0) {
        return false;
    }

    let rect_px = (max_uv - min_uv) * vec2<f32>(hzb_w, hzb_h);
    let max_dim = max(rect_px.x, rect_px.y);
    let mip_hi = i32(clamp(ceil(log2(max(max_dim, 1.0))), 0.0, max(mip_count - 1.0, 0.0)));
    let mip_lo = max(mip_hi - 1, 0);

    let dims_lo = vec2<i32>(textureDimensions(hzb_tex, mip_lo));
    let c0_lo = clamp(vec2<i32>(floor(min_uv * vec2<f32>(dims_lo))), vec2<i32>(0), dims_lo - vec2<i32>(1));
    let c1_lo = clamp(vec2<i32>(floor(max_uv * vec2<f32>(dims_lo))), vec2<i32>(0), dims_lo - vec2<i32>(1));

    var mip = mip_hi;
    var c0 = c0_lo;
    var c1 = c1_lo;
    if ((c1_lo.x - c0_lo.x) <= 1 && (c1_lo.y - c0_lo.y) <= 1) {
        mip = mip_lo;
    } else {
        let dims_hi = vec2<i32>(textureDimensions(hzb_tex, mip_hi));
        c0 = clamp(vec2<i32>(floor(min_uv * vec2<f32>(dims_hi))), vec2<i32>(0), dims_hi - vec2<i32>(1));
        c1 = clamp(vec2<i32>(floor(max_uv * vec2<f32>(dims_hi))), vec2<i32>(0), dims_hi - vec2<i32>(1));
    }

    let d00 = textureLoad(hzb_tex, vec2<i32>(c0.x, c0.y), mip).x;
    let d10 = textureLoad(hzb_tex, vec2<i32>(c1.x, c0.y), mip).x;
    let d01 = textureLoad(hzb_tex, vec2<i32>(c0.x, c1.y), mip).x;
    let d11 = textureLoad(hzb_tex, vec2<i32>(c1.x, c1.y), mip).x;
    let max_depth = max(max(d00, d10), max(d01, d11));

    // Standard Less depth (0 = near, 1 = far): occluded iff sphere's nearest Z is farther than HZB max.
    return min_z > max_depth + 0.0005;
}

fn emit_cluster_indices(cluster: SceneCluster) {
    let src_start = cluster.range.x;
    let count = cluster.range.y;
    let arg_slot = cu.params.y;
    let dst_base = cu.params.z;
    let local_offset = atomicAdd(&draw_args[arg_slot].index_count, count);
    for (var i = 0u; i < count; i = i + 1u) {
        dst_indices[dst_base + local_offset + i] = src_indices[src_start + i];
    }
}

@compute @workgroup_size(64)
fn cull_pass1(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= cu.params.x) {
        return;
    }
    let retest_idx = cu.params.w + idx;
    let cluster = clusters[idx];

    let sx = length(cu.model[0].xyz);
    let sy = length(cu.model[1].xyz);
    let sz = length(cu.model[2].xyz);
    let max_scale = max(max(sx, sy), sz);
    let safe_scale = max(max_scale, 0.0001);

    // 1. Crack-free GPU DAG LOD cut evaluation using each transition's shared bounding sphere.
    let threshold = cu.hzb_info.w;
    let prod_center = (cu.model * vec4<f32>(cluster.prod_bounds.xyz, 1.0)).xyz;
    let prod_radius = cluster.prod_bounds.w * safe_scale;
    let prod_dist = max(length(prod_center - cu.camera_proj.xyz) - prod_radius, 0.25);
    let prod_scale = select(1.0, cu.camera_proj.w / prod_dist, cu.camera_proj.w > 0.0);

    let cons_center = (cu.model * vec4<f32>(cluster.cons_bounds.xyz, 1.0)).xyz;
    let cons_radius = cluster.cons_bounds.w * safe_scale;
    let cons_dist = max(length(cons_center - cu.camera_proj.xyz) - cons_radius, 0.25);
    let cons_scale = select(1.0, cu.camera_proj.w / cons_dist, cu.camera_proj.w > 0.0);

    let prod_err = cluster.lod.x * max_scale;
    let cons_err = cluster.lod.y * max_scale;
    let prod_active = (cluster.lod.x < 0.0) || (threshold > 0.0 && prod_err * prod_scale <= threshold);
    let cons_active = (cluster.lod.y < 1.0e19) && (threshold > 0.0 && cons_err * cons_scale <= threshold);
    if (!prod_active || cons_active) {
        retest_mask[retest_idx] = 0u;
        return;
    }

    let world_center = (cu.model * vec4<f32>(cluster.bounds.xyz, 1.0)).xyz;
    let world_radius = cluster.bounds.w * safe_scale;

    // 2. GPU 6-plane frustum culling.
    if (!sphere_in_frustum(world_center, world_radius)) {
        retest_mask[retest_idx] = 0u;
        _ = atomicAdd(&stats.culled_frustum, 1u);
        return;
    }

    // 3. Pass 1 previous-frame Hi-Z occlusion check: defer occluded candidates to Pass 2.
    if (cu.flags.x != 0u && sphere_hzb_occluded(world_center, world_radius)) {
        retest_mask[retest_idx] = 1u;
        return;
    }

    retest_mask[retest_idx] = 0u;
    emit_cluster_indices(cluster);
    _ = atomicAdd(&stats.visible_pass1, 1u);
}

@compute @workgroup_size(64)
fn cull_pass2(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= cu.params.x) {
        return;
    }
    let retest_idx = cu.params.w + idx;
    if (retest_mask[retest_idx] == 0u) {
        return;
    }
    retest_mask[retest_idx] = 0u;

    let cluster = clusters[idx];
    let sx = length(cu.model[0].xyz);
    let sy = length(cu.model[1].xyz);
    let sz = length(cu.model[2].xyz);
    let safe_scale = max(max(max(sx, sy), sz), 0.0001);
    let world_center = (cu.model * vec4<f32>(cluster.bounds.xyz, 1.0)).xyz;
    let world_radius = cluster.bounds.w * safe_scale;

    // Re-test against the CURRENT frame's freshly built HZB + current view_proj.
    if (sphere_hzb_occluded(world_center, world_radius)) {
        _ = atomicAdd(&stats.culled_hzb, 1u);
        return;
    }

    emit_cluster_indices(cluster);
    _ = atomicAdd(&stats.visible_pass2, 1u);
}
