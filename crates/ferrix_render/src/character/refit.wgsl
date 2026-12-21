// Leaves reference consecutive triangles. Internal nodes reference the previous
// dispatch's bounds. Topology fields stay immutable across poses.
struct Node { lo: vec3f, first: u32, hi: vec3f, count: u32 }
struct Vertex { position: vec4f, normal: vec4f, color: vec4f }
@group(0) @binding(0) var<storage,read> vertices: array<Vertex>;
@group(0) @binding(1) var<storage,read> indices: array<u32>;
@group(0) @binding(2) var<storage,read_write> nodes: array<Node>;
@group(0) @binding(3) var<uniform> level: vec4u;

fn update_bounds(i: u32, leaf: bool) {
    let first = nodes[i].first;
    let count = nodes[i].count;
    var lo = vec3f(3.402823466e38);
    var hi = -lo;
    if leaf {
        for (var j = first * 3u; j < (first + count) * 3u; j++) {
            let p = vertices[indices[j]].position.xyz;
            lo = min(lo, p);
            hi = max(hi, p);
        }
    } else {
        for (var j = first; j < first + count; j++) {
            lo = min(lo, nodes[j].lo);
            hi = max(hi, nodes[j].hi);
        }
    }
    nodes[i].lo = lo;
    nodes[i].hi = hi;
}

// Each group owns a contiguous subtree. Lanes outside a partial subtree
// still participate in every barrier. No parent reads another group's data.
@compute @workgroup_size(64)
fn refit(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32) {
    var base = level.x;
    var count = level.y;
    var width = 64u;
    for (var tier = 0u; tier < level.z; tier++) {
        let offset = group.x * width + lane;
        if lane < width && offset < count {
            update_bounds(base + offset, base == 0u);
        }
        if tier + 1u < level.z { storageBarrier(); }
        base += count;
        count = (count + 3u) / 4u;
        width /= 4u;
    }
}
