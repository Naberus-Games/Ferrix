use ferrix_storage::{
    AssetCache, AssetEntry, AssetFormat, AssetLock, MaterializeMode, PackedCluster, QuatKeyframe,
    StorageError, Vec3Keyframe, decode_octahedral_normal, decode_smallest_three,
    encode_octahedral_normal, encode_smallest_three, pack_clip, pack_cluster, reduce_quat_track,
    reduce_vec3_track, sha256_hex, unpack_clip, unpack_cluster,
};
use glam::{Quat, Vec3};
use std::{collections::BTreeSet, fs};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ferrix_storage_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn assets_lock_ron_roundtrip_and_validation() {
    let mut lock = AssetLock::new();
    lock.insert(
        "meshes/courier.fxgm".into(),
        AssetEntry {
            sha256: sha256_hex(b"mesh-bytes"),
            size: 10,
            format: AssetFormat::PackedMesh,
            scenes: BTreeSet::from(["intro".into(), "hub".into()]),
        },
    )
    .unwrap();
    let ron_a = lock.to_ron().unwrap();
    let parsed = AssetLock::from_ron(&ron_a).unwrap();
    assert_eq!(lock, parsed);
    assert_eq!(parsed.to_ron().unwrap(), ron_a);

    // Path traversal, bad SHA-256, and empty scenes are rejected.
    let mut bad = AssetLock::new();
    assert!(matches!(
        bad.insert(
            "../escape.bin".into(),
            AssetEntry {
                sha256: sha256_hex(b"x"),
                size: 1,
                format: AssetFormat::Raw,
                scenes: BTreeSet::from(["s".into()]),
            }
        ),
        Err(StorageError::InvalidPath(_))
    ));
    assert!(matches!(
        bad.insert(
            "ok.bin".into(),
            AssetEntry {
                sha256: "deadbeef".into(),
                size: 1,
                format: AssetFormat::Raw,
                scenes: BTreeSet::from(["s".into()]),
            }
        ),
        Err(StorageError::InvalidSha256(_))
    ));
    assert!(matches!(
        bad.insert(
            "ok.bin".into(),
            AssetEntry {
                sha256: sha256_hex(b"x"),
                size: 1,
                format: AssetFormat::Raw,
                scenes: BTreeSet::new(),
            }
        ),
        Err(StorageError::EmptyScenes(_))
    ));
}

#[test]
fn hardlink_deduplication_and_sparse_scene_pull() {
    let root = temp_dir("cache_dedup");
    let cache = AssetCache::new(root.join("cache"));
    let proj_a = root.join("proj_a");
    let proj_b = root.join("proj_b");

    let blob_shared = b"shared hero character mesh data";
    let blob_level2 = b"level 2 exclusive corridor audio";
    let h_shared = cache.ingest(blob_shared).unwrap();
    let h_level2 = cache.ingest(blob_level2).unwrap();

    let mut lock = AssetLock::new();
    lock.insert(
        "characters/hero.fxgm".into(),
        AssetEntry {
            sha256: h_shared.clone(),
            size: blob_shared.len() as u64,
            format: AssetFormat::PackedMesh,
            scenes: BTreeSet::from(["level_1".into(), "level_2".into()]),
        },
    )
    .unwrap();
    lock.insert(
        "audio/ambience.opus".into(),
        AssetEntry {
            sha256: h_level2,
            size: blob_level2.len() as u64,
            format: AssetFormat::Opus,
            scenes: BTreeSet::from(["level_2".into()]),
        },
    )
    .unwrap();

    // Sparse pull of level_1 into proj_a only materializes hero.fxgm.
    let rep_a = cache.pull_scene(&lock, "level_1", &proj_a).unwrap();
    assert_eq!(rep_a.linked + rep_a.copied, 1);
    assert!(proj_a.join("characters/hero.fxgm").exists());
    assert!(!proj_a.join("audio/ambience.opus").exists());
    assert_eq!(
        AssetCache::verify_workdir(&lock, &proj_a, Some("level_1")).unwrap(),
        1
    );

    // Pull same scene into proj_b: hardlinks share the exact same underlying inode on Unix.
    let mode_b = cache
        .materialize(&h_shared, &proj_b.join("characters/hero.fxgm"))
        .unwrap();
    assert_eq!(mode_b, MaterializeMode::HardLinked);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ino_cache = fs::metadata(cache.object_path(&h_shared)).unwrap().ino();
        let ino_a = fs::metadata(proj_a.join("characters/hero.fxgm"))
            .unwrap()
            .ino();
        let ino_b = fs::metadata(proj_b.join("characters/hero.fxgm"))
            .unwrap()
            .ino();
        assert_eq!(ino_cache, ino_a);
        assert_eq!(ino_cache, ino_b);
    }

    // Re-pulling is a no-op (UpToDate / skipped).
    let rep_again = cache.pull_scene(&lock, "level_1", &proj_a).unwrap();
    assert_eq!(rep_again.skipped, 1);
    assert_eq!(rep_again.linked, 0);

    // Tampering with a materialized file is caught by verify_workdir.
    fs::remove_file(proj_a.join("characters/hero.fxgm")).unwrap();
    fs::write(proj_a.join("characters/hero.fxgm"), b"corrupted").unwrap();
    assert!(matches!(
        AssetCache::verify_workdir(&lock, &proj_a, Some("level_1")),
        Err(StorageError::ChecksumMismatch { .. })
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn geometry_cluster_quantization_octahedral_normals_and_zstd_ratio() {
    let mut positions = Vec::with_capacity(4096);
    let mut normals = Vec::with_capacity(4096);
    let mut tangents = Vec::with_capacity(4096);
    for iy in 0..64u32 {
        for ix in 0..64u32 {
            #[allow(clippy::cast_precision_loss)]
            let x = (ix as f32 / 63.0 - 0.5) * 2.0;
            #[allow(clippy::cast_precision_loss)]
            let z = (iy as f32 / 63.0 - 0.5) * 2.0;
            let y = (x * 1.5).sin() * (z * 1.5).cos() * 0.25;
            positions.push(Vec3::new(x, y, z));
            let n = Vec3::new(-0.375 * (x * 1.5).cos(), 1.0, 0.375 * (z * 1.5).sin()).normalize();
            normals.push(n);
            tangents.push(n.cross(Vec3::Z).normalize_or(Vec3::X));
        }
    }

    let packed = pack_cluster(&positions, &normals, Some(&tangents)).unwrap();
    let bytes = packed.to_bytes();
    let decoded_header = PackedCluster::from_bytes(&bytes).unwrap();
    let unpacked = unpack_cluster(&decoded_header).unwrap();

    // Uncompressed float3 pos + normal + tangent = 36 bytes/vert; expect > 4x reduction.
    let raw_bytes = positions.len() * 36;
    assert!(
        bytes.len() * 4 < raw_bytes,
        "expected >4x compression, got {} -> {}",
        raw_bytes,
        bytes.len()
    );

    let max_pos_err = positions
        .iter()
        .zip(&unpacked.positions)
        .map(|(a, b)| a.distance(*b))
        .fold(0.0f32, f32::max);
    assert!(max_pos_err < 1e-4, "pos err {max_pos_err}");

    let max_norm_deg = normals
        .iter()
        .zip(&unpacked.normals)
        .map(|(a, b)| a.dot(*b).clamp(-1.0, 1.0).acos().to_degrees())
        .fold(0.0f32, f32::max);
    assert!(max_norm_deg < 1.2, "normal err {max_norm_deg} deg");

    // Verify octahedral encoding covers negative-Z hemisphere accurately.
    for dir in [Vec3::NEG_Z, Vec3::new(-0.6, -0.5, -0.62).normalize()] {
        let dec = decode_octahedral_normal(encode_octahedral_normal(dir));
        assert!(dir.dot(dec).clamp(-1.0, 1.0).acos().to_degrees() < 1.0);
    }
}

#[test]
fn smallest_three_quaternions_and_keyframe_reduction_preserve_motion() {
    // Test all four largest-component quadrants and sign equivalence (q == -q).
    let samples = [
        Quat::IDENTITY,
        Quat::from_rotation_x(1.2),
        Quat::from_rotation_y(-2.1),
        Quat::from_rotation_z(2.8),
        Quat::from_euler(glam::EulerRot::XYZ, 0.7, -1.1, 2.3),
        -Quat::from_euler(glam::EulerRot::XYZ, 0.7, -1.1, 2.3),
    ];
    for q in samples {
        let dec = decode_smallest_three(encode_smallest_three(q));
        let angle = q.normalize().angle_between(dec);
        assert!(angle < 0.003, "smallest-three error {angle} rad for {q:?}");
    }

    // Linear translation track of 120 samples reduces to just 2 endpoints.
    let linear: Vec<Vec3Keyframe> = (0..120u32)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let t = i as f32 / 60.0;
            Vec3Keyframe {
                time: t,
                value: Vec3::new(t * 2.0, 1.0, -t),
            }
        })
        .collect();
    let reduced_t = reduce_vec3_track(&linear, 1e-4);
    assert_eq!(reduced_t.len(), 2);

    // Constant-velocity slerp rotation reduces to 2 endpoints as well.
    let q_start = Quat::IDENTITY;
    let q_end = Quat::from_rotation_y(1.4);
    let rot_track: Vec<QuatKeyframe> = (0..120u32)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let f = i as f32 / 119.0;
            QuatKeyframe {
                time: f * 2.0,
                value: q_start.slerp(q_end, f),
            }
        })
        .collect();
    let reduced_r = reduce_quat_track(&rot_track, 1e-3);
    assert_eq!(reduced_r.len(), 2);

    // Full pack/unpack round-trip of curved animation clip.
    let curved_r: Vec<QuatKeyframe> = (0..120u32)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let t = i as f32 / 60.0;
            QuatKeyframe {
                time: t,
                value: Quat::from_rotation_y((t * 2.0).sin() * 0.6),
            }
        })
        .collect();
    let clip = pack_clip(&linear, &curved_r, 1e-3, 0.005).unwrap();
    let (out_t, out_r) = unpack_clip(&clip).unwrap();
    assert_eq!(out_t.len(), 2);
    assert!(out_r.len() < curved_r.len() / 2);
}
