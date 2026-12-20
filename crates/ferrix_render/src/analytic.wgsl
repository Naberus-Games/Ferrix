// Object-space slab intersection for the preview's lone occluder.
fn trace(origin: vec3f, direction: vec3f) -> f32 {
    let inv = 1.0 / select(direction, vec3f(1e-12), abs(direction) < vec3f(1e-12));
    let a = (-0.5 - origin) * inv;
    let b = (0.5 - origin) * inv;
    let near = min(a,b);
    let far = max(a,b);
    let t = max(max(near.x,near.y),near.z);
    return select(-1.0, t, t > 0.0001 && t <= min(min(far.x,far.y),far.z));
}
