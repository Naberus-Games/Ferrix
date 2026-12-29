// Conservative 4x MSAA depth resolve into power-of-two Hierarchical-Z (HZB) mip 0.
// Takes max depth across all 4 MSAA samples and every source depth pixel whose extent
// overlaps each mip-0 texel for standard Less depth compare (0.0 = near, 1.0 = far) so
// thin foliage and silhouette edges never cause false occlusion.

@group(0) @binding(0) var depth_msaa: texture_depth_multisampled_2d;
@group(0) @binding(1) var dst_mip0: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn resolve_msaa_depth(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_dims = vec2<i32>(textureDimensions(dst_mip0));
    let coord = vec2<i32>(gid.xy);
    if (coord.x >= dst_dims.x || coord.y >= dst_dims.y) {
        return;
    }
    let src_dims = vec2<i32>(textureDimensions(depth_msaa));
    let src_min_x = (coord.x * src_dims.x) / dst_dims.x;
    let src_max_x = min(((coord.x + 1) * src_dims.x + dst_dims.x - 1) / dst_dims.x - 1, src_dims.x - 1);
    let src_min_y = (coord.y * src_dims.y) / dst_dims.y;
    let src_max_y = min(((coord.y + 1) * src_dims.y + dst_dims.y - 1) / dst_dims.y - 1, src_dims.y - 1);

    var farthest = 0.0;
    for (var py = src_min_y; py <= src_max_y; py = py + 1) {
        for (var px = src_min_x; px <= src_max_x; px = px + 1) {
            let p = vec2<i32>(px, py);
            let s0 = textureLoad(depth_msaa, p, 0);
            let s1 = textureLoad(depth_msaa, p, 1);
            let s2 = textureLoad(depth_msaa, p, 2);
            let s3 = textureLoad(depth_msaa, p, 3);
            farthest = max(farthest, max(max(s0, s1), max(s2, s3)));
        }
    }
    textureStore(dst_mip0, coord, vec4<f32>(farthest, 0.0, 0.0, 1.0));
}
