struct Hud {
    // [viewport_w, viewport_h, margin_px, pixel_scale]
    metrics: vec4f,
    // 7 rows * 40 chars = 280 bytes packed into 18 vec4u (288 bytes)
    chars: array<vec4u, 18>,
}
@group(0) @binding(0) var<uniform> hud: Hud;

// 5x7 bitmap font packed into two u32s per glyph:
// .x holds rows 0..3 (5 bits per row, bit 4 = leftmost pixel)
// .y holds rows 4..6 (5 bits per row)
// Indices:
//  0..9  : '0'..'9'
// 10..35 : 'A'..'Z'
// 36     : ' '
// 37     : '.'
// 38     : ':'
// 39     : '/'
// 40     : '-'
// 41     : '+'
// 42     : '['
// 43     : ']'
// 44     : '>'
// 45     : '|'
// 46     : '%'
// 47     : '*'
const GLYPHS: array<vec2u, 48> = array(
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
    vec2u(0x0eu | (0x11u << 5u) | (0x11u << 10u) | (0x1fu << 15u), 0x11u | (0x11u << 5u) | (0x11u << 10u)), // A
    vec2u(0x1eu | (0x11u << 5u) | (0x11u << 10u) | (0x1eu << 15u), 0x11u | (0x11u << 5u) | (0x1eu << 10u)), // B
    vec2u(0x0eu | (0x11u << 5u) | (0x10u << 10u) | (0x10u << 15u), 0x10u | (0x11u << 5u) | (0x0eu << 10u)), // C
    vec2u(0x1cu | (0x12u << 5u) | (0x11u << 10u) | (0x11u << 15u), 0x11u | (0x12u << 5u) | (0x1cu << 10u)), // D
    vec2u(0x1fu | (0x10u << 5u) | (0x10u << 10u) | (0x1eu << 15u), 0x10u | (0x10u << 5u) | (0x1fu << 10u)), // E
    vec2u(0x1fu | (0x10u << 5u) | (0x10u << 10u) | (0x1eu << 15u), 0x10u | (0x10u << 5u) | (0x10u << 10u)), // F
    vec2u(0x0eu | (0x11u << 5u) | (0x10u << 10u) | (0x17u << 15u), 0x11u | (0x11u << 5u) | (0x0fu << 10u)), // G
    vec2u(0x11u | (0x11u << 5u) | (0x11u << 10u) | (0x1fu << 15u), 0x11u | (0x11u << 5u) | (0x11u << 10u)), // H
    vec2u(0x0eu | (0x04u << 5u) | (0x04u << 10u) | (0x04u << 15u), 0x04u | (0x04u << 5u) | (0x0eu << 10u)), // I
    vec2u(0x07u | (0x02u << 5u) | (0x02u << 10u) | (0x02u << 15u), 0x12u | (0x12u << 5u) | (0x0cu << 10u)), // J
    vec2u(0x11u | (0x12u << 5u) | (0x14u << 10u) | (0x18u << 15u), 0x14u | (0x12u << 5u) | (0x11u << 10u)), // K
    vec2u(0x10u | (0x10u << 5u) | (0x10u << 10u) | (0x10u << 15u), 0x10u | (0x10u << 5u) | (0x1fu << 10u)), // L
    vec2u(0x11u | (0x1bu << 5u) | (0x15u << 10u) | (0x11u << 15u), 0x11u | (0x11u << 5u) | (0x11u << 10u)), // M
    vec2u(0x11u | (0x19u << 5u) | (0x15u << 10u) | (0x13u << 15u), 0x11u | (0x11u << 5u) | (0x11u << 10u)), // N
    vec2u(0x0eu | (0x11u << 5u) | (0x11u << 10u) | (0x11u << 15u), 0x11u | (0x11u << 5u) | (0x0eu << 10u)), // O
    vec2u(0x1eu | (0x11u << 5u) | (0x11u << 10u) | (0x1eu << 15u), 0x10u | (0x10u << 5u) | (0x10u << 10u)), // P
    vec2u(0x0eu | (0x11u << 5u) | (0x11u << 10u) | (0x11u << 15u), 0x15u | (0x12u << 5u) | (0x0du << 10u)), // Q
    vec2u(0x1eu | (0x11u << 5u) | (0x11u << 10u) | (0x1eu << 15u), 0x14u | (0x12u << 5u) | (0x11u << 10u)), // R
    vec2u(0x0fu | (0x10u << 5u) | (0x10u << 10u) | (0x0eu << 15u), 0x01u | (0x01u << 5u) | (0x1eu << 10u)), // S
    vec2u(0x1fu | (0x04u << 5u) | (0x04u << 10u) | (0x04u << 15u), 0x04u | (0x04u << 5u) | (0x04u << 10u)), // T
    vec2u(0x11u | (0x11u << 5u) | (0x11u << 10u) | (0x11u << 15u), 0x11u | (0x11u << 5u) | (0x0eu << 10u)), // U
    vec2u(0x11u | (0x11u << 5u) | (0x11u << 10u) | (0x11u << 15u), 0x0au | (0x0au << 5u) | (0x04u << 10u)), // V
    vec2u(0x11u | (0x11u << 5u) | (0x11u << 10u) | (0x15u << 15u), 0x15u | (0x1bu << 5u) | (0x11u << 10u)), // W
    vec2u(0x11u | (0x11u << 5u) | (0x0au << 10u) | (0x04u << 15u), 0x0au | (0x11u << 5u) | (0x11u << 10u)), // X
    vec2u(0x11u | (0x11u << 5u) | (0x0au << 10u) | (0x04u << 15u), 0x04u | (0x04u << 5u) | (0x04u << 10u)), // Y
    vec2u(0x1fu | (0x01u << 5u) | (0x02u << 10u) | (0x04u << 15u), 0x08u | (0x10u << 5u) | (0x1fu << 10u)), // Z
    vec2u(0x00u, 0x00u),                                                                                     // space
    vec2u(0x00u, (0x0cu << 5u) | (0x0cu << 10u)),                                                            // .
    vec2u((0x0cu << 5u) | (0x0cu << 10u), (0x0cu << 5u) | (0x0cu << 10u)),                                   // :
    vec2u(0x01u | (0x02u << 5u) | (0x04u << 10u) | (0x04u << 15u), 0x08u | (0x10u << 5u) | (0x00u << 10u)), // /
    vec2u(0x00u | (0x0eu << 15u), 0x00u),                                                                    // -
    vec2u((0x04u << 5u) | (0x04u << 10u) | (0x1fu << 15u), 0x04u | (0x04u << 5u)),                           // +
    vec2u(0x0eu | (0x08u << 5u) | (0x08u << 10u) | (0x08u << 15u), 0x08u | (0x08u << 5u) | (0x0eu << 10u)), // [
    vec2u(0x0eu | (0x02u << 5u) | (0x02u << 10u) | (0x02u << 15u), 0x02u | (0x02u << 5u) | (0x0eu << 10u)), // ]
    vec2u((0x10u << 5u) | (0x08u << 10u) | (0x04u << 15u), 0x08u | (0x10u << 5u)),                           // >
    vec2u(0x04u | (0x04u << 5u) | (0x04u << 10u) | (0x04u << 15u), 0x04u | (0x04u << 5u) | (0x04u << 10u)), // |
    vec2u(0x19u | (0x1au << 5u) | (0x04u << 10u) | (0x04u << 15u), 0x0bu | (0x13u << 5u)),                   // %
    vec2u((0x15u << 5u) | (0x0eu << 10u) | (0x1fu << 15u), 0x0eu | (0x15u << 5u)),                           // *
);

const COLS: u32 = 40u;
const ROWS: u32 = 7u;
const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 5.0;
const TEXT_W: f32 = 239.0; // 40 * 6 - 1
const TEXT_H: f32 = 61.0;  // 7 * 9 - 2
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
    let vec_idx = index >> 4u;
    let word_idx = (index >> 2u) & 3u;
    let byte_idx = index & 3u;
    let word = hud.chars[vec_idx][word_idx];
    return min((word >> (byte_idx * 8u)) & 63u, 47u);
}

fn glyph_lit(glyph: u32, col: u32, row: u32) -> bool {
    let g = GLYPHS[glyph];
    let bits = select(g.y >> ((row - 4u) * 5u), g.x >> (row * 5u), row < 4u);
    return ((bits >> (4u - col)) & 1u) != 0u;
}

fn row_color(row: u32) -> vec3f {
    if row == 0u {
        return vec3f(0.80, 0.97, 1.0);
    }
    if row == 1u {
        return vec3f(0.92, 0.96, 1.0);
    }
    if row == 2u {
        return vec3f(0.58, 0.82, 0.95);
    }
    if row == 3u {
        return vec3f(0.45, 0.92, 0.78);
    }
    if row == 6u {
        return vec3f(0.98, 0.78, 0.35);
    }
    return vec3f(0.42, 0.56, 0.68);
}

@fragment fn overlay(v: Vertex) -> @location(0) vec4f {
    let half = vec2f(BOX_W, BOX_H) * 0.5;
    let p = abs(v.local - half) - (half - vec2f(3.0));
    let dist = length(max(p, vec2f(0.0))) + min(max(p.x, p.y), 0.0) - 3.0;
    let aa = 1.0 / max(hud.metrics.w, 1.0);
    let fill = 1.0 - smoothstep(-aa, aa, dist);
    if fill <= 0.001 {
        discard;
    }
    let border = (1.0 - smoothstep(0.0, aa * 1.5, abs(dist + 0.35))) * fill;
    let bg = vec3f(0.010, 0.016, 0.030);
    let edge = vec3f(0.14, 0.44, 0.64);
    var color = mix(bg, edge, border * 0.55);
    var alpha = fill * 0.82;

    let tp = v.local - vec2f(PAD_X, PAD_Y);
    if tp.x >= 0.0 && tp.x < TEXT_W && tp.y >= 0.0 && tp.y < TEXT_H {
        let cell = vec2u(floor(tp));
        let col_idx = cell.x / 6u;
        let gx = cell.x % 6u;
        let row_idx = cell.y / 9u;
        let gy = cell.y % 9u;
        if col_idx < COLS && row_idx < ROWS && gx < 5u && gy < 7u {
            let idx = row_idx * COLS + col_idx;
            if glyph_lit(char_at(idx), gx, gy) {
                color = row_color(row_idx);
                alpha = 1.0;
            }
        }
    }
    return vec4f(color, alpha);
}
