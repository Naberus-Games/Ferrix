//! Binary glTF 2.0 (`.glb`) exporter for [`BMesh`] procedural geometry.
//!
//! Produces standard glTF 2.0 binary files readable by `ferrix_render::scene::MeshAsset`,
//! `ferrix_editor`, `horror_kit`, and external 3D tools.

use crate::BMesh;
use std::{fs, io, path::Path};

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

/// PBR material parameters embedded into an exported `.glb`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbMaterial {
    pub base_color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
}

impl Default for GlbMaterial {
    fn default() -> Self {
        Self {
            base_color: [0.8, 0.8, 0.85, 1.0],
            roughness: 0.45,
            metallic: 0.0,
        }
    }
}

/// Encode `mesh` as a valid binary glTF 2.0 (`.glb`) byte vector.
///
/// # Errors
/// Returns an error if the mesh has no vertices or triangles.
#[allow(clippy::cast_possible_truncation)]
pub fn encode_glb(mesh: &BMesh, material: GlbMaterial) -> Result<Vec<u8>, String> {
    let tris = mesh.to_triangles();
    if tris.positions.is_empty() || tris.indices.is_empty() {
        return Err("cannot export empty mesh to GLB".into());
    }

    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];
    for p in &tris.positions {
        for i in 0..3 {
            if !p[i].is_finite() {
                return Err("mesh contains non-finite vertex position".into());
            }
            min_p[i] = min_p[i].min(p[i]);
            max_p[i] = max_p[i].max(p[i]);
        }
    }

    // Build binary buffer: positions (f32x3), normals (f32x3), uvs (f32x2), indices (u32).
    let pos_offset = 0usize;
    let pos_bytes = tris.positions.len() * 12;
    let norm_offset = pos_offset + pos_bytes;
    let norm_bytes = tris.normals.len() * 12;
    let uv_offset = norm_offset + norm_bytes;
    let uv_bytes = tris.uvs.len() * 8;
    let idx_offset = uv_offset + uv_bytes;
    let idx_bytes = tris.indices.len() * 4;

    let mut bin = Vec::with_capacity(idx_offset + idx_bytes + 4);
    for p in &tris.positions {
        for v in p {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    for n in &tris.normals {
        for v in n {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    for uv in &tris.uvs {
        for v in uv {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    for &i in &tris.indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    let bin_unpadded_len = bin.len();
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    let [r, g, b, a] = material.base_color.map(|c| c.clamp(0.0, 1.0));
    let rough = material.roughness.clamp(0.04, 1.0);
    let metal = material.metallic.clamp(0.0, 1.0);
    let vert_count = tris.positions.len();
    let idx_count = tris.indices.len();

    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\",\"generator\":\"ferrix_bmesh\"}},\
\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],\"nodes\":[{{\"mesh\":0}}],\
\"materials\":[{{\"pbrMetallicRoughness\":{{\"baseColorFactor\":[{r:.6},{g:.6},{b:.6},{a:.6}],\
\"metallicFactor\":{metal:.6},\"roughnessFactor\":{rough:.6}}}}}],\
\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2}},\
\"indices\":3,\"material\":0}}]}}],\
\"buffers\":[{{\"byteLength\":{bin_unpadded_len}}}],\
\"bufferViews\":[\
{{\"buffer\":0,\"byteOffset\":{pos_offset},\"byteLength\":{pos_bytes},\"target\":34962}},\
{{\"buffer\":0,\"byteOffset\":{norm_offset},\"byteLength\":{norm_bytes},\"target\":34962}},\
{{\"buffer\":0,\"byteOffset\":{uv_offset},\"byteLength\":{uv_bytes},\"target\":34962}},\
{{\"buffer\":0,\"byteOffset\":{idx_offset},\"byteLength\":{idx_bytes},\"target\":34963}}],\
\"accessors\":[\
{{\"bufferView\":0,\"componentType\":5126,\"count\":{vert_count},\"type\":\"VEC3\",\
\"min\":[{min0:.6},{min1:.6},{min2:.6}],\"max\":[{max0:.6},{max1:.6},{max2:.6}]}},\
{{\"bufferView\":1,\"componentType\":5126,\"count\":{vert_count},\"type\":\"VEC3\"}},\
{{\"bufferView\":2,\"componentType\":5126,\"count\":{vert_count},\"type\":\"VEC2\"}},\
{{\"bufferView\":3,\"componentType\":5125,\"count\":{idx_count},\"type\":\"SCALAR\"}}]}}",
        min0 = min_p[0],
        min1 = min_p[1],
        min2 = min_p[2],
        max0 = max_p[0],
        max1 = max_p[1],
        max2 = max_p[2],
    );

    let mut json_bytes = json.into_bytes();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total_len);
    // Header
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&GLB_VERSION.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    // JSON chunk
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    // BIN chunk
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    out.extend_from_slice(&bin);
    Ok(out)
}

/// Write `mesh` to a `.glb` file on disk, creating parent directories if needed.
///
/// # Errors
/// Returns mesh validation or filesystem I/O errors.
pub fn write_glb(mesh: &BMesh, material: GlbMaterial, path: &Path) -> Result<(), String> {
    let bytes = encode_glb(mesh, material)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e: io::Error| e.to_string())?;
    }
    fs::write(path, bytes).map_err(|e: io::Error| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_exports_valid_glb_header_and_chunks() {
        let mut cube = BMesh::cube(1.0);
        crate::uv::unwrap_conformal(&mut cube, 60.0);
        let bytes = encode_glb(&cube, GlbMaterial::default()).unwrap();
        assert_eq!(&bytes[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 2);
        let declared_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        assert_eq!(declared_len, bytes.len());
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        assert_eq!(&bytes[16..20], b"JSON");
        let bin_header = 20 + json_len;
        assert_eq!(&bytes[bin_header + 4..bin_header + 8], b"BIN\0");
    }
}
