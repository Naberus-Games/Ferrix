//! Human-readable ASCII Universal Scene Description (`.usda`) round-trip interchange.

use crate::BMesh;
use std::fmt::Write as _;

#[derive(Debug, thiserror::Error)]
pub enum UsdaError {
    #[error("invalid USDA header (expected `#usda 1.0`)")]
    InvalidHeader,
    #[error("missing required USDA mesh attribute: {0}")]
    MissingAttribute(&'static str),
    #[error("malformed USDA numeric literal: {0}")]
    ParseValue(String),
}

/// Export a [`BMesh`] to human-readable ASCII Universal Scene Description (`.usda`).
#[must_use]
pub fn export_usda(mesh: &BMesh, prim_name: &str) -> String {
    let mut out = String::new();
    let safe_name: String = prim_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_name = if safe_name.is_empty() {
        "Mesh".to_owned()
    } else {
        safe_name
    };

    let _ = writeln!(out, "#usda 1.0");
    let _ = writeln!(out, "(");
    let _ = writeln!(out, "    upAxis = \"Y\"");
    let _ = writeln!(out, "    metersPerUnit = 1.0");
    let _ = writeln!(out, ")\n");
    let _ = writeln!(out, "def Mesh \"{safe_name}\"");
    let _ = writeln!(out, "{{");

    // faceVertexCounts
    let counts: Vec<String> = mesh
        .faces
        .iter()
        .map(|f| f.vertices.len().to_string())
        .collect();
    let _ = writeln!(out, "    int[] faceVertexCounts = [{}]", counts.join(", "));

    // faceVertexIndices
    let indices: Vec<String> = mesh
        .faces
        .iter()
        .flat_map(|f| f.vertices.iter().map(usize::to_string))
        .collect();
    let _ = writeln!(
        out,
        "    int[] faceVertexIndices = [{}]",
        indices.join(", ")
    );

    // points
    let points: Vec<String> = mesh
        .vertices
        .iter()
        .map(|v| {
            format!(
                "({:.6}, {:.6}, {:.6})",
                v.position[0], v.position[1], v.position[2]
            )
        })
        .collect();
    let _ = writeln!(out, "    point3f[] points = [{}]", points.join(", "));

    // primvars:st (UVs)
    let uvs: Vec<String> = mesh
        .vertices
        .iter()
        .map(|v| format!("({:.6}, {:.6})", v.uv[0], v.uv[1]))
        .collect();
    let _ = writeln!(out, "    texCoord2f[] primvars:st = [{}]", uvs.join(", "));

    let _ = writeln!(out, "}}");
    out
}

fn extract_bracket_array<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let open = rest.find('[')?;
    let after_open = &rest[open + 1..];
    let close = after_open.find(']')?;
    Some(after_open[..close].trim())
}

fn parse_usize_list(raw: &str) -> Result<Vec<usize>, UsdaError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    raw.split(',')
        .map(|tok| {
            let t = tok.trim();
            t.parse::<usize>()
                .map_err(|_| UsdaError::ParseValue(t.to_owned()))
        })
        .collect()
}

fn parse_tuple3_list(raw: &str) -> Result<Vec<[f32; 3]>, UsdaError> {
    let mut out = Vec::new();
    let mut cursor = raw;
    while let Some(open) = cursor.find('(') {
        let rest = &cursor[open + 1..];
        let close = rest
            .find(')')
            .ok_or_else(|| UsdaError::ParseValue(rest.to_owned()))?;
        let parts: Vec<&str> = rest[..close].split(',').map(str::trim).collect();
        if parts.len() != 3 {
            return Err(UsdaError::ParseValue(rest[..close].to_owned()));
        }
        let x = parts[0]
            .parse::<f32>()
            .map_err(|_| UsdaError::ParseValue(parts[0].to_owned()))?;
        let y = parts[1]
            .parse::<f32>()
            .map_err(|_| UsdaError::ParseValue(parts[1].to_owned()))?;
        let z = parts[2]
            .parse::<f32>()
            .map_err(|_| UsdaError::ParseValue(parts[2].to_owned()))?;
        out.push([x, y, z]);
        cursor = &rest[close + 1..];
    }
    Ok(out)
}

fn parse_tuple2_list(raw: &str) -> Result<Vec<[f32; 2]>, UsdaError> {
    let mut out = Vec::new();
    let mut cursor = raw;
    while let Some(open) = cursor.find('(') {
        let rest = &cursor[open + 1..];
        let close = rest
            .find(')')
            .ok_or_else(|| UsdaError::ParseValue(rest.to_owned()))?;
        let parts: Vec<&str> = rest[..close].split(',').map(str::trim).collect();
        if parts.len() != 2 {
            return Err(UsdaError::ParseValue(rest[..close].to_owned()));
        }
        let u = parts[0]
            .parse::<f32>()
            .map_err(|_| UsdaError::ParseValue(parts[0].to_owned()))?;
        let v = parts[1]
            .parse::<f32>()
            .map_err(|_| UsdaError::ParseValue(parts[1].to_owned()))?;
        out.push([u, v]);
        cursor = &rest[close + 1..];
    }
    Ok(out)
}

/// Import a [`BMesh`] from human-readable ASCII `.usda` text.
///
/// # Errors
/// Returns [`UsdaError`] if the header, counts, indices, or point coordinates are malformed.
pub fn import_usda(text: &str) -> Result<BMesh, UsdaError> {
    if !text.trim_start().starts_with("#usda 1.0") {
        return Err(UsdaError::InvalidHeader);
    }
    let counts_raw = extract_bracket_array(text, "faceVertexCounts")
        .ok_or(UsdaError::MissingAttribute("faceVertexCounts"))?;
    let indices_raw = extract_bracket_array(text, "faceVertexIndices")
        .ok_or(UsdaError::MissingAttribute("faceVertexIndices"))?;
    let points_raw =
        extract_bracket_array(text, "points").ok_or(UsdaError::MissingAttribute("points"))?;

    let counts = parse_usize_list(counts_raw)?;
    let indices = parse_usize_list(indices_raw)?;
    let positions = parse_tuple3_list(points_raw)?;

    let mut polygons = Vec::with_capacity(counts.len());
    let mut cursor = 0usize;
    for count in counts {
        if cursor + count > indices.len() {
            return Err(UsdaError::ParseValue("faceVertexIndices truncated".into()));
        }
        let face = indices[cursor..cursor + count].to_vec();
        if face.iter().any(|&vi| vi >= positions.len()) {
            return Err(UsdaError::ParseValue("vertex index out of range".into()));
        }
        polygons.push(face);
        cursor += count;
    }

    let mut mesh = BMesh::from_polygons(&positions, &polygons);
    if let Some(uv_raw) = extract_bracket_array(text, "primvars:st") {
        let uvs = parse_tuple2_list(uv_raw)?;
        for (v, uv) in mesh.vertices.iter_mut().zip(uvs) {
            v.uv = uv;
        }
    }
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uv::unwrap_conformal;

    #[test]
    fn usda_roundtrip_preserves_geometry_and_uvs() {
        let mut cube = BMesh::cube(2.0);
        unwrap_conformal(&mut cube, 45.0);
        let usda = export_usda(&cube, "HeroCube");
        assert!(usda.starts_with("#usda 1.0"));
        let imported = import_usda(&usda).unwrap();
        assert_eq!(imported.vertices.len(), cube.vertices.len());
        assert_eq!(imported.faces.len(), cube.faces.len());
        for (a, b) in cube.vertices.iter().zip(&imported.vertices) {
            for i in 0..3 {
                assert!((a.position[i] - b.position[i]).abs() < 1e-4);
            }
            for i in 0..2 {
                assert!((a.uv[i] - b.uv[i]).abs() < 1e-4);
            }
        }
    }
}
