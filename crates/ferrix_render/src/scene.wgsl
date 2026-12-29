struct Light {
    pos_range: vec4f,
    color_intensity: vec4f,
}

struct FrameUniforms {
    view_projection: mat4x4f,
    camera_pos: vec4f,
    fog_color_density: vec4f,
    ambient_color: vec4f,
    spot_pos_range: vec4f,
    spot_dir_inner: vec4f,
    spot_color_intensity: vec4f,
    // x = outer_cos, y = exposure, z = volumetric_scattering, w = reserved
    spot_outer_pad: vec4f,
    // x = point_light_count, y = render_mode (0=Forward, 1=RtOnly, 2=FallbackBaked),
    // z = hw_ray_query (0|1), w = irradiance_enabled (0|1)
    light_count: vec4u,
    // Baked irradiance probe hemisphere samples around the active camera (xyz = linear RGB, w = blend).
    probe_sky: vec4f,
    probe_ground: vec4f,
    lights: array<Light, 8>,
    shadows: array<mat4x4f, 50>,
    inv_view_projection: mat4x4f,
}

struct ObjectUniforms {
    model: mat4x4f,
    normal_matrix: mat4x4f,
    color_roughness: vec4f,
    emissive_flags: vec4f,
    // xyz = trilinear-sampled baked irradiance at object position, w = blend weight
    probe_irradiance: vec4f,
}

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(1) @binding(0) var<storage, read> obj: ObjectUniforms;

struct VertexIn {
    @location(0) position: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
}

struct Varyings {
    @builtin(position) clip: vec4f,
    @location(0) world_pos: vec3f,
    @location(1) world_normal: vec3f,
    @location(2) uv: vec2f,
}

struct Material {
    base_enabled: vec4f,
    factors: vec4f,
}
@group(2) @binding(0) var linear_sampler: sampler;
@group(2) @binding(1) var base_map: texture_2d<f32>;
@group(2) @binding(2) var normal_map: texture_2d<f32>;
@group(2) @binding(3) var mr_map: texture_2d<f32>;
@group(2) @binding(4) var ao_map: texture_2d<f32>;
@group(2) @binding(5) var<uniform> material: Material;
@group(3) @binding(0) var shadow_maps: texture_depth_2d_array;
@group(3) @binding(1) var shadow_sampler: sampler_comparison;

@vertex
fn vs_shadow(v: VertexIn, @builtin(instance_index) layer: u32) -> @builtin(position) vec4f {
    return frame.shadows[layer] * (obj.model * vec4f(v.position, 1.0));
}

fn visibility(layer: u32, world: vec3f) -> f32 {
    let clip = frame.shadows[layer] * vec4f(world, 1.0);
    if clip.w <= 0.0 { return 1.0; }
    let p = clip.xyz / clip.w;
    if any(abs(p.xy) > vec2f(1.0)) || p.z < 0.0 || p.z > 1.0 { return 1.0; }
    let uv = p.xy * vec2f(0.5, -0.5) + 0.5;
    let depth = p.z - 0.00018;
    // 4-tap PCF soft filtering for sun & spotlight shadows; 1-tap for point cubemaps.
    if layer <= 1u {
        let texel = 1.0 / 512.0;
        let s0 = textureSampleCompareLevel(shadow_maps, shadow_sampler, uv + vec2f(-texel, -texel), i32(layer), depth);
        let s1 = textureSampleCompareLevel(shadow_maps, shadow_sampler, uv + vec2f(texel, -texel), i32(layer), depth);
        let s2 = textureSampleCompareLevel(shadow_maps, shadow_sampler, uv + vec2f(-texel, texel), i32(layer), depth);
        let s3 = textureSampleCompareLevel(shadow_maps, shadow_sampler, uv + vec2f(texel, texel), i32(layer), depth);
        return (s0 + s1 + s2 + s3) * 0.25;
    }
    return textureSampleCompareLevel(shadow_maps, shadow_sampler, uv, i32(layer), depth);
}

// Match the +/- X, Y, Z projection order in shadows.rs.
fn point_face(d: vec3f) -> u32 {
    let a = abs(d);
    if a.x >= max(a.y, a.z) { return select(0u, 1u, d.x < 0.0); }
    if a.y >= a.z { return select(2u, 3u, d.y < 0.0); }
    return select(4u, 5u, d.z < 0.0);
}

const PI: f32 = 3.14159265;

fn hash3(p: vec3f) -> f32 {
    var q = fract(p * 0.1031);
    q = q + dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

fn value_noise(p: vec3f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let n000 = hash3(i + vec3f(0.0, 0.0, 0.0));
    let n100 = hash3(i + vec3f(1.0, 0.0, 0.0));
    let n010 = hash3(i + vec3f(0.0, 1.0, 0.0));
    let n110 = hash3(i + vec3f(1.0, 1.0, 0.0));
    let n001 = hash3(i + vec3f(0.0, 0.0, 1.0));
    let n101 = hash3(i + vec3f(1.0, 0.0, 1.0));
    let n011 = hash3(i + vec3f(0.0, 1.0, 1.0));
    let n111 = hash3(i + vec3f(1.0, 1.0, 1.0));
    let nx00 = mix(n000, n100, u.x);
    let nx10 = mix(n010, n110, u.x);
    let nx01 = mix(n001, n101, u.x);
    let nx11 = mix(n011, n111, u.x);
    return mix(mix(nx00, nx10, u.y), mix(nx01, nx11, u.y), u.z);
}

fn fbm3(p: vec3f) -> f32 {
    var sum = 0.0;
    var amp = 0.5;
    var freq = p;
    for (var i = 0; i < 4; i = i + 1) {
        sum = sum + amp * value_noise(freq);
        freq = freq * 2.07 + vec3f(13.7, 7.3, 19.1);
        amp = amp * 0.5;
    }
    return sum;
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

fn eval_atmospheric_sky(dir: vec3f, sun_dir: vec3f, include_clouds: bool) -> vec3f {
    let up = clamp(dir.y, -0.25, 1.0);
    let h = pow(1.0 - max(up, 0.0), 3.2);
    // Physical afternoon Rayleigh gradient anchored around fog_color horizon tint
    let tint = max(frame.fog_color_density.xyz, vec3f(0.10, 0.14, 0.20));
    let zenith = tint * vec3f(0.24, 0.46, 0.92);
    let horizon = tint * vec3f(1.18, 1.10, 0.96) + vec3f(0.10, 0.08, 0.05);
    let ground_bounce = tint * vec3f(0.22, 0.26, 0.18);
    var sky = mix(zenith, horizon, h);
    if up < 0.0 {
        sky = mix(horizon * 0.85, ground_bounce, clamp(-up * 4.0, 0.0, 1.0));
    }

    // Mie forward scatter + warm solar corona
    let sun_cos = max(dot(dir, sun_dir), 0.0);
    let mie = pow(sun_cos, 6.0) * 0.34 + pow(sun_cos, 48.0) * 0.65;
    let sun_disc = smoothstep(0.9985, 0.9996, sun_cos) * 4.5;
    let sun_col = vec3f(1.0, 0.88, 0.68);
    sky = sky + sun_col * (mie + sun_disc);

    // High-altitude sunlit wispy clouds above the horizon
    if include_clouds && dir.y > 0.03 {
        let cloud_uv = dir.xz / (dir.y + 0.16);
        let c1 = fbm3(vec3f(cloud_uv * 0.55 + vec2f(1.4, -0.8), 0.35));
        let c2 = fbm3(vec3f(cloud_uv * 1.45 - vec2f(2.1, 1.3), 1.25));
        let density = smoothstep(0.47, 0.78, c1 * 0.72 + c2 * 0.28) * smoothstep(0.03, 0.24, dir.y);
        let cloud_lit = mix(horizon * 0.78, vec3f(1.18, 1.12, 1.02), clamp(0.45 + 0.55 * sun_cos, 0.0, 1.0));
        sky = mix(sky, cloud_lit, density * 0.68);
    }
    return sky;
}

struct SkyVaryings {
    @builtin(position) clip: vec4f,
    @location(0) ndc: vec2f,
}

@vertex
fn vs_sky(@builtin(vertex_index) vid: u32) -> SkyVaryings {
    var pos = array<vec2f, 3>(
        vec2f(-1.0, -1.0),
        vec2f(3.0, -1.0),
        vec2f(-1.0, 3.0),
    );
    let p = pos[vid];
    return SkyVaryings(vec4f(p, 1.0, 1.0), p);
}

@fragment
fn fs_sky(v: SkyVaryings) -> @location(0) vec4f {
    let far_clip = frame.inv_view_projection * vec4f(v.ndc, 1.0, 1.0);
    let far_world = far_clip.xyz / max(abs(far_clip.w), 1e-5) * sign(far_clip.w);
    let dir = normalize(far_world - frame.camera_pos.xyz);
    let sun_dir = normalize(vec3f(-0.4, 0.85, 0.55));
    let sky = eval_atmospheric_sky(dir, sun_dir, true);
    let exposure = select(frame.spot_outer_pad.y, 1.0, frame.spot_outer_pad.y <= 0.0);
    return vec4f(aces_tonemap(sky * 1.05 * exposure), 1.0);
}

@vertex
fn vs_main(v: VertexIn) -> Varyings {
    let world = (obj.model * vec4f(v.position, 1.0)).xyz;
    let normal = normalize((obj.normal_matrix * vec4f(v.normal, 0.0)).xyz);
    return Varyings(
        frame.view_projection * vec4f(world, 1.0),
        world,
        normal,
        v.uv,
    );
}

@fragment
fn fs_main(v: Varyings) -> @location(0) vec4f {
    let is_grid = obj.emissive_flags.y > 0.5;
    if is_grid {
        let grid = v.world_pos.xz * 2.0;
        let width = max(fwidth(grid), vec2f(0.0001));
        let d = abs(fract(grid + 0.5) - 0.5) / width;
        let line = 1.0 - smoothstep(0.0, 1.1, min(d.x, d.y));
        let r2 = dot(v.world_pos.xz, v.world_pos.xz);
        let fade = exp(-0.025 * r2);
        let base = frame.fog_color_density.xyz * 0.65;
        let grid_col = base + vec3f(0.035, 0.055, 0.085) * fade * (0.4 + line * 0.9);
        return vec4f(grid_col, 1.0);
    }

    let base_n = normalize(v.world_normal);
    let view_dir = normalize(frame.camera_pos.xyz - v.world_pos);
    var albedo = obj.color_roughness.xyz;
    var roughness = clamp(obj.color_roughness.w, 0.08, 0.98);
    var metallic = 0.05;
    var n = base_n;

    // Procedural photorealistic concrete / wet-floor / wall seam micro-detail.
    let emissive = obj.emissive_flags.x;
    let sun_strength = frame.ambient_color.w;
    var ao = 1.0;
    if material.base_enabled.w > 0.5 {
        let base_sample = textureSample(base_map, linear_sampler, v.uv);
        if material.base_enabled.w > 1.01 && base_sample.a < (material.base_enabled.w - 1.0) {
            discard;
        }
        albedo *= material.base_enabled.rgb * base_sample.rgb;
        let mr = textureSample(mr_map, linear_sampler, v.uv).gb * material.factors.xy;
        roughness = clamp(mr.x * obj.color_roughness.w, 0.045, 1.0);
        metallic = mr.y;
        ao = mix(1.0, textureSample(ao_map, linear_sampler, v.uv).r, material.factors.w);
        let mapped_n = textureSample(normal_map, linear_sampler, v.uv).xyz * 2.0 - 1.0;
        let dx = dpdx(v.world_pos);
        let dy = dpdy(v.world_pos);
        let du = dpdx(v.uv);
        let dv = dpdy(v.uv);
        let det = du.x * dv.y - du.y * dv.x;
        if abs(det) > 1e-12 && material.factors.z != 0.0 {
            let t = normalize((dx * dv.y - dy * du.y) * sign(det));
            let b = normalize((dy * du.x - dx * dv.x) * sign(det));
            n = normalize(base_n * mapped_n.z + (t * mapped_n.x + b * mapped_n.y) * material.factors.z);
        }
    } else if emissive < 0.1 {
        let fine = fbm3(v.world_pos * 3.8);
        let macro_n = fbm3(v.world_pos * 0.65 + vec3f(4.2, 1.7, 9.1));

        // Perturb surface normal with procedural concrete grain.
        let eps = 0.025;
        let gx = fbm3((v.world_pos + vec3f(eps, 0.0, 0.0)) * 3.8) - fine;
        let gy = fbm3((v.world_pos + vec3f(0.0, eps, 0.0)) * 3.8) - fine;
        let gz = fbm3((v.world_pos + vec3f(0.0, 0.0, eps)) * 3.8) - fine;
        let bump_strength = select(0.55, 0.18, sun_strength > 0.5);
        n = normalize(base_n - vec3f(gx, gy, gz) * bump_strength);

        // Concrete panel seams along walls & floor.
        let seam_z = abs(fract(v.world_pos.z * 0.5 + 0.5) - 0.5);
        let seam_y = abs(fract(v.world_pos.y * 0.65 + 0.5) - 0.5);
        let seam_mask = smoothstep(0.0, 0.018, seam_z) * smoothstep(0.0, 0.022, seam_y);
        albedo = albedo * (0.76 + 0.36 * fine) * (0.85 + 0.28 * macro_n);
        albedo = albedo * mix(0.68, 1.0, seam_mask);

        // Wet concrete floor puddles (glossy reflections in puddles, rough concrete around).
        if base_n.y > 0.82 && v.world_pos.y < 0.25 {
            let puddle = smoothstep(0.46, 0.64, macro_n);
            roughness = mix(roughness, 0.10, puddle);
            albedo = albedo * mix(1.0, 0.62, puddle);
            n = normalize(mix(n, base_n, puddle * 0.92));
        }

        // Moisture & grime darkening near floor baseboards and ceiling corners.
        if sun_strength < 0.5 {
            let floor_grime = smoothstep(0.0, 0.65, v.world_pos.y);
            let ceil_ao = smoothstep(3.25, 2.75, v.world_pos.y);
            let corner_ao = mix(0.48, 1.0, floor_grime) * mix(0.62, 1.0, ceil_ao);
            albedo = albedo * corner_ao;
        }
    }

    // Ambient + unified render-mode indirect bounce + optional studio key sun.
    let key_dir = normalize(vec3f(-0.4, 0.85, 0.55));
    let hemi = 0.5 + 0.5 * n.y;
    var ambient_irradiance = frame.ambient_color.xyz * mix(0.45, 1.1, hemi);
    let render_mode = frame.light_count.y;
    if render_mode == 2u {
        // FallbackBaked: combine hemisphere probe bounce with per-object trilinear probe sample.
        let hemi_probe = mix(frame.probe_ground.xyz, frame.probe_sky.xyz, hemi);
        if obj.probe_irradiance.w > 0.001 {
            let baked = mix(hemi_probe, obj.probe_irradiance.xyz, 0.7);
            ambient_irradiance = mix(ambient_irradiance, baked, clamp(obj.probe_irradiance.w, 0.0, 1.0));
        } else if frame.probe_sky.w > 0.001 {
            ambient_irradiance = mix(ambient_irradiance, hemi_probe, clamp(frame.probe_sky.w, 0.0, 1.0));
        }
    } else if render_mode == 1u {
        // RtOnly: hardware ray-query readiness tracked in light_count.z; analytic hemisphere GI fallback.
        let gi_bounce = mix(frame.fog_color_density.xyz * 0.45, frame.ambient_color.xyz * 1.15, hemi);
        let bounce_weight = select(0.18, 0.28, frame.light_count.z > 0u);
        ambient_irradiance = ambient_irradiance + gi_bounce * bounce_weight;
    }
    var lit = ao * albedo * ambient_irradiance;
    // Analytical sky-hemisphere IBL specular & foliage backlit translucency in outdoor sunlight.
    if sun_strength > 0.001 {
        let sun_vis = visibility(0u, v.world_pos);
        let sun_col = vec3f(1.24, 1.12, 0.94) * sun_strength;
        lit = lit + eval_ggx(n, view_dir, key_dir, albedo, roughness, metallic) * sun_col * sun_vis;

        // Sky IBL reflection (gives grass blades, bark, wet dirt, and stone grazing sheen).
        let refl_dir = reflect(-view_dir, n);
        let sky_refl = eval_atmospheric_sky(refl_dir, key_dir, false);
        let ndotv_ibl = max(dot(n, view_dir), 0.0);
        let f0_ibl = mix(vec3f(0.04), albedo, metallic);
        let fresnel_ibl = f0_ibl + (max(vec3f(1.0 - roughness), f0_ibl) - f0_ibl) * pow(1.0 - ndotv_ibl, 5.0);
        let env_intensity = mix(0.28, 0.65, metallic) * (1.0 - roughness * 0.55);
        lit = lit + sky_refl * fresnel_ibl * env_intensity * ao;

        // Backlit subsurface translucency & wrap diffuse for organic sunlit foliage.
        let is_foliage = material.base_enabled.w > 0.5 && metallic < 0.1 && albedo.g > albedo.r * 1.04;
        if is_foliage {
            let backlit = pow(max(dot(view_dir, -key_dir), 0.0), 3.0);
            let wrap = clamp((dot(n, key_dir) + 0.55) / 1.55, 0.0, 1.0);
            let sss_tint = albedo * vec3f(1.15, 1.35, 0.55);
            lit = lit + sss_tint * sun_col * (backlit * 0.48 + wrap * 0.16) * (0.35 + 0.65 * sun_vis);
        }
    }

    // Focused realistic flashlight spotlight (dual-ring lens + hotspot + inverse-square falloff).
    if frame.spot_color_intensity.w > 0.001 {
        let to_spot = frame.spot_pos_range.xyz - v.world_pos;
        let dist = length(to_spot);
        let range = max(frame.spot_pos_range.w, 0.1);
        if dist < range {
            let ldir = to_spot / max(dist, 0.0001);
            let spot_fwd = normalize(frame.spot_dir_inner.xyz);
            let beam_cos = dot(-ldir, spot_fwd);
            let outer_cos = frame.spot_outer_pad.x;
            let inner_cos = frame.spot_dir_inner.w;
            if beam_cos > outer_cos {
                let spill = smoothstep(outer_cos, inner_cos, beam_cos);
                let core = pow(clamp((beam_cos - outer_cos) / max(1.0 - outer_cos, 0.001), 0.0, 1.0), 5.0);
                // Subtle dual-ring LED lens artifact.
                let ring = exp(-pow((beam_cos - (inner_cos * 0.992)) * 45.0, 2.0)) * 0.16;
                let ratio = dist / range;
                let range_fade = clamp(1.0 - ratio * ratio, 0.0, 1.0);
                let atten = (range_fade * range_fade) / (0.65 + 0.24 * dist * dist);
                let beam = (spill * 0.55 + core * 1.15 + ring) * frame.spot_color_intensity.w * atten;
                let brdf = eval_ggx(n, view_dir, ldir, albedo, roughness, metallic);
                // Subtle warm-to-cool shift from beam core to edge.
                let beam_tint = mix(vec3f(0.86, 0.90, 1.0), frame.spot_color_intensity.xyz, core);
                lit = lit + brdf * beam_tint * beam * visibility(1u, v.world_pos);
            }
        }
    }

    // Dynamic point lights (up to 8) with GGX PBR specular & reflections.
    let count = min(frame.light_count.x, 8u);
    for (var i = 0u; i < count; i = i + 1u) {
        let light = frame.lights[i];
        let to_light = light.pos_range.xyz - v.world_pos;
        let dist = length(to_light);
        let range = max(light.pos_range.w, 0.1);
        if dist < range {
            let ldir = to_light / max(dist, 0.0001);
            let ratio = dist / range;
            let smooth_falloff = clamp(1.0 - ratio * ratio, 0.0, 1.0);
            let atten = (smooth_falloff * smooth_falloff) / (0.5 + 0.42 * dist * dist);
            let radiance = light.color_intensity.xyz * light.color_intensity.w * atten;
            lit = lit + eval_ggx(n, view_dir, ldir, albedo, roughness, metallic) * radiance
                * visibility(2u + 6u * i + point_face(-to_light), v.world_pos);
        }
    }

    // Emissive contribution.
    lit = lit + albedo * emissive;

    // Selection rim highlight in editor.
    if obj.emissive_flags.z > 0.5 {
        let rim = pow(1.0 - max(dot(n, view_dir), 0.0), 2.5);
        lit = lit + vec3f(0.25, 0.58, 1.0) * rim * 0.75;
    }

    // Volumetric distance fog / outdoor aerial perspective.
    let dist_cam = length(frame.camera_pos.xyz - v.world_pos);
    let fog_density = frame.fog_color_density.w;
    let ray_dir = normalize(v.world_pos - frame.camera_pos.xyz);
    var fog_factor = clamp(1.0 - exp(-fog_density * dist_cam), 0.0, 1.0);
    var fog_col = frame.fog_color_density.xyz;
    if sun_strength > 0.001 {
        // Height-attenuated outdoor aerial perspective matched to the atmospheric sky horizon.
        let aerial_dist = max(dist_cam - 4.0, 0.0);
        let height_atten = exp(-max(v.world_pos.y, 0.0) * 0.08);
        fog_factor = clamp(1.0 - exp(-fog_density * aerial_dist * height_atten), 0.0, 0.72);
        fog_col = eval_atmospheric_sky(vec3f(ray_dir.x, max(ray_dir.y, 0.02), ray_dir.z), key_dir, false);
    }
    if frame.spot_color_intensity.w > 0.001 && sun_strength < 0.5 {
        let align = max(dot(ray_dir, normalize(frame.spot_dir_inner.xyz)), 0.0);
        let dust_haze = pow(align, 14.0) * min(dist_cam * 0.055, 0.22) * frame.spot_color_intensity.w * 0.028;
        fog_col = fog_col + frame.spot_color_intensity.xyz * dust_haze;
    }
    var fogged = mix(lit, fog_col, fog_factor);

    let vol_scatter = frame.spot_outer_pad.z;
    if vol_scatter > 0.001 {
        var in_scatter = vec3f(0.0);
        if frame.spot_color_intensity.w > 0.001 {
            let spot_range = max(frame.spot_pos_range.w, 0.1);
            let march_dist = min(dist_cam, spot_range);
            let steps = 6u;
            let step_len = march_dist / f32(steps);
            let spot_fwd = normalize(frame.spot_dir_inner.xyz);
            let outer_cos = frame.spot_outer_pad.x;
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

    // ACES filmic tone mapping for realistic highlight roll-off.
    let exposure = select(frame.spot_outer_pad.y, 1.0, frame.spot_outer_pad.y <= 0.0);
    let mapped = aces_tonemap(fogged * 1.15 * exposure);
    return vec4f(mapped, 1.0);
}
