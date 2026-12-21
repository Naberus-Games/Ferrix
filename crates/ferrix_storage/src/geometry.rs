//! Cluster-local 16-bit quantized positions, 8-bit octahedral normals/tangents,
//! and byte-grouped Zstandard compression for sub-10 GB geometry streams.
use crate::lock::StorageError;
use glam::Vec3;

const MAGIC: [u8; 4] = *b"FXGM";
const FORMAT_VERSION: u8 = 1;
const ZSTD_LEVEL: i32 = 9;

/// Compressed vertex cluster payload ready for storage or streaming.
#[derive(Debug, Clone, PartialEq)]
pub struct PackedCluster {
    pub vertex_count: u32,
    pub min: [f32; 3],
    pub extent: [f32; 3],
    pub has_tangents: bool,
    /// Zstandard-compressed byte-grouped vertex attributes.
    pub compressed: Vec<u8>,
}

/// Decoded vertex cluster attributes.
#[derive(Debug, Clone, PartialEq)]
pub struct UnpackedCluster {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub tangents: Option<Vec<Vec3>>,
}

/// Encode a unit 3D normal/tangent into 2 signed 8-bit octahedral coordinates (`[-127, 127]`).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn encode_octahedral_normal(n: Vec3) -> [i8; 2] {
    let n = n.normalize_or(Vec3::Y);
    let denom = n.x.abs() + n.y.abs() + n.z.abs();
    let (mut ox, mut oy) = if denom > 0.0 {
        (n.x / denom, n.y / denom)
    } else {
        (0.0, 0.0)
    };
    if n.z < 0.0 {
        let folded_x = (1.0 - oy.abs()) * if ox >= 0.0 { 1.0 } else { -1.0 };
        let folded_y = (1.0 - ox.abs()) * if oy >= 0.0 { 1.0 } else { -1.0 };
        ox = folded_x;
        oy = folded_y;
    }
    let q = |v: f32| (v.clamp(-1.0, 1.0) * 127.0).round() as i8;
    [q(ox), q(oy)]
}

/// Decode 2 signed 8-bit octahedral coordinates back to a unit 3D vector.
#[must_use]
pub fn decode_octahedral_normal(oct: [i8; 2]) -> Vec3 {
    let ox = (f32::from(oct[0]) / 127.0).clamp(-1.0, 1.0);
    let oy = (f32::from(oct[1]) / 127.0).clamp(-1.0, 1.0);
    let z = 1.0 - ox.abs() - oy.abs();
    let (x, y) = if z < 0.0 {
        (
            (1.0 - oy.abs()) * if ox >= 0.0 { 1.0 } else { -1.0 },
            (1.0 - ox.abs()) * if oy >= 0.0 { 1.0 } else { -1.0 },
        )
    } else {
        (ox, oy)
    };
    Vec3::new(x, y, z).normalize_or(Vec3::Y)
}

/// Pack a vertex cluster using 16-bit cluster-local positions, 8-bit octahedral normals
/// (and optional tangents), byte-grouped lane transposition, and Zstandard compression.
///
/// # Errors
/// Returns [`StorageError`] if counts mismatch, inputs are non-finite, or compression fails.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn pack_cluster(
    positions: &[Vec3],
    normals: &[Vec3],
    tangents: Option<&[Vec3]>,
) -> Result<PackedCluster, StorageError> {
    if positions.len() != normals.len() {
        return Err(StorageError::InvalidStream(
            "positions and normals length mismatch".into(),
        ));
    }
    if let Some(t) = tangents {
        if t.len() != positions.len() {
            return Err(StorageError::InvalidStream(
                "positions and tangents length mismatch".into(),
            ));
        }
    }
    let count = u32::try_from(positions.len())
        .map_err(|_| StorageError::InvalidStream("cluster exceeds u32 vertex count".into()))?;
    if positions.is_empty() {
        return Ok(PackedCluster {
            vertex_count: 0,
            min: [0.0; 3],
            extent: [0.0; 3],
            has_tangents: tangents.is_some(),
            compressed: Vec::new(),
        });
    }

    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for &p in positions {
        if !p.is_finite() {
            return Err(StorageError::InvalidStream(
                "non-finite vertex position".into(),
            ));
        }
        min = min.min(p);
        max = max.max(p);
    }
    let extent = max - min;
    let inv = Vec3::new(
        if extent.x > 0.0 {
            65535.0 / extent.x
        } else {
            0.0
        },
        if extent.y > 0.0 {
            65535.0 / extent.y
        } else {
            0.0
        },
        if extent.z > 0.0 {
            65535.0 / extent.z
        } else {
            0.0
        },
    );

    // Byte-grouped SoA layout: [x_lo..., x_hi..., y_lo..., y_hi..., z_lo..., z_hi..., nx..., ny..., (tx..., ty...)]
    let n = positions.len();
    let lanes = if tangents.is_some() { 10 } else { 8 };
    let mut grouped = vec![0u8; n * lanes];

    for (i, (&p, &norm)) in positions.iter().zip(normals).enumerate() {
        let qx = ((p.x - min.x) * inv.x).clamp(0.0, 65535.0).round() as u16;
        let qy = ((p.y - min.y) * inv.y).clamp(0.0, 65535.0).round() as u16;
        let qz = ((p.z - min.z) * inv.z).clamp(0.0, 65535.0).round() as u16;
        let bx = qx.to_le_bytes();
        let by = qy.to_le_bytes();
        let bz = qz.to_le_bytes();
        grouped[i] = bx[0];
        grouped[n + i] = bx[1];
        grouped[2 * n + i] = by[0];
        grouped[3 * n + i] = by[1];
        grouped[4 * n + i] = bz[0];
        grouped[5 * n + i] = bz[1];

        let [nx, ny] = encode_octahedral_normal(norm);
        grouped[6 * n + i] = nx.to_le_bytes()[0];
        grouped[7 * n + i] = ny.to_le_bytes()[0];
    }
    if let Some(tans) = tangents {
        for (i, &t) in tans.iter().enumerate() {
            let [tx, ty] = encode_octahedral_normal(t);
            grouped[8 * n + i] = tx.to_le_bytes()[0];
            grouped[9 * n + i] = ty.to_le_bytes()[0];
        }
    }

    let compressed = zstd::bulk::compress(&grouped, ZSTD_LEVEL)?;
    Ok(PackedCluster {
        vertex_count: count,
        min: min.to_array(),
        extent: extent.to_array(),
        has_tangents: tangents.is_some(),
        compressed,
    })
}

/// Unpack a [`PackedCluster`] back into floating-point positions, unit normals, and optional tangents.
///
/// # Errors
/// Returns [`StorageError`] if decompression fails or the stream size is invalid.
pub fn unpack_cluster(packed: &PackedCluster) -> Result<UnpackedCluster, StorageError> {
    let n = packed.vertex_count as usize;
    if n == 0 {
        return Ok(UnpackedCluster {
            positions: Vec::new(),
            normals: Vec::new(),
            tangents: packed.has_tangents.then(Vec::new),
        });
    }
    let lanes = if packed.has_tangents { 10 } else { 8 };
    let expected = n
        .checked_mul(lanes)
        .ok_or_else(|| StorageError::InvalidStream("vertex byte count overflow".into()))?;
    let grouped = zstd::bulk::decompress(&packed.compressed, expected)?;
    if grouped.len() != expected {
        return Err(StorageError::InvalidStream(format!(
            "expected {expected} unpacked bytes, got {}",
            grouped.len()
        )));
    }

    let min = Vec3::from_array(packed.min);
    let scale = Vec3::from_array(packed.extent) / 65535.0;
    let mut positions = Vec::with_capacity(n);
    let mut normals = Vec::with_capacity(n);
    let mut tangents = packed.has_tangents.then(|| Vec::with_capacity(n));

    for i in 0..n {
        let qx = u16::from_le_bytes([grouped[i], grouped[n + i]]);
        let qy = u16::from_le_bytes([grouped[2 * n + i], grouped[3 * n + i]]);
        let qz = u16::from_le_bytes([grouped[4 * n + i], grouped[5 * n + i]]);
        positions.push(min + Vec3::new(f32::from(qx), f32::from(qy), f32::from(qz)) * scale);

        let nx = i8::from_le_bytes([grouped[6 * n + i]]);
        let ny = i8::from_le_bytes([grouped[7 * n + i]]);
        normals.push(decode_octahedral_normal([nx, ny]));

        if let Some(tans) = &mut tangents {
            let tx = i8::from_le_bytes([grouped[8 * n + i]]);
            let ty = i8::from_le_bytes([grouped[9 * n + i]]);
            tans.push(decode_octahedral_normal([tx, ty]));
        }
    }

    Ok(UnpackedCluster {
        positions,
        normals,
        tangents,
    })
}

impl PackedCluster {
    /// Serialize the full cluster (header + Zstd payload) to a portable little-endian byte stream.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(34 + self.compressed.len());
        out.extend_from_slice(&MAGIC);
        out.push(FORMAT_VERSION);
        out.push(u8::from(self.has_tangents));
        out.extend_from_slice(&self.vertex_count.to_le_bytes());
        for f in self.min.into_iter().chain(self.extent) {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out.extend_from_slice(&self.compressed);
        out
    }

    /// Parse a portable little-endian byte stream produced by [`Self::to_bytes`].
    /// # Errors
    /// Returns [`StorageError`] if the header is truncated or malformed.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, StorageError> {
        if bytes.len() < 34 || bytes[..4] != MAGIC || bytes[4] != FORMAT_VERSION {
            return Err(StorageError::InvalidStream(
                "invalid packed geometry header".into(),
            ));
        }
        let has_tangents = match bytes[5] {
            0 => false,
            1 => true,
            _ => return Err(StorageError::InvalidStream("invalid tangent flag".into())),
        };
        let vertex_count = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        let f = |off: usize| {
            f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        };
        let min = [f(10), f(14), f(18)];
        let extent = [f(22), f(26), f(30)];
        Ok(Self {
            vertex_count,
            min,
            extent,
            has_tangents,
            compressed: bytes[34..].to_vec(),
        })
    }
}
