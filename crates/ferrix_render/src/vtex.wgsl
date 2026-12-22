// Streaming Virtual Texture (SVT) page-table indirection, physical atlas sampling,
// and GPU feedback buffer recording.

struct VtUniforms {
    // x = virtual_pages_x (mip 0), y = virtual_pages_y (mip 0), z = tile_size, w = mip_count
    virtual_info: vec4<u32>,
    // x = phys_tiles_x, y = phys_tiles_y, z = max_feedback, w = requested_mip
    physical_info: vec4<u32>,
    // xy = sample_uv, zw = unused
    sample_uv: vec4<f32>,
}

struct FeedbackBuffer {
    count: atomic<u32>,
    // Packed PageId: bits 0..11 = page_x, bits 12..23 = page_y, bits 24..31 = mip
    requests: array<u32>,
}

@group(0) @binding(0) var<uniform> vt: VtUniforms;
@group(0) @binding(1) var page_table: texture_2d<u32>;
@group(0) @binding(2) var physical_atlas: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> feedback: FeedbackBuffer;
@group(0) @binding(4) var<storage, read_write> out_color: array<vec4<f32>>;

fn pack_page_id(px: u32, py: u32, mip: u32) -> u32 {
    return (px & 0xFFFu) | ((py & 0xFFFu) << 12u) | ((mip & 0xFFu) << 24u);
}

fn sample_virtual(uv: vec2<f32>, req_mip: u32) -> vec4<f32> {
    let clamped_uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(0.999999));
    let mip = min(req_mip, vt.virtual_info.w - 1u);
    let pages_x = max(vt.virtual_info.x >> mip, 1u);
    let pages_y = max(vt.virtual_info.y >> mip, 1u);

    let page_f = clamped_uv * vec2<f32>(f32(pages_x), f32(pages_y));
    let page_coord = min(vec2<u32>(page_f), vec2<u32>(pages_x - 1u, pages_y - 1u));

    let entry = textureLoad(page_table, vec2<i32>(page_coord), i32(mip)).x;
    let resident = (entry >> 31u) != 0u;
    let res_mip = (entry >> 24u) & 0x7Fu;

    // Emit a feedback request whenever the exact requested mip is not resident.
    if (!resident || res_mip != mip) {
        let slot = atomicAdd(&feedback.count, 1u);
        if (slot < vt.physical_info.z) {
            feedback.requests[slot] = pack_page_id(page_coord.x, page_coord.y, mip);
        }
    }

    if (!resident) {
        return vec4<f32>(1.0, 0.0, 1.0, 1.0);
    }

    let phys_x = entry & 0xFFFu;
    let phys_y = (entry >> 12u) & 0xFFFu;

    // Compute local texel within the resident mip's tile (handles coarser fallback mips).
    let res_pages_x = max(vt.virtual_info.x >> res_mip, 1u);
    let res_pages_y = max(vt.virtual_info.y >> res_mip, 1u);
    let res_page_f = clamped_uv * vec2<f32>(f32(res_pages_x), f32(res_pages_y));
    let local_uv = fract(res_page_f);

    let tile_size = vt.virtual_info.z;
    let local_px = min(
        vec2<u32>(local_uv * f32(tile_size)),
        vec2<u32>(tile_size - 1u, tile_size - 1u),
    );
    let atlas_px = vec2<i32>(
        i32(phys_x * tile_size + local_px.x),
        i32(phys_y * tile_size + local_px.y),
    );
    return textureLoad(physical_atlas, atlas_px, 0);
}

@compute @workgroup_size(1)
fn resolve_probe() {
    out_color[0] = sample_virtual(vt.sample_uv.xy, vt.physical_info.w);
}
