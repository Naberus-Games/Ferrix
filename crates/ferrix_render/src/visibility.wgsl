struct Scene {
    vp: mat4x4f,
    model: mat4x4f,
    previous_vp: mat4x4f,
    previous_model: mat4x4f,
    // Render extent followed by the current projection shift in pixels.
    viewport: vec4f,
}
struct Cluster {
    vertex_base: u32,
    triangle_base: u32,
    instance: u32,
    material: u32,
}
@group(0) @binding(0) var<uniform> scene: Scene;
@group(0) @binding(1) var<storage, read> positions: array<vec4f>;
@group(0) @binding(2) var<storage, read> triangles: array<vec2u>;
@group(0) @binding(3) var<storage, read> clusters: array<Cluster>;
@group(0) @binding(4) var ids: texture_2d<u32>;

fn position(cluster: Cluster, packed: u32, corner: u32) -> vec4f {
    return positions[cluster.vertex_base + ((packed >> (8u * corner)) & 255u)];
}
fn world_position(local: vec4f, instance: u32) -> vec4f {
    return select(local, scene.model * local, instance == 0u);
}
struct Raster {
    @builtin(position) clip: vec4f,
    @location(0) @interpolate(flat) id: vec2u,
    @location(1) previous: vec4f,
}
@vertex fn raster(@builtin(vertex_index) vertex: u32) -> Raster {
    let index = vertex / 3u;
    let tri = triangles[index];
    let cluster = clusters[tri.y];
    let local = position(cluster, tri.x, vertex % 3u);
    let clip = scene.vp * world_position(local, cluster.instance);
    // Low to high bits: instance 24, meshlet 24, triangle 8, material 8.
    let id = vec2u(cluster.instance | (tri.y << 24u),
                   (tri.y >> 8u) | ((index - cluster.triangle_base) << 16u) | (cluster.material << 24u));
    let old = select(local, scene.previous_model * local, cluster.instance == 0u);
    return Raster(clip, id, scene.previous_vp * old);
}
@fragment fn visibility(input: Raster) -> @location(0) vec2u {
    return input.id;
}

@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0, 0, 1);
}

// Homogeneous edge functions avoid dividing by w for vertices behind the camera.
fn edge(p: vec4f, ndc: vec2f) -> vec2f {
    return p.xy - ndc * p.w;
}
fn det(a: vec2f, b: vec2f) -> f32 {
    return a.x*b.y - a.y*b.x;
}
struct Surface {
    color: vec4f,
    world: vec3f,
    ground: bool,
}
fn surface(pixel: vec4f) -> Surface {
    let id = textureLoad(ids, vec2i(pixel.xy), 0).xy;
    let instance = id.x & 0xffffffu;
    let cluster = clusters[(id.x >> 24u) | ((id.y & 0xffffu) << 8u)];
    let triangle = (id.y >> 16u) & 255u;
    let background = triangle == 255u;
    // Keep derivatives in shade uniform, even on silhouette quads.
    let packed = triangles[cluster.triangle_base + select(triangle, 0u, background)].x;
    let a = position(cluster, packed, 0u);
    let b = position(cluster, packed, 1u);
    let c = position(cluster, packed, 2u);
    let ndc = pixel.xy / vec2f(textureDimensions(ids)) * vec2f(2,-2) + vec2f(-1,1);
    let u = edge(scene.vp * world_position(a, instance), ndc);
    let v = edge(scene.vp * world_position(b, instance), ndc);
    let w = edge(scene.vp * world_position(c, instance), ndc);
    let weights = vec3f(det(v,w), det(w,u), det(u,v));
    let sum = dot(weights, vec3f(1));
    let bary = weights / select(sum, 1.0, background);
    let local = a.xyz*bary.x + b.xyz*bary.y + c.xyz*bary.z;
    let world = world_position(vec4f(local,1), instance);
    let color = shade(world.xyz, local, (id.y >> 24u) == 1u, scene.model);
    return Surface(select(color, vec4f(0.008,0.013,0.025,1), background), world.xyz,
                   !background && (id.y >> 24u) == 1u);
}
@fragment fn resolve(@builtin(position) pixel: vec4f) -> @location(0) vec4f {
    return surface(pixel).color;
}

struct MotionOutput {
    @location(0) id: vec2u,
    @location(1) motion: vec4f,
}
@fragment fn velocity(input: Raster) -> MotionOutput {
    let ndc = input.previous.xyz / max(input.previous.w, 0.00001);
    let prev = (ndc.xy * vec2f(0.5,-0.5) + 0.5) * scene.viewport.xy;
    let current = input.clip.xy - scene.viewport.zw;
    return MotionOutput(input.id, vec4f(prev-current,1.0-ndc.z,select(0.0,1.0,input.previous.w>0.0)));
}
