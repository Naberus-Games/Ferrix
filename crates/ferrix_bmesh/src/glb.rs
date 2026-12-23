//! Binary glTF 2.0 (`.glb`) exporter for [`BMesh`] procedural geometry.
//!
//! Produces standard glTF 2.0 binary files readable by `ferrix_render::scene::MeshAsset`,
//! `ferrix_editor`, `horror_kit`, and external 3D tools.

use crate::{
    BMesh,
    rig::{Skeleton, SkinWeights},
};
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
    while bin.len() & 3 != 0 {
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
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e: io::Error| e.to_string())?;
        }
    }
    fs::write(path, bytes).map_err(|e: io::Error| e.to_string())
}

/// Per-joint keyframe animation channel for glTF 2.0 export.
#[derive(Clone, Debug, PartialEq)]
pub struct GlbAnimationChannel {
    pub joint_index: usize,
    pub times: Vec<f32>,
    pub translations: Option<Vec<[f32; 3]>>,
    pub rotations: Option<Vec<[f32; 4]>>,
}

/// Named skeletal animation clip embedded in a skinned `.glb`.
#[derive(Clone, Debug, PartialEq)]
pub struct GlbAnimation {
    pub name: String,
    pub channels: Vec<GlbAnimationChannel>,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Encode a rigged (and optionally animated) [`BMesh`] as a standard glTF 2.0 `.glb`
/// containing `JOINTS_0`, `WEIGHTS_0`, `skins` (`inverseBindMatrices`), joint hierarchy
/// `nodes`, and optional `animations`.
///
/// # Errors
/// Returns an error if geometry, skeleton, or skin weights are empty or mismatched.
#[allow(
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::format_push_string
)]
pub fn encode_skinned_glb(
    mesh: &BMesh,
    material: GlbMaterial,
    skeleton: &Skeleton,
    weights: &SkinWeights,
    animations: &[GlbAnimation],
) -> Result<Vec<u8>, String> {
    let tris = mesh.to_triangles();
    if tris.positions.is_empty() || tris.indices.is_empty() {
        return Err("cannot export empty mesh to skinned GLB".into());
    }
    if skeleton.bones.is_empty() {
        return Err("cannot export skinned GLB with empty skeleton".into());
    }
    if weights.influences.len() != tris.positions.len() {
        return Err(format!(
            "skin weights ({}) must match vertex count ({})",
            weights.influences.len(),
            tris.positions.len()
        ));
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

    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views: Vec<String> = Vec::new();
    let mut accessors: Vec<String> = Vec::new();

    let push_view =
        |bin: &mut Vec<u8>, views: &mut Vec<String>, bytes: &[u8], target: Option<u32>| -> usize {
            while bin.len() & 3 != 0 {
                bin.push(0);
            }
            let offset = bin.len();
            bin.extend_from_slice(bytes);
            let idx = views.len();
            if let Some(t) = target {
                views.push(format!(
                    "{{\"buffer\":0,\"byteOffset\":{offset},\"byteLength\":{},\"target\":{t}}}",
                    bytes.len()
                ));
            } else {
                views.push(format!(
                    "{{\"buffer\":0,\"byteOffset\":{offset},\"byteLength\":{}}}",
                    bytes.len()
                ));
            }
            idx
        };

    // 0: POSITION
    let mut buf = Vec::with_capacity(tris.positions.len() * 12);
    for p in &tris.positions {
        for v in p {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    let pos_bv = push_view(&mut bin, &mut buffer_views, &buf, Some(34962));
    accessors.push(format!(
        "{{\"bufferView\":{pos_bv},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\",\
\"min\":[{:.6},{:.6},{:.6}],\"max\":[{:.6},{:.6},{:.6}]}}",
        tris.positions.len(),
        min_p[0],
        min_p[1],
        min_p[2],
        max_p[0],
        max_p[1],
        max_p[2]
    ));

    // 1: NORMAL
    buf.clear();
    for n in &tris.normals {
        for v in n {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    let norm_bv = push_view(&mut bin, &mut buffer_views, &buf, Some(34962));
    accessors.push(format!(
        "{{\"bufferView\":{norm_bv},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}}",
        tris.normals.len()
    ));

    // 2: TEXCOORD_0
    buf.clear();
    for uv in &tris.uvs {
        for v in uv {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    let uv_bv = push_view(&mut bin, &mut buffer_views, &buf, Some(34962));
    accessors.push(format!(
        "{{\"bufferView\":{uv_bv},\"componentType\":5126,\"count\":{},\"type\":\"VEC2\"}}",
        tris.uvs.len()
    ));

    // 3: JOINTS_0 (u16x4)
    buf.clear();
    for inf in &weights.influences {
        for j in inf.joints {
            buf.extend_from_slice(&j.to_le_bytes());
        }
    }
    let joints_bv = push_view(&mut bin, &mut buffer_views, &buf, Some(34962));
    accessors.push(format!(
        "{{\"bufferView\":{joints_bv},\"componentType\":5123,\"count\":{},\"type\":\"VEC4\"}}",
        weights.influences.len()
    ));

    // 4: WEIGHTS_0 (f32x4)
    buf.clear();
    for inf in &weights.influences {
        for w in inf.weights {
            buf.extend_from_slice(&w.to_le_bytes());
        }
    }
    let weights_bv = push_view(&mut bin, &mut buffer_views, &buf, Some(34962));
    accessors.push(format!(
        "{{\"bufferView\":{weights_bv},\"componentType\":5126,\"count\":{},\"type\":\"VEC4\"}}",
        weights.influences.len()
    ));

    // 5: indices (u32)
    buf.clear();
    for &i in &tris.indices {
        buf.extend_from_slice(&i.to_le_bytes());
    }
    let idx_bv = push_view(&mut bin, &mut buffer_views, &buf, Some(34963));
    accessors.push(format!(
        "{{\"bufferView\":{idx_bv},\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"}}",
        tris.indices.len()
    ));

    // 6: inverseBindMatrices (MAT4 per bone, column-major)
    let inv_binds = skeleton.inverse_bind_matrices();
    buf.clear();
    for m in &inv_binds {
        for f in m.to_cols_array() {
            buf.extend_from_slice(&f.to_le_bytes());
        }
    }
    let ibm_bv = push_view(&mut bin, &mut buffer_views, &buf, None);
    let ibm_acc = accessors.len();
    accessors.push(format!(
        "{{\"bufferView\":{ibm_bv},\"componentType\":5126,\"count\":{},\"type\":\"MAT4\"}}",
        inv_binds.len()
    ));

    // Nodes: 0 = skinned mesh node, 1..=N = bone joint nodes.
    let locals = skeleton.rest_local_transforms();
    let mut children_by_bone: Vec<Vec<usize>> = vec![Vec::new(); skeleton.bones.len()];
    let mut root_joints: Vec<usize> = Vec::new();
    for (bi, bone) in skeleton.bones.iter().enumerate() {
        let node_id = bi + 1;
        if let Some(p) = bone.parent {
            children_by_bone[p].push(node_id);
        } else {
            root_joints.push(node_id);
        }
    }

    let mut nodes: Vec<String> = Vec::with_capacity(skeleton.bones.len() + 1);
    nodes.push("{\"name\":\"Mesh\",\"mesh\":0,\"skin\":0}".into());
    for (bi, bone) in skeleton.bones.iter().enumerate() {
        let (t, r) = locals[bi];
        let mut node = format!(
            "{{\"name\":{},\"translation\":[{:.6},{:.6},{:.6}],\"rotation\":[{:.6},{:.6},{:.6},{:.6}]",
            json_escape(&bone.name),
            t.x,
            t.y,
            t.z,
            r.x,
            r.y,
            r.z,
            r.w
        );
        if !children_by_bone[bi].is_empty() {
            let kids: Vec<String> = children_by_bone[bi]
                .iter()
                .map(ToString::to_string)
                .collect();
            node.push_str(&format!(",\"children\":[{}]", kids.join(",")));
        }
        node.push('}');
        nodes.push(node);
    }

    let mut scene_nodes = vec!["0".to_string()];
    for rj in &root_joints {
        scene_nodes.push(rj.to_string());
    }
    let joint_node_ids: Vec<String> = (1..=skeleton.bones.len()).map(|i| i.to_string()).collect();

    // Animations
    let mut anim_json_list: Vec<String> = Vec::new();
    for anim in animations {
        let mut samplers: Vec<String> = Vec::new();
        let mut channels: Vec<String> = Vec::new();
        for ch in &anim.channels {
            if ch.times.is_empty() || ch.joint_index >= skeleton.bones.len() {
                continue;
            }
            let min_t = ch.times.iter().copied().fold(f32::INFINITY, f32::min);
            let max_t = ch.times.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            buf.clear();
            for &t in &ch.times {
                buf.extend_from_slice(&t.to_le_bytes());
            }
            let t_bv = push_view(&mut bin, &mut buffer_views, &buf, None);
            let t_acc = accessors.len();
            accessors.push(format!(
                "{{\"bufferView\":{t_bv},\"componentType\":5126,\"count\":{},\"type\":\"SCALAR\",\
\"min\":[{min_t:.6}],\"max\":[{max_t:.6}]}}",
                ch.times.len()
            ));

            let target_node = ch.joint_index + 1;
            if let Some(translations) = &ch.translations {
                if translations.len() == ch.times.len() {
                    buf.clear();
                    for v in translations {
                        for f in v {
                            buf.extend_from_slice(&f.to_le_bytes());
                        }
                    }
                    let bv = push_view(&mut bin, &mut buffer_views, &buf, None);
                    let out_acc = accessors.len();
                    accessors.push(format!(
                        "{{\"bufferView\":{bv},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}}",
                        translations.len()
                    ));
                    let s_idx = samplers.len();
                    samplers.push(format!(
                        "{{\"input\":{t_acc},\"interpolation\":\"LINEAR\",\"output\":{out_acc}}}"
                    ));
                    channels.push(format!(
                        "{{\"sampler\":{s_idx},\"target\":{{\"node\":{target_node},\"path\":\"translation\"}}}}"
                    ));
                }
            }
            if let Some(rotations) = &ch.rotations {
                if rotations.len() == ch.times.len() {
                    buf.clear();
                    for q in rotations {
                        for f in q {
                            buf.extend_from_slice(&f.to_le_bytes());
                        }
                    }
                    let bv = push_view(&mut bin, &mut buffer_views, &buf, None);
                    let out_acc = accessors.len();
                    accessors.push(format!(
                        "{{\"bufferView\":{bv},\"componentType\":5126,\"count\":{},\"type\":\"VEC4\"}}",
                        rotations.len()
                    ));
                    let s_idx = samplers.len();
                    samplers.push(format!(
                        "{{\"input\":{t_acc},\"interpolation\":\"LINEAR\",\"output\":{out_acc}}}"
                    ));
                    channels.push(format!(
                        "{{\"sampler\":{s_idx},\"target\":{{\"node\":{target_node},\"path\":\"rotation\"}}}}"
                    ));
                }
            }
        }
        if !channels.is_empty() {
            anim_json_list.push(format!(
                "{{\"name\":{},\"samplers\":[{}],\"channels\":[{}]}}",
                json_escape(&anim.name),
                samplers.join(","),
                channels.join(",")
            ));
        }
    }

    let bin_unpadded_len = bin.len();
    while bin.len() & 3 != 0 {
        bin.push(0);
    }

    let [r, g, b, a] = material.base_color.map(|c| c.clamp(0.0, 1.0));
    let rough = material.roughness.clamp(0.04, 1.0);
    let metal = material.metallic.clamp(0.0, 1.0);

    let anim_section = if anim_json_list.is_empty() {
        String::new()
    } else {
        format!(",\"animations\":[{}]", anim_json_list.join(","))
    };

    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\",\"generator\":\"ferrix_bmesh\"}},\
\"scene\":0,\"scenes\":[{{\"nodes\":[{}]}}],\
\"nodes\":[{}],\
\"skins\":[{{\"inverseBindMatrices\":{ibm_acc},\"joints\":[{}]}}],\
\"materials\":[{{\"pbrMetallicRoughness\":{{\"baseColorFactor\":[{r:.6},{g:.6},{b:.6},{a:.6}],\
\"metallicFactor\":{metal:.6},\"roughnessFactor\":{rough:.6}}}}}],\
\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2,\"JOINTS_0\":3,\"WEIGHTS_0\":4}},\
\"indices\":5,\"material\":0}}]}}],\
\"buffers\":[{{\"byteLength\":{bin_unpadded_len}}}],\
\"bufferViews\":[{}],\
\"accessors\":[{}]{anim_section}}}",
        scene_nodes.join(","),
        nodes.join(","),
        joint_node_ids.join(","),
        buffer_views.join(","),
        accessors.join(","),
    );

    let mut json_bytes = json.into_bytes();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&GLB_VERSION.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    out.extend_from_slice(&bin);
    Ok(out)
}

/// Write a skinned (and optionally animated) `.glb` file to disk.
///
/// # Errors
/// Returns mesh/rig validation or filesystem I/O errors.
pub fn write_skinned_glb(
    mesh: &BMesh,
    material: GlbMaterial,
    skeleton: &Skeleton,
    weights: &SkinWeights,
    animations: &[GlbAnimation],
    path: &Path,
) -> Result<(), String> {
    let bytes = encode_skinned_glb(mesh, material, skeleton, weights, animations)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e: io::Error| e.to_string())?;
        }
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

    #[test]
    fn skinned_animated_glb_has_valid_skin_and_animation_json() {
        let mut mesh = BMesh::cylinder(0.25, 2.0, 10);
        crate::uv::unwrap_conformal(&mut mesh, 45.0);
        let mut skel = Skeleton::default();
        let b0 = skel
            .add_bone(crate::rig::Bone {
                name: "Root".into(),
                parent: None,
                head: [0.0, -1.0, 0.0],
                tail: [0.0, 0.0, 0.0],
                roll_deg: 0.0,
            })
            .unwrap();
        skel.add_bone(crate::rig::Bone {
            name: "Tip".into(),
            parent: Some(b0),
            head: [0.0, 0.0, 0.0],
            tail: [0.0, 1.0, 0.0],
            roll_deg: 0.0,
        })
        .unwrap();
        let weights = crate::rig::auto_weight_heat_diffusion(&mesh, &skel, 12).unwrap();
        let anim = GlbAnimation {
            name: "Wave".into(),
            channels: vec![GlbAnimationChannel {
                joint_index: 1,
                times: vec![0.0, 1.0],
                translations: None,
                rotations: Some(vec![
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 0.0, 0.382_683_4, 0.923_879_5],
                ]),
            }],
        };
        let bytes =
            encode_skinned_glb(&mesh, GlbMaterial::default(), &skel, &weights, &[anim]).unwrap();
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json_str = std::str::from_utf8(&bytes[20..20 + json_len]).unwrap();
        assert!(json_str.contains("\"JOINTS_0\":3"));
        assert!(json_str.contains("\"WEIGHTS_0\":4"));
        assert!(json_str.contains("\"skins\":[{\"inverseBindMatrices\":6"));
        assert!(json_str.contains("\"animations\":[{\"name\":\"Wave\""));
    }
}
