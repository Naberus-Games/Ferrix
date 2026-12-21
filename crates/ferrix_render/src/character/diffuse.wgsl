@group(0) @binding(0) var scene: texture_2d<f32>;
struct Frame { camera: mat4x4f, face: array<vec4f,16>, controls: vec4f }
@group(0) @binding(1) var<uniform> frame: Frame;

@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(vec2f(f32((i<<1u)&2u),f32(i&2u))*2.-1.,0.,1.);
}

// Gaussian core and long Cauchy tail, with wider red diffusion.
fn profile(r2: f32) -> vec3f {
    let d = vec3f(1.6,4.3,8.)*r2;
    return .68*exp(-d)+.32/(1.+d*1.8);
}
@fragment fn diffuse(@builtin(position) p: vec4f) -> @location(0) vec4f {
    let size = textureDimensions(scene);
    let xy = vec2i(p.xy);
    let c = textureLoad(scene,xy,0);
    if c.a >= 0. || frame.controls.y == 0. {return vec4f(c.rgb,1);}
    let radius = frame.controls.y * f32(size.y) * .024 / max(-c.a,.1);
    var sum = c.rgb;
    var weight = vec3f(1.);
    var direction = vec2f(1.,0.);
    for(var i=0; i<12; i++){
        let r = (f32(i)+1.)/12.;
        let q = clamp(xy+vec2i(round(direction*r*radius)),vec2i(0),vec2i(size)-1);
        let s = textureLoad(scene,q,0);
        let w = profile(r*r)*(1.-smoothstep(.018,.068,abs(s.a-c.a)));
        sum += s.rgb*w;
        weight += w;
        direction = mat2x2f(-.737369,.67549,-.67549,-.737369)*direction;
    }
    return vec4f(sum/weight,1);
}
