//! `ferrix` CLI for project creation, discovery, engine version pinning, and sparse asset sync.
use ferrix_hub::{
    ProjectTemplate, create_project, detect_blender_addon, detect_gh_auth, discover_projects,
    pin_engine_version, project::DEFAULT_ENGINE_VERSION, pull_project_scene, summarize_cache,
    verify_project_assets,
};
use ferrix_storage::AssetCache;
use std::{env, path::PathBuf};

fn usage() -> &'static str {
    "Usage:\n  \
     ferrix new <dir> [--name <name>] [--template starter|horror|empty] [--engine <ver>]\n  \
     ferrix list [root_dir]\n  \
     ferrix pin <project_dir> <engine_version>\n  \
     ferrix assets pull --project <dir> --scene <scene_id|*> [--cache <dir>]\n  \
     ferrix assets verify --project <dir> [--scene <scene_id>]\n  \
     ferrix cache status [--cache <dir>]\n  \
     ferrix auth status\n  \
     ferrix blender status"
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn cmd_new(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(args.get(1).ok_or("missing target directory")?);
    let name = flag(args, "--name").unwrap_or_else(|| {
        dir.file_name().map_or_else(
            || "FerrixProject".into(),
            |s| s.to_string_lossy().into_owned(),
        )
    });
    let template = flag(args, "--template").map_or(Ok(ProjectTemplate::Starter), |raw| {
        ProjectTemplate::parse(&raw)
            .ok_or_else(|| format!("unknown template {raw:?} (use starter|horror|empty)"))
    })?;
    let engine = flag(args, "--engine").unwrap_or_else(|| DEFAULT_ENGINE_VERSION.to_owned());
    let manifest = create_project(&dir, &name, template, &engine)?;
    println!(
        "Created Ferrix project {:?} ({}) at {} [engine {}]",
        manifest.name,
        manifest.template.label(),
        dir.display(),
        manifest.engine_version
    );
    Ok(())
}

fn cmd_assets(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.get(1).map(String::as_str) {
        Some("pull") => {
            let dir = PathBuf::from(flag(args, "--project").ok_or("missing --project")?);
            let scene = flag(args, "--scene").ok_or("missing --scene")?;
            let cache =
                flag(args, "--cache").map_or_else(AssetCache::default_user_cache, AssetCache::new);
            let report = pull_project_scene(&dir, &scene, &cache)?;
            println!(
                "Pulled scene {scene:?}: {} linked, {} copied, {} up-to-date ({} B)",
                report.linked, report.copied, report.skipped, report.total_bytes
            );
            Ok(())
        }
        Some("verify") => {
            let dir = PathBuf::from(flag(args, "--project").ok_or("missing --project")?);
            let scene = flag(args, "--scene");
            let count = verify_project_assets(&dir, scene.as_deref())?;
            println!("Verified {count} assets in {}", dir.display());
            Ok(())
        }
        _ => {
            eprintln!("{}", usage());
            Err("expected `assets pull` or `assets verify`".into())
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("new") => cmd_new(&args),
        Some("list") => {
            let root = args
                .get(1)
                .map_or_else(env::current_dir, |p| Ok(PathBuf::from(p)))?;
            let projects = discover_projects(&[root]);
            if projects.is_empty() {
                println!("No Ferrix projects found.");
            } else {
                for p in projects {
                    println!(
                        "{} | engine {} | {} | {} assets ({} B) | {}",
                        p.manifest.name,
                        p.manifest.engine_version,
                        p.manifest.template.label(),
                        p.locked_assets,
                        p.locked_bytes,
                        p.root.display()
                    );
                }
            }
            Ok(())
        }
        Some("pin") => {
            let dir = PathBuf::from(args.get(1).ok_or("missing project directory")?);
            let ver = args.get(2).ok_or("missing engine version")?;
            let manifest = pin_engine_version(&dir, ver)?;
            println!(
                "Pinned {:?} to engine {}",
                manifest.name, manifest.engine_version
            );
            Ok(())
        }
        Some("assets") => cmd_assets(&args),
        Some("cache") => {
            let cache =
                flag(&args, "--cache").map_or_else(AssetCache::default_user_cache, AssetCache::new);
            let summary = summarize_cache(&cache);
            println!(
                "Cache {} | {} objects | {} bytes",
                summary.root.display(),
                summary.object_count,
                summary.total_bytes
            );
            Ok(())
        }
        Some("auth") => {
            println!("{}", detect_gh_auth().label());
            Ok(())
        }
        Some("blender") => {
            let root = env::current_dir()?;
            let status = detect_blender_addon(&root, None);
            println!(
                "Blender MCP source: {} | ZIP: {}",
                status.source_dir.is_some(),
                status.zip_path.is_some()
            );
            Ok(())
        }
        _ => {
            eprintln!("{}", usage());
            Err("invalid subcommand".into())
        }
    }
}
