// Decoupled soft direct key shadow and cosine-weighted diffuse bounce ReSTIR.
// Direct visibility uses stratified rotated-disk rays so moving shadows never
// lag or inherit luminance-scaled indirect color fringes.
struct Frame {
    inverse_model: mat4x4f,
    previous_vp: mat4x4f,
    number: u32,
}
@group(1) @binding(5) var<uniform> frame: Frame;
@group(1) @binding(6) var history: texture_2d<u32>;
@group(1) @binding(7) var output_history: texture_storage_2d<rgba32uint,write>;

fn hash(value: u32) -> u32 {
    var x = value * 747796405u + 2891336453u;
    x = ((x >> ((x >> 28u) + 4u)) ^ x) * 277803737u;
    return (x >> 22u) ^ x;
}
fn random(seed: u32) -> f32 {
    return f32(hash(seed) >> 8u) / 16777216.0;
}
fn ign(p: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715))));
}
fn disk(seed: u32) -> vec2f {
    let angle = 6.2831853 * random(seed);
    return sqrt(random(seed+1u)) * vec2f(cos(angle),sin(angle));
}
fn direct_light(origin: vec3f, pixel: vec2f) -> vec3f {
    let key = normalize(vec3f(-0.45,0.85,0.65));
    // Golden-ratio temporal phase with interleaved gradient noise keeps soft
    // penumbra noise high-frequency and free of moving-shadow temporal lag.
    let base_angle = 6.2831853 * fract(ign(pixel) + f32(frame.number & 63u) * 0.61803399);
    var lit = 0.0;
    for (var s = 0u; s < 4u; s++) {
        let sector = (f32(s) + 0.5) * 0.25;
        let angle = base_angle + 6.2831853 * sector;
        let radius = sqrt(sector) * 0.09;
        let light = normalize(key + vec3f(cos(angle) * radius, 0.0, sin(angle) * radius));
        let shadow = trace(origin, (frame.inverse_model * vec4f(light,0)).xyz);
        lit += select(light.y * 1.1, 0.0, shadow > 0.0);
    }
    return vec3f(lit * 0.25);
}
fn indirect_radiance(origin: vec3f, seed: u32) -> vec3f {
    let key = normalize(vec3f(-0.45,0.85,0.65));
    let d = disk(seed+2u);
    let dir = vec3f(d.x,sqrt(max(0.0,1.0-dot(d,d))),d.y);
    let ray = (frame.inverse_model * vec4f(dir,0)).xyz;
    let t = trace(origin,ray);
    var indirect = vec3f(0.16,0.19,0.24);
    if t > 0.0 {
        let p = origin + t*ray;
        let n = normalize(p - clamp(p,vec3f(-0.49),vec3f(0.49)));
        let normal = normalize((vec4f(n,0)*frame.inverse_model).xyz);
        let albedo = mix(vec3f(0.012,0.16,0.49),vec3f(0.06,0.83,0.93),p.y + 0.5);
        indirect = albedo * (0.22 + 1.5*max(0.0,dot(normal,key)));
    }
    return indirect;
}
struct Reservoir {
    seed: u32,
    count: u32,
    total: f32,
    selected: vec3f,
}
fn importance(rgb: vec3f) -> f32 {
    return max(dot(rgb,vec3f(0.2126,0.7152,0.0722)),0.001);
}
fn merge(r: Reservoir, seed: u32, rgb: vec3f, count: u32, correction: f32, coin: f32) -> Reservoir {
    let weight = importance(rgb) * correction * f32(count);
    let total = r.total + weight;
    let choose = coin * total < weight;
    return Reservoir(select(r.seed,seed,choose),r.count+count,total,select(r.selected,rgb,choose));
}
@fragment fn lighting(@builtin(position) pixel: vec4f) -> @location(0) vec4f {
    let s = surface(pixel);
    let xy = vec2i(pixel.xy);
    if !s.ground || dot(s.world.xz,s.world.xz) > 36.0 {
        textureStore(output_history,xy,vec4u(0));
        return s.color;
    }
    let origin = (frame.inverse_model * vec4f(s.world,1)).xyz;
    let size = textureDimensions(history);
    let seed = hash(u32(xy.x) + size.x*u32(xy.y) + hash(frame.number));
    var r = merge(Reservoir(),seed,indirect_radiance(origin,seed),1u,1.0,0.0);
    let clip = frame.previous_vp * vec4f(s.world,1);
    if frame.number != 0u && clip.w > 0.0 {
        let uv = clip.xy / clip.w * vec2f(0.5,-0.5) + 0.5;
        let center = vec2i(floor(uv * vec2f(size)));
        let neighbor = vec2i(round(disk(seed+4u)*3.0));
        for (var i = 0u; i < 2u; i++) {
            let q = center + select(vec2i(0),neighbor,i==1u);
            if any(q < vec2i(0)) || any(q >= vec2i(size)) || (i==1u && all(neighbor==vec2i(0))) { continue; }
            let old = textureLoad(history,q,0);
            if old.y == 0u || distance(unpack2x16float(old.w),s.world.xz) > 0.15 { continue; }
            let count = min(old.y,select(8u,3u,i==1u));
            let old_corr = clamp(bitcast<f32>(old.z), 0.0, 2.0);
            r = merge(r,old.x,indirect_radiance(origin,old.x),count,old_corr,random(seed+6u+i));
        }
    }
    let correction = clamp(r.total / (f32(r.count)*importance(r.selected)), 0.0, 2.0);
    textureStore(output_history,xy,vec4u(r.seed,r.count,bitcast<u32>(correction),pack2x16float(s.world.xz)));
    // Remove the reference renderer's baked contact shadow before applying GI.
    let r2 = dot(s.world.xz,s.world.xz);
    let base = s.color.rgb / (1.0 - 0.87*exp(-3.4*r2));
    let total_light = direct_light(origin, pixel.xy) + r.selected * correction;
    let result = base * total_light;
    return vec4f(mix(result,s.color.rgb,smoothstep(16.0,36.0,r2)),1);
}
