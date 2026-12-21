//! Smallest-Three 32-bit quaternion compression and tolerance-based keyframe reduction
//! for skeletal animation tracks.
use crate::lock::StorageError;
use glam::{Quat, Vec3};

const INV_SQRT2: f32 = std::f32::consts::FRAC_1_SQRT_2;
const SCALE_10BIT: f32 = 511.0 / INV_SQRT2;
const ZSTD_LEVEL: i32 = 9;

/// Single translation or scale keyframe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3Keyframe {
    pub time: f32,
    pub value: Vec3,
}

/// Single rotation keyframe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuatKeyframe {
    pub time: f32,
    pub value: Quat,
}

/// Compressed skeletal animation clip storing reduced translation and Smallest-Three
/// rotation tracks packed with Zstandard.
#[derive(Debug, Clone, PartialEq)]
pub struct PackedAnimClip {
    pub translation_count: u32,
    pub rotation_count: u32,
    pub compressed: Vec<u8>,
}

/// Encode a unit quaternion using the Smallest-Three 32-bit format:
/// 2-bit index of the largest-magnitude component + three 10-bit signed components.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn encode_smallest_three(q: Quat) -> u32 {
    let q = q.normalize();
    let arr = [q.x, q.y, q.z, q.w];
    let mut largest = 0usize;
    let mut max_abs = arr[0].abs();
    for (i, &v) in arr.iter().enumerate().skip(1) {
        if v.abs() > max_abs {
            max_abs = v.abs();
            largest = i;
        }
    }
    let sign = if arr[largest] < 0.0 { -1.0 } else { 1.0 };
    let mut packed = (largest as u32) << 30;
    let mut shift = 20u32;
    for (i, &v) in arr.iter().enumerate() {
        if i == largest {
            continue;
        }
        let s = (v * sign).clamp(-INV_SQRT2, INV_SQRT2);
        let q10 = ((s * SCALE_10BIT).round() as i32).clamp(-511, 511);
        let u10 = (q10 + 511) as u32;
        packed |= (u10 & 0x3ff) << shift;
        shift = shift.saturating_sub(10);
    }
    packed
}

/// Decode a Smallest-Three 32-bit packed quaternion back to a unit [`Quat`].
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn decode_smallest_three(packed: u32) -> Quat {
    let largest = ((packed >> 30) & 0x3) as usize;
    let mut c = [0.0f32; 4];
    let mut sum_sq = 0.0f32;
    let mut shift = 20u32;
    for (i, slot) in c.iter_mut().enumerate() {
        if i == largest {
            continue;
        }
        #[allow(clippy::cast_possible_truncation)]
        let u10 = ((packed >> shift) & 0x3ff) as u16;
        let val = (f32::from(u10) - 511.0) / SCALE_10BIT;
        *slot = val;
        sum_sq += val * val;
        shift = shift.saturating_sub(10);
    }
    c[largest] = (1.0 - sum_sq).max(0.0).sqrt();
    Quat::from_xyzw(c[0], c[1], c[2], c[3]).normalize()
}

/// Reduce a sorted [`Vec3Keyframe`] track using recursive chordal error simplification
/// so every omitted sample deviates by at most `tolerance` units from linear interpolation.
#[must_use]
pub fn reduce_vec3_track(keys: &[Vec3Keyframe], tolerance: f32) -> Vec<Vec3Keyframe> {
    if keys.len() <= 2 || tolerance <= 0.0 {
        return keys.to_vec();
    }
    let mut keep = vec![false; keys.len()];
    keep[0] = true;
    keep[keys.len() - 1] = true;
    rdp_vec3(keys, 0, keys.len() - 1, tolerance, &mut keep);
    keys.iter()
        .zip(keep)
        .filter_map(|(&k, yes)| yes.then_some(k))
        .collect()
}

fn rdp_vec3(keys: &[Vec3Keyframe], start: usize, end: usize, tol: f32, keep: &mut [bool]) {
    if end <= start + 1 {
        return;
    }
    let a = keys[start];
    let b = keys[end];
    let dt = (b.time - a.time).max(f32::EPSILON);
    let mut worst_idx = start;
    let mut worst_err = 0.0f32;
    for (i, &k) in keys.iter().enumerate().take(end).skip(start + 1) {
        let t = ((k.time - a.time) / dt).clamp(0.0, 1.0);
        let interp = a.value.lerp(b.value, t);
        let err = interp.distance(k.value);
        if err > worst_err {
            worst_err = err;
            worst_idx = i;
        }
    }
    if worst_err > tol {
        keep[worst_idx] = true;
        rdp_vec3(keys, start, worst_idx, tol, keep);
        rdp_vec3(keys, worst_idx, end, tol, keep);
    }
}

/// Reduce a sorted [`QuatKeyframe`] track so every omitted sample deviates by at most
/// `angle_tolerance_rad` radians from spherical linear interpolation (`slerp`).
#[must_use]
pub fn reduce_quat_track(keys: &[QuatKeyframe], angle_tolerance_rad: f32) -> Vec<QuatKeyframe> {
    if keys.len() <= 2 || angle_tolerance_rad <= 0.0 {
        return keys.to_vec();
    }
    let mut keep = vec![false; keys.len()];
    keep[0] = true;
    keep[keys.len() - 1] = true;
    rdp_quat(keys, 0, keys.len() - 1, angle_tolerance_rad, &mut keep);
    keys.iter()
        .zip(keep)
        .filter_map(|(&k, yes)| yes.then_some(k))
        .collect()
}

fn rdp_quat(keys: &[QuatKeyframe], start: usize, end: usize, tol: f32, keep: &mut [bool]) {
    if end <= start + 1 {
        return;
    }
    let a = keys[start];
    let b = keys[end];
    let dt = (b.time - a.time).max(f32::EPSILON);
    let mut worst_idx = start;
    let mut worst_err = 0.0f32;
    for (i, &k) in keys.iter().enumerate().take(end).skip(start + 1) {
        let t = ((k.time - a.time) / dt).clamp(0.0, 1.0);
        let interp = a.value.normalize().slerp(b.value.normalize(), t);
        let err = interp.angle_between(k.value.normalize());
        if err > worst_err {
            worst_err = err;
            worst_idx = i;
        }
    }
    if worst_err > tol {
        keep[worst_idx] = true;
        rdp_quat(keys, start, worst_idx, tol, keep);
        rdp_quat(keys, worst_idx, end, tol, keep);
    }
}

/// Reduce and Zstandard-compress a pair of translation and rotation tracks.
///
/// # Errors
/// Returns [`StorageError`] if track lengths overflow `u32` or compression fails.
pub fn pack_clip(
    translations: &[Vec3Keyframe],
    rotations: &[QuatKeyframe],
    pos_tolerance: f32,
    angle_tolerance_rad: f32,
) -> Result<PackedAnimClip, StorageError> {
    let t_keys = reduce_vec3_track(translations, pos_tolerance);
    let r_keys = reduce_quat_track(rotations, angle_tolerance_rad);
    let t_count = u32::try_from(t_keys.len())
        .map_err(|_| StorageError::InvalidStream("translation track exceeds u32".into()))?;
    let r_count = u32::try_from(r_keys.len())
        .map_err(|_| StorageError::InvalidStream("rotation track exceeds u32".into()))?;

    let mut raw = Vec::with_capacity(t_keys.len() * 16 + r_keys.len() * 8);
    for k in &t_keys {
        raw.extend_from_slice(&k.time.to_le_bytes());
        raw.extend_from_slice(&k.value.x.to_le_bytes());
        raw.extend_from_slice(&k.value.y.to_le_bytes());
        raw.extend_from_slice(&k.value.z.to_le_bytes());
    }
    for k in &r_keys {
        raw.extend_from_slice(&k.time.to_le_bytes());
        raw.extend_from_slice(&encode_smallest_three(k.value).to_le_bytes());
    }

    let compressed = zstd::bulk::compress(&raw, ZSTD_LEVEL)?;
    Ok(PackedAnimClip {
        translation_count: t_count,
        rotation_count: r_count,
        compressed,
    })
}

/// Decompress a [`PackedAnimClip`] back into translation and rotation keyframes.
///
/// # Errors
/// Returns [`StorageError`] if decompression fails or byte length mismatches header counts.
pub fn unpack_clip(
    clip: &PackedAnimClip,
) -> Result<(Vec<Vec3Keyframe>, Vec<QuatKeyframe>), StorageError> {
    let t_len = clip.translation_count as usize;
    let r_len = clip.rotation_count as usize;
    let expected = t_len
        .checked_mul(16)
        .and_then(|a| r_len.checked_mul(8).and_then(|b| a.checked_add(b)))
        .ok_or_else(|| StorageError::InvalidStream("animation byte size overflow".into()))?;
    let raw = zstd::bulk::decompress(&clip.compressed, expected)?;
    if raw.len() != expected {
        return Err(StorageError::InvalidStream(format!(
            "expected {expected} animation bytes, got {}",
            raw.len()
        )));
    }
    let f4 = |buf: &[u8], idx: usize| {
        f32::from_le_bytes([buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]])
    };
    let mut translations = Vec::with_capacity(t_len);
    let mut off = 0usize;
    for _ in 0..t_len {
        let time = f4(&raw, off);
        let x = f4(&raw, off + 4);
        let y = f4(&raw, off + 8);
        let z = f4(&raw, off + 12);
        translations.push(Vec3Keyframe {
            time,
            value: Vec3::new(x, y, z),
        });
        off += 16;
    }
    let mut rotations = Vec::with_capacity(r_len);
    for _ in 0..r_len {
        let time = f4(&raw, off);
        let q_bits = u32::from_le_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
        rotations.push(QuatKeyframe {
            time,
            value: decode_smallest_three(q_bits),
        });
        off += 8;
    }
    Ok((translations, rotations))
}
