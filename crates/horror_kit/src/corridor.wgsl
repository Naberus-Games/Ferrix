struct SceneUniform {
    view_proj: mat4x4f,
    eye: vec4f,         // xyz = eye pos, w = elapsed time
    flash_dir: vec4f,   // xyz = normalized flashlight dir, w = flashlight intensity
    beacon: vec4f,      // xyz = emergency beacon pos, w = beacon pulse intensity
}

@group(0) @binding(0)
var<uniform> scene: SceneUniform;

struct VertexIn {
    @location(0) pos: vec3f,
    @location(1) normal: vec3f,
    @location(2) material: u32,
}

struct VertexOut {
    @builtin(position) clip_pos: vec4f,
    @location(0) world_pos: vec3f,
    @location(1) normal: vec3f,
    @location(2) @interpolate(flat) material: u32,
}

@vertex
fn vertex(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    out.clip_pos = scene.view_proj * vec4f(in.pos, 1.0);
    out.world_pos = in.pos;
    out.normal = in.normal;
    out.material = in.material;
    return out;
}

fn hash2(p: vec2f) -> f32 {
    let h = dot(p, vec2f(127.1, 311.7));
    return fract(sin(h) * 43758.5453);
}

fn material_albedo(pos: vec3f, mat_id: u32) -> vec3f {
    // 0: floor tiles, 1: concrete walls/pillars, 2: ceiling ribs, 3: battery/prop, 4: fuse/beacon
    if mat_id == 0u {
        let grid = abs(fract(pos.xz * 1.0) - 0.5);
        let seam = smoothstep(0.46, 0.49, max(grid.x, grid.y));
        let grime = hash2(floor(pos.xz * 2.0)) * 0.04;
        return mix(vec3f(0.11, 0.12, 0.13) + grime, vec3f(0.04, 0.045, 0.05), seam);
    }
    if mat_id == 1u {
        let panel = smoothstep(0.47, 0.495, abs(fract(pos.z * 0.5) - 0.5));
        let stripe = smoothstep(0.06, 0.02, abs(pos.y - 1.1));
        let base = mix(vec3f(0.16, 0.17, 0.18), vec3f(0.08, 0.09, 0.10), panel);
        return mix(base, vec3f(0.24, 0.19, 0.12), stripe * 0.45);
    }
    if mat_id == 2u {
        return vec3f(0.07, 0.08, 0.095);
    }
    if mat_id == 3u {
        return vec3f(0.20, 0.62, 0.54);
    }
    return vec3f(0.75, 0.14, 0.12);
}

@fragment
fn fragment(in: VertexOut) -> @location(0) vec4f {
    let n = normalize(in.normal);
    let albedo = material_albedo(in.world_pos, in.material);
    let to_frag = in.world_pos - scene.eye.xyz;
    let dist = length(to_frag);
    let view_dir = -to_frag / max(dist, 1e-4);

    // Subtle cold ambient floor so silhouettes remain readable when flashlight is off.
    var lit = albedo * vec3f(0.018, 0.024, 0.032);

    // Dynamic flashlight frustum (slightly offset to right hand).
    let flash_origin = scene.eye.xyz + vec3f(0.14, -0.10, 0.0);
    let from_flash = in.world_pos - flash_origin;
    let flash_dist = length(from_flash);
    let flash_vec = from_flash / max(flash_dist, 1e-4);
    let cos_angle = dot(flash_vec, normalize(scene.flash_dir.xyz));
    let spot = smoothstep(0.84, 0.965, cos_angle);
    let atten = 1.0 / (1.0 + 0.09 * flash_dist + 0.035 * flash_dist * flash_dist);
    let ndotl = max(dot(n, -flash_vec), 0.0);
    let half_v = normalize(-flash_vec + view_dir);
    let spec = pow(max(dot(n, half_v), 0.0), 32.0) * 0.25;
    let flash_color = vec3f(1.0, 0.94, 0.84) * scene.flash_dir.w * 3.8;
    lit += (albedo * ndotl + vec3f(spec)) * flash_color * spot * atten;

    // Pulsing emergency red beacon down the corridor.
    let to_beacon = scene.beacon.xyz - in.world_pos;
    let b_dist = length(to_beacon);
    let b_dir = to_beacon / max(b_dist, 1e-4);
    let b_atten = 1.0 / (1.0 + 0.14 * b_dist + 0.06 * b_dist * b_dist);
    let b_ndotl = max(dot(n, b_dir), 0.0);
    lit += albedo * vec3f(1.0, 0.16, 0.12) * scene.beacon.w * 2.4 * b_ndotl * b_atten;
    if in.material == 4u {
        lit += vec3f(1.0, 0.18, 0.12) * (0.4 + scene.beacon.w * 1.4);
    }

    // Exponential height + distance atmospheric fog with subtle volumetric flashlight scatter.
    let height_density = exp(-max(in.world_pos.y, 0.0) * 0.35);
    let fog_density = 0.075 + 0.035 * height_density;
    let fog_factor = 1.0 - exp(-dist * fog_density);
    let beam_scatter = pow(max(dot(normalize(to_frag), normalize(scene.flash_dir.xyz)), 0.0), 14.0)
        * scene.flash_dir.w
        * (1.0 - exp(-dist * 0.18))
        * 0.16;
    let fog_color = vec3f(0.012, 0.017, 0.025) + vec3f(0.18, 0.17, 0.14) * beam_scatter;

    let final_rgb = mix(lit, fog_color, clamp(fog_factor, 0.0, 0.96)) + vec3f(0.14, 0.13, 0.11) * beam_scatter * 0.35;
    // Simple Reinhard-style filmic curve before sRGB output.
    let mapped = final_rgb / (final_rgb + vec3f(1.0));
    return vec4f(mapped, 1.0);
}
