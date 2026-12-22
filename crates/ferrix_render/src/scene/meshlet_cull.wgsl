// SceneRenderer GPU-driven meshlet DAG LOD + frustum culling -> draw_indexed_indirect.

struct SceneCullUniform {
    model: mat4x4<f32>,
    planes: array<vec4<f32>, 6>,
    // xyz = camera world pos, w = projection scale (height / (2 * tan(fov/2)))
    camera_proj: vec4<f32>,
    // x = cluster_count, y = arg_slot, z = dst_index_base, w = error_threshold_bits (f32)
    params: vec4<u32>,
}

struct SceneCluster {
    // xyz = local bounding sphere center, w = local radius
    bounds: vec4<f32>,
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

@group(0) @binding(0) var<uniform> cu: SceneCullUniform;
@group(0) @binding(1) var<storage, read> clusters: array<SceneCluster>;
@group(0) @binding(2) var<storage, read> src_indices: array<u32>;
@group(0) @binding(3) var<storage, read_write> dst_indices: array<u32>;
@group(0) @binding(4) var<storage, read_write> draw_args: array<DrawIndexedIndirect>;

fn sphere_in_frustum(center: vec3<f32>, radius: f32) -> bool {
    for (var i = 0u; i < 6u; i = i + 1u) {
        let p = cu.planes[i];
        if (dot(p.xyz, center) + p.w < -radius) {
            return false;
        }
    }
    return true;
}

@compute @workgroup_size(64)
fn cull_scene_meshlets(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= cu.params.x) {
        return;
    }
    let cluster = clusters[idx];

    // Transform local bounding sphere into world space using conservative max axis scale.
    let world_center = (cu.model * vec4<f32>(cluster.bounds.xyz, 1.0)).xyz;
    let sx = length(cu.model[0].xyz);
    let sy = length(cu.model[1].xyz);
    let sz = length(cu.model[2].xyz);
    let max_scale = max(max(sx, sy), sz);
    let world_radius = cluster.bounds.w * max(max_scale, 0.0001);

    // 1. GPU DAG LOD cut evaluation.
    let threshold = bitcast<f32>(cu.params.w);
    let prod_err = cluster.lod.x * max_scale;
    let cons_err = cluster.lod.y * max_scale;
    let dist = max(length(world_center - cu.camera_proj.xyz) - world_radius, 0.25);
    let scale = select(1.0, cu.camera_proj.w / dist, cu.camera_proj.w > 0.0);
    let prod_active = (cluster.lod.x < 0.0) || (threshold > 0.0 && prod_err * scale <= threshold);
    let cons_active = (cluster.lod.y < 1.0e19) && (threshold > 0.0 && cons_err * scale <= threshold);
    if (!prod_active || cons_active) {
        return;
    }

    // 2. GPU 6-plane frustum culling.
    if (!sphere_in_frustum(world_center, world_radius)) {
        return;
    }

    // 3. Compact surviving indices into the shared index buffer for draw_indexed_indirect.
    let src_start = cluster.range.x;
    let count = cluster.range.y;
    let arg_slot = cu.params.y;
    let dst_base = cu.params.z;
    let local_offset = atomicAdd(&draw_args[arg_slot].index_count, count);
    for (var i = 0u; i < count; i = i + 1u) {
        dst_indices[dst_base + local_offset + i] = src_indices[src_start + i];
    }
}
