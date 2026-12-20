struct Hud {
    // [viewport_w, viewport_h, margin_px, pixel_scale]
    metrics: vec4f,
    // 16 glyph indices (0..15) packed 4 per u32 (1 byte each)
    chars: vec4u,
}
@group(0) @binding(0) var<uniform> hud: Hud;

// 5x7 bitmap font packed into two u32s per glyph:
// .x holds rows 0..3 (5 bits per row, bit 4 = leftmost pixel)
// .y holds rows 4..6 (5 bits per row)
// Order: 0..9, F, P, S, M, '.', ' '
const GLYPHS: array<vec2u, 16> = array(
    vec2u(0x0eu | (0x11u << 5u) | (0x13u << 10u) | (0x15u << 15u), 0x19u | (0x11u << 5u) | (0x0eu << 10u)), // 0
    vec2u(0x04u | (0x0cu << 5u) | (0x04u << 10u) | (0x04u << 15u), 0x04u | (0x04u << 5u) | (0x0eu << 10u)), // 1
    vec2u(0x0eu | (0x11u << 5u) | (0x01u << 10u) | (0x06u << 15u), 0x08u | (0x10u << 5u) | (0x1fu << 10u)), // 2
    vec2u(0x0eu | (0x11u << 5u) | (0x01u << 10u) | (0x06u << 15u), 0x01u | (0x11u << 5u) | (0x0eu << 10u)), // 3
    vec2u(0x02u | (0x06u << 5u) | (0x0au << 10u) | (0x12u << 15u), 0x1fu | (0x02u << 5u) | (0x02u << 10u)), // 4
    vec2u(0x1fu | (0x10u << 5u) | (0x1eu << 10u) | (0x01u << 15u), 0x01u | (0x11u << 5u) | (0x0eu << 10u)), // 5
    vec2u(0x06u | (0x08u << 5u) | (0x10u << 10u) | (0x1eu << 15u), 0x11u | (0x11u << 5u) | (0x0eu << 10u)), // 6
    vec2u(0x1fu | (0x01u << 5u) | (0x02u << 10u) | (0x04u << 15u), 0x08u | (0x08u << 5u) | (0x08u << 10u)), // 7
    vec2u(0x0eu | (0x11u << 5u) | (0x11u << 10u) | (0x0eu << 15u), 0x11u | (0x11u << 5u) | (0x0eu << 10u)), // 8
    vec2u(0x0eu | (0x11u << 5u) | (0x11u << 10u) | (0x0fu << 15u), 0x01u | (0x02u << 5u) | (0x0cu << 10u)), // 9
    vec2u(0x1fu | (0x10u << 5u) | (0x10u << 10u) | (0x1eu << 15u), 0x10u | (0x10u << 5u) | (0x10u << 10u)), // F
    vec2u(0x1eu | (0x11u << 5u) | (0x11u << 10u) | (0x1eu << 15u), 0x10u | (0x10u << 5u) | (0x10u << 10u)), // P
    vec2u(0x0fu | (0x10u << 5u) | (0x10u << 10u) | (0x0eu << 15u), 0x01u | (0x01u << 5u) | (0x1eu << 10u)), // S
    vec2u(0x11u | (0x1bu << 5u) | (0x15u << 10u) | (0x11u << 15u), 0x11u | (0x11u << 5u) | (0x11u << 10u)), // M
    vec2u(0x00u, (0x0cu << 5u) | (0x0cu << 10u)),                                                            // .
    vec2u(0x00u, 0x00u),                                                                                     // space
);

const PAD_X: f32 = 4.0;
const PAD_Y: f32 = 3.0;
const TEXT_W: f32 = 95.0; // 16 chars * 6 - 1
const TEXT_H: f32 = 7.0;
const BOX_W: f32 = TEXT_W + PAD_X * 2.0;
const BOX_H: f32 = TEXT_H + PAD_Y * 2.0;

struct Vertex {
    @builtin(position) clip: vec4f,
    @location(0) local: vec2f,
}

@vertex fn quad(@builtin(vertex_index) i: u32) -> Vertex {
    let corner = vec2f(f32(i & 1u), f32((i >> 1u) & 1u));
    let scale = hud.metrics.w;
    let size = vec2f(BOX_W, BOX_H) * scale;
    let px = vec2f(hud.metrics.z) + corner * size;
    let ndc = px / hud.metrics.xy * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0);
    return Vertex(vec4f(ndc, 0.0, 1.0), corner * vec2f(BOX_W, BOX_H));
}

fn char_at(index: u32) -> u32 {
    let word = hud.chars[index >> 2u];
    return (word >> ((index & 3u) * 8u)) & 15u;
}

fn glyph_lit(glyph: u32, col: u32, row: u32) -> bool {
    let g = GLYPHS[glyph];
    let bits = select(g.y >> ((row - 4u) * 5u), g.x >> (row * 5u), row < 4u);
    return ((bits >> (4u - col)) & 1u) != 0u;
}

@fragment fn overlay(v: Vertex) -> @location(0) vec4f {
    let half = vec2f(BOX_W, BOX_H) * 0.5;
    let p = abs(v.local - half) - (half - vec2f(2.5));
    let dist = length(max(p, vec2f(0.0))) + min(max(p.x, p.y), 0.0) - 2.5;
    let aa = 1.0 / max(hud.metrics.w, 1.0);
    let fill = 1.0 - smoothstep(-aa, aa, dist);
    if fill <= 0.001 {
        discard;
    }
    let border = (1.0 - smoothstep(0.0, aa * 1.5, abs(dist + 0.35))) * fill;
    let bg = vec3f(0.012, 0.019, 0.034);
    let edge = vec3f(0.14, 0.42, 0.62);
    var color = mix(bg, edge, border * 0.55);
    var alpha = fill * 0.80;

    let tp = v.local - vec2f(PAD_X, PAD_Y);
    if tp.x >= 0.0 && tp.x < TEXT_W && tp.y >= 0.0 && tp.y < TEXT_H {
        let cell = vec2u(floor(tp));
        let idx = cell.x / 6u;
        let col = cell.x % 6u;
        if idx < 16u && col < 5u && glyph_lit(char_at(idx), col, cell.y) {
            color = select(vec3f(0.55, 0.78, 0.92), vec3f(0.82, 0.97, 1.0), idx < 8u);
            alpha = 1.0;
        }
    }
    return vec4f(color, alpha);
}
