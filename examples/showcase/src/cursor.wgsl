struct Cursor {
    // [viewport_w, viewport_h, cursor_x_px, cursor_y_px]
    pos: vec4f,
    // [scale_factor, 0, 0, 0]
    metrics: vec4f,
}
@group(0) @binding(0) var<uniform> cursor: Cursor;

// Classic crisp pointer arrow in logical pixels with hotspot at (0, 0).
const VERTS: array<vec2f, 7> = array(
    vec2f(0.0, 0.0),
    vec2f(0.0, 15.5),
    vec2f(3.8, 12.1),
    vec2f(6.6, 18.2),
    vec2f(8.8, 17.2),
    vec2f(6.1, 11.1),
    vec2f(11.2, 11.1),
);

const QUAD_MIN: vec2f = vec2f(-3.0, -3.0);
const QUAD_SIZE: vec2f = vec2f(19.0, 26.0);

struct Vertex {
    @builtin(position) clip: vec4f,
    @location(0) local: vec2f,
}

@vertex fn quad(@builtin(vertex_index) i: u32) -> Vertex {
    let corner = vec2f(f32(i & 1u), f32((i >> 1u) & 1u));
    let local = QUAD_MIN + corner * QUAD_SIZE;
    let scale = max(cursor.metrics.x, 1.0);
    let px = cursor.pos.zw + local * scale;
    let ndc = px / cursor.pos.xy * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0);
    return Vertex(vec4f(ndc, 0.0, 1.0), local);
}

fn sd_polygon(p: vec2f) -> f32 {
    var d = dot(p - VERTS[0], p - VERTS[0]);
    var s = 1.0;
    var j = 6u;
    for (var i = 0u; i < 7u; i++) {
        let vi = VERTS[i];
        let vj = VERTS[j];
        let e = vj - vi;
        let w = p - vi;
        let b = w - e * clamp(dot(w, e) / dot(e, e), 0.0, 1.0);
        d = min(d, dot(b, b));
        let c0 = p.y >= vi.y;
        let c1 = p.y < vj.y;
        let c2 = e.x * w.y > e.y * w.x;
        if (c0 && c1 && c2) || (!c0 && !c1 && !c2) {
            s = -s;
        }
        j = i;
    }
    return s * sqrt(d);
}

@fragment fn pointer(v: Vertex) -> @location(0) vec4f {
    let aa = 0.75 / max(cursor.metrics.x, 1.0);
    let d = sd_polygon(v.local);
    let ds = sd_polygon(v.local - vec2f(1.0, 1.5));

    let shadow = (1.0 - smoothstep(-0.4, 2.2, ds - 0.9)) * 0.42;
    let outer = 1.0 - smoothstep(1.05 - aa, 1.05 + aa, d);
    let inner = 1.0 - smoothstep(-aa, aa, d);

    let outline_rgb = vec3f(0.008, 0.012, 0.022);
    let fill_rgb = vec3f(0.95, 0.98, 1.0);

    let base_alpha = outer + shadow * (1.0 - outer);
    if base_alpha <= 0.001 && inner <= 0.001 {
        discard;
    }
    let outline_blend = outline_rgb * outer / max(base_alpha, 0.0001);
    let color = mix(outline_blend, fill_rgb, inner);
    let alpha = max(base_alpha, inner);
    return vec4f(color, alpha);
}
