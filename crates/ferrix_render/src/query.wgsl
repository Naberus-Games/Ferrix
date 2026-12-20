@group(1) @binding(8) var geometry: acceleration_structure;

fn trace(origin: vec3f, direction: vec3f) -> f32 {
    var query: ray_query;
    rayQueryInitialize(&query, geometry, RayDesc(0u, 255u, 0.0001, 128.0, origin, direction));
    while rayQueryProceed(&query) {}
    let hit = rayQueryGetCommittedIntersection(&query);
    return select(-1.0, hit.t, hit.kind != 0u);
}
