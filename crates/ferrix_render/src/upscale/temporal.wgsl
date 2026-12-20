@group(0) @binding(0) var color: texture_2d<f32>;
@group(0) @binding(1) var bilinear: sampler;
@group(0) @binding(2) var depth: texture_depth_2d;
@group(0) @binding(3) var motion: texture_2d<f32>;
@group(0) @binding(4) var history: texture_2d<f32>;
@group(0) @binding(5) var<uniform> params: vec4f;
@group(0) @binding(6) var bounds: texture_2d<u32>;
@group(0) @binding(7) var dst_bounds: texture_storage_2d<rgba32uint, write>;

var<workgroup> tile: array<vec3f, 100>;

// Precompute the 3x3 render-pixel color neighborhood once per render pixel
// using workgroup shared memory instead of 9 loads per display pixel.
@compute @workgroup_size(8, 8)
fn neighborhood(
    @builtin(workgroup_id) wg: vec3u,
    @builtin(local_invocation_id) lid: vec3u,
    @builtin(global_invocation_id) gid: vec3u,
) {
    let size = textureDimensions(color);
    let last = vec2i(size) - 1;
    let base = vec2i(wg.xy * vec2u(8u, 8u)) - vec2i(1, 1);
    let local = lid.y * 8u + lid.x;
    for (var i = local; i < 100u; i += 64u) {
        let coord = clamp(base + vec2i(i32(i % 10u), i32(i / 10u)), vec2i(0), last);
        tile[i] = textureLoad(color, coord, 0).rgb;
    }
    workgroupBarrier();
    if gid.x >= size.x || gid.y >= size.y {
        return;
    }
    var lo = tile[(lid.y + 1u) * 10u + lid.x + 1u];
    var hi = lo;
    var m1 = vec3f(0.0);
    var m2 = vec3f(0.0);
    for (var dy = 0u; dy < 3u; dy++) {
        let row = (lid.y + dy) * 10u + lid.x;
        let a = tile[row];
        let b = tile[row + 1u];
        let c = tile[row + 2u];
        lo = min(lo, min(a, min(b, c)));
        hi = max(hi, max(a, max(b, c)));
        m1 += a + b + c;
        m2 += a * a + b * b + c * c;
    }
    // Intersect variance bounds (mean +/- 1.25 sigma) with the 3x3 min/max
    // box so moving shadows on static geometry do not ghost across outliers.
    let mean = m1 * (1.0 / 9.0);
    let sigma = sqrt(max(m2 * (1.0 / 9.0) - mean * mean, vec3f(0.0)));
    lo = max(lo, mean - sigma * 1.25);
    hi = min(hi, mean + sigma * 1.25);
    textureStore(
        dst_bounds,
        vec2i(gid.xy),
        vec4u(
            pack2x16float(lo.rg),
            pack2x16float(vec2f(lo.b, hi.r)),
            pack2x16float(hi.gb),
            0u,
        ),
    );
}

@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(vec2f(f32((i << 1u) & 2u), f32(i & 2u))*2.0-1.0,0,1);
}

struct Result {
    @location(0) display: vec4f,
    @location(1) next: vec4f,
}
@fragment fn reconstruct(@builtin(position) position: vec4f) -> Result {
    let size = vec2f(textureDimensions(color));
    let uv = position.xy / vec2f(textureDimensions(history));
    let shifted = uv + params.xy / size;
    let last = vec2i(size)-1;
    let p = clamp(vec2i(floor(shifted*size)), vec2i(0), last);
    let velocity = textureLoad(motion,p,0);
    let old_uv = uv + velocity.xy / size;
    let current = textureSampleLevel(color,bilinear,shifted,0).rgb;
    // Store reversed depth in the FP16 alpha channel for precision in the distance.
    let z = 1.0-textureLoad(depth,p,0);
    var result = current;
    if params.z == 0.0 && velocity.w > 0.0 && all(old_uv >= vec2f(0)) && all(old_uv < vec2f(1)) {
        let old = textureSampleLevel(history,bilinear,old_uv,0);
        if abs(old.a-velocity.z) < max(0.00002,0.015*velocity.z) {
            // Bound history to the precomputed variance-clipped 3x3 neighborhood.
            let packed = textureLoad(bounds,p,0);
            let b0 = unpack2x16float(packed.x);
            let b1 = unpack2x16float(packed.y);
            let b2 = unpack2x16float(packed.z);
            let lo = min(current,vec3f(b0,b1.x));
            let hi = max(current,vec3f(b1.y,b2));
            let clamped = clamp(old.rgb,lo,hi);
            let mismatch = length(old.rgb - clamped) / max(length(hi - lo), 0.04);
            let base_reuse = clamp(0.9-length(velocity.xy)*0.035,0.45,0.9);
            let reuse = base_reuse / (1.0 + mismatch * 0.75);
            result = mix(current,clamped,reuse);
        }
    }
    return Result(vec4f(result,1),vec4f(result,z));
}
