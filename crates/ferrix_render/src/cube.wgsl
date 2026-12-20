struct Matrices {
    view_projection: mat4x4f,
    model: mat4x4f,
}
@group(0) @binding(0) var<uniform> scene: Matrices;

struct Varyings {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) local: vec3f,
    @location(2) @interpolate(flat) face: u32,
}

// Two triangles per outward-facing quad. Face six is the ground.
const corners = array(vec2f(-1,-1), vec2f(1,-1), vec2f(1,1),
                      vec2f(-1,-1), vec2f(1,1), vec2f(-1,1));
@vertex fn vertex(@builtin(vertex_index) index: u32) -> Varyings {
    let face = index / 6u;
    let uv = corners[index % 6u];
    let axis = face % 3u;
    let sign_z = select(-1.0, 1.0, face < 3u);
    let p = vec3f(uv.x * sign_z, uv.y, sign_z) * 0.5;
    let local = select(select(p, p.zxy, axis == 0u), p.yzx, axis == 1u);
    var world = (scene.model * vec4f(local, 1)).xyz;
    if face == 6u { world = vec3f(uv.x, 0, -uv.y) * 32.0; }
    return Varyings(scene.view_projection * vec4f(world, 1), world, local, face);
}

@fragment fn fragment(v: Varyings) -> @location(0) vec4f {
    return shade(v.world, v.local, v.face == 6u, scene.model);
}
