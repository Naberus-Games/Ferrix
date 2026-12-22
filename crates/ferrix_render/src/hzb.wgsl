// Hierarchical-Z (HZB) conservative depth pyramid downsampler (max-depth for Less depth compare).

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var dst_tex: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_dims = vec2<i32>(textureDimensions(dst_tex));
    let coord = vec2<i32>(gid.xy);
    if (coord.x >= dst_dims.x || coord.y >= dst_dims.y) {
        return;
    }
    let src_dims = vec2<i32>(textureDimensions(src_tex, 0));
    let base = coord * 2;
    let c00 = clamp(base, vec2<i32>(0), src_dims - vec2<i32>(1));
    let c10 = clamp(base + vec2<i32>(1, 0), vec2<i32>(0), src_dims - vec2<i32>(1));
    let c01 = clamp(base + vec2<i32>(0, 1), vec2<i32>(0), src_dims - vec2<i32>(1));
    let c11 = clamp(base + vec2<i32>(1, 1), vec2<i32>(0), src_dims - vec2<i32>(1));

    let d00 = textureLoad(src_tex, c00, 0).x;
    let d10 = textureLoad(src_tex, c10, 0).x;
    let d01 = textureLoad(src_tex, c01, 0).x;
    let d11 = textureLoad(src_tex, c11, 0).x;
    let farthest = max(max(d00, d10), max(d01, d11));
    textureStore(dst_tex, coord, vec4<f32>(farthest, 0.0, 0.0, 1.0));
}
