// GPU-driven meshlet DAG LOD selection, frustum culling, Hi-Z occlusion culling,
// and draw_indirect stream compaction.

struct CullUniforms {
    view_proj: mat4x4<f32>,
    // 6 normalized frustum planes (nx, ny, nz, d) pointing inward.
    planes: array<vec4<f32>, 6>,
    // xyz = camera world position, w = projection scale (height / (2 * tan(fov/2)))
    camera_proj: vec4<f32>,
    // x = hzb width, y = hzb height, z = hzb mip count, w = pixel error threshold
    hzb_and_error: vec4<f32>,
    // x = cluster_count, y = enable_lod, z = enable_frustum, w = enable_hzb
    flags: vec4<u32>,
}

struct GpuCluster {
    // xyz = bounding sphere center (world space), w = radius
    bounds: vec4<f32>,
    // x = source triangle start, y = triangle count, z = instance, w = material
    info: vec4<u32>,
    // x = producer_error (< 0 for base meshlets), y = consumer_error (>= 1e20 for roots),
    // z = vertex_base, w = cluster_slot
    lod_and_slot: vec4<f32>,
}

struct DrawIndirectArgs {
    vertex_count: atomic<u32>,
    instance_count: u32,
    first_vertex: u32,
    first_instance: u32,
}

struct CullStats {
    visible_clusters: atomic<u32>,
    culled_lod: atomic<u32>,
    culled_frustum: atomic<u32>,
    culled_hzb: atomic<u32>,
}

@group(0) @binding(0) var<uniform> u: CullUniforms;
@group(0) @binding(1) var<storage, read> clusters: array<GpuCluster>;
@group(0) @binding(2) var<storage, read> src_triangles: array<vec2<u32>>;
@group(0) @binding(3) var<storage, read_write> dst_triangles: array<vec2<u32>>;
@group(0) @binding(4) var<storage, read_write> draw_args: DrawIndirectArgs;
@group(0) @binding(5) var<storage, read_write> stats: CullStats;
@group(0) @binding(6) var hzb_tex: texture_2d<f32>;

fn frustum_visible(center: vec3<f32>, radius: f32) -> bool {
    for (var i = 0u; i < 6u; i = i + 1u) {
        let p = u.planes[i];
        if (dot(p.xyz, center) + p.w < -radius) {
            return false;
        }
    }
    return true;
}

fn hzb_occluded(center: vec3<f32>, radius: f32) -> bool {
    let hzb_w = u.hzb_and_error.x;
    let hzb_h = u.hzb_and_error.y;
    let mip_count = u.hzb_and_error.z;
    if (hzb_w < 1.0 || hzb_h < 1.0 || mip_count < 1.0) {
        return false;
    }

    // Project 8 corners of the bounding cube around the sphere for conservative screen AABB.
    var min_uv = vec2<f32>(1.0, 1.0);
    var max_uv = vec2<f32>(0.0, 0.0);
    var min_z = 1.0;

    for (var corner = 0u; corner < 8u; corner = corner + 1u) {
        let sx = select(-radius, radius, (corner & 1u) != 0u);
        let sy = select(-radius, radius, (corner & 2u) != 0u);
        let sz = select(-radius, radius, (corner & 4u) != 0u);
        let clip = u.view_proj * vec4<f32>(center + vec3<f32>(sx, sy, sz), 1.0);
        // If any corner is behind or on the near plane, conservatively keep visible.
        if (clip.w <= 0.0001) {
            return false;
        }
        let ndc = clip.xyz / clip.w;
        let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        min_uv = min(min_uv, uv);
        max_uv = max(max_uv, uv);
        min_z = min(min_z, ndc.z);
    }

    min_uv = clamp(min_uv, vec2<f32>(0.0), vec2<f32>(1.0));
    max_uv = clamp(max_uv, vec2<f32>(0.0), vec2<f32>(1.0));
    if (min_z <= 0.0) {
        return false;
    }

    let rect_px = (max_uv - min_uv) * vec2<f32>(hzb_w, hzb_h);
    let max_dim = max(rect_px.x, rect_px.y);
    let mip_f = clamp(ceil(log2(max(max_dim, 1.0))), 0.0, max(mip_count - 1.0, 0.0));
    let mip = i32(mip_f);

    let dims = vec2<i32>(textureDimensions(hzb_tex, mip));
    let c0 = clamp(vec2<i32>(min_uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));
    let c1 = clamp(vec2<i32>(max_uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));

    let d00 = textureLoad(hzb_tex, vec2<i32>(c0.x, c0.y), mip).x;
    let d10 = textureLoad(hzb_tex, vec2<i32>(c1.x, c0.y), mip).x;
    let d01 = textureLoad(hzb_tex, vec2<i32>(c0.x, c1.y), mip).x;
    let d11 = textureLoad(hzb_tex, vec2<i32>(c1.x, c1.y), mip).x;
    let max_depth = max(max(d00, d10), max(d01, d11));

    // Standard Less depth (0 = near, 1 = far): occluded if sphere's nearest Z is farther than HZB max.
    return min_z > max_depth + 0.0005;
}

@compute @workgroup_size(64)
fn cull(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= u.flags.x) {
        return;
    }
    let cluster = clusters[idx];
    let center = cluster.bounds.xyz;
    let radius = cluster.bounds.w;

    // 1. GPU DAG LOD cut evaluation.
    let producer_err = cluster.lod_and_slot.x;
    let consumer_err = cluster.lod_and_slot.y;
    if (u.flags.y != 0u) {
        let threshold = u.hzb_and_error.w;
        // Convert world-space error to screen-space pixels when proj_scale > 0, else direct tolerance.
        let dist = max(length(center - u.camera_proj.xyz) - radius, 0.25);
        let scale = select(1.0, u.camera_proj.w / dist, u.camera_proj.w > 0.0);
        let prod_active = (producer_err < 0.0) || (threshold > 0.0 && producer_err * scale <= threshold);
        let cons_active = (consumer_err < 1.0e19) && (threshold > 0.0 && consumer_err * scale <= threshold);
        if (!prod_active || cons_active) {
            _ = atomicAdd(&stats.culled_lod, 1u);
            return;
        }
    } else {
        // When LOD is disabled, draw base full-detail meshlets only.
        if (producer_err >= 0.0) {
            _ = atomicAdd(&stats.culled_lod, 1u);
            return;
        }
    }

    // 2. GPU Frustum culling.
    if (u.flags.z != 0u && !frustum_visible(center, radius)) {
        _ = atomicAdd(&stats.culled_frustum, 1u);
        return;
    }

    // 3. GPU Hi-Z occlusion culling.
    if (u.flags.w != 0u && hzb_occluded(center, radius)) {
        _ = atomicAdd(&stats.culled_hzb, 1u);
        return;
    }

    // 4. Compact surviving triangles into the draw_indirect buffer.
    let tri_start = cluster.info.x;
    let tri_count = cluster.info.y;
    let out_vert_base = atomicAdd(&draw_args.vertex_count, tri_count * 3u);
    let out_tri_base = out_vert_base / 3u;
    for (var t = 0u; t < tri_count; t = t + 1u) {
        dst_triangles[out_tri_base + t] = src_triangles[tri_start + t];
    }
    _ = atomicAdd(&stats.visible_clusters, 1u);
}
