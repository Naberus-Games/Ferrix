@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var y_plane: texture_storage_2d<r8unorm, write>;
@group(0) @binding(2) var cbcr_plane: texture_storage_2d<rg8unorm, write>;

// Single-pass 2x2 quad RGB -> BT.601 full-range NV12 converter matching
// gpui_platform_apple's ycbcrToRGBTransform shader. Reads each source pixel once.
@compute @workgroup_size(8, 8, 1)
fn cs_nv12(@builtin(global_invocation_id) id: vec3<u32>) {
    let chroma_size = textureDimensions(cbcr_plane);
    if id.x >= chroma_size.x || id.y >= chroma_size.y {
        return;
    }
    let base = id.xy * 2u;
    let p00 = textureLoad(src_tex, base + vec2<u32>(0u, 0u), 0).rgb;
    let p10 = textureLoad(src_tex, base + vec2<u32>(1u, 0u), 0).rgb;
    let p01 = textureLoad(src_tex, base + vec2<u32>(0u, 1u), 0).rgb;
    let p11 = textureLoad(src_tex, base + vec2<u32>(1u, 1u), 0).rgb;

    let y_coeff = vec3<f32>(0.299, 0.587, 0.114);
    textureStore(
        y_plane,
        base + vec2<u32>(0u, 0u),
        vec4<f32>(clamp(dot(p00, y_coeff), 0.0, 1.0), 0.0, 0.0, 1.0),
    );
    textureStore(
        y_plane,
        base + vec2<u32>(1u, 0u),
        vec4<f32>(clamp(dot(p10, y_coeff), 0.0, 1.0), 0.0, 0.0, 1.0),
    );
    textureStore(
        y_plane,
        base + vec2<u32>(0u, 1u),
        vec4<f32>(clamp(dot(p01, y_coeff), 0.0, 1.0), 0.0, 0.0, 1.0),
    );
    textureStore(
        y_plane,
        base + vec2<u32>(1u, 1u),
        vec4<f32>(clamp(dot(p11, y_coeff), 0.0, 1.0), 0.0, 0.0, 1.0),
    );

    let avg = (p00 + p10 + p01 + p11) * 0.25;
    let cb = clamp(dot(avg, vec3<f32>(-0.168736, -0.331264, 0.5)) + 0.5, 0.0, 1.0);
    let cr = clamp(dot(avg, vec3<f32>(0.5, -0.418688, -0.081312)) + 0.5, 0.0, 1.0);
    textureStore(cbcr_plane, id.xy, vec4<f32>(cb, cr, 0.0, 1.0));
}
