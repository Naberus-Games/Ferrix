#![forbid(unsafe_code)]
//! `ferrix` CLI for project creation, discovery, engine version pinning, and sparse asset sync.
#[path = "ferrix/workflow.rs"]
mod workflow;
use ferrix_cli::{
    CustomExport, ExportOptions, ExportTarget, ProjectTemplate, ReleaseChannel, create_project,
    detect_gh_auth, discover_projects, export_project, install_plugin, list_installed_plugins,
    load_updater_state, pin_engine_version, project::DEFAULT_ENGINE_VERSION, pull_project_scene,
    remove_plugin, rollback_toolchain, search_catalog, summarize_cache, switch_channel,
    verify_project_assets,
};
use ferrix_storage::AssetCache;
use std::{collections::BTreeMap, env, path::PathBuf};

fn usage() -> &'static str {
    "Usage:\n  \
     ferrix new <dir> [--name <name>] [--template starter|horror|empty] [--engine <ver>]\n  \
     ferrix schema [--out DIR]\n  \
     ferrix tools [--with-blender]\n  \
     ferrix mcp --project DIR [--scene PATH] [--with-blender] [--blender-blend PATH] [--blender-headless] [--blender-save]\n  \
     ferrix scene query|batch --project DIR [--scene PATH]\n  \
     ferrix scene move ID X Y Z --project DIR [--scene PATH] [--save]\n  \
     ferrix scene render --project DIR [--scene PATH] --out FILE.png [--eye X,Y,Z] [--target X,Y,Z] [--focus ID] [--width W] [--height H] [--no-hud] [--no-grid]\n  \
     ferrix prefab list|save|spawn --project DIR [--scene PATH] [--name NAME] [--id ID] [--pos X,Y,Z] [--rename NEW] [--save]\n  \
     ferrix mesh create --project DIR [--scene PATH] --shape cube|plane|cylinder|sphere --out assets/NAME.glb [--size S] [--height H] [--subdivide N] [--color R,G,B] [--spawn ID] [--name NAME] [--pos X,Y,Z] [--save]\n  \
     ferrix anim query|set-clip|key|remove-key|sample --project DIR [--scene PATH] [--id ID] [--target ID] [--prop PROP] [--time T] [--value X,Y,Z] [--easing E] [--duration D] [--save]\n  \
     ferrix material list|create|compile --project DIR [--scene PATH] [--name NAME] [--preset solid|checker|mix] [--color R,G,B] [--secondary R,G,B] [--roughness R] [--metallic M] [--emissive E] [--apply ID] [--save]\n  \
     ferrix terrain create|sculpt|sample|meshlets --project DIR [--scene PATH] [--id ID] [--preset flat|hills|canyon|island|crater] [--out assets/terrain.glb] [--size S] [--height H] [--res N] [--brush raise|lower|flatten|smooth] [--pos X,Z] [--radius R] [--strength V] [--tolerance T] [--save]\n  \
     ferrix sculpt create|stroke|dyntopo|remesh|unwrap|export|info --project DIR --name NAME [--shape cube|sphere|cylinder|plane] [--subdivide N] [--brush clay|flatten|pinch|grab|smooth|crease] [--center X,Y,Z] [--delta X,Y,Z] [--radius R] [--strength S] [--voxel V] [--out assets/NAME.glb] [--spawn ID] [--pos X,Y,Z] [--save]\n  \
     ferrix rig init|add-bone|auto-weight|paint-weight|export-glb|info --project DIR --name NAME [--bone NAME] [--parent IDX] [--head X,Y,Z] [--tail X,Y,Z] [--op add|subtract|replace|smooth] [--center X,Y,Z] [--radius R] [--strength S] [--value V] [--out assets/NAME_rigged.glb] [--spawn ID] [--save]\n  \
     ferrix ik solve-two-bone|solve-fabrik|key-bone|bake-glb|dope-sheet --project DIR [--name NAME] [--clip NAME] [--time T] [--target X,Y,Z] [--root X,Y,Z] [--pole X,Y,Z] [--easing step|linear|ease_in_out|bezier] [--fps N] [--out assets/NAME_anim.glb] [--spawn ID] [--save]\n  \
     ferrix open scene [--project DIR] [--pak FILE.pak]... [--pak-dir DIR] [--scene PATH] [--state all|past|present|ash|double_exposure] [--spawn ID] [--flags PATH.ron] [--dev-overlay] [--capture-out FILE.png] [--mute] [--upscale] [--smoke-test]\n  \
     ferrix play [--project DIR] [--pak FILE.pak]... [--pak-dir DIR] [--scene PATH] [--state all|past|present|ash|double_exposure] [--spawn ID] [--flags PATH.ron] [--dev-overlay] [--capture-out FILE.png] [--mute] [--upscale] [--smoke-test]\n  \
     ferrix play-test --project DIR [--scene PATH] [--script FILE.json] [--pov FILE.png]\n  \
     ferrix hud query|apply|edit [--save] --project DIR\n  \
     ferrix check --project DIR [--scene PATH] [--strict] [--demo] [--target windows-rt|linux-rt|macos|steamdeck|ios|android] [--json]\n  \
     ferrix saves test [--project DIR] [--dir data/saves] [--json]\n  \
     ferrix audio-sync --project DIR [--scripts DIR] [--out DIR] [--json]\n  \
     ferrix preset list|save|remove --project DIR [--name NAME] [--target TARGET|custom:NAME] [--out DIR] [--app-name APP] [--bundle-id ID] [--version VER] [--icon PATH] [--data-dir SUBDIR] [--include PATH]... [--exclude PAT]... [--meta K=V]... [--hook CMD] [--no-binary] [--debug]\n  \
     ferrix build --project DIR [--preset NAME] [--out NEW_DIR] [--target TARGET|custom:NAME] [--name APP] [--bundle-id ID] [--icon PATH] [--data-dir SUBDIR] [--include PATH]... [--exclude PAT]... [--meta K=V]... [--hook CMD] [--no-binary] [--debug] [--rebuild]\n  \
     ferrix cook --project DIR [--target windows-rt|linux-rt|macos|steamdeck|ios|android] [--clean] [--recipe-version N] [--json]\n  \
     ferrix pack --project DIR [--manifest PATH] [--target windows-rt|linux-rt|macos|steamdeck|ios|android] [--out dist/steam/] [--demo] [--json]\n  \
     ferrix package|release --project DIR [--format homebrew|winget|deb|all] [--out DIR] [--version V] [--sign-dry-run] [--json]\n  \
     ferrix install [--dir DIR] [--debug]\n  \
     ferrix doctor [--targets]\n  \
     ferrix list [root_dir]\n  \
     ferrix pin <project_dir> <engine_version>\n  \
     ferrix assets pull --project <dir> --scene <scene_id|*> [--cache <dir>]\n  \
     ferrix assets verify --project <dir> [--scene <scene_id>]\n  \
     ferrix cache status [--cache <dir>]\n  \
     ferrix export --project <dir> [--target macos-app|linux-bundle|windows-bundle|ios-bundle|android-bundle|custom:<name>] [--out <dir>] [--name <app>] [--bundle-id <id>] [--icon <path>] [--binary <path>] [--data-dir <subdir>] [--include <path>]... [--exclude <pat>]... [--meta <k=v>]... [--hook <cmd>]\n  \
     ferrix plugin search [query] | list --project <dir> | install --project <dir> --from <dir> | remove --project <dir> --id <id> | verify --project <dir> (--id <id> | --dir <rel>) | run --project <dir> (--id <id> | --dir <rel>) --export <fn> [--arg <f32>]\n  \
     ferrix update status|switch <stable|beta|nightly> <version>|rollback [--dir <state_dir>]\n  \
     ferrix auth status\n  \
     ferrix blender status\n  \
     ferrix blender doctor [--json] [--dir DIR]\n  \
     ferrix blender install [--dir DIR]\n  \
     ferrix blender exec [--blend PATH] --tool NAME [--args JSON] [--headless] [--save-blend]\n  \
     ferrix blender export --project DIR [--blend PATH] [--scene NAME] [--changed] [--save-ids] [--json]"
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn flags_all(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == name)
        .map(|w| w[1].clone())
        .collect()
}

fn parse_meta_pairs(
    pairs: &[String],
) -> Result<BTreeMap<String, String>, Box<dyn std::error::Error>> {
    let mut map = BTreeMap::new();
    for item in pairs {
        let (k, v) = item
            .split_once('=')
            .ok_or_else(|| format!("expected KEY=VALUE for --meta, got {item:?}"))?;
        let key = k.trim();
        if key.is_empty() {
            return Err("empty key in --meta".into());
        }
        map.insert(key.to_owned(), v.to_owned());
    }
    Ok(map)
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

fn cmd_export(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let project_dir = PathBuf::from(flag(args, "--project").ok_or("missing --project")?);
    let (target, custom_target_name) =
        flag(args, "--target").map_or(Ok((ExportTarget::host_default(), None)), |raw| {
            ExportTarget::parse_with_custom(&raw).ok_or_else(|| {
                format!(
                    "unknown target {raw:?} (use macos-app|linux-bundle|windows-bundle|ios-bundle|android-bundle|custom:<name>)"
                )
            })
        })?;
    let app_name = flag(args, "--name").unwrap_or_else(|| {
        project_dir
            .file_name()
            .map_or_else(|| "FerrixGame".into(), |s| s.to_string_lossy().into_owned())
    });
    let output_dir = flag(args, "--out").map_or_else(|| project_dir.join("exports"), PathBuf::from);
    let bundle_id = flag(args, "--bundle-id").unwrap_or_default();
    let version = flag(args, "--version").unwrap_or_else(|| "0.1.0".into());
    let runtime_binary = flag(args, "--binary").map(PathBuf::from);
    let icon_path = flag(args, "--icon").map(PathBuf::from);
    let custom = CustomExport {
        target_name: custom_target_name,
        data_subdir: flag(args, "--data-dir"),
        include_paths: flags_all(args, "--include"),
        exclude_patterns: flags_all(args, "--exclude"),
        metadata: parse_meta_pairs(&flags_all(args, "--meta"))?,
        post_export_hook: flag(args, "--hook"),
    };
    let report = export_project(&ExportOptions {
        project_dir,
        output_dir,
        target,
        app_name,
        bundle_id,
        version,
        runtime_binary,
        icon_path,
        custom,
    })?;
    println!(
        "Exported {} bundle to {} ({} files, {} B, {} excluded, binary={}, cooked={}, cached={}, sha256={})",
        report.target.label(),
        report.bundle_root.display(),
        report.file_count,
        report.total_bytes,
        report.excluded_count,
        report.included_binary,
        report.cook.cooked,
        report.cook.cached,
        &report.manifest_sha256[..12]
    );
    Ok(())
}

fn cmd_plugin(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.get(1).map(String::as_str) {
        Some("search") => {
            let query = args.get(2).map_or("", String::as_str);
            for item in search_catalog(query) {
                println!(
                    "{} ({}) [{:?}] — {}",
                    item.id, item.version, item.kind, item.description
                );
            }
            Ok(())
        }
        Some("list") => {
            let dir = PathBuf::from(flag(args, "--project").ok_or("missing --project")?);
            let list = list_installed_plugins(&dir);
            if list.is_empty() {
                println!("No plugins installed.");
            } else {
                for p in list {
                    println!(
                        "{} {} [{:?}] ({})",
                        p.manifest.id,
                        p.manifest.version,
                        p.manifest.kind,
                        p.dir.display()
                    );
                }
            }
            Ok(())
        }
        Some("install") => {
            let dir = PathBuf::from(flag(args, "--project").ok_or("missing --project")?);
            let src = PathBuf::from(flag(args, "--from").ok_or("missing --from")?);
            let installed = install_plugin(&dir, &src)?;
            println!(
                "Installed plugin {} {} -> {}",
                installed.manifest.id,
                installed.manifest.version,
                installed.dir.display()
            );
            Ok(())
        }
        Some("remove") => {
            let dir = PathBuf::from(flag(args, "--project").ok_or("missing --project")?);
            let id = flag(args, "--id").ok_or("missing --id")?;
            remove_plugin(&dir, &id)?;
            println!("Removed plugin {id}");
            Ok(())
        }
        _ => Err("expected `plugin search|list|install|remove`".into()),
    }
}

fn cmd_update(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let dir = flag(args, "--dir").map_or_else(
        || {
            env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(".ferrix")
        },
        PathBuf::from,
    );
    match args.get(1).map(String::as_str) {
        Some("status") | None => {
            let state = load_updater_state(&dir)?;
            println!(
                "Active toolchain: {} {} (rollback history: {})",
                state.active.channel.label(),
                state.active.version,
                state.rollback_stack.len()
            );
            Ok(())
        }
        Some("switch") => {
            let raw = args.get(2).ok_or("missing channel (stable|beta|nightly)")?;
            let channel =
                ReleaseChannel::parse(raw).ok_or_else(|| format!("unknown channel {raw:?}"))?;
            let version = args.get(3).ok_or("missing version")?;
            let state = switch_channel(&dir, channel, version, "verified")?;
            println!(
                "Switched to {} {} (rollback depth: {})",
                state.active.channel.label(),
                state.active.version,
                state.rollback_stack.len()
            );
            Ok(())
        }
        Some("rollback") => {
            let state = rollback_toolchain(&dir)?;
            println!(
                "Rolled back to {} {}",
                state.active.channel.label(),
                state.active.version
            );
            Ok(())
        }
        _ => Err("expected `update status|switch|rollback`".into()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h" | "help") => {
            println!("{}", usage());
            Ok(())
        }
        Some(
            "hud" | "check" | "saves" | "audio-sync" | "scene" | "prefab" | "mesh" | "anim"
            | "material" | "terrain" | "sculpt" | "rig" | "ik" | "preset" | "tools" | "mcp"
            | "open" | "play" | "play-test" | "build" | "cook" | "pack" | "package" | "release"
            | "install" | "doctor" | "blender" | "schema",
        ) => workflow::execute(args),
        Some("plugin") if matches!(args.get(1).map(String::as_str), Some("verify" | "run")) => {
            workflow::execute(args)
        }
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
        Some("export") => cmd_export(&args),
        Some("plugin") => cmd_plugin(&args),
        Some("update") => cmd_update(&args),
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
        _ => {
            eprintln!("{}", usage());
            Err("invalid subcommand".into())
        }
    }
}
