//! CLI utility for Ferrix sparse scene asset pulling, lock verification, and codec stats.
use ferrix_storage::{AssetCache, AssetLock, QuatKeyframe, Vec3Keyframe, pack_clip, pack_cluster};
use glam::{Quat, Vec3};
use std::{env, fs, path::PathBuf};

fn usage() -> &'static str {
    "Usage:\n  \
     ferrix_storage pull --lock <assets.lock> --scene <scene_id|*> --dir <workdir> [--cache <dir>]\n  \
     ferrix_storage verify --lock <assets.lock> --dir <workdir> [--scene <scene_id>]\n  \
     ferrix_storage bench-pack"
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn run_bench() -> Result<(), Box<dyn std::error::Error>> {
    // Benchmark 16,384-vertex smooth surface cluster + 240-keyframe skeletal animation track.
    let mut positions = Vec::with_capacity(16_384);
    let mut normals = Vec::with_capacity(16_384);
    for gy in 0..128u32 {
        for gx in 0..128u32 {
            #[allow(clippy::cast_precision_loss)]
            let su = gx as f32 / 127.0;
            #[allow(clippy::cast_precision_loss)]
            let sv = gy as f32 / 127.0;
            let x = (su - 0.5) * 4.0;
            let z = (sv - 0.5) * 4.0;
            let y = (x * 1.3).sin() * (z * 1.1).cos() * 0.35;
            positions.push(Vec3::new(x, y, z));
            let dx = 1.3 * (x * 1.3).cos() * (z * 1.1).cos() * 0.35;
            let dz = -1.1 * (x * 1.3).sin() * (z * 1.1).sin() * 0.35;
            normals.push(Vec3::new(-dx, 1.0, -dz).normalize());
        }
    }
    let raw_geo_bytes = positions.len() * (12 + 12);
    let packed_geo = pack_cluster(&positions, &normals, None)?;
    let geo_bytes = packed_geo.to_bytes().len();
    #[allow(clippy::cast_precision_loss)]
    let geo_ratio = raw_geo_bytes as f64 / geo_bytes.max(1) as f64;

    let mut t_keys = Vec::with_capacity(240);
    let mut r_keys = Vec::with_capacity(240);
    for i in 0..240u32 {
        #[allow(clippy::cast_precision_loss)]
        let t = i as f32 / 60.0;
        t_keys.push(Vec3Keyframe {
            time: t,
            value: Vec3::new(t * 0.5, (t * 2.0).sin() * 0.05, 0.0),
        });
        r_keys.push(QuatKeyframe {
            time: t,
            value: Quat::from_rotation_y((t * 1.5).sin() * 0.4),
        });
    }
    let raw_anim_bytes = t_keys.len() * 16 + r_keys.len() * 20;
    let packed_anim = pack_clip(&t_keys, &r_keys, 0.002, 0.004)?;
    let anim_bytes = packed_anim.compressed.len();
    #[allow(clippy::cast_precision_loss)]
    let anim_ratio = raw_anim_bytes as f64 / anim_bytes.max(1) as f64;

    println!(
        "Geometry (16,384 verts): {raw_geo_bytes} B -> {geo_bytes} B ({geo_ratio:.2}x reduction)"
    );
    println!(
        "Animation (240 frames):  {raw_anim_bytes} B -> {anim_bytes} B ({anim_ratio:.2}x reduction; {} T / {} R kept)",
        packed_anim.translation_count, packed_anim.rotation_count
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("pull") => {
            let lock_path = flag(&args, "--lock").ok_or("missing --lock")?;
            let scene = flag(&args, "--scene").ok_or("missing --scene")?;
            let dir = PathBuf::from(flag(&args, "--dir").ok_or("missing --dir")?);
            let cache =
                flag(&args, "--cache").map_or_else(AssetCache::default_user_cache, AssetCache::new);
            let lock = AssetLock::from_ron(&fs::read_to_string(lock_path)?)?;
            let report = cache.pull_scene(&lock, &scene, &dir)?;
            println!(
                "Pulled scene {scene:?}: {} linked, {} copied, {} up-to-date ({} bytes)",
                report.linked, report.copied, report.skipped, report.total_bytes
            );
            Ok(())
        }
        Some("verify") => {
            let lock_path = flag(&args, "--lock").ok_or("missing --lock")?;
            let dir = PathBuf::from(flag(&args, "--dir").ok_or("missing --dir")?);
            let scene = flag(&args, "--scene");
            let lock = AssetLock::from_ron(&fs::read_to_string(lock_path)?)?;
            let checked = AssetCache::verify_workdir(&lock, &dir, scene.as_deref())?;
            println!("Verified {checked} assets in {}", dir.display());
            Ok(())
        }
        Some("bench-pack") => run_bench(),
        _ => {
            eprintln!("{}", usage());
            Err("invalid subcommand".into())
        }
    }
}
