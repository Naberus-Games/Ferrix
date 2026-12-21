struct Source {
    position: vec4f,
    normal: vec4f,
    color: vec4f,
    joints: vec4u,
    weights: vec4f,
    span: vec4u,
}
struct Delta { displacement: vec3f, channel: u32 }
struct Skinned { position: vec4f, normal: vec4f, color: vec4f }
struct Frame { camera: mat4x4f, face: array<vec4f,16>, controls: vec4f }

@group(0) @binding(0) var<storage,read> vertices: array<Source>;
@group(0) @binding(1) var<storage,read> deltas: array<Delta>;
@group(0) @binding(2) var<storage,read> palette: array<mat4x4f>;
@group(0) @binding(3) var<storage,read_write> output_mesh: array<Skinned>;
@group(0) @binding(4) var<uniform> frame: Frame;

@compute @workgroup_size(64)
fn skin(@builtin(global_invocation_id) id: vec3u) {
    let i = id.x;
    if i >= arrayLength(&vertices) { return; }
    let v = vertices[i];
    var p = v.position.xyz;
    for (var k = v.span.x; k < v.span.y; k++) {
        let d = deltas[k];
        p += d.displacement * frame.face[d.channel / 4u][d.channel % 4u];
    }
    let m = palette[v.joints.x] * v.weights.x + palette[v.joints.y] * v.weights.y
          + palette[v.joints.z] * v.weights.z + palette[v.joints.w] * v.weights.w;
    let n = mat3x3f(cross(m[1].xyz,m[2].xyz), cross(m[2].xyz,m[0].xyz), cross(m[0].xyz,m[1].xyz));
    output_mesh[i] = Skinned(m * vec4f(p,1), vec4f(normalize(n * v.normal.xyz),0), v.color);
}

struct Varying { @builtin(position) position: vec4f, @location(0) normal: vec3f, @location(1) color: vec3f }
@vertex fn vertex(@location(0) p: vec4f, @location(1) n: vec4f, @location(2) c: vec4f) -> Varying {
    return Varying(frame.camera * p,n.xyz,c.rgb);
}
@fragment fn fragment(v: Varying) -> @location(0) vec4f {
    let n = normalize(v.normal);
    let key = normalize(vec3f(-0.55,0.8,0.65));
    let light = 0.34 + 0.76 * max(0.,dot(n,key));
    let rim = pow(max(0.,dot(n,normalize(vec3f(1,0.6,-0.45)))),3.);
    let glint = pow(max(0.,dot(n,normalize(key+vec3f(0,0,1)))),44.);
    return vec4f(v.color * light + vec3f(0.22,0.48,0.68)*rim + 0.24*glint,1);
}
