struct ArenaUniform {
    vp: mat4x4f,
    // [cluster_colors (0 or 1), time_sec, 0, 0]
    params: vec4f,
}
@group(0) @binding(0) var<uniform> arena: ArenaUniform;
@group(0) @binding(1) var<storage, read> positions: array<vec4f>;
// Each triangle: [v0, v1, v2, meshlet_id]
@group(0) @binding(2) var<storage, read> triangles: array<vec4u>;
@group(0) @binding(3) var<storage, read> instances: array<mat4x4f>;

const LIGHT: vec3f = vec3f(0.4279605, 0.8024259, 0.4158083);

struct MeshletVertex {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) @interpolate(flat) meshlet: u32,
}

@vertex fn meshlet_vs(@builtin(vertex_index) vid: u32) -> MeshletVertex {
    let tri = triangles[vid / 3u];
    let corner = vid % 3u;
    let p0 = positions[tri.x].xyz;
    let p1 = positions[tri.y].xyz;
    let p2 = positions[tri.z].xyz;
    let n = normalize(cross(p1 - p0, p2 - p0));
    var p = p0;
    if corner == 1u {
        p = p1;
    } else if corner == 2u {
        p = p2;
    }
    return MeshletVertex(arena.vp * vec4f(p, 1.0), p, n, tri.w);
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> vec3f {
    let k = vec3f(1.0, 2.0 / 3.0, 1.0 / 3.0);
    let p = abs(fract(vec3f(h) + k) * 6.0 - 3.0);
    return v * mix(vec3f(1.0), clamp(p - 1.0, vec3f(0.0), vec3f(1.0)), s);
}

@fragment fn meshlet_fs(v: MeshletVertex) -> @location(0) vec4f {
    let n = normalize(v.normal);
    let ndl = max(dot(n, LIGHT), 0.0);
    let sky = 0.22 + 0.16 * max(n.y, 0.0);
    let rim = pow(1.0 - max(n.y, 0.0), 2.5) * 0.18;

    let height_t = clamp((v.world.y - 0.12) / 1.15, 0.0, 1.0);
    let sculpted = mix(vec3f(0.06, 0.24, 0.42), vec3f(0.28, 0.78, 0.94), height_t);

    let hue = fract(f32(v.meshlet) * 0.61803399 + 0.13);
    let cluster = hsv_to_rgb(hue, 0.68, 0.85);
    let base = mix(sculpted, cluster, arena.params.x);

    let lit = base * (sky + ndl * 0.95) + vec3f(0.10, 0.35, 0.55) * rim;
    return vec4f(lit, 1.0);
}

// Unit cube (36 vertices, CCW outward faces).
const CUBE_POS: array<vec3f, 8> = array(
    vec3f(-0.5, -0.5, -0.5),
    vec3f(0.5, -0.5, -0.5),
    vec3f(-0.5, 0.5, -0.5),
    vec3f(0.5, 0.5, -0.5),
    vec3f(-0.5, -0.5, 0.5),
    vec3f(0.5, -0.5, 0.5),
    vec3f(-0.5, 0.5, 0.5),
    vec3f(0.5, 0.5, 0.5),
);

const CUBE_IDX: array<u32, 36> = array(
    0u, 2u, 3u, 0u, 3u, 1u,
    4u, 5u, 7u, 4u, 7u, 6u,
    0u, 4u, 6u, 0u, 6u, 2u,
    1u, 3u, 7u, 1u, 7u, 5u,
    0u, 1u, 5u, 0u, 5u, 4u,
    2u, 6u, 7u, 2u, 7u, 3u,
);

const CUBE_NORM: array<vec3f, 6> = array(
    vec3f(0.0, 0.0, -1.0),
    vec3f(0.0, 0.0, 1.0),
    vec3f(-1.0, 0.0, 0.0),
    vec3f(1.0, 0.0, 0.0),
    vec3f(0.0, -1.0, 0.0),
    vec3f(0.0, 1.0, 0.0),
);

struct CubeVertex {
    @builtin(position) clip: vec4f,
    @location(0) normal: vec3f,
    @location(1) @interpolate(flat) id: u32,
}

@vertex fn cube_vs(
    @builtin(vertex_index) vid: u32,
    @builtin(instance_index) iid: u32,
) -> CubeVertex {
    let model = instances[iid];
    let local = CUBE_POS[CUBE_IDX[vid]];
    let n_local = CUBE_NORM[vid / 6u];
    let world = (model * vec4f(local, 1.0)).xyz;
    let n_world = normalize((model * vec4f(n_local, 0.0)).xyz);
    return CubeVertex(arena.vp * vec4f(world, 1.0), n_world, iid);
}

@fragment fn cube_fs(v: CubeVertex) -> @location(0) vec4f {
    let n = normalize(v.normal);
    let ndl = max(dot(n, LIGHT), 0.0);
    let sky = 0.24 + 0.14 * max(n.y, 0.0);
    let accent = select(
        vec3f(0.18, 0.72, 0.92),
        vec3f(0.95, 0.56, 0.22),
        (v.id % 4u) == 0u,
    );
    return vec4f(accent * (sky + ndl * 0.92), 1.0);
}

const GROUND_POS: array<vec3f, 6> = array(
    vec3f(-32.0, 0.0, 32.0),
    vec3f(32.0, 0.0, 32.0),
    vec3f(32.0, 0.0, -32.0),
    vec3f(-32.0, 0.0, 32.0),
    vec3f(32.0, 0.0, -32.0),
    vec3f(-32.0, 0.0, -32.0),
);

struct GroundVertex {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
}

@vertex fn ground_vs(@builtin(vertex_index) vid: u32) -> GroundVertex {
    let p = GROUND_POS[vid];
    return GroundVertex(arena.vp * vec4f(p, 1.0), p);
}

@fragment fn ground_fs(v: GroundVertex) -> @location(0) vec4f {
    let xz = v.world.xz;
    let fw = max(fwidth(xz), vec2f(1e-4));
    let cell = abs(fract(xz - 0.5) - 0.5) / fw;
    let line = 1.0 - min(min(cell.x, cell.y), 1.0);
    let major_cell = abs(fract(xz * 0.25 - 0.5) - 0.5) / (fw * 0.25);
    let major = 1.0 - min(min(major_cell.x, major_cell.y), 1.0);
    let fade = exp(-dot(xz, xz) * 0.0045);
    let base = vec3f(0.014, 0.022, 0.042);
    let grid = vec3f(0.08, 0.22, 0.36) * line * 0.45 + vec3f(0.16, 0.45, 0.65) * major * 0.45;
    let bg = vec3f(0.008, 0.013, 0.025);
    return vec4f(mix(bg, base + grid, fade), 1.0);
}
