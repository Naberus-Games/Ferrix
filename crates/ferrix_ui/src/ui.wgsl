struct Viewport {
    size: vec2f,
    _pad: vec2f,
}

@group(0) @binding(0)
var<uniform> viewport: Viewport;

@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

struct Instance {
    @location(0) rect: vec4f,
    @location(1) clip: vec4f,
    @location(2) fill: vec4f,
    @location(3) border_color: vec4f,
    @location(4) metrics: vec4f,
}

struct VertexOut {
    @builtin(position) clip_pos: vec4f,
    @location(0) pos: vec2f,
    @location(1) rect: vec4f,
    @location(2) clip: vec4f,
    @location(3) fill: vec4f,
    @location(4) border_color: vec4f,
    @location(5) metrics: vec4f,
}

@vertex
fn vertex(@builtin(vertex_index) vid: u32, inst: Instance) -> VertexOut {
    var corners = array<vec2f, 6>(
        vec2f(0.0, 0.0),
        vec2f(1.0, 0.0),
        vec2f(0.0, 1.0),
        vec2f(1.0, 0.0),
        vec2f(1.0, 1.0),
        vec2f(0.0, 1.0),
    );
    let corner = corners[vid];
    // Expand by 1 physical pixel on each side for outer edge anti-aliasing.
    let expanded_min = inst.rect.xy - vec2f(1.0);
    let expanded_size = inst.rect.zw + vec2f(2.0);
    let pos = expanded_min + corner * expanded_size;

    let ndc = vec2f(
        (pos.x / viewport.size.x) * 2.0 - 1.0,
        1.0 - (pos.y / viewport.size.y) * 2.0,
    );

    var out: VertexOut;
    out.clip_pos = vec4f(ndc, 0.0, 1.0);
    out.pos = pos;
    out.rect = inst.rect;
    out.clip = inst.clip;
    out.fill = inst.fill;
    out.border_color = inst.border_color;
    out.metrics = inst.metrics;
    return out;
}

fn sdf_rounded_box(p: vec2f, half_size: vec2f, radius: f32) -> f32 {
    let q = abs(p) - (half_size - vec2f(radius));
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

@fragment
fn fragment(in: VertexOut) -> @location(0) vec4f {
    if in.pos.x < in.clip.x || in.pos.y < in.clip.y || in.pos.x > in.clip.z || in.pos.y > in.clip.w {
        discard;
    }

    if in.metrics.z > 0.0 {
        let t = (in.pos - in.rect.xy) / in.rect.zw;
        if any(t < vec2f(0.0)) || any(t > vec2f(1.0)) { discard; }
        let uv = mix(in.border_color.xy, in.border_color.zw, t);
        let s = textureSampleLevel(atlas, linear_sampler, uv, 0.0).rgb;
        let median = max(min(s.r, s.g), min(max(s.r, s.g), s.b));
        let coverage = clamp((median - 0.5) * in.metrics.z + 0.5, 0.0, 1.0);
        return vec4f(in.fill.rgb, in.fill.a * coverage);
    }

    let half_size = 0.5 * in.rect.zw;
    let center = in.rect.xy + half_size;
    let radius = min(in.metrics.x, min(half_size.x, half_size.y));
    let d = sdf_rounded_box(in.pos - center, half_size, radius);
    let outer_alpha = 1.0 - smoothstep(-0.5, 0.5, d);
    if outer_alpha <= 0.0 {
        discard;
    }

    var color = in.fill;
    let border_width = in.metrics.y;
    if border_width > 0.0 && in.border_color.a > 0.0 {
        let inner_d = d + border_width;
        let border_t = smoothstep(-0.5, 0.5, inner_d);
        let fill_a = in.fill.a * (1.0 - border_t);
        let border_a = in.border_color.a * border_t;
        let out_a = fill_a + border_a;
        if out_a > 0.0 {
            color = vec4f(
                (in.fill.rgb * fill_a + in.border_color.rgb * border_a) / out_a,
                out_a,
            );
        } else {
            color = vec4f(0.0);
        }
    }

    let final_alpha = color.a * outer_alpha;
    if final_alpha <= 0.0 {
        discard;
    }
    return vec4f(color.rgb, final_alpha);
}
