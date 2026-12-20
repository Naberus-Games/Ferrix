@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}
@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> Vertex {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Vertex(vec4f(uv * vec2f(2,-2) + vec2f(-1,1),0,1),uv);
}
@fragment fn linear_filter(v: Vertex) -> @location(0) vec4f {
    return textureSampleLevel(scene,linear_sampler,v.uv,0);
}

// Collapse the two positive central Catmull-Rom weights into one bilinear
// lookup per axis. The outer lobes retain their negative weights.
@fragment fn cubic_filter(v: Vertex) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(scene));
    let p = v.uv * size - 0.5;
    let f = fract(p);
    let left = -0.5 * f * (1.0-f) * (1.0-f);
    let right = -0.5 * f * f * (1.0-f);
    let middle = 1.0-left-right;
    let offset = f * (0.5 + f * (2.0-1.5*f)) / middle;
    let center = floor(p) + 0.5;
    let taps = array((center-1.0)/size,(center+offset)/size,(center+2.0)/size);
    let weights = array(left,middle,right);
    var result = vec4f(0);
    for (var y=0; y<3; y++) {
        for (var x=0; x<3; x++) {
            let uv = vec2f(taps[x].x,taps[y].y);
            result += textureSampleLevel(scene,linear_sampler,uv,0) * weights[x].x * weights[y].y;
        }
    }
    return max(result,vec4f(0));
}
