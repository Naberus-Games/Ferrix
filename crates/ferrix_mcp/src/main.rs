use rmcp::ServiceExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    error::Error,
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    name: String,
    arguments: Value,
}

fn batch(
    root: &Path,
    scene: Option<&Path>,
    blender: Option<ferrix_mcp::blender_bridge::BlenderBridgeConfig>,
) -> Result<(), Box<dyn Error>> {
    let requests: Vec<Request> = serde_json::from_reader(std::io::stdin().lock())?;
    if requests.is_empty() {
        return Err("expected a nonempty JSON array of requests".into());
    }
    let server = ferrix_mcp::Server::open_scene_with_blender(root, scene, blender)?;
    let mut out = Vec::new();
    let count = requests.len();
    for (i, r) in requests.into_iter().enumerate() {
        if r.name == "scene_diff_sync" && r.arguments["action"] == "save" && i + 1 != count {
            return Err("save must be the last request".into());
        }
        let result = server.execute(&r.name, r.arguments)?;
        if r.name == "viewport_inspect" || r.name == "game_play" {
            out.push(json!(result));
        } else {
            out.push(result.structured_content.ok_or("missing tool response")?);
        }
    }
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}

fn check_scripts(dir: &Path, vm: &ferrix_script::ScriptVm) -> Result<usize, Box<dyn Error>> {
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            count += check_scripts(&path, vm)?;
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "fx") {
            vm.validate(&std::fs::read_to_string(&path)?)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            count += 1;
        }
    }
    Ok(count)
}

fn validate(root: &Path, scene: Option<&Path>) -> Result<(), Box<dyn Error>> {
    use ferrix_ui::UiTree;
    let dir = root.join(".ferrix");
    let scene_path = match scene {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => root.join(p),
        None => ferrix_mcp::resolve_default_scene(root),
    };
    let world = ferrix_scene::registry()?.load(&scene_path)?;
    ferrix_core::hierarchy::validate_hierarchy(&world)?;
    let ron = dir.join("hud.ron");
    let json = dir.join("hud.json");
    let hud = if ron.try_exists()? {
        Some(UiTree::from_ron(&std::fs::read_to_string(ron)?)?)
    } else {
        None
    };
    if json.try_exists()? {
        let tree: UiTree = serde_json::from_slice(&std::fs::read(json)?)?;
        tree.validate()?;
        if hud.as_ref() != Some(&tree) {
            return Err("hud.json needs a matching runtime hud.ron".into());
        }
    }
    let scripts = root.join("scripts");
    let count = if scripts.try_exists()? {
        check_scripts(&scripts, &ferrix_script::ScriptVm::new())?
    } else {
        0
    };
    println!(
        "{}",
        json!({"entities":world.len(),"hud":hud.is_some(),"scripts":count})
    );
    Ok(())
}

fn play_test(
    root: &Path,
    scene: Option<&Path>,
    pov_out: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    let scene_path = match scene {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => root.join(p),
        None => ferrix_mcp::resolve_default_scene(root),
    };
    let stdin = std::io::stdin();
    let script: ferrix_mcp::PlayTestScript = if stdin.is_terminal() {
        ferrix_mcp::PlayTestScript::default()
    } else {
        let mut raw = String::new();
        stdin.lock().read_to_string(&mut raw)?;
        if raw.trim().is_empty() {
            ferrix_mcp::PlayTestScript::default()
        } else {
            serde_json::from_str(&raw)?
        }
    };
    let report = ferrix_mcp::run_play_test(&scene_path, &script, pov_out)?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
        true
    } else {
        false
    }
}

fn take_value(args: &mut Vec<String>, flag: &str) -> Result<Option<String>, Box<dyn Error>> {
    if let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
        if i >= args.len() {
            return Err(format!("missing value for {flag}").into());
        }
        Ok(Some(args.remove(i)))
    } else {
        Ok(None)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let root = if args.first().is_some_and(|a| !a.starts_with("--")) {
        PathBuf::from(args.remove(0))
    } else {
        std::env::current_dir()?
    };

    let scene = take_value(&mut args, "--scene")?.map(PathBuf::from);
    let pov = take_value(&mut args, "--pov")?.map(PathBuf::from);
    let with_blender = take_flag(&mut args, "--with-blender");
    let blender_headless = take_flag(&mut args, "--blender-headless");
    let blender_save = take_flag(&mut args, "--blender-save");
    let blender_blend = take_value(&mut args, "--blender-blend")?.map(PathBuf::from);

    let blender_cfg = if with_blender || blender_headless || blender_save || blender_blend.is_some()
    {
        let blend_path = match blender_blend {
            Some(p) if p.is_absolute() => Some(p),
            Some(p) if p.exists() && !root.join(&p).exists() => {
                Some(std::env::current_dir()?.join(p))
            }
            Some(p) => Some(root.join(p)),
            None => None,
        };
        Some(ferrix_mcp::blender_bridge::BlenderBridgeConfig {
            session_path: None,
            blend_path,
            headless: blender_headless,
            save_blend: blender_save,
            blender_bin: None,
            addon_parent_dir: None,
            project_root: Some(root.clone()),
        })
    } else {
        None
    };

    match args.first().map(String::as_str) {
        Some("--hud-query") => {
            let path = root.join(".ferrix/hud.ron");
            let tree = ferrix_ui::UiTree::from_ron(&std::fs::read_to_string(path)?)?;
            println!("{}", serde_json::to_string(&tree)?);
            return Ok(());
        }
        Some(mode @ ("--hud-save" | "--hud-check")) => {
            let tree: ferrix_ui::UiTree = serde_json::from_reader(std::io::stdin().lock())?;
            tree.validate()?;
            if tree.version != ferrix_ui::UiTree::VERSION {
                return Err("unsupported HUD version".into());
            }
            let save = mode == "--hud-save";
            if save {
                ferrix_scene::save_hud(&root.join(".ferrix"), &tree)?;
            }
            println!("{}", json!({"saved":save,"version":tree.version}));
            return Ok(());
        }
        Some("--validate") => {
            return validate(&root, scene.as_deref());
        }
        Some("--batch") => return batch(&root, scene.as_deref(), blender_cfg),
        Some("--play-test") => return play_test(&root, scene.as_deref(), pov.as_deref()),
        Some("--tools") => {
            let list = if blender_cfg.is_some() {
                ferrix_mcp::tools_with_blender()
            } else {
                ferrix_mcp::tools()
            };
            println!("{}", serde_json::to_string(&list)?);
            return Ok(());
        }
        Some(_) => return Err("unknown mode".into()),
        None => {}
    }
    ferrix_mcp::Server::open_scene_with_blender(&root, scene.as_deref(), blender_cfg)?
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
