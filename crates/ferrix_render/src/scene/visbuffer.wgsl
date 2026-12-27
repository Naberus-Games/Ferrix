// Multi-instance 64-bit Rg32Uint Visibility Buffer + 1-bounce temporal/spatial ReSTIR diffuse GI.

struct VisLight {
    pos_range: vec4f,
    color_intensity: vec4f,
}

struct VisFrameUniforms {
    view_projection: mat4x4f,
    previous_vp: mat4x4f,
    camera_pos: vec4f,
    // xyz = previous camera world pos, w = 1.0 when temporal history is valid else 0.0
    prev_camera_pos: vec4f,
    fog_color_density: vec4f,
    ambient_sun: vec4f,
    spot_pos_range: vec4f,
    spot_dir_inner: vec4f,
    spot_color_intensity: vec4f,
    // x = outer_cos, y = exposure, z = volumetric_scattering, w = reserved
    spot_outer_exposure: vec4f,
    // x = instance_count, y = occluder_limit, z = light_count, w = frame_index
    counts: vec4u,
    lights: array<VisLight, 8>,
}

struct VisVertex {
    // xyz = local position, w = uv.x
    pos_u: vec4f,
    // xyz = local normal, w = uv.y
    norm_v: vec4f,
}

struct VisCluster {
    vertex_base: u32,
    triangle_base: u32,
    triangle_count: u32,
    mesh_id: u32,
}

struct VisInstance {
    model: mat4x4f,
    inv_model: mat4x4f,
    normal_matrix: mat4x4f,
    // xyz = albedo, w = roughness
    color_roughness: vec4f,
    // x = emissive, y = is_grid, z = selected, w = metallic
    emissive_flags: vec4f,
    // xyz = local AABB min, w = shape kind (0=Box/GLB, 1=Plane, 2=Cylinder, 3=Sphere, 4=Grid)
    local_min_shape: vec4f,
    // xyz = local AABB max, w = reserved
    local_max_flags: vec4f,
    world_min: vec4f,
    world_max: vec4f,
    // x = material_slot, y = shadow_occluder (0|1), z = bounce_receiver (0|1), w = mesh_tri_base
    tags: vec4u,
}

@group(0) @binding(0) var<uniform> frame: VisFrameUniforms;
@group(0) @binding(1) var<storage, read> vis_vertices: array<VisVertex>;
@group(0) @binding(2) var<storage, read> vis_triangles: array<vec2u>;
@group(0) @binding(3) var<storage, read> vis_clusters: array<VisCluster>;
@group(0) @binding(4) var<storage, read> instances: array<VisInstance>;

@group(1) @binding(0) var vis_ids: texture_2d<u32>;
@group(1) @binding(1) var gi_history_in: texture_2d<u32>;
@group(1) @binding(2) var gi_history_out: texture_storage_2d<rgba32uint, write>;

const PI: f32 = 3.14159265;
const KEY_DIR: vec3f = vec3f(-0.37139067, 0.7892052, 0.5106622);

struct RasterOut {
    @builtin(position) clip: vec4f,
    @location(0) @interpolate(flat) vis_id: vec2u,
}

@vertex
fn vs_raster(
    @builtin(vertex_index) vertex_idx: u32,
    @builtin(instance_index) inst_id: u32,
) -> RasterOut {
    let global_tri = vertex_idx / 3u;
    let corner = vertex_idx % 3u;
    let tri = vis_triangles[global_tri];
    let meshlet_slot = tri.y;
    let cluster = vis_clusters[meshlet_slot];
    let local_tri = global_tri - cluster.triangle_base;
    let local_v = vis_vertices[cluster.vertex_base + ((tri.x >> (8u * corner)) & 255u)];
    let inst = instances[inst_id];
    let world = inst.model * vec4f(local_v.pos_u.xyz, 1.0);
    let clip = frame.view_projection * world;
    let mat_slot = inst.tags.x & 255u;
    // Low-to-high 64-bit layout matching crate::visibility::decode:
    // instance_id (24b), meshlet_slot (24b), local_triangle (8b, 255=background), material_slot (8b).
    let lo = (inst_id & 0x00ffffffu) | ((meshlet_slot & 0xffu) << 24u);
    let hi = ((meshlet_slot >> 8u) & 0xffffu) | ((local_tri & 0xffu) << 16u) | (mat_slot << 24u);
    return RasterOut(clip, vec2u(lo, hi));
}

@fragment
fn fs_vis(input: RasterOut) -> @location(0) vec2u {
    return input.vis_id;
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4f {
    let uv = vec2f(f32((idx << 1u) & 2u), f32(idx & 2u));
    return vec4f(uv * 2.0 - 1.0, 0.0, 1.0);
}

fn edge_fn(p: vec4f, ndc: vec2f) -> vec2f {
    return p.xy - ndc * p.w;
}

fn det2(a: vec2f, b: vec2f) -> f32 {
    return a.x * b.y - a.y * b.x;
}

fn pcg_hash(value: u32) -> u32 {
    var x = value * 747796405u + 2891336453u;
    x = ((x >> ((x >> 28u) + 4u)) ^ x) * 277803737u;
    return (x >> 22u) ^ x;
}

fn rand01(seed: u32) -> f32 {
    return f32(pcg_hash(seed) >> 8u) / 16777216.0;
}

fn ign(p: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715))));
}

fn sample_disk(seed: u32) -> vec2f {
    let angle = 6.2831853 * rand01(seed);
    return sqrt(rand01(seed + 1u)) * vec2f(cos(angle), sin(angle));
}

fn cosine_hemisphere(n: vec3f, seed: u32) -> vec3f {
    let u1 = rand01(seed);
    let u2 = rand01(seed + 1u);
    let r = sqrt(u1);
    let phi = 6.2831853 * u2;
    let local = vec3f(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - u1)));
    let up = select(vec3f(1.0, 0.0, 0.0), vec3f(0.0, 1.0, 0.0), abs(n.y) < 0.99);
    let t = normalize(cross(up, n));
    let b = cross(n, t);
    return normalize(t * local.x + b * local.y + n * local.z);
}

fn oct_encode(n_in: vec3f) -> u32 {
    let n = normalize(n_in);
    let sum = abs(n.x) + abs(n.y) + abs(n.z);
    var p = n.xy / max(sum, 1e-6);
    if n.z < 0.0 {
        let s = vec2f(select(-1.0, 1.0, p.x >= 0.0), select(-1.0, 1.0, p.y >= 0.0));
        p = (vec2f(1.0) - abs(p.yx)) * s;
    }
    let q = clamp(p * 0.5 + 0.5, vec2f(0.0), vec2f(1.0));
    let ix = u32(round(q.x * 4095.0)) & 0xfffu;
    let iy = u32(round(q.y * 4095.0)) & 0xfffu;
    return ix | (iy << 12u);
}

fn oct_decode(bits: u32) -> vec3f {
    let ix = f32(bits & 0xfffu) / 4095.0;
    let iy = f32((bits >> 12u) & 0xfffu) / 4095.0;
    let p = vec2f(ix, iy) * 2.0 - 1.0;
    var n = vec3f(p.x, p.y, 1.0 - abs(p.x) - abs(p.y));
    if n.z < 0.0 {
        let s = vec2f(select(-1.0, 1.0, n.x >= 0.0), select(-1.0, 1.0, n.y >= 0.0));
        let folded = (vec2f(1.0) - abs(n.yx)) * s;
        n.x = folded.x;
        n.y = folded.y;
    }
    return normalize(n);
}

fn eval_ggx(n: vec3f, v: vec3f, l: vec3f, albedo: vec3f, roughness: f32, metallic: f32) -> vec3f {
    let ndotl = max(dot(n, l), 0.0);
    if ndotl <= 0.0 {
        return vec3f(0.0);
    }
    let ndotv = max(dot(n, v), 0.001);
    let h = normalize(l + v);
    let ndoth = max(dot(n, h), 0.0);
    let vdoth = max(dot(v, h), 0.0);

    let a = roughness * roughness;
    let a2 = max(a * a, 0.0004);
    let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    let d = a2 / (PI * denom * denom);

    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let gv = ndotv / (ndotv * (1.0 - k) + k);
    let gl = ndotl / (ndotl * (1.0 - k) + k);
    let g = gv * gl;

    let f0 = mix(vec3f(0.04), albedo, metallic);
    let f = f0 + (vec3f(1.0) - f0) * pow(1.0 - vdoth, 5.0);

    let spec = (d * g * f) / max(4.0 * ndotv * ndotl, 0.001);
    let kd = (vec3f(1.0) - f) * (1.0 - metallic);
    return (kd * albedo / PI + spec) * ndotl;
}

fn aces_tonemap(x: vec3f) -> vec3f {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3f(0.0), vec3f(1.0));
}

struct BounceHit {
    hit: bool,
    t: f32,
    pos: vec3f,
    normal: vec3f,
    albedo: vec3f,
    emissive: f32,
    inst_id: u32,
}

// TRACE_BACKEND_BEGIN
struct InstHit {
    hit: bool,
    t: f32,
    normal: vec3f,
}

fn slab_hit(ro: vec3f, rd: vec3f, bmin: vec3f, bmax: vec3f) -> vec2f {
    let safe_rd = select(rd, vec3f(1e-12), abs(rd) < vec3f(1e-12));
    let inv = 1.0 / safe_rd;
    let t0 = (bmin - ro) * inv;
    let t1 = (bmax - ro) * inv;
    let lo = min(t0, t1);
    let hi = max(t0, t1);
    let t_near = max(max(lo.x, lo.y), lo.z);
    let t_far = min(min(hi.x, hi.y), hi.z);
    return vec2f(t_near, t_far);
}

fn intersect_instance(origin: vec3f, dir: vec3f, max_dist: f32, inst: VisInstance) -> InstHit {
    let wb = slab_hit(origin, dir, inst.world_min.xyz, inst.world_max.xyz);
    if wb.y < max(wb.x, 0.002) || wb.x > max_dist {
        return InstHit(false, max_dist, vec3f(0.0, 1.0, 0.0));
    }

    let ro = (inst.inv_model * vec4f(origin, 1.0)).xyz;
    let rd = (inst.inv_model * vec4f(dir, 0.0)).xyz;
    let shape = u32(inst.local_min_shape.w + 0.5);

    var best_t = max_dist;
    var hit = false;
    var local_n = vec3f(0.0, 1.0, 0.0);

    if shape == 3u {
        // Exact local unit-diameter sphere (radius = 0.5).
        let a = dot(rd, rd);
        let b = dot(ro, rd);
        let c = dot(ro, ro) - 0.25;
        let disc = b * b - a * c;
        if disc >= 0.0 && a > 1e-12 {
            let sq = sqrt(disc);
            var t = (-b - sq) / a;
            if t <= 0.002 {
                t = (-b + sq) / a;
            }
            if t > 0.002 && t < best_t {
                best_t = t;
                hit = true;
                local_n = normalize(ro + rd * t);
            }
        }
    } else if shape == 2u {
        // Exact capped cylinder (radius = 0.5, y in [-0.5, 0.5]).
        let a = rd.x * rd.x + rd.z * rd.z;
        let b = ro.x * rd.x + ro.z * rd.z;
        let c = ro.x * ro.x + ro.z * ro.z - 0.25;
        let disc = b * b - a * c;
        if disc >= 0.0 && a > 1e-12 {
            let sq = sqrt(disc);
            let t0 = (-b - sq) / a;
            let t1 = (-b + sq) / a;
            let t_side = select(t1, t0, t0 > 0.002);
            if t_side > 0.002 && t_side < best_t {
                let py = ro.y + rd.y * t_side;
                if abs(py) <= 0.5 {
                    best_t = t_side;
                    hit = true;
                    let hp = ro + rd * t_side;
                    local_n = normalize(vec3f(hp.x, 0.0, hp.z));
                }
            }
        }
        if abs(rd.y) > 1e-6 {
            for (var cap = 0u; cap < 2u; cap = cap + 1u) {
                let cy = select(-0.5, 0.5, cap == 0u);
                let tc = (cy - ro.y) / rd.y;
                if tc > 0.002 && tc < best_t {
                    let hx = ro.x + rd.x * tc;
                    let hz = ro.z + rd.z * tc;
                    if hx * hx + hz * hz <= 0.25 {
                        best_t = tc;
                        hit = true;
                        local_n = vec3f(0.0, select(-1.0, 1.0, cap == 0u), 0.0);
                    }
                }
            }
        }
    } else {
        // Exact oriented box / plane / GLB local AABB slab.
        let bmin = inst.local_min_shape.xyz;
        let bmax = inst.local_max_flags.xyz;
        let safe_rd = select(rd, vec3f(1e-12), abs(rd) < vec3f(1e-12));
        let inv = 1.0 / safe_rd;
        let t0 = (bmin - ro) * inv;
        let t1 = (bmax - ro) * inv;
        let lo = min(t0, t1);
        let hi = max(t0, t1);
        let t_near = max(max(lo.x, lo.y), lo.z);
        let t_far = min(min(hi.x, hi.y), hi.z);
        if t_far >= max(t_near, 0.002) && t_near < best_t {
            let t_box = select(t_far, t_near, t_near > 0.002);
            if t_box > 0.002 && t_box < best_t {
                best_t = t_box;
                hit = true;
                if lo.x >= max(lo.y, lo.z) {
                    local_n = vec3f(select(1.0, -1.0, rd.x > 0.0), 0.0, 0.0);
                } else if lo.y >= lo.z {
                    local_n = vec3f(0.0, select(1.0, -1.0, rd.y > 0.0), 0.0);
                } else {
                    local_n = vec3f(0.0, 0.0, select(1.0, -1.0, rd.z > 0.0));
                }
            }
        }
    }

    if !hit {
        return InstHit(false, max_dist, vec3f(0.0, 1.0, 0.0));
    }
    let wn = normalize((inst.normal_matrix * vec4f(local_n, 0.0)).xyz);
    let oriented = select(-wn, wn, dot(wn, -dir) >= 0.0);
    return InstHit(true, best_t, oriented);
}

fn trace_shadow(origin: vec3f, dir: vec3f, max_dist: f32, skip_instance: u32) -> f32 {
    let count = min(frame.counts.x, frame.counts.y);
    for (var i = 0u; i < count; i = i + 1u) {
        if i == skip_instance {
            continue;
        }
        let inst = instances[i];
        if inst.tags.y == 0u {
            continue;
        }
        if intersect_instance(origin, dir, max_dist, inst).hit {
            return 0.0;
        }
    }
    return 1.0;
}

fn trace_bounce(origin: vec3f, dir: vec3f, max_dist: f32, skip_instance: u32) -> BounceHit {
    let count = min(frame.counts.x, frame.counts.y);
    var best_t = max_dist;
    var found = false;
    var best_n = vec3f(0.0, 1.0, 0.0);
    var best_albedo = vec3f(0.0);
    var best_emissive = 0.0;
    var best_id = 0u;

    for (var i = 0u; i < count; i = i + 1u) {
        if i == skip_instance {
            continue;
        }
        let inst = instances[i];
        if inst.tags.z == 0u {
            continue;
        }
        let res = intersect_instance(origin, dir, best_t, inst);
        if res.hit && res.t < best_t {
            best_t = res.t;
            found = true;
            best_n = res.normal;
            best_albedo = inst.color_roughness.xyz;
            best_emissive = inst.emissive_flags.x;
            best_id = i;
        }
    }

    if !found {
        return BounceHit(false, -1.0, vec3f(0.0), vec3f(0.0, 1.0, 0.0), vec3f(0.0), 0.0, 0u);
    }
    return BounceHit(true, best_t, origin + dir * best_t, best_n, best_albedo, best_emissive, best_id);
}
// TRACE_BACKEND_END

fn eval_bounce_radiance(origin: vec3f, normal: vec3f, skip_instance: u32, seed: u32) -> vec3f {
    let bounce_dir = cosine_hemisphere(normal, seed);
    let ray_origin = origin + normal * 0.025;
    let hit = trace_bounce(ray_origin, bounce_dir, 48.0, skip_instance);
    if !hit.hit {
        let sky_t = clamp(0.5 + 0.5 * bounce_dir.y, 0.0, 1.0);
        return mix(frame.fog_color_density.xyz * 0.45, frame.ambient_sun.xyz * 1.0, sky_t);
    }

    let hit_hemi = 0.5 + 0.5 * hit.normal.y;
    var rad = hit.albedo * frame.ambient_sun.xyz * mix(0.35, 0.85, hit_hemi);
    rad = rad + hit.albedo * hit.emissive;

    // 1-bounce sunlit diffuse color bleeding.
    let sun_strength = frame.ambient_sun.w;
    if sun_strength > 0.001 {
        let ndotl = max(dot(hit.normal, KEY_DIR), 0.0);
        if ndotl > 0.0 {
            let b_vis = trace_shadow(hit.pos + hit.normal * 0.025, KEY_DIR, 48.0, hit.inst_id);
            rad = rad + (hit.albedo / PI) * vec3f(1.1, 1.15, 1.25) * sun_strength * ndotl * b_vis;
        }
    }

    // 1-bounce flashlight contribution.
    if frame.spot_color_intensity.w > 0.001 {
        let to_spot = frame.spot_pos_range.xyz - hit.pos;
        let dist = length(to_spot);
        let range = max(frame.spot_pos_range.w, 0.1);
        if dist < range {
            let ldir = to_spot / max(dist, 0.0001);
            let ndotl = max(dot(hit.normal, ldir), 0.0);
            if ndotl > 0.0 {
                let spot_fwd = normalize(frame.spot_dir_inner.xyz);
                let beam_cos = dot(-ldir, spot_fwd);
                let outer_cos = frame.spot_outer_exposure.x;
                let inner_cos = frame.spot_dir_inner.w;
                if beam_cos > outer_cos {
                    let spill = smoothstep(outer_cos, inner_cos, beam_cos);
                    let ratio = dist / range;
                    let fade = clamp(1.0 - ratio * ratio, 0.0, 1.0);
                    let atten = (fade * fade) / (0.65 + 0.24 * dist * dist);
                    rad = rad + (hit.albedo / PI) * frame.spot_color_intensity.xyz
                        * frame.spot_color_intensity.w * spill * atten * ndotl;
                }
            }
        }
    }

    // 1-bounce point lights contribution.
    let light_count = min(frame.counts.z, 8u);
    for (var i = 0u; i < light_count; i = i + 1u) {
        let light = frame.lights[i];
        let to_light = light.pos_range.xyz - hit.pos;
        let dist = length(to_light);
        let range = max(light.pos_range.w, 0.1);
        if dist < range {
            let ldir = to_light / max(dist, 0.0001);
            let ndotl = max(dot(hit.normal, ldir), 0.0);
            if ndotl > 0.0 {
                let ratio = dist / range;
                let fade = clamp(1.0 - ratio * ratio, 0.0, 1.0);
                let atten = (fade * fade) / (0.5 + 0.42 * dist * dist);
                rad = rad + (hit.albedo / PI) * light.color_intensity.xyz
                    * light.color_intensity.w * atten * ndotl;
            }
        }
    }

    return rad;
}

struct GiReservoir {
    radiance: vec3f,
    w_sum: f32,
    m: u32,
}

fn target_pdf(rgb: vec3f) -> f32 {
    return max(dot(rgb, vec3f(0.2126, 0.7152, 0.0722)), 0.001);
}

fn merge_reservoir(
    r: GiReservoir,
    cand_rad: vec3f,
    cand_w: f32,
    cand_m: u32,
    coin: f32,
) -> GiReservoir {
    let weight = target_pdf(cand_rad) * cand_w * f32(cand_m);
    let total = r.w_sum + weight;
    let pick = coin * total < weight;
    return GiReservoir(
        select(r.radiance, cand_rad, pick),
        total,
        r.m + cand_m,
    );
}

fn soft_sun_visibility(origin: vec3f, normal: vec3f, skip_instance: u32, pixel: vec2f) -> f32 {
    let ray_origin = origin + normal * 0.025;
    let base_angle = 6.2831853 * fract(ign(pixel) + f32(frame.counts.w & 63u) * 0.61803399);
    let up = vec3f(0.0, 1.0, 0.0);
    let t_axis = normalize(cross(up, KEY_DIR));
    let b_axis = cross(KEY_DIR, t_axis);
    var vis = 0.0;
    for (var s = 0u; s < 4u; s = s + 1u) {
        let sector = (f32(s) + 0.5) * 0.25;
        let angle = base_angle + 6.2831853 * sector;
        let radius = sqrt(sector) * 0.045;
        let ldir = normalize(KEY_DIR + (t_axis * cos(angle) + b_axis * sin(angle)) * radius);
        vis = vis + trace_shadow(ray_origin, ldir, 64.0, skip_instance);
    }
    return vis * 0.25;
}

@fragment
fn fs_resolve(@builtin(position) pixel: vec4f) -> @location(0) vec4f {
    let xy = vec2i(pixel.xy);
    let dims = textureDimensions(vis_ids);
    let id = textureLoad(vis_ids, xy, 0).xy;

    let raw_inst = id.x & 0x00ffffffu;
    let raw_meshlet = (id.x >> 24u) | ((id.y & 0xffffu) << 8u);
    let local_tri = (id.y >> 16u) & 255u;
    let is_bg = local_tri == 255u || frame.counts.x == 0u;

    let safe_inst = select(min(raw_inst, max(frame.counts.x, 1u) - 1u), 0u, is_bg);
    let safe_cluster = select(raw_meshlet, 0u, is_bg);
    let safe_tri = select(local_tri, 0u, is_bg);

    let cluster = vis_clusters[safe_cluster];
    let packed = vis_triangles[cluster.triangle_base + safe_tri].x;
    let v0 = vis_vertices[cluster.vertex_base + (packed & 255u)];
    let v1 = vis_vertices[cluster.vertex_base + ((packed >> 8u) & 255u)];
    let v2 = vis_vertices[cluster.vertex_base + ((packed >> 16u) & 255u)];
    let inst = instances[safe_inst];

    let w0 = inst.model * vec4f(v0.pos_u.xyz, 1.0);
    let w1 = inst.model * vec4f(v1.pos_u.xyz, 1.0);
    let w2 = inst.model * vec4f(v2.pos_u.xyz, 1.0);
    let c0 = frame.view_projection * w0;
    let c1 = frame.view_projection * w1;
    let c2 = frame.view_projection * w2;

    let ndc = pixel.xy / vec2f(dims) * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0);
    let e0 = edge_fn(c0, ndc);
    let e1 = edge_fn(c1, ndc);
    let e2 = edge_fn(c2, ndc);
    let weights = vec3f(det2(e1, e2), det2(e2, e0), det2(e0, e1));
    let w_sum = dot(weights, vec3f(1.0));
    let valid_bary = !is_bg && abs(w_sum) > 1e-12;
    let bary = select(vec3f(1.0, 0.0, 0.0), weights / select(w_sum, 1.0, !valid_bary), valid_bary);

    let world_pos = w0.xyz * bary.x + w1.xyz * bary.y + w2.xyz * bary.z;
    // Compute grid derivatives in uniform control flow before branching on background/grid.
    let grid_coord = world_pos.xz * 2.0;
    let grid_width = max(fwidth(grid_coord), vec2f(0.0001));

    if is_bg {
        textureStore(gi_history_out, xy, vec4u(0u));
        return vec4f(frame.fog_color_density.xyz, 1.0);
    }

    let local_n = v0.norm_v.xyz * bary.x + v1.norm_v.xyz * bary.y + v2.norm_v.xyz * bary.z;
    let transformed_n = (inst.normal_matrix * vec4f(local_n, 0.0)).xyz;
    let geo_n = cross(w1.xyz - w0.xyz, w2.xyz - w0.xyz);
    let raw_n = select(geo_n, transformed_n, dot(transformed_n, transformed_n) > 1e-10);
    let n = select(vec3f(0.0, 1.0, 0.0), normalize(raw_n), dot(raw_n, raw_n) > 1e-10);
    let uv = vec2f(v0.pos_u.w, v0.norm_v.w) * bary.x
        + vec2f(v1.pos_u.w, v1.norm_v.w) * bary.y
        + vec2f(v2.pos_u.w, v2.norm_v.w) * bary.z;

    let is_grid = inst.emissive_flags.y > 0.5;
    if is_grid {
        let d = abs(fract(grid_coord + 0.5) - 0.5) / grid_width;
        let line = 1.0 - smoothstep(0.0, 1.1, min(d.x, d.y));
        let r2 = dot(world_pos.xz, world_pos.xz);
        let fade = exp(-0.025 * r2);
        let base = frame.fog_color_density.xyz * 0.65;
        let sun_vis = select(
            1.0,
            soft_sun_visibility(world_pos, vec3f(0.0, 1.0, 0.0), safe_inst, pixel.xy),
            frame.ambient_sun.w > 0.001 && r2 < 144.0,
        );
        let grid_col = base + vec3f(0.035, 0.055, 0.085) * fade * (0.4 + line * 0.9) * mix(0.45, 1.0, sun_vis);
        textureStore(gi_history_out, xy, vec4u(0u));
        return vec4f(grid_col, 1.0);
    }

    let view_dir = normalize(frame.camera_pos.xyz - world_pos);
    let albedo = inst.color_roughness.xyz;
    let roughness = clamp(inst.color_roughness.w, 0.04, 0.98);
    let metallic = clamp(inst.emissive_flags.w, 0.0, 1.0);
    let emissive = inst.emissive_flags.x;
    let sun_strength = frame.ambient_sun.w;

    // 1-bounce temporal + spatial ReSTIR diffuse GI reservoir reuse.
    let seed = pcg_hash(u32(xy.x) + dims.x * u32(xy.y) + pcg_hash(frame.counts.w + 1u));
    let fresh_rad = eval_bounce_radiance(world_pos, n, safe_inst, seed);
    var r = merge_reservoir(GiReservoir(vec3f(0.0), 0.0, 0u), fresh_rad, 1.0, 1u, 0.0);

    let history_valid = frame.prev_camera_pos.w > 0.5 && frame.counts.w > 0u;
    let prev_clip = frame.previous_vp * vec4f(world_pos, 1.0);
    if history_valid && prev_clip.w > 0.0001 {
        let prev_uv = (prev_clip.xy / prev_clip.w) * vec2f(0.5, -0.5) + 0.5;
        let center = vec2i(floor(prev_uv * vec2f(dims)));
        let expected_prev_depth = length(world_pos - frame.prev_camera_pos.xyz);

        // Tap 0: temporal reprojection; taps 1..2: stratified spatial neighbors.
        for (var tap = 0u; tap < 3u; tap = tap + 1u) {
            var offset = vec2i(0, 0);
            if tap > 0u {
                offset = vec2i(round(sample_disk(seed + 10u + tap * 2u) * 5.0));
                if all(offset == vec2i(0, 0)) {
                    continue;
                }
            }
            let q = center + offset;
            if any(q < vec2i(0)) || any(q >= vec2i(dims)) {
                continue;
            }
            let old = textureLoad(gi_history_in, q, 0);
            let old_m = old.z & 0xffu;
            if old_m == 0u {
                continue;
            }
            let old_n = oct_decode(old.z >> 8u);
            let old_depth = bitcast<f32>(old.w);
            let depth_rel = abs(old_depth - expected_prev_depth) / max(expected_prev_depth, 0.25);
            if dot(old_n, n) < 0.85 || depth_rel > 0.12 {
                continue;
            }
            let rg = unpack2x16float(old.x);
            let bw = unpack2x16float(old.y);
            let old_rad = max(vec3f(rg.x, rg.y, bw.x), vec3f(0.0));
            let old_w = clamp(bw.y, 0.0, 4.0);
            let capped_m = min(old_m, select(4u, 16u, tap == 0u));
            r = merge_reservoir(r, old_rad, old_w, capped_m, rand01(seed + 20u + tap));
        }
    }

    let final_w = clamp(r.w_sum / max(f32(r.m) * target_pdf(r.radiance), 1e-4), 0.0, 4.0);
    let gi_irradiance = r.radiance * final_w;

    let packed_rg = pack2x16float(clamp(r.radiance.rg, vec2f(0.0), vec2f(64.0)));
    let packed_bw = pack2x16float(vec2f(clamp(r.radiance.b, 0.0, 64.0), final_w));
    let packed_mn = min(r.m, 20u) | (oct_encode(n) << 8u);
    let curr_depth = length(world_pos - frame.camera_pos.xyz);
    textureStore(gi_history_out, xy, vec4u(packed_rg, packed_bw, packed_mn, bitcast<u32>(curr_depth)));

    // Diffuse indirect GI + minimal ambient floor (sky hemisphere already integrated by ReSTIR GI).
    let base_ambient = frame.ambient_sun.xyz * 0.06;
    var lit = albedo * (1.0 - metallic) * (base_ambient + gi_irradiance);

    // Direct sun key light with soft visibility shadow rays.
    if sun_strength > 0.001 && dot(n, KEY_DIR) > 0.0 {
        let sun_vis = soft_sun_visibility(world_pos, n, safe_inst, pixel.xy);
        lit = lit + eval_ggx(n, view_dir, KEY_DIR, albedo, roughness, metallic)
            * vec3f(1.1, 1.15, 1.25) * sun_strength * sun_vis;
    }

    // Direct flashlight spotlight with ray-traced visibility shadow.
    if frame.spot_color_intensity.w > 0.001 {
        let to_spot = frame.spot_pos_range.xyz - world_pos;
        let dist = length(to_spot);
        let range = max(frame.spot_pos_range.w, 0.1);
        if dist < range {
            let ldir = to_spot / max(dist, 0.0001);
            let spot_fwd = normalize(frame.spot_dir_inner.xyz);
            let beam_cos = dot(-ldir, spot_fwd);
            let outer_cos = frame.spot_outer_exposure.x;
            let inner_cos = frame.spot_dir_inner.w;
            if beam_cos > outer_cos && dot(n, ldir) > 0.0 {
                let spill = smoothstep(outer_cos, inner_cos, beam_cos);
                let core = pow(clamp((beam_cos - outer_cos) / max(1.0 - outer_cos, 0.001), 0.0, 1.0), 5.0);
                let ring = exp(-pow((beam_cos - (inner_cos * 0.992)) * 45.0, 2.0)) * 0.16;
                let ratio = dist / range;
                let range_fade = clamp(1.0 - ratio * ratio, 0.0, 1.0);
                let atten = (range_fade * range_fade) / (0.65 + 0.24 * dist * dist);
                let beam = (spill * 0.55 + core * 1.15 + ring) * frame.spot_color_intensity.w * atten;
                let brdf = eval_ggx(n, view_dir, ldir, albedo, roughness, metallic);
                let beam_tint = mix(vec3f(0.86, 0.90, 1.0), frame.spot_color_intensity.xyz, core);
                let spot_vis = trace_shadow(world_pos + n * 0.025, ldir, max(dist - 0.06, 0.01), safe_inst);
                lit = lit + brdf * beam_tint * beam * spot_vis;
            }
        }
    }

    // Direct dynamic point lights (up to 8) with ray-traced visibility shadows.
    let light_count = min(frame.counts.z, 8u);
    for (var i = 0u; i < light_count; i = i + 1u) {
        let light = frame.lights[i];
        let to_light = light.pos_range.xyz - world_pos;
        let dist = length(to_light);
        let range = max(light.pos_range.w, 0.1);
        if dist < range {
            let ldir = to_light / max(dist, 0.0001);
            if dot(n, ldir) > 0.0 {
                let ratio = dist / range;
                let smooth_falloff = clamp(1.0 - ratio * ratio, 0.0, 1.0);
                let atten = (smooth_falloff * smooth_falloff) / (0.5 + 0.42 * dist * dist);
                let radiance = light.color_intensity.xyz * light.color_intensity.w * atten;
                let pt_vis = trace_shadow(world_pos + n * 0.025, ldir, max(dist - 0.06, 0.01), safe_inst);
                lit = lit + eval_ggx(n, view_dir, ldir, albedo, roughness, metallic) * radiance * pt_vis;
            }
        }
    }

    // Emissive contribution.
    lit = lit + albedo * emissive;

    // Selection rim highlight matching forward path.
    if inst.emissive_flags.z > 0.5 {
        let rim = pow(1.0 - max(dot(n, view_dir), 0.0), 2.5);
        lit = lit + vec3f(0.25, 0.58, 1.0) * rim * 0.75;
    }

    // Volumetric distance fog + subtle flashlight cone / fog in-scattering matching forward path.
    let dist_cam = length(frame.camera_pos.xyz - world_pos);
    let fog_density = frame.fog_color_density.w;
    let fog_factor = clamp(1.0 - exp(-fog_density * dist_cam), 0.0, 1.0);
    var fog_col = frame.fog_color_density.xyz;
    let ray_dir = normalize(world_pos - frame.camera_pos.xyz);
    if frame.spot_color_intensity.w > 0.001 && sun_strength < 0.5 {
        let align = max(dot(ray_dir, normalize(frame.spot_dir_inner.xyz)), 0.0);
        let dust_haze = pow(align, 14.0) * min(dist_cam * 0.055, 0.22) * frame.spot_color_intensity.w * 0.028;
        fog_col = fog_col + frame.spot_color_intensity.xyz * dust_haze;
    }
    var fogged = mix(lit, fog_col, fog_factor);

    let vol_scatter = frame.spot_outer_exposure.z;
    if vol_scatter > 0.001 {
        var in_scatter = vec3f(0.0);
        if frame.spot_color_intensity.w > 0.001 {
            let spot_range = max(frame.spot_pos_range.w, 0.1);
            let march_dist = min(dist_cam, spot_range);
            let steps = 6u;
            let step_len = march_dist / f32(steps);
            let spot_fwd = normalize(frame.spot_dir_inner.xyz);
            let outer_cos = frame.spot_outer_exposure.x;
            let inner_cos = frame.spot_dir_inner.w;
            let phase = 0.25 + 0.75 * pow(max(dot(ray_dir, spot_fwd), 0.0), 4.0);
            for (var s = 0u; s < steps; s = s + 1u) {
                let t = (f32(s) + 0.5) * step_len;
                let sample_pos = frame.camera_pos.xyz + ray_dir * t;
                let from_spot = sample_pos - frame.spot_pos_range.xyz;
                let s_dist = length(from_spot);
                if s_dist < spot_range {
                    let s_dir = from_spot / max(s_dist, 0.0001);
                    let cone_cos = dot(s_dir, spot_fwd);
                    if cone_cos > outer_cos {
                        let cone = smoothstep(outer_cos, inner_cos, cone_cos);
                        let r_norm = s_dist / spot_range;
                        let r_fade = clamp(1.0 - r_norm * r_norm, 0.0, 1.0);
                        let atten = (r_fade * r_fade) / (0.65 + 0.35 * s_dist * s_dist);
                        let transmittance = exp(-max(fog_density, 0.015) * t);
                        in_scatter = in_scatter + frame.spot_color_intensity.xyz
                            * frame.spot_color_intensity.w * cone * phase * atten
                            * step_len * transmittance;
                    }
                }
            }
        }
        let fog_glow = frame.fog_color_density.xyz * (1.0 - exp(-max(fog_density, 0.01) * dist_cam)) * 0.15;
        fogged = fogged + (in_scatter * 0.045 + fog_glow) * vol_scatter;
    }

    // ACES filmic tone mapping matching forward path.
    let exposure = select(frame.spot_outer_exposure.y, 1.0, frame.spot_outer_exposure.y <= 0.0);
    let mapped = aces_tonemap(fogged * 1.15 * exposure);
    return vec4f(mapped, 1.0);
}
