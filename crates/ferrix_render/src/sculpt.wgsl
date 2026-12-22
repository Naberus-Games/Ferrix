// GPU compute digital sculpting shader for Ferrix M8.
// Supports Clay (0), Flatten (1), Pinch (2), Grab (3), Smooth (4), and Crease (5).

struct SculptVertex {
    position: vec4<f32>,
    normal: vec4<f32>,
};

struct SculptUniforms {
    center_radius: vec4<f32>,
    delta_strength: vec4<f32>,
    area_pos_pad: vec4<f32>,
    area_norm_pad: vec4<f32>,
    counts: vec4<u32>, // x = vertex_count, y = brush_id
};

@group(0) @binding(0) var<uniform> params: SculptUniforms;
@group(0) @binding(1) var<storage, read> src_verts: array<SculptVertex>;
@group(0) @binding(2) var<storage, read_write> dst_verts: array<SculptVertex>;
@group(0) @binding(3) var<storage, read> neighbor_offsets: array<u32>;
@group(0) @binding(4) var<storage, read> neighbor_indices: array<u32>;

fn brush_falloff(dist: f32, radius: f32) -> f32 {
    if (radius <= 1e-6 || dist >= radius) {
        return 0.0;
    }
    let t = clamp(dist / radius, 0.0, 1.0);
    let inv = 1.0 - t * t;
    return inv * inv;
}

@compute @workgroup_size(64)
fn sculpt_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= params.counts.x) {
        return;
    }

    let v = src_verts[idx];
    let p = v.position.xyz;
    let center = params.center_radius.xyz;
    let radius = params.center_radius.w;
    let delta = params.delta_strength.xyz;
    let strength = clamp(params.delta_strength.w, -4.0, 4.0);
    let area_pos = params.area_pos_pad.xyz;
    let area_norm = params.area_norm_pad.xyz;
    let brush = params.counts.y;

    let dist = length(p - center);
    let w = brush_falloff(dist, radius);
    var disp = vec3<f32>(0.0, 0.0, 0.0);

    if (w > 0.0) {
        if (brush == 0u) {
            // Clay
            let target_plane = area_pos + area_norm * (radius * 0.25 * strength);
            let to_plane = dot(target_plane - p, area_norm);
            disp = area_norm * (to_plane * w * min(abs(strength), 1.0) * 0.65)
                + area_norm * (radius * 0.12 * strength * w);
        } else if (brush == 1u) {
            // Flatten
            let signed_dist = dot(p - area_pos, area_norm);
            disp = -area_norm * (signed_dist * w * clamp(strength, 0.0, 1.0));
        } else if (brush == 2u) {
            // Pinch
            disp = (center - p) * (w * clamp(strength, -1.0, 1.0) * 0.5);
        } else if (brush == 3u) {
            // Grab
            disp = delta * (w * clamp(strength, 0.0, 2.0));
        } else if (brush == 4u) {
            // Smooth (Laplacian umbrella via CSR neighbor list)
            let start = neighbor_offsets[idx];
            let end = neighbor_offsets[idx + 1u];
            if (end > start) {
                var sum = vec3<f32>(0.0, 0.0, 0.0);
                for (var ni = start; ni < end; ni = ni + 1u) {
                    let nb_idx = neighbor_indices[ni];
                    sum = sum + src_verts[nb_idx].position.xyz;
                }
                let centroid = sum / f32(end - start);
                disp = (centroid - p) * (w * clamp(strength, 0.0, 1.0) * 0.75);
            }
        } else if (brush == 5u) {
            // Crease
            let pinch = (center - p) * (w * min(abs(strength), 1.0) * 0.35);
            let carve = -area_norm * (radius * 0.2 * strength * w);
            disp = pinch + carve;
        }
    }

    dst_verts[idx] = SculptVertex(vec4<f32>(p + disp, v.position.w), v.normal);
}
