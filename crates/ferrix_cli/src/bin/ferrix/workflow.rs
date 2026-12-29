use ferrix_cli::{
    AudioSyncOptions, BlenderExecOptions, BlenderExportOptions, CustomExport, DepotPackOptions,
    ExportPreset, ExportTarget, FindingSeverity, PackageFormat, PackageOptions, SigningConfig,
    ValidationFinding, ValidationGate, blender_doctor, cook_project, exec_blender_tool,
    export_blender_project, install_blender_addon_auto, load_export_presets, pack_depot,
    package_release, probe_cross_targets, remove_export_preset, sync_audio_dialogue,
    upsert_export_preset, validate_project_strict,
};
use ferrix_scene::{markers::TimelineState, schemas::write_all_schemas};
use ferrix_storage::{CookOptions, CookTarget, DEFAULT_COOK_RECIPE_VERSION};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn exe_name(base: &str) -> String {
    format!("{base}{}", env::consts::EXE_SUFFIX)
}

fn checkout_root() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join("Cargo.toml").is_file().then_some(root)
}

fn blender_repo_root() -> PathBuf {
    if let Ok(cwd) = env::current_dir() {
        if cwd
            .join("tools/blender/ferrix_blender/__init__.py")
            .is_file()
            || cwd.join("tools/export_glb.py").is_file()
        {
            return cwd;
        }
    }
    checkout_root().unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn build_mcp_args(
    root: &Path,
    scene_arg: Option<&str>,
    mut args: Vec<String>,
) -> Result<Vec<String>> {
    let with_blender = take(&mut args, "--with-blender");
    let blender_blend = option(&mut args, "--blender-blend")?;
    let blender_headless = take(&mut args, "--blender-headless");
    let blender_save = take(&mut args, "--blender-save");
    empty(&args)?;

    let mut out = vec![root.display().to_string()];
    if let Some(s) = scene_arg {
        out.push("--scene".into());
        out.push(s.to_owned());
    }
    if with_blender {
        out.push("--with-blender".into());
    }
    if let Some(blend) = blender_blend {
        out.push("--blender-blend".into());
        out.push(blend);
    }
    if blender_headless {
        out.push("--blender-headless".into());
    }
    if blender_save {
        out.push("--blender-save".into());
    }
    Ok(out)
}

fn blender_doctor_cmd(repo_root: &Path, mut args: Vec<String>) -> Result<()> {
    let json_output = take(&mut args, "--json");
    let dir = option(&mut args, "--dir")?.map(PathBuf::from);
    empty(&args)?;
    let report = blender_doctor(repo_root, dir.as_deref());
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Blender executable: {}",
            report
                .executable
                .as_ref()
                .map_or_else(|| "not found".to_owned(), |p| p.display().to_string())
        );
        println!(
            "Blender version: {} (5.0+ ok: {})",
            report.version_string.as_deref().unwrap_or("unknown"),
            report.version_ok
        );
        println!(
            "Add-ons dir: {}",
            report
                .addons_dir
                .as_ref()
                .map_or_else(|| "unknown".to_owned(), |p| p.display().to_string())
        );
        println!(
            "Add-on installed: {} | manifest version: {}",
            report.addon_status.installed_dir.is_some(),
            report.manifest_version.as_deref().unwrap_or("unknown")
        );
        println!(
            "Live MCP session: active={} (port={:?}, file={})",
            report.live_session.active,
            report.live_session.port,
            report.live_session.session_file.display()
        );
    }
    Ok(())
}

fn blender_export_cmd(repo_root: &Path, mut args: Vec<String>) -> Result<()> {
    let project_dir =
        PathBuf::from(option(&mut args, "--project")?.ok_or("missing --project DIR")?);
    let blend_file = option(&mut args, "--blend")?.map(PathBuf::from);
    let scene_name = option(&mut args, "--scene")?;
    let changed_only = take(&mut args, "--changed");
    let save_ids = take(&mut args, "--save-ids");
    let json_output = take(&mut args, "--json");
    empty(&args)?;
    let report = export_blender_project(
        repo_root,
        &BlenderExportOptions {
            project_dir,
            blend_file,
            scene_name,
            changed_only,
            save_ids,
        },
    )?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Blender export: {} exported, {} skipped, {} GLB(s) registered in assets.lock",
            report.exported_count, report.skipped_count, report.registered_glbs
        );
        for warning in &report.warnings {
            eprintln!("warning: {warning}");
        }
    }
    Ok(())
}

fn blender_cmd(mut args: Vec<String>) -> Result<()> {
    let sub = if args.is_empty() {
        "status".to_owned()
    } else {
        args.remove(0)
    };
    let repo_root = blender_repo_root();
    match sub.as_str() {
        "status" => {
            let dir = option(&mut args, "--dir")?.map(PathBuf::from);
            empty(&args)?;
            let report = blender_doctor(&repo_root, dir.as_deref());
            println!(
                "Blender MCP source: {} | ZIP: {} | installed: {}",
                report.addon_status.source_dir.is_some(),
                report.addon_status.zip_path.is_some(),
                report.addon_status.installed_dir.is_some()
            );
            Ok(())
        }
        "doctor" => blender_doctor_cmd(&repo_root, args),
        "install" => {
            let dir = option(&mut args, "--dir")?.map(PathBuf::from);
            empty(&args)?;
            let installed = install_blender_addon_auto(&repo_root, dir.as_deref())?;
            println!("Installed Ferrix Blender add-on to {}", installed.display());
            Ok(())
        }
        "exec" => {
            let blend_path = option(&mut args, "--blend")?.map(PathBuf::from);
            let tool = option(&mut args, "--tool")?.ok_or("missing --tool NAME")?;
            let args_json: Value = match option(&mut args, "--args")? {
                Some(raw) => serde_json::from_str(&raw)?,
                None => json!({}),
            };
            let headless = take(&mut args, "--headless");
            let save_blend = take(&mut args, "--save-blend");
            empty(&args)?;
            let result = exec_blender_tool(
                &repo_root,
                &BlenderExecOptions {
                    tool,
                    args: args_json,
                    blend_path,
                    headless,
                    save_blend,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        "export" => blender_export_cmd(&repo_root, args),
        _ => Err("expected blender status | doctor | install | exec | export".into()),
    }
}

/// Locate a prebuilt standalone companion binary without invoking Cargo.
/// Search order: `FERRIX_BIN_DIR` -> sibling of `ferrix` executable -> `PATH`.
pub fn find_standalone_binary(bin_name: &str) -> Option<PathBuf> {
    let file = exe_name(bin_name);
    if let Some(dir) = env::var_os("FERRIX_BIN_DIR") {
        let candidate = PathBuf::from(dir).join(&file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(&file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(&file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_cargo_bin() -> PathBuf {
    if let Some(cargo) = env::var_os("CARGO") {
        let candidate = PathBuf::from(cargo);
        if candidate.is_file() {
            return candidate;
        }
    }
    let cargo_exe = exe_name("cargo");
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(&cargo_exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        let candidate = PathBuf::from(home)
            .join(".cargo")
            .join("bin")
            .join(&cargo_exe);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("cargo")
}

fn cargo_in_checkout(action: &str, package: &str) -> Result<Command> {
    let root = checkout_root().ok_or(
        "engine source checkout unavailable; install companion binaries with `ferrix install` or set FERRIX_BIN_DIR",
    )?;
    let mut cmd = Command::new(resolve_cargo_bin());
    cmd.current_dir(root)
        .args([action, "--quiet", "--locked", "-p", package]);
    Ok(cmd)
}

/// Build a command targeting a companion tool (`ferrix_mcp`, `horror_kit`).
/// Prefers a standalone sibling/installed binary and falls back to `cargo run` in a source checkout.
fn tool_cmd(bin_name: &str, package: &str, features: &[&str]) -> Result<Command> {
    if let Some(bin) = find_standalone_binary(bin_name) {
        return Ok(Command::new(bin));
    }
    let mut cmd = cargo_in_checkout("run", package)?;
    if !features.is_empty() {
        cmd.arg("--features").arg(features.join(","));
    }
    cmd.arg("--");
    Ok(cmd)
}

fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("command failed ({status})").into());
    }
    Ok(())
}

fn take(args: &mut Vec<String>, key: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == key) {
        args.remove(i);
        true
    } else {
        false
    }
}

fn option(args: &mut Vec<String>, key: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == key) else {
        return Ok(None);
    };
    args.remove(i);
    if i >= args.len() || args[i].starts_with("--") {
        return Err(format!("missing value for {key}").into());
    }
    Ok(Some(args.remove(i)))
}

fn options_all(args: &mut Vec<String>, key: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    while let Some(v) = option(args, key)? {
        out.push(v);
    }
    Ok(out)
}

fn parse_meta(pairs: &[String]) -> Result<BTreeMap<String, String>> {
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

fn empty(args: &[String]) -> Result<()> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("unexpected arguments {args:?}").into())
    }
}

fn parse_vec3(raw: &str) -> Result<[f32; 3]> {
    let parts: Vec<f32> = raw
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<std::result::Result<_, _>>()?;
    let [x, y, z] = parts.as_slice() else {
        return Err(format!("expected X,Y,Z triple, got {raw:?}").into());
    };
    if ![*x, *y, *z].iter().all(|v| v.is_finite()) {
        return Err("expected finite coordinates".into());
    }
    Ok([*x, *y, *z])
}

fn run_batch(root: &Path, scene_arg: Option<&str>, requests: &[Value]) -> Result<()> {
    let mut cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
    cmd.arg(root);
    if let Some(s) = scene_arg {
        cmd.args(["--scene", s]);
    }
    cmd.arg("--batch");
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let sent = child
        .stdin
        .take()
        .ok_or("missing stdin")?
        .write_all(&serde_json::to_vec(requests)?);
    let status = child.wait()?;
    sent?;
    if !status.success() {
        return Err("scene operation failed".into());
    }
    Ok(())
}

fn scene(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let save = take(&mut args, "--save");
    if args.first().map(String::as_str) == Some("render") {
        args.remove(0);
        let out = option(&mut args, "--out")?.ok_or("missing --out FILE.png")?;
        let eye = option(&mut args, "--eye")?
            .map(|s| parse_vec3(&s))
            .transpose()?;
        let target = option(&mut args, "--target")?
            .map(|s| parse_vec3(&s))
            .transpose()?;
        let focus_id = option(&mut args, "--focus")?
            .map(|s| s.parse::<u64>())
            .transpose()?;
        let width = option(&mut args, "--width")?
            .map(|s| s.parse::<u32>())
            .transpose()?;
        let height = option(&mut args, "--height")?
            .map(|s| s.parse::<u32>())
            .transpose()?;
        let no_hud = take(&mut args, "--no-hud");
        let no_grid = take(&mut args, "--no-grid");
        empty(&args)?;
        let out_abs = env::current_dir()?.join(out);
        let mut req = json!({
            "mode": "scene",
            "output_path": out_abs.to_string_lossy(),
            "include_hud": !no_hud,
            "show_grid": !no_grid,
        });
        if let Some(v) = eye {
            req["eye"] = json!(v);
        }
        if let Some(v) = target {
            req["target"] = json!(v);
        }
        if let Some(id) = focus_id {
            req["focus_id"] = json!(id);
        }
        if let Some(w) = width {
            req["width"] = json!(w);
        }
        if let Some(h) = height {
            req["height"] = json!(h);
        }
        return run_batch(
            root,
            scene_arg,
            &[json!({"name": "viewport_inspect", "arguments": req})],
        );
    }

    let mut requests = match args.as_slice() {
        [action] if action == "batch" && !save => {
            let mut cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
            cmd.arg(root);
            if let Some(s) = scene_arg {
                cmd.args(["--scene", s]);
            }
            cmd.arg("--batch");
            return run(&mut cmd);
        }
        [action] if action == "query" && !save => vec![],
        [action, id, x, y, z] if action == "move" => {
            let pos = [x.parse::<f32>()?, y.parse()?, z.parse()?];
            if !pos.iter().all(|v| v.is_finite()) {
                return Err("expected finite coordinates".into());
            }
            vec![
                json!({"name":"ecs_apply_tx","arguments":{"revision":0,"operations":[{"op":"move","id":id.parse::<u64>()?,"translation":pos}]}}),
                json!({"name":"scene_diff_sync","arguments":{"action":"diff"}}),
            ]
        }
        _ => {
            return Err(
                "expected scene query | batch | move ID X Y Z [--save] | render --out FILE.png"
                    .into(),
            );
        }
    };
    requests.push(json!({"name":"ecs_query","arguments":{}}));
    if save {
        requests.push(json!({"name":"scene_diff_sync","arguments":{"action":"save","revision":1}}));
    }
    run_batch(root, scene_arg, &requests)
}

fn prefab(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected prefab list|save|spawn")?;
    args.remove(0);
    let save = take(&mut args, "--save");
    match sub.as_str() {
        "list" => {
            empty(&args)?;
            run_batch(
                root,
                scene_arg,
                &[json!({"name":"prefab_tool","arguments":{"action":"list"}})],
            )
        }
        "save" => {
            let name = option(&mut args, "--name")?.ok_or("missing --name")?;
            let id: u64 = option(&mut args, "--id")?.ok_or("missing --id")?.parse()?;
            empty(&args)?;
            run_batch(
                root,
                scene_arg,
                &[json!({"name":"prefab_tool","arguments":{"action":"save","name":name,"id":id}})],
            )
        }
        "spawn" => {
            let name = option(&mut args, "--name")?.ok_or("missing --name")?;
            let pos = option(&mut args, "--pos")?
                .map(|s| parse_vec3(&s))
                .transpose()?;
            let rename = option(&mut args, "--rename")?;
            empty(&args)?;
            let mut arg = json!({"action":"instantiate","name":name,"revision":0});
            if let Some(p) = pos {
                arg["translation"] = json!(p);
            }
            if let Some(r) = rename {
                arg["name_override"] = json!(r);
            }
            let mut reqs = vec![json!({"name":"prefab_tool","arguments":arg})];
            if save {
                reqs.push(
                    json!({"name":"scene_diff_sync","arguments":{"action":"save","revision":1}}),
                );
            }
            run_batch(root, scene_arg, &reqs)
        }
        _ => Err("expected prefab list | save | spawn".into()),
    }
}

fn mesh(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args.first().cloned().ok_or("expected mesh create")?;
    if sub != "create" {
        return Err("expected mesh create".into());
    }
    args.remove(0);
    let save = take(&mut args, "--save");
    let shape = option(&mut args, "--shape")?.unwrap_or_else(|| "cube".into());
    let file = option(&mut args, "--out")?.ok_or("missing --out assets/NAME.glb")?;
    let size: f32 = option(&mut args, "--size")?
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(1.0);
    let height: f32 = option(&mut args, "--height")?
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(1.0);
    let subdivide: Option<u8> = option(&mut args, "--subdivide")?
        .map(|s| s.parse())
        .transpose()?;
    let color = option(&mut args, "--color")?
        .map(|s| parse_vec3(&s))
        .transpose()?;
    let spawn_id: Option<u64> = option(&mut args, "--spawn")?
        .map(|s| s.parse())
        .transpose()?;
    let spawn_name = option(&mut args, "--name")?;
    let pos = option(&mut args, "--pos")?
        .map(|s| parse_vec3(&s))
        .transpose()?;
    empty(&args)?;

    let mut arg = json!({
        "shape": shape,
        "file": file,
        "size": size,
        "height": height,
    });
    if let Some(levels) = subdivide {
        arg["modifiers"] = json!([{"op": "subdivide", "levels": levels}]);
    }
    if let Some(c) = color {
        arg["color"] = json!(c);
    }
    if let Some(id) = spawn_id {
        arg["spawn_id"] = json!(id);
        arg["revision"] = json!(0);
        if let Some(n) = spawn_name {
            arg["spawn_name"] = json!(n);
        }
        if let Some(p) = pos {
            arg["translation"] = json!(p);
        }
    }
    let mut reqs = vec![json!({"name": "mesh_create", "arguments": arg})];
    if save && spawn_id.is_some() {
        reqs.push(
            json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
        );
    }
    run_batch(root, scene_arg, &reqs)
}

fn anim(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected anim query | set-clip | key | remove-key | sample")?;
    args.remove(0);
    let save = take(&mut args, "--save");
    let id = option(&mut args, "--id")?
        .map(|s| s.parse::<u64>())
        .transpose()?;
    let target_id = option(&mut args, "--target")?
        .map(|s| s.parse::<u64>())
        .transpose()?;
    let prop = option(&mut args, "--prop")?;
    let time = option(&mut args, "--time")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let value = option(&mut args, "--value")?
        .map(|s| parse_vec3(&s))
        .transpose()?;
    let easing = option(&mut args, "--easing")?;
    let name = option(&mut args, "--name")?;
    let duration = option(&mut args, "--duration")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let speed = option(&mut args, "--speed")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let no_loop = take(&mut args, "--no-loop");
    empty(&args)?;

    let mut arg = match sub.as_str() {
        "query" => json!({"action": "query"}),
        "sample" => json!({"action": "sample"}),
        "set-clip" => json!({"action": "set_clip", "revision": 0}),
        "key" => json!({"action": "upsert_key", "revision": 0}),
        "remove-key" => json!({"action": "remove_key", "revision": 0}),
        _ => return Err("expected anim query | set-clip | key | remove-key | sample".into()),
    };
    if let Some(v) = id {
        arg["id"] = json!(v);
    }
    if let Some(v) = target_id {
        arg["target_id"] = json!(v);
    }
    if let Some(v) = prop {
        arg["property"] = json!(v);
    }
    if let Some(v) = time {
        arg["time"] = json!(v);
    }
    if let Some(v) = value {
        arg["value"] = json!(v);
    }
    if let Some(v) = easing {
        arg["easing"] = json!(v);
    }
    if let Some(v) = name {
        arg["name"] = json!(v);
    }
    if let Some(v) = duration {
        arg["duration"] = json!(v);
    }
    if let Some(v) = speed {
        arg["speed"] = json!(v);
    }
    if no_loop {
        arg["looping"] = json!(false);
    }
    let mut reqs = vec![json!({"name": "anim_edit", "arguments": arg})];
    if save && matches!(sub.as_str(), "set-clip" | "key" | "remove-key") {
        reqs.push(
            json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
        );
    }
    run_batch(root, scene_arg, &reqs)
}

fn material(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected material list | create | compile")?;
    args.remove(0);
    let save = take(&mut args, "--save");
    match sub.as_str() {
        "list" => {
            empty(&args)?;
            run_batch(
                root,
                scene_arg,
                &[json!({"name": "material_create", "arguments": {"action": "list"}})],
            )
        }
        "compile" => {
            let name = option(&mut args, "--name")?.ok_or("missing --name")?;
            empty(&args)?;
            run_batch(
                root,
                scene_arg,
                &[
                    json!({"name": "material_create", "arguments": {"action": "compile", "name": name}}),
                ],
            )
        }
        "create" => {
            let name = option(&mut args, "--name")?.ok_or("missing --name")?;
            let preset = option(&mut args, "--preset")?;
            let color = option(&mut args, "--color")?
                .map(|s| parse_vec3(&s))
                .transpose()?;
            let secondary = option(&mut args, "--secondary")?
                .map(|s| parse_vec3(&s))
                .transpose()?;
            let checker_scale = option(&mut args, "--scale")?
                .map(|s| s.parse::<f32>())
                .transpose()?;
            let roughness = option(&mut args, "--roughness")?
                .map(|s| s.parse::<f32>())
                .transpose()?;
            let metallic = option(&mut args, "--metallic")?
                .map(|s| s.parse::<f32>())
                .transpose()?;
            let emissive = option(&mut args, "--emissive")?
                .map(|s| s.parse::<f32>())
                .transpose()?;
            let apply_id = option(&mut args, "--apply")?
                .map(|s| s.parse::<u64>())
                .transpose()?;
            empty(&args)?;
            let mut arg = json!({"action": "create", "name": name});
            if let Some(v) = preset {
                arg["preset"] = json!(v);
            }
            if let Some(v) = color {
                arg["base_color"] = json!(v);
            }
            if let Some(v) = secondary {
                arg["secondary_color"] = json!(v);
            }
            if let Some(v) = checker_scale {
                arg["checker_scale"] = json!(v);
            }
            if let Some(v) = roughness {
                arg["roughness"] = json!(v);
            }
            if let Some(v) = metallic {
                arg["metallic"] = json!(v);
            }
            if let Some(v) = emissive {
                arg["emissive"] = json!(v);
            }
            if let Some(id) = apply_id {
                arg["apply_entity_id"] = json!(id);
                arg["revision"] = json!(0);
            }
            let mut reqs = vec![json!({"name": "material_create", "arguments": arg})];
            if save && apply_id.is_some() {
                reqs.push(
                    json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
                );
            }
            run_batch(root, scene_arg, &reqs)
        }
        _ => Err("expected material list | create | compile".into()),
    }
}

fn plugin_cmd(root: &Path, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected plugin verify | run")?;
    args.remove(0);
    let id = option(&mut args, "--id")?;
    let dir = option(&mut args, "--dir")?;
    let export = option(&mut args, "--export")?;
    let arg_val = option(&mut args, "--arg")?
        .map(|s| s.parse::<f32>())
        .transpose()?
        .unwrap_or(0.0);
    empty(&args)?;
    let mut arg = match sub.as_str() {
        "verify" => json!({"action": "verify"}),
        "run" => json!({"action": "call", "arg": arg_val}),
        _ => return Err("expected plugin verify | run".into()),
    };
    if let Some(v) = id {
        arg["id"] = json!(v);
    }
    if let Some(v) = dir {
        arg["dir"] = json!(v);
    }
    if let Some(v) = export {
        arg["export"] = json!(v);
    }
    run_batch(
        root,
        None,
        &[json!({"name": "plugin_run", "arguments": arg})],
    )
}

fn parse_vec2(raw: &str) -> Result<[f32; 2]> {
    let parts: Vec<f32> = raw
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<std::result::Result<_, _>>()?;
    let [x, z] = parts.as_slice() else {
        return Err(format!("expected X,Z pair, got {raw:?}").into());
    };
    if !x.is_finite() || !z.is_finite() {
        return Err("expected finite coordinates".into());
    }
    Ok([*x, *z])
}

fn terrain(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected terrain create | sculpt | sample | meshlets")?;
    args.remove(0);
    let save = take(&mut args, "--save");
    let id = option(&mut args, "--id")?
        .map(|s| s.parse::<u64>())
        .transpose()?;
    let preset = option(&mut args, "--preset")?;
    let file = option(&mut args, "--out")?;
    let name = option(&mut args, "--name")?;
    let size = option(&mut args, "--size")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let height = option(&mut args, "--height")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let resolution = option(&mut args, "--res")?
        .map(|s| s.parse::<u32>())
        .transpose()?;
    let seed = option(&mut args, "--seed")?
        .map(|s| s.parse::<u64>())
        .transpose()?;
    let color = option(&mut args, "--color")?
        .map(|s| parse_vec3(&s))
        .transpose()?;
    let brush = option(&mut args, "--brush")?;
    let pos = option(&mut args, "--pos")?
        .map(|s| parse_vec2(&s))
        .transpose()?;
    let radius = option(&mut args, "--radius")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let strength = option(&mut args, "--strength")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    let tolerance = option(&mut args, "--tolerance")?
        .map(|s| s.parse::<f32>())
        .transpose()?;
    empty(&args)?;

    let mut arg = match sub.as_str() {
        "create" => json!({"action": "create", "revision": 0, "id": id.unwrap_or(100)}),
        "sculpt" => json!({"action": "sculpt", "revision": 0}),
        "sample" => json!({"action": "sample"}),
        "meshlets" => json!({"action": "meshlets"}),
        _ => return Err("expected terrain create | sculpt | sample | meshlets".into()),
    };
    if sub != "create" {
        if let Some(v) = id {
            arg["id"] = json!(v);
        }
    }
    if let Some(v) = preset {
        arg["preset"] = json!(v);
    }
    if let Some(v) = file {
        arg["file"] = json!(v);
    }
    if let Some(v) = name {
        arg["name"] = json!(v);
    }
    if let Some(v) = size {
        arg["size_x"] = json!(v);
        arg["size_z"] = json!(v);
    }
    if let Some(v) = height {
        arg["max_height"] = json!(v);
    }
    if let Some(v) = resolution {
        arg["resolution"] = json!(v);
    }
    if let Some(v) = seed {
        arg["seed"] = json!(v);
    }
    if let Some(v) = color {
        arg["color"] = json!(v);
    }
    if let Some(v) = brush {
        arg["brush"] = json!(v);
    }
    if let Some(v) = pos {
        arg["position"] = json!(v);
    }
    if let Some(v) = radius {
        arg["radius"] = json!(v);
    }
    if let Some(v) = strength {
        arg["strength"] = json!(v);
    }
    if let Some(v) = tolerance {
        arg["tolerance"] = json!(v);
    }
    let mut reqs = vec![json!({"name": "terrain_create", "arguments": arg})];
    if save && matches!(sub.as_str(), "create" | "sculpt") {
        reqs.push(
            json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
        );
    }
    run_batch(root, scene_arg, &reqs)
}

fn hud(root: &Path, mut args: Vec<String>) -> Result<()> {
    let save = take(&mut args, "--save");
    match args.as_slice() {
        [a] if a == "query" && !save => run(tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?
            .arg(root)
            .arg("--hud-query")),
        [a] if a == "apply" => {
            let mode = if save { "--hud-save" } else { "--hud-check" };
            run(tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?
                .arg(root)
                .arg(mode))
        }
        [a] if a == "edit" => {
            let mut raw = String::new();
            std::io::stdin().read_to_string(&mut raw)?;
            let ops: Value = serde_json::from_str(&raw)?;
            run_batch(
                root,
                None,
                &[json!({"name": "hud_apply_tx", "arguments": {"operations": ops, "save": save}})],
            )
        }
        _ => Err("expected hud query | apply [--save] | edit [--save]".into()),
    }
}

fn preset(root: &Path, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected preset list | save | remove")?;
    args.remove(0);
    match sub.as_str() {
        "list" => {
            empty(&args)?;
            let store = load_export_presets(root)?;
            println!("{}", serde_json::to_string(&store)?);
            Ok(())
        }
        "save" => {
            let name = option(&mut args, "--name")?.ok_or("missing --name")?;
            let (target, custom_name) = match option(&mut args, "--target")? {
                Some(raw) => ExportTarget::parse_with_custom(&raw)
                    .ok_or_else(|| format!("unknown export target {raw:?}"))?,
                None => (ExportTarget::host_default(), None),
            };
            let app_name = option(&mut args, "--app-name")?
                .or(option(&mut args, "--app")?)
                .unwrap_or_else(|| "FerrixGame".into());
            let bundle_id = option(&mut args, "--bundle-id")?.unwrap_or_default();
            let version = option(&mut args, "--version")?.unwrap_or_else(|| "0.1.0".into());
            let out_dir = option(&mut args, "--out")?.unwrap_or_else(|| format!("dist/{name}"));
            let icon_path = option(&mut args, "--icon")?;
            let data_subdir = option(&mut args, "--data-dir")?;
            let include_paths = options_all(&mut args, "--include")?;
            let exclude_patterns = options_all(&mut args, "--exclude")?;
            let metadata = parse_meta(&options_all(&mut args, "--meta")?)?;
            let post_export_hook = option(&mut args, "--hook")?;
            let include_runtime = !take(&mut args, "--no-binary");
            let debug = take(&mut args, "--debug");
            empty(&args)?;
            let store = upsert_export_preset(
                root,
                ExportPreset {
                    name: name.clone(),
                    target,
                    app_name,
                    bundle_id,
                    version,
                    out_dir,
                    debug,
                    include_runtime,
                    icon_path,
                    custom: CustomExport {
                        target_name: custom_name,
                        data_subdir,
                        include_paths,
                        exclude_patterns,
                        metadata,
                        post_export_hook,
                    },
                },
            )?;
            println!(
                "{}",
                json!({"saved": name, "count": store.presets.len(), "preset": store.presets.get(&name)})
            );
            Ok(())
        }
        "remove" => {
            let name = option(&mut args, "--name")?.ok_or("missing --name")?;
            empty(&args)?;
            let store = remove_export_preset(root, &name)?;
            println!("{}", json!({"removed": name, "count": store.presets.len()}));
            Ok(())
        }
        _ => Err("expected preset list | save | remove".into()),
    }
}

fn doctor_payload(include_targets: bool) -> Result<Value> {
    let checkout = checkout_root();
    let probe = |bin: &str| {
        if let Some(path) = find_standalone_binary(bin) {
            json!({"mode": "standalone", "path": path.display().to_string()})
        } else if let Some(root) = &checkout {
            json!({"mode": "cargo_fallback", "checkout": root.display().to_string()})
        } else {
            json!({"mode": "missing"})
        }
    };
    let exe = env::current_exe().ok().map(|p| p.display().to_string());
    let mut payload = json!({
        "ferrix": exe,
        "ferrix_bin_dir": env::var_os("FERRIX_BIN_DIR").map(|s| PathBuf::from(s).display().to_string()),
        "binaries": {
            "ferrix_mcp": probe("ferrix_mcp"),
            "horror_kit": probe("horror_kit"),
        }
    });
    if include_targets {
        payload["cross_targets"] = serde_json::to_value(probe_cross_targets())?;
    }
    Ok(payload)
}

fn doctor(mut args: Vec<String>) -> Result<()> {
    let include_targets = take(&mut args, "--targets");
    empty(&args)?;
    let payload = doctor_payload(include_targets)?;
    println!("{payload}");
    Ok(())
}

fn schema_cmd(mut args: Vec<String>) -> Result<()> {
    let out_dir = PathBuf::from(option(&mut args, "--out")?.unwrap_or_else(|| "schemas".into()));
    empty(&args)?;
    let written = write_all_schemas(&out_dir)?;
    let files: Vec<String> = written
        .iter()
        .map(|p| {
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "out_dir": out_dir.display().to_string(),
            "files": files,
        }))?
    );
    Ok(())
}

fn parse_cook_target(raw: &str) -> Result<CookTarget> {
    CookTarget::parse(raw).ok_or_else(|| {
        format!("unknown target {raw:?} (expected windows-rt|linux-rt|macos|steamdeck|ios|android)")
            .into()
    })
}

fn saves_cmd(mut args: Vec<String>) -> Result<()> {
    let sub = args.first().cloned().ok_or("expected `saves test`")?;
    if sub != "test" {
        return Err(format!("unknown saves subcommand {sub:?}; expected `saves test`").into());
    }
    args.remove(0);
    let project_dir = option(&mut args, "--project")?.map(PathBuf::from);
    let dir_arg = option(&mut args, "--dir")?.map(PathBuf::from);
    let json_output = take(&mut args, "--json");
    empty(&args)?;

    let target_dir = match (project_dir, dir_arg) {
        (_, Some(d)) if d.is_absolute() => d,
        (Some(proj), Some(d)) => proj.join(d),
        (None, Some(d)) => d,
        (Some(proj), None) => proj.join("data").join("saves"),
        (None, None) => PathBuf::from("data/saves"),
    };

    let report = ferrix_platform::test_save_fixtures(&target_dir)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Save fixtures: {}/{} passed (dir={})",
            report.passed, report.total, report.directory
        );
        for item in &report.fixtures {
            if let Some(err) = &item.error {
                eprintln!("  FAIL {}: {err}", item.path);
            }
        }
    }
    if !report.all_passed() {
        return Err(format!(
            "save fixture verification failed: {} of {} failed",
            report.failed, report.total
        )
        .into());
    }
    Ok(())
}

fn cook_cmd(root: &Path, mut args: Vec<String>) -> Result<()> {
    let clean = take(&mut args, "--clean");
    let json_output = take(&mut args, "--json");
    let no_prune = take(&mut args, "--no-prune");
    let target = option(&mut args, "--target")?
        .map(|raw| parse_cook_target(&raw))
        .transpose()?;
    let recipe_version = option(&mut args, "--recipe-version")?
        .map(|raw| raw.parse::<u32>())
        .transpose()?
        .unwrap_or(DEFAULT_COOK_RECIPE_VERSION);
    empty(&args)?;

    let report = cook_project(
        root,
        &CookOptions {
            recipe_version,
            clean,
            prune: !no_prune,
            target,
        },
    )?;
    if json_output {
        print!("{}", report.to_json());
    } else {
        let short = &report.manifest_sha256[..report.manifest_sha256.len().min(12)];
        let target_label = report.target.map_or("host", CookTarget::slug);
        println!(
            "Cooked {} | cached {} | skipped {} | pruned {} (target={target_label}, recipe v{}, manifest sha256={short})",
            report.cooked, report.cached, report.skipped, report.pruned, report.recipe_version
        );
    }
    Ok(())
}

fn pack_cmd(root: &Path, mut args: Vec<String>) -> Result<()> {
    let manifest = option(&mut args, "--manifest")?.map(PathBuf::from);
    let target = option(&mut args, "--target")?
        .map(|raw| parse_cook_target(&raw))
        .transpose()?;
    let out_dir = match option(&mut args, "--out")? {
        Some(raw) => {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                env::current_dir()?.join(p)
            }
        }
        None => root.join("dist").join("steam"),
    };
    let demo = take(&mut args, "--demo");
    let json_output = take(&mut args, "--json");
    empty(&args)?;

    let report = pack_depot(&DepotPackOptions {
        project_dir: root.to_path_buf(),
        manifest,
        target,
        out_dir,
        demo,
    })?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Packed {} .pak depot(s) ({} entries, stripped_rt_only={}, demo={}) -> {}",
            report.paks.len(),
            report.total_entries,
            report.stripped_rt_only,
            report.demo,
            report.out_dir
        );
        for pak in &report.paks {
            let short = &pak.archive_sha256[..pak.archive_sha256.len().min(12)];
            println!(
                "  {}.pak: {} entries, {} B (sha256={short})",
                pak.pack_id, pak.entry_count, pak.archive_bytes
            );
        }
    }
    Ok(())
}

fn audio_sync_cmd(root: &Path, mut args: Vec<String>) -> Result<()> {
    let scripts_dir = option(&mut args, "--scripts")?.map(PathBuf::from);
    let out_dir = option(&mut args, "--out")?.map(PathBuf::from);
    let json_output = take(&mut args, "--json");
    empty(&args)?;

    let report = sync_audio_dialogue(&AudioSyncOptions {
        project_dir: root.to_path_buf(),
        scripts_dir,
        out_dir,
    })?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Audio sync: {} script(s), {} line(s), {} mimicry slot(s)",
            report.scripts_processed, report.total_lines, report.total_mimic_lines
        );
        for tbl in &report.tables {
            println!(
                "  {} -> {} ({} lines, {:.2}s)",
                tbl.source_script, tbl.output_path, tbl.line_count, tbl.total_duration_secs
            );
        }
    }
    Ok(())
}

fn check_cmd(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let strict = take(&mut args, "--strict");
    let demo = take(&mut args, "--demo");
    let json_output = take(&mut args, "--json");
    let target = option(&mut args, "--target")?
        .map(|raw| parse_cook_target(&raw))
        .transpose()?;
    empty(&args)?;

    if !strict && !demo && target.is_none() {
        let mut cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
        cmd.arg(root);
        if let Some(s) = scene_arg {
            cmd.args(["--scene", s]);
        }
        cmd.arg("--validate");
        return run(&mut cmd);
    }

    let mut report = validate_project_strict(root, scene_arg.map(Path::new), demo, target);

    // Also run the standard scene/HUD/script validator via `ferrix_mcp --validate`.
    let mut base_cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
    base_cmd.arg(root);
    if let Some(s) = scene_arg {
        base_cmd.args(["--scene", s]);
    }
    base_cmd.arg("--validate");
    let base_out = base_cmd.output()?;
    if !base_out.status.success() {
        let stderr = String::from_utf8_lossy(&base_out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&base_out.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("ferrix_mcp --validate exited with {}", base_out.status)
        };
        report.push(ValidationFinding {
            gate: ValidationGate::ReferenceIntegrity,
            severity: FindingSeverity::Error,
            path_or_id: scene_arg.unwrap_or("project").to_owned(),
            message: format!("base validation failed: {detail}"),
        });
    }

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Strict check: ok={} (scenes={}, errors={}, warnings={})",
            report.ok, report.scenes_checked, report.error_count, report.warning_count
        );
        for f in &report.findings {
            let sev = match f.severity {
                FindingSeverity::Error => "ERROR",
                FindingSeverity::Warning => "WARN",
            };
            eprintln!(
                "  [{sev}] [{}] {}: {}",
                f.gate.as_str(),
                f.path_or_id,
                f.message
            );
        }
    }

    if !report.ok {
        return Err(format!(
            "strict release validation failed with {} error(s)",
            report.error_count
        )
        .into());
    }
    Ok(())
}

fn package_cmd(root: &Path, mut args: Vec<String>) -> Result<()> {
    let format = match option(&mut args, "--format")? {
        Some(raw) => PackageFormat::parse(&raw).ok_or_else(|| {
            format!("unknown package format {raw:?} (use homebrew|winget|deb|all)")
        })?,
        None => PackageFormat::All,
    };
    let out_dir = match option(&mut args, "--out")? {
        Some(raw) => {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                env::current_dir()?.join(p)
            }
        }
        None => root.join("dist").join("packages"),
    };
    let version = option(&mut args, "--version")?;
    let sign_dry_run = take(&mut args, "--sign-dry-run");
    let json_output = take(&mut args, "--json");
    empty(&args)?;

    let report = package_release(&PackageOptions {
        project_dir: root.to_path_buf(),
        out_dir,
        format,
        version,
        metadata_override: None,
        signing: sign_dry_run.then(SigningConfig::default_dry_run_preset),
        include_cross_matrix: true,
    })?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let short = &report.manifest_sha256[..report.manifest_sha256.len().min(12)];
        let signing_note = report.signing_plan.as_ref().map_or_else(
            || "signing=disabled".to_owned(),
            |plan| format!("signing_dry_run={} steps", plan.steps.len()),
        );
        println!(
            "Packaged {} v{} ({}) -> {} ({} files, {signing_note}, manifest sha256={short})",
            report.package_slug,
            report.version,
            report.format.slug(),
            report.out_dir.display(),
            report.files.len(),
        );
    }
    Ok(())
}

fn default_install_dir() -> Result<PathBuf> {
    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        return Ok(PathBuf::from(home).join(".local").join("bin"));
    }
    Err("could not determine home directory; pass --dir <path>".into())
}

fn cargo_build_binary(
    package: &str,
    bin_name: &str,
    features: &[&str],
    no_default_features: bool,
    debug: bool,
) -> Result<PathBuf> {
    let mut build = cargo_in_checkout("build", package)?;
    build.arg("--message-format=json-render-diagnostics");
    if no_default_features {
        build.arg("--no-default-features");
    }
    if !features.is_empty() {
        build.arg("--features").arg(features.join(","));
    }
    if !debug {
        build.arg("--release");
    }
    build.args(["--bin", bin_name]);
    let result = build.output()?;
    std::io::stderr().write_all(&result.stderr)?;
    if !result.status.success() {
        return Err(format!("build failed for {bin_name}").into());
    }
    result
        .stdout
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|v| v["target"]["name"] == bin_name && v["executable"].is_string())
        .and_then(|v| v["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("missing built binary for {bin_name}").into())
}

fn install(mut args: Vec<String>) -> Result<()> {
    let dir = match option(&mut args, "--dir")? {
        Some(raw) => {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                env::current_dir()?.join(p)
            }
        }
        None => default_install_dir()?,
    };
    let debug = take(&mut args, "--debug");
    empty(&args)?;
    fs::create_dir_all(&dir)?;

    let targets: [(&str, &str, &[&str], bool); 3] = [
        ("ferrix_cli", "ferrix", &[], false),
        ("ferrix_mcp", "ferrix_mcp", &[], false),
        ("horror_kit", "horror_kit", &[], true),
    ];

    let mut installed = Vec::new();
    for (pkg, bin, feats, no_default) in targets {
        let src = cargo_build_binary(pkg, bin, feats, no_default, debug)?;
        let dst = dir.join(exe_name(bin));
        let tmp = dir.join(format!(".{}.tmp", exe_name(bin)));
        fs::copy(&src, &tmp)?;
        fs::rename(&tmp, &dst)?;
        installed.push(json!({"name": bin, "path": dst.display().to_string()}));
    }

    println!(
        "{}",
        json!({
            "installed_dir": dir.display().to_string(),
            "profile": if debug { "debug" } else { "release" },
            "binaries": installed,
        })
    );
    Ok(())
}

fn sculpt_cmd(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected sculpt create|stroke|dyntopo|remesh|unwrap|export|info")?;
    args.remove(0);
    let save = take(&mut args, "--save");
    let name = option(&mut args, "--name")?.ok_or("missing --name")?;
    let mut req = json!({"action": sub, "name": name});
    if let Some(v) = option(&mut args, "--shape")? {
        req["shape"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--subdivide")? {
        req["subdivide"] = json!(v.parse::<u8>()?);
    }
    if let Some(v) = option(&mut args, "--size")? {
        req["size"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--height")? {
        req["height"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--brush")? {
        req["brush"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--center")? {
        req["center"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--delta")? {
        req["delta"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--radius")? {
        req["radius"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--strength")? {
        req["strength"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--max-edge")? {
        req["max_edge_length"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--voxel")? {
        req["voxel_size"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--out")? {
        req["out_path"] = json!(v);
    }
    let spawned = if let Some(v) = option(&mut args, "--spawn")? {
        req["spawn_id"] = json!(v.parse::<u64>()?);
        req["revision"] = json!(0);
        true
    } else {
        false
    };
    if let Some(v) = option(&mut args, "--pos")? {
        req["pos"] = json!(parse_vec3(&v)?);
    }
    empty(&args)?;
    let mut batch = vec![json!({"name": "sculpt_mesh", "arguments": req})];
    if save && spawned {
        batch.push(
            json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
        );
    }
    run_batch(root, scene_arg, &batch)
}

fn rig_cmd(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected rig init|add-bone|auto-weight|paint-weight|export-glb|info")?;
    args.remove(0);
    let action = sub.replace('-', "_");
    let save = take(&mut args, "--save");
    let name = option(&mut args, "--name")?.ok_or("missing --name")?;
    let mut req = json!({"action": action, "name": name});
    if let Some(v) = option(&mut args, "--bone")? {
        req["bone_name"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--bone-index")? {
        req["bone_index"] = json!(v.parse::<u16>()?);
    }
    if let Some(v) = option(&mut args, "--parent")? {
        req["parent"] = json!(v.parse::<usize>()?);
    }
    if let Some(v) = option(&mut args, "--head")? {
        req["head"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--tail")? {
        req["tail"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--iterations")? {
        req["iterations"] = json!(v.parse::<usize>()?);
    }
    if let Some(v) = option(&mut args, "--op")? {
        req["op"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--center")? {
        req["center"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--radius")? {
        req["radius"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--strength")? {
        req["strength"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--value")? {
        req["value"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--out")? {
        req["out_path"] = json!(v);
    }
    let spawned = if let Some(v) = option(&mut args, "--spawn")? {
        req["spawn_id"] = json!(v.parse::<u64>()?);
        req["revision"] = json!(0);
        true
    } else {
        false
    };
    if let Some(v) = option(&mut args, "--pos")? {
        req["pos"] = json!(parse_vec3(&v)?);
    }
    empty(&args)?;
    let mut batch = vec![json!({"name": "rig_mesh", "arguments": req})];
    if save && spawned {
        batch.push(
            json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
        );
    }
    run_batch(root, scene_arg, &batch)
}

fn ik_cmd(root: &Path, scene_arg: Option<&str>, mut args: Vec<String>) -> Result<()> {
    let sub = args
        .first()
        .cloned()
        .ok_or("expected ik solve-two-bone|solve-fabrik|key-bone|bake-glb|dope-sheet")?;
    args.remove(0);
    let action = sub.replace('-', "_");
    let save = take(&mut args, "--save");
    let mut req = json!({"action": action});
    if let Some(v) = option(&mut args, "--name")? {
        req["name"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--clip")? {
        req["clip_name"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--root")? {
        req["root"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--target")? {
        req["target"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--pole")? {
        req["pole"] = json!(parse_vec3(&v)?);
    }
    if let Some(v) = option(&mut args, "--upper-len")? {
        req["upper_len"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--lower-len")? {
        req["lower_len"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--bone-index")? {
        req["bone_index"] = json!(v.parse::<usize>()?);
    }
    if let Some(v) = option(&mut args, "--time")? {
        req["time"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--easing")? {
        req["easing"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--fps")? {
        req["fps"] = json!(v.parse::<f32>()?);
    }
    if let Some(v) = option(&mut args, "--out")? {
        req["out_path"] = json!(v);
    }
    if let Some(v) = option(&mut args, "--entity")? {
        req["entity_id"] = json!(v.parse::<u64>()?);
    }
    if let Some(v) = option(&mut args, "--scale")? {
        req["retime_scale"] = json!(v.parse::<f32>()?);
        req["revision"] = json!(0);
    }
    if let Some(v) = option(&mut args, "--offset")? {
        req["retime_offset"] = json!(v.parse::<f32>()?);
        req["revision"] = json!(0);
    }
    let spawned = if let Some(v) = option(&mut args, "--spawn")? {
        req["spawn_id"] = json!(v.parse::<u64>()?);
        req["revision"] = json!(0);
        true
    } else {
        false
    };
    if let Some(v) = option(&mut args, "--pos")? {
        req["pos"] = json!(parse_vec3(&v)?);
    }
    empty(&args)?;
    let mut batch = vec![json!({"name": "ik_animate", "arguments": req})];
    if save && (spawned || req.get("retime_scale").is_some() || req.get("retime_offset").is_some())
    {
        batch.push(
            json!({"name": "scene_diff_sync", "arguments": {"action": "save", "revision": 1}}),
        );
    }
    run_batch(root, scene_arg, &batch)
}

fn validate_open_view(view: Option<&str>) -> Result<()> {
    match view {
        Some("scene") => Ok(()),
        None => Err(
            "expected `open scene` (GPUI editor views were removed; use `ferrix play` / `ferrix open scene`, `ferrix scene render`, `ferrix mcp`, or Blender 5.0)"
                .into(),
        ),
        Some(v @ ("editor" | "ui" | "code" | "assets" | "timeline")) => Err(format!(
            "`ferrix open {v}` was removed with the GPUI editor; use `ferrix play` / `ferrix open scene`, `ferrix scene render`, `ferrix mcp`, or Blender 5.0 instead"
        )
        .into()),
        Some(v) => Err(format!("unknown view {v:?}; expected `scene`").into()),
    }
}

#[allow(clippy::too_many_lines)]
pub fn execute(mut args: Vec<String>) -> Result<()> {
    let action = args.remove(0);
    if action == "tools" {
        let with_blender = take(&mut args, "--with-blender");
        empty(&args)?;
        let mut cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
        cmd.args([".", "--tools"]);
        if with_blender {
            cmd.arg("--with-blender");
        }
        return run(&mut cmd);
    }
    if action == "doctor" {
        return doctor(args);
    }
    if action == "schema" {
        return schema_cmd(args);
    }
    if action == "install" {
        return install(args);
    }
    if action == "blender" {
        return blender_cmd(args);
    }
    if action == "saves" {
        return saves_cmd(args);
    }
    if matches!(action.as_str(), "open" | "play") {
        return play_workflow(action == "open", args);
    }
    let root = PathBuf::from(option(&mut args, "--project")?.ok_or("missing --project")?)
        .canonicalize()?;
    let scene_arg = option(&mut args, "--scene")?;
    let scene_path = match &scene_arg {
        Some(s) => {
            let p = PathBuf::from(s);
            if p.is_absolute() { p } else { root.join(p) }
        }
        None => ferrix_cli::resolve_main_scene(&root),
    };
    if !matches!(
        action.as_str(),
        "preset" | "plugin" | "cook" | "pack" | "audio-sync" | "package" | "release"
    ) && !scene_path.is_file()
    {
        return Err(format!("missing {}", scene_path.display()).into());
    }
    match action.as_str() {
        "preset" => preset(&root, args),
        "cook" => cook_cmd(&root, args),
        "pack" => pack_cmd(&root, args),
        "audio-sync" => audio_sync_cmd(&root, args),
        "package" | "release" => package_cmd(&root, args),
        "plugin" => plugin_cmd(&root, args),
        "anim" => anim(&root, scene_arg.as_deref(), args),
        "material" => material(&root, scene_arg.as_deref(), args),
        "terrain" => terrain(&root, scene_arg.as_deref(), args),
        "sculpt" => sculpt_cmd(&root, scene_arg.as_deref(), args),
        "rig" => rig_cmd(&root, scene_arg.as_deref(), args),
        "ik" => ik_cmd(&root, scene_arg.as_deref(), args),
        "hud" => hud(&root, args),
        "check" => check_cmd(&root, scene_arg.as_deref(), args),
        "scene" => scene(&root, scene_arg.as_deref(), args),
        "prefab" => prefab(&root, scene_arg.as_deref(), args),
        "mesh" => mesh(&root, scene_arg.as_deref(), args),
        "mcp" => {
            let mcp_args = build_mcp_args(&root, scene_arg.as_deref(), args)?;
            let mut cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
            cmd.args(&mcp_args);
            run(&mut cmd)
        }
        "play-test" => {
            let script = option(&mut args, "--script")?;
            let pov = option(&mut args, "--pov")?;
            empty(&args)?;
            let mut cmd = tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?;
            cmd.arg(&root);
            if let Some(s) = &scene_arg {
                cmd.args(["--scene", s]);
            }
            if let Some(p) = pov {
                let abs = env::current_dir()?.join(p);
                cmd.arg("--pov").arg(abs);
            }
            cmd.arg("--play-test");
            if let Some(script_path) = script {
                let bytes = std::fs::read(script_path)?;
                let mut child = cmd.stdin(Stdio::piped()).spawn()?;
                child
                    .stdin
                    .take()
                    .ok_or("missing stdin")?
                    .write_all(&bytes)?;
                let status = child.wait()?;
                if !status.success() {
                    return Err(format!("play-test failed ({status})").into());
                }
                Ok(())
            } else {
                cmd.stdin(Stdio::null());
                run(&mut cmd)
            }
        }
        "build" => build_project(&root, args),
        _ => Err("unknown workflow".into()),
    }
}

fn play_workflow(is_open: bool, mut args: Vec<String>) -> Result<()> {
    let project_arg = option(&mut args, "--project")?;
    let scene_arg = option(&mut args, "--scene")?;
    let pak_args = options_all(&mut args, "--pak")?;
    let pak_dir_arg = option(&mut args, "--pak-dir")?;

    if is_open {
        let view = args.first().cloned();
        validate_open_view(view.as_deref())?;
        args.remove(0);
    }

    let has_paks = !pak_args.is_empty() || pak_dir_arg.is_some();
    let root = match project_arg {
        Some(raw) => Some(PathBuf::from(raw).canonicalize()?),
        None if has_paks => None,
        None => return Err("missing --project".into()),
    };

    if has_paks {
        return play_from_paks(
            root.as_deref(),
            scene_arg.as_deref(),
            &pak_args,
            pak_dir_arg.as_deref(),
            args,
        );
    }

    let root = root.ok_or("missing --project")?;
    let scene_path = match &scene_arg {
        Some(s) => {
            let p = PathBuf::from(s);
            if p.is_absolute() { p } else { root.join(p) }
        }
        None => ferrix_cli::resolve_main_scene(&root),
    };
    if !scene_path.is_file() {
        return Err(format!("missing {}", scene_path.display()).into());
    }
    play_scene(&root, &scene_path, args)
}

#[derive(Debug, PartialEq, Eq)]
struct PlayInvocation {
    dev_overlay: bool,
    forwarded_args: Vec<String>,
}

const fn timeline_cli_value(state: TimelineState) -> &'static str {
    match state {
        TimelineState::All => "all",
        TimelineState::Past => "past",
        TimelineState::Present => "present",
        TimelineState::Ash => "ash",
        TimelineState::DoubleExposure => "double_exposure",
    }
}

fn resolve_flags_path(root: Option<&Path>, raw: &str) -> Result<PathBuf> {
    if raw.trim().is_empty() {
        return Err("empty value for --flags".into());
    }
    let candidate = PathBuf::from(raw);
    if candidate.is_absolute() {
        if candidate.is_file() {
            return Ok(candidate);
        }
        return Err(format!("missing --flags file {}", candidate.display()).into());
    }
    if let Some(proj) = root {
        let in_project = proj.join(&candidate);
        if in_project.is_file() {
            return Ok(in_project);
        }
    }
    let in_cwd = env::current_dir()?.join(&candidate);
    if in_cwd.is_file() {
        return Ok(in_cwd);
    }
    if let Some(proj) = root {
        return Err(format!(
            "missing --flags file {raw:?} (checked {} and {})",
            proj.join(&candidate).display(),
            in_cwd.display()
        )
        .into());
    }
    Err(format!(
        "missing --flags file {raw:?} (checked {})",
        in_cwd.display()
    )
    .into())
}

fn resolve_pak_path(root: Option<&Path>, raw: &str, expect_dir: bool) -> Result<PathBuf> {
    let flag_name = if expect_dir { "--pak-dir" } else { "--pak" };
    if raw.trim().is_empty() {
        return Err(format!("empty value for {flag_name}").into());
    }
    let matches_kind = |p: &Path| if expect_dir { p.is_dir() } else { p.is_file() };
    let candidate = PathBuf::from(raw);
    if candidate.is_absolute() {
        if matches_kind(&candidate) {
            return Ok(candidate.canonicalize()?);
        }
        return Err(format!("missing {flag_name} path {}", candidate.display()).into());
    }
    let in_cwd = env::current_dir()?.join(&candidate);
    if matches_kind(&in_cwd) {
        return Ok(in_cwd.canonicalize()?);
    }
    if let Some(proj) = root {
        let in_project = proj.join(&candidate);
        if matches_kind(&in_project) {
            return Ok(in_project.canonicalize()?);
        }
    }
    Err(format!("missing {flag_name} path {raw:?}").into())
}

fn parse_play_args(root: Option<&Path>, mut args: Vec<String>) -> Result<PlayInvocation> {
    let state_arg = option(&mut args, "--state")?;
    let spawn_arg = option(&mut args, "--spawn")?;
    let flags_arg = option(&mut args, "--flags")?;
    let capture_out_arg = option(&mut args, "--capture-out")?;
    let dev_overlay = take(&mut args, "--dev-overlay");

    let mut forwarded_args = Vec::new();
    if let Some(raw_state) = state_arg {
        let parsed = TimelineState::parse(&raw_state).ok_or_else(|| {
            format!("invalid --state {raw_state:?} (expected all|past|present|ash|double_exposure)")
        })?;
        forwarded_args.push("--state".into());
        forwarded_args.push(timeline_cli_value(parsed).into());
    }
    if let Some(spawn_id) = spawn_arg {
        if spawn_id.trim().is_empty() {
            return Err("empty value for --spawn".into());
        }
        forwarded_args.push("--spawn".into());
        forwarded_args.push(spawn_id);
    }
    if let Some(raw_flags) = flags_arg {
        let resolved = resolve_flags_path(root, &raw_flags)?;
        forwarded_args.push("--flags".into());
        forwarded_args.push(resolved.display().to_string());
    }
    if let Some(raw_capture) = capture_out_arg {
        if raw_capture.trim().is_empty() {
            return Err("empty value for --capture-out".into());
        }
        let path = PathBuf::from(&raw_capture);
        let resolved = if path.is_absolute() {
            path
        } else {
            env::current_dir()?.join(path)
        };
        forwarded_args.push("--capture-out".into());
        forwarded_args.push(resolved.display().to_string());
    }
    if dev_overlay {
        forwarded_args.push("--dev-overlay".into());
    }

    for flag_arg in args {
        if matches!(
            flag_arg.as_str(),
            "--mute" | "--smoke-test" | "--upscale" | "--horror" | "--uncapped" | "--bench-frames"
        ) {
            forwarded_args.push(flag_arg);
        } else {
            return Err(format!("unknown play option: {flag_arg}").into());
        }
    }

    Ok(PlayInvocation {
        dev_overlay,
        forwarded_args,
    })
}

fn build_pak_play_invocation(
    root: Option<&Path>,
    scene_arg: Option<&str>,
    pak_args: &[String],
    pak_dir_arg: Option<&str>,
    args: Vec<String>,
) -> Result<PlayInvocation> {
    let mut forwarded = Vec::new();
    if let Some(raw_dir) = pak_dir_arg {
        let resolved_dir = resolve_pak_path(root, raw_dir, true)?;
        forwarded.push("--pak-dir".into());
        forwarded.push(resolved_dir.display().to_string());
    }
    for raw_pak in pak_args {
        let resolved_pak = resolve_pak_path(root, raw_pak, false)?;
        forwarded.push("--pak".into());
        forwarded.push(resolved_pak.display().to_string());
    }
    if let Some(scene_rel) = scene_arg {
        if scene_rel.trim().is_empty() {
            return Err("empty value for --scene".into());
        }
        forwarded.push("--scene".into());
        forwarded.push(scene_rel.to_owned());
    }
    let parsed = parse_play_args(root, args)?;
    forwarded.extend(parsed.forwarded_args);
    Ok(PlayInvocation {
        dev_overlay: parsed.dev_overlay,
        forwarded_args: forwarded,
    })
}

fn play_tool_cmd(dev_overlay: bool) -> Result<Command> {
    if !dev_overlay {
        return tool_cmd("horror_kit", "horror_kit", &[]);
    }
    if let Some(bin) = env::var_os("FERRIX_DEV_OVERLAY_BIN") {
        let candidate = PathBuf::from(bin);
        if candidate.is_file() {
            return Ok(Command::new(candidate));
        }
    }
    if checkout_root().is_some() {
        let mut cmd = cargo_in_checkout("run", "horror_kit")?;
        cmd.args(["--release", "--features", "dev-overlay", "--"]);
        return Ok(cmd);
    }
    if let Some(bin) = find_standalone_binary("horror_kit") {
        return Ok(Command::new(bin));
    }
    Err(
        "`--dev-overlay` requires a source checkout (`cargo run -p horror_kit --features dev-overlay`) or `FERRIX_DEV_OVERLAY_BIN` pointing to a dev-overlay-enabled `horror_kit` binary"
            .into(),
    )
}

fn play_scene(root: &Path, scene_path: &Path, args: Vec<String>) -> Result<()> {
    let invocation = parse_play_args(Some(root), args)?;
    let mut cmd = play_tool_cmd(invocation.dev_overlay)?;
    cmd.arg("--scene")
        .arg(scene_path)
        .args(&invocation.forwarded_args);
    run(&mut cmd)
}

fn play_from_paks(
    root: Option<&Path>,
    scene_arg: Option<&str>,
    pak_args: &[String],
    pak_dir_arg: Option<&str>,
    args: Vec<String>,
) -> Result<()> {
    let invocation = build_pak_play_invocation(root, scene_arg, pak_args, pak_dir_arg, args)?;
    let mut cmd = play_tool_cmd(invocation.dev_overlay)?;
    cmd.args(&invocation.forwarded_args);
    run(&mut cmd)
}

#[allow(clippy::too_many_lines)]
fn build_project(root: &Path, mut args: Vec<String>) -> Result<()> {
    let preset_name = option(&mut args, "--preset")?;
    let loaded_preset = if let Some(name) = preset_name.as_deref() {
        let store = load_export_presets(root)?;
        Some(
            store
                .presets
                .get(name)
                .cloned()
                .ok_or_else(|| format!("unknown export preset {name:?}"))?,
        )
    } else {
        None
    };

    let output = option(&mut args, "--out")?
        .or_else(|| {
            loaded_preset
                .as_ref()
                .map(|p| p.out_dir.clone())
                .filter(|s| !s.is_empty())
        })
        .ok_or("missing --out (new directory) or preset out_dir")?;
    let target = option(&mut args, "--target")?.or_else(|| {
        loaded_preset.as_ref().map(|p| {
            if p.target == ExportTarget::Custom {
                format!(
                    "custom:{}",
                    p.custom.target_name.as_deref().unwrap_or("custom")
                )
            } else {
                p.target.slug().to_owned()
            }
        })
    });
    let app_name = option(&mut args, "--name")?
        .or_else(|| loaded_preset.as_ref().map(|p| p.app_name.clone()))
        .unwrap_or_else(|| "FerrixGame".into());
    let bundle_id = option(&mut args, "--bundle-id")?.or_else(|| {
        loaded_preset
            .as_ref()
            .map(|p| p.bundle_id.clone())
            .filter(|s| !s.is_empty())
    });
    let version = option(&mut args, "--version")?.or_else(|| {
        loaded_preset
            .as_ref()
            .map(|p| p.version.clone())
            .filter(|s| !s.is_empty())
    });
    let icon = option(&mut args, "--icon")?
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.icon_path.clone()));
    let data_dir = option(&mut args, "--data-dir")?.or_else(|| {
        loaded_preset
            .as_ref()
            .and_then(|p| p.custom.data_subdir.clone())
    });
    let mut includes = loaded_preset
        .as_ref()
        .map(|p| p.custom.include_paths.clone())
        .unwrap_or_default();
    includes.extend(options_all(&mut args, "--include")?);
    let mut excludes = loaded_preset
        .as_ref()
        .map(|p| p.custom.exclude_patterns.clone())
        .unwrap_or_default();
    excludes.extend(options_all(&mut args, "--exclude")?);
    let mut metadata = loaded_preset
        .as_ref()
        .map(|p| p.custom.metadata.clone())
        .unwrap_or_default();
    metadata.extend(parse_meta(&options_all(&mut args, "--meta")?)?);
    let hook = option(&mut args, "--hook")?.or_else(|| {
        loaded_preset
            .as_ref()
            .and_then(|p| p.custom.post_export_hook.clone())
    });
    let no_binary = take(&mut args, "--no-binary")
        || loaded_preset.as_ref().is_some_and(|p| !p.include_runtime);
    let debug = take(&mut args, "--debug") || loaded_preset.as_ref().is_some_and(|p| p.debug);
    let rebuild = take(&mut args, "--rebuild");
    empty(&args)?;

    let out = {
        let p = PathBuf::from(&output);
        if p.is_absolute() {
            p
        } else {
            env::current_dir()?.join(p)
        }
    };
    if out.try_exists()? {
        return Err("choose a new output directory".into());
    }
    run(tool_cmd("ferrix_mcp", "ferrix_mcp", &[])?
        .arg(root)
        .arg("--validate"))?;

    let binary = if no_binary {
        None
    } else if let Some(prebuilt) = (!rebuild)
        .then(|| find_standalone_binary("horror_kit"))
        .flatten()
    {
        Some(prebuilt)
    } else {
        Some(cargo_build_binary(
            "horror_kit",
            "horror_kit",
            &[],
            true,
            debug,
        )?)
    };

    std::fs::create_dir_all(out.parent().ok_or("invalid output")?)?;
    std::fs::create_dir(&out)?;
    let mut export_args = vec![
        "export".into(),
        "--project".into(),
        root.to_str().ok_or("invalid project path")?.into(),
        "--out".into(),
        out.to_str().ok_or("invalid output path")?.into(),
        "--name".into(),
        app_name,
    ];
    if let Some(bin) = binary {
        export_args.push("--binary".into());
        export_args.push(bin.to_str().ok_or("invalid binary path")?.into());
    }
    if let Some(t) = target {
        export_args.push("--target".into());
        export_args.push(t);
    }
    if let Some(bid) = bundle_id {
        export_args.push("--bundle-id".into());
        export_args.push(bid);
    }
    if let Some(ver) = version {
        export_args.push("--version".into());
        export_args.push(ver);
    }
    if let Some(ic) = icon {
        export_args.push("--icon".into());
        export_args.push(ic);
    }
    if let Some(dd) = data_dir {
        export_args.push("--data-dir".into());
        export_args.push(dd);
    }
    for inc in includes {
        export_args.push("--include".into());
        export_args.push(inc);
    }
    for exc in excludes {
        export_args.push("--exclude".into());
        export_args.push(exc);
    }
    for (k, v) in metadata {
        export_args.push("--meta".into());
        export_args.push(format!("{k}={v}"));
    }
    if let Some(h) = hook {
        export_args.push("--hook".into());
        export_args.push(h);
    }
    super::cmd_export(&export_args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_cli::{ProjectTemplate, create_project};

    #[test]
    fn cli_cook_and_package_and_doctor_targets_work_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        create_project(&proj, "DemoCli", ProjectTemplate::Starter, "0.2.0").unwrap();
        fs::write(proj.join("assets/hero.glb"), b"glb-bytes").unwrap();

        execute(vec![
            "cook".into(),
            "--project".into(),
            proj.display().to_string(),
            "--json".into(),
        ])
        .unwrap();
        assert!(proj.join(ferrix_storage::COOK_MANIFEST_REL).is_file());

        execute(vec![
            "cook".into(),
            "--project".into(),
            proj.display().to_string(),
            "--clean".into(),
        ])
        .unwrap();

        let pkg_out = tmp.path().join("pkg_out");
        execute(vec![
            "package".into(),
            "--project".into(),
            proj.display().to_string(),
            "--format".into(),
            "all".into(),
            "--out".into(),
            pkg_out.display().to_string(),
            "--version".into(),
            "1.0.0".into(),
            "--sign-dry-run".into(),
            "--json".into(),
        ])
        .unwrap();
        assert!(pkg_out.join("homebrew/democli.rb").is_file());
        assert!(pkg_out.join("winget/Ferrix.Democli.yaml").is_file());
        assert!(pkg_out.join("signing_plan.ron").is_file());
        assert!(pkg_out.join("package_manifest.ron").is_file());

        // `release` alias works identically and invalid format is rejected.
        let rel_out = tmp.path().join("rel_out");
        execute(vec![
            "release".into(),
            "--project".into(),
            proj.display().to_string(),
            "--format".into(),
            "homebrew".into(),
            "--out".into(),
            rel_out.display().to_string(),
        ])
        .unwrap();
        assert!(rel_out.join("homebrew/democli.rb").is_file());

        assert!(
            execute(vec![
                "package".into(),
                "--project".into(),
                proj.display().to_string(),
                "--format".into(),
                "invalid-format".into(),
                "--out".into(),
                tmp.path().join("bad_out").display().to_string(),
            ])
            .is_err()
        );

        // `doctor --targets` succeeds cleanly and rejects unknown flags.
        execute(vec!["doctor".into(), "--targets".into()]).unwrap();
        assert!(execute(vec!["doctor".into(), "--bogus".into()]).is_err());
    }

    #[test]
    fn open_rejects_removed_gpui_views_and_routes_scene_to_play() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("open_demo");
        create_project(&proj, "OpenDemo", ProjectTemplate::Starter, "0.2.0").unwrap();
        let proj_str = proj.display().to_string();

        for removed_view in ["editor", "ui", "code", "assets", "timeline"] {
            for target_proj in [
                proj_str.clone(),
                tmp.path().join("nonexistent_proj").display().to_string(),
            ] {
                let err = execute(vec![
                    "open".into(),
                    removed_view.into(),
                    "--project".into(),
                    target_proj,
                ])
                .unwrap_err()
                .to_string();
                assert!(
                    err.contains("ferrix play")
                        && err.contains("ferrix scene render")
                        && err.contains("ferrix mcp")
                        && err.contains("Blender 5.0"),
                    "expected migration guidance for `{removed_view}`, got: {err}"
                );
            }
        }

        // `open scene` routes into `play_scene`, validating play options without invoking a removed editor.
        let err = execute(vec![
            "open".into(),
            "scene".into(),
            "--project".into(),
            proj_str.clone(),
            "--invalid-flag".into(),
        ])
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("unknown play option"),
            "unexpected error: {err}"
        );

        assert!(
            execute(vec![
                "open".into(),
                "unknown".into(),
                "--project".into(),
                proj_str,
            ])
            .is_err()
        );
    }

    #[test]
    fn install_rejects_with_editor_and_doctor_omits_removed_editor() {
        let err = execute(vec!["install".into(), "--with-editor".into()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--with-editor"),
            "expected rejected `--with-editor`, got: {err}"
        );

        let payload = doctor_payload(false).unwrap();
        let binaries = payload["binaries"].as_object().unwrap();
        assert!(binaries.contains_key("ferrix_mcp"));
        assert!(binaries.contains_key("horror_kit"));
        assert!(!binaries.contains_key("ferrix_editor"));
    }

    #[test]
    fn blender_cli_subcommands_and_mcp_with_blender_flags_validate_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let addons = tmp.path().join("addons");
        let proj = tmp.path().join("empty_proj");
        create_project(&proj, "BlenderCliTest", ProjectTemplate::Empty, "0.2.0").unwrap();

        execute(vec!["blender".into(), "status".into()]).unwrap();
        execute(vec![
            "blender".into(),
            "doctor".into(),
            "--json".into(),
            "--dir".into(),
            addons.display().to_string(),
        ])
        .unwrap();
        execute(vec![
            "blender".into(),
            "install".into(),
            "--dir".into(),
            addons.display().to_string(),
        ])
        .unwrap();
        assert!(addons.join("ferrix_blender/__init__.py").is_file());

        // Project with zero .blend files exports cleanly as a no-op.
        execute(vec![
            "blender".into(),
            "export".into(),
            "--project".into(),
            proj.display().to_string(),
            "--changed".into(),
            "--json".into(),
        ])
        .unwrap();

        // Reject invalid blender subcommand and missing --tool / bad JSON --args.
        assert!(execute(vec!["blender".into(), "bogus".into()]).is_err());
        assert!(execute(vec!["blender".into(), "exec".into()]).is_err());
        assert!(
            execute(vec![
                "blender".into(),
                "exec".into(),
                "--tool".into(),
                "blender_scene".into(),
                "--args".into(),
                "{bad-json".into(),
            ])
            .is_err()
        );

        // `ferrix mcp` forwards `--with-blender` and Blender bridge flags to `ferrix_mcp`.
        let forwarded = build_mcp_args(
            &proj,
            Some("scenes/main.ron"),
            vec![
                "--with-blender".into(),
                "--blender-blend".into(),
                "art/level.blend".into(),
                "--blender-headless".into(),
                "--blender-save".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            forwarded,
            vec![
                proj.display().to_string(),
                "--scene".to_owned(),
                "scenes/main.ron".to_owned(),
                "--with-blender".to_owned(),
                "--blender-blend".to_owned(),
                "art/level.blend".to_owned(),
                "--blender-headless".to_owned(),
                "--blender-save".to_owned(),
            ]
        );
        assert!(build_mcp_args(&proj, None, vec!["--unknown-flag".into()]).is_err());
    }

    #[test]
    fn schema_command_writes_all_six_draft_2020_12_schemas() {
        let tmp = tempfile::tempdir().unwrap();
        let out_dir = tmp.path().join("schemas");
        execute(vec![
            "schema".into(),
            "--out".into(),
            out_dir.display().to_string(),
        ])
        .unwrap();

        for file in ferrix_scene::schemas::SCHEMA_FILES {
            let path = out_dir.join(file);
            assert!(path.is_file(), "expected schema file {}", path.display());
            let raw = fs::read_to_string(&path).unwrap();
            let parsed: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                parsed.get("$schema").and_then(Value::as_str),
                Some(ferrix_scene::schemas::JSON_SCHEMA_DRAFT_2020_12),
                "schema {file} must advertise Draft 2020-12"
            );
            assert!(
                parsed.get("properties").is_some_and(Value::is_object),
                "schema {file} must define top-level properties"
            );
        }

        // Missing value for `--out` and unexpected extra args must fail.
        assert!(execute(vec!["schema".into(), "--out".into()]).is_err());
        assert!(execute(vec!["schema".into(), "--bogus".into()]).is_err());
    }

    #[test]
    fn play_args_parse_and_dev_overlay_command_wiring() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("phase3_play_parse");
        create_project(&proj, "Phase3Play", ProjectTemplate::Starter, "0.2.0").unwrap();
        let flags_rel = "data/saves/test_ep02.ron";
        let flags_abs = proj.join(flags_rel);
        fs::create_dir_all(flags_abs.parent().unwrap()).unwrap();
        fs::write(&flags_abs, "(version: 1, slot: \"test_ep02\")\n").unwrap();

        let capture_abs = tmp.path().join("overlay_capture.png");
        let parsed = parse_play_args(
            Some(&proj),
            vec![
                "--state".into(),
                "DoubleExposure".into(),
                "--spawn".into(),
                "barn_door".into(),
                "--flags".into(),
                flags_rel.into(),
                "--dev-overlay".into(),
                "--capture-out".into(),
                capture_abs.display().to_string(),
                "--mute".into(),
                "--upscale".into(),
                "--smoke-test".into(),
            ],
        )
        .unwrap();
        assert!(parsed.dev_overlay);
        assert_eq!(
            parsed.forwarded_args,
            vec![
                "--state".to_owned(),
                "double_exposure".to_owned(),
                "--spawn".to_owned(),
                "barn_door".to_owned(),
                "--flags".to_owned(),
                flags_abs.display().to_string(),
                "--capture-out".to_owned(),
                capture_abs.display().to_string(),
                "--dev-overlay".to_owned(),
                "--mute".to_owned(),
                "--upscale".to_owned(),
                "--smoke-test".to_owned(),
            ]
        );

        for (raw, expected) in [
            ("all", "all"),
            ("past", "past"),
            ("present", "present"),
            ("ash", "ash"),
            ("double_exposure", "double_exposure"),
            ("bleed", "double_exposure"),
        ] {
            let inv = parse_play_args(Some(&proj), vec!["--state".into(), raw.into()]).unwrap();
            assert!(!inv.dev_overlay);
            assert_eq!(
                inv.forwarded_args,
                vec!["--state".to_owned(), expected.to_owned()]
            );
        }

        // In a workspace checkout, `--dev-overlay` builds a cargo command with `--features dev-overlay`.
        if env::var_os("FERRIX_DEV_OVERLAY_BIN").is_none() {
            let cmd = play_tool_cmd(true).unwrap();
            let args: Vec<String> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(
                args.windows(2)
                    .any(|w| w[0] == "--features" && w[1] == "dev-overlay"),
                "expected `--features dev-overlay` in {args:?}"
            );
        }
    }

    #[test]
    fn play_and_open_scene_reject_invalid_phase3_flags() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("phase3_play_reject");
        create_project(&proj, "Phase3Reject", ProjectTemplate::Starter, "0.2.0").unwrap();
        let proj_str = proj.display().to_string();

        for prefix in [
            vec!["play".to_owned(), "--project".to_owned(), proj_str.clone()],
            vec![
                "open".to_owned(),
                "scene".to_owned(),
                "--project".to_owned(),
                proj_str.clone(),
            ],
        ] {
            let mut bad_state = prefix.clone();
            bad_state.extend(["--state".into(), "bogus".into()]);
            let err = execute(bad_state).unwrap_err().to_string();
            assert!(
                err.contains("invalid --state"),
                "expected invalid --state error, got: {err}"
            );

            for flag_name in ["--state", "--spawn", "--flags", "--capture-out"] {
                let mut missing_val = prefix.clone();
                missing_val.push(flag_name.into());
                let err = execute(missing_val).unwrap_err().to_string();
                assert!(
                    err.contains(&format!("missing value for {flag_name}")),
                    "expected missing value for {flag_name}, got: {err}"
                );
            }

            let mut missing_flags = prefix.clone();
            missing_flags.extend(["--flags".into(), "data/saves/does_not_exist.ron".into()]);
            let err = execute(missing_flags).unwrap_err().to_string();
            assert!(
                err.contains("missing --flags file"),
                "expected missing --flags file error, got: {err}"
            );

            let mut dev_with_unknown = prefix.clone();
            dev_with_unknown.extend(["--dev-overlay".into(), "--bogus-flag".into()]);
            let err = execute(dev_with_unknown).unwrap_err().to_string();
            assert!(
                err.contains("unknown play option: --bogus-flag"),
                "expected --dev-overlay to be accepted and --bogus-flag rejected, got: {err}"
            );
        }
    }

    #[test]
    fn phase5_workflow_commands_validate_targets_saves_pack_and_audio_sync() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("phase5_wf");
        create_project(&proj, "Phase5Wf", ProjectTemplate::Starter, "0.2.0").unwrap();
        let proj_str = proj.display().to_string();

        // Target-aware cook succeeds and rejects bogus targets.
        execute(vec![
            "cook".into(),
            "--project".into(),
            proj_str.clone(),
            "--target".into(),
            "steamdeck".into(),
            "--json".into(),
        ])
        .unwrap();
        assert!(
            execute(vec![
                "cook".into(),
                "--project".into(),
                proj_str.clone(),
                "--target".into(),
                "invalid-target".into(),
            ])
            .is_err()
        );

        // `saves test` runs against the repository's `data/saves` fixtures and rejects unknown subcommands.
        let repo_saves = checkout_root().unwrap().join("data/saves");
        execute(vec![
            "saves".into(),
            "test".into(),
            "--dir".into(),
            repo_saves.display().to_string(),
            "--json".into(),
        ])
        .unwrap();
        assert!(execute(vec!["saves".into(), "bogus".into()]).is_err());

        // `pack --demo` writes core.pak and ep01.pak cleanly.
        let pak_out = tmp.path().join("pak_out");
        execute(vec![
            "pack".into(),
            "--project".into(),
            proj_str.clone(),
            "--demo".into(),
            "--target".into(),
            "windows-rt".into(),
            "--out".into(),
            pak_out.display().to_string(),
            "--json".into(),
        ])
        .unwrap();
        assert!(pak_out.join("core.pak").is_file());
        assert!(pak_out.join("ep01.pak").is_file());

        // `audio-sync` handles empty dialogue folders cleanly as a no-op.
        execute(vec![
            "audio-sync".into(),
            "--project".into(),
            proj_str,
            "--json".into(),
        ])
        .unwrap();
    }

    #[test]
    fn play_and_open_scene_forward_pak_and_pak_dir_without_project() {
        let tmp = tempfile::tempdir().unwrap();
        let pak_dir = tmp.path().join("dist_demo");
        fs::create_dir_all(&pak_dir).unwrap();
        let core_pak = pak_dir.join("core.pak");
        let ep01_pak = pak_dir.join("ep01.pak");
        ferrix_storage::PakBuilder::new("core")
            .write_to(&core_pak)
            .unwrap();
        ferrix_storage::PakBuilder::new("ep01")
            .write_to(&ep01_pak)
            .unwrap();

        let canon_dir = pak_dir.canonicalize().unwrap();
        let canon_core = core_pak.canonicalize().unwrap();
        let canon_ep01 = ep01_pak.canonicalize().unwrap();

        // Direct invocation builder supports `--pak-dir`, repeatable `--pak`, and VFS `--scene` with `root = None`.
        let inv = build_pak_play_invocation(
            None,
            Some("scenes/main.ron"),
            &[
                core_pak.display().to_string(),
                ep01_pak.display().to_string(),
            ],
            Some(&pak_dir.display().to_string()),
            vec![
                "--state".into(),
                "past".into(),
                "--mute".into(),
                "--smoke-test".into(),
            ],
        )
        .unwrap();
        assert!(!inv.dev_overlay);
        assert_eq!(
            inv.forwarded_args,
            vec![
                "--pak-dir".to_owned(),
                canon_dir.display().to_string(),
                "--pak".to_owned(),
                canon_core.display().to_string(),
                "--pak".to_owned(),
                canon_ep01.display().to_string(),
                "--scene".to_owned(),
                "scenes/main.ron".to_owned(),
                "--state".to_owned(),
                "past".to_owned(),
                "--mute".to_owned(),
                "--smoke-test".to_owned(),
            ]
        );

        // `ferrix play --pak-dir <dir> --scene scenes/main.ron` works WITHOUT `--project`
        // (reaching play option validation instead of failing on missing `--project`).
        let play_err = execute(vec![
            "play".into(),
            "--pak-dir".into(),
            pak_dir.display().to_string(),
            "--scene".into(),
            "scenes/main.ron".into(),
            "--bogus-pak-test".into(),
        ])
        .unwrap_err()
        .to_string();
        assert!(
            play_err.contains("unknown play option: --bogus-pak-test"),
            "expected play without --project to validate play options, got: {play_err}"
        );

        // `ferrix open scene --pak <file>` also works WITHOUT `--project`.
        let open_err = execute(vec![
            "open".into(),
            "scene".into(),
            "--pak".into(),
            core_pak.display().to_string(),
            "--bogus-open-pak".into(),
        ])
        .unwrap_err()
        .to_string();
        assert!(
            open_err.contains("unknown play option: --bogus-open-pak"),
            "expected open scene --pak without --project to route to play, got: {open_err}"
        );

        // Missing `--pak-dir` or missing `--pak` file fails clearly, and bare `ferrix play` still requires `--project`.
        let missing_dir = execute(vec![
            "play".into(),
            "--pak-dir".into(),
            tmp.path().join("no_such_dir").display().to_string(),
        ])
        .unwrap_err()
        .to_string();
        assert!(
            missing_dir.contains("missing --pak-dir path"),
            "{missing_dir}"
        );

        let missing_pak = execute(vec![
            "play".into(),
            "--pak".into(),
            tmp.path().join("no_such.pak").display().to_string(),
        ])
        .unwrap_err()
        .to_string();
        assert!(missing_pak.contains("missing --pak path"), "{missing_pak}");

        let bare_play = execute(vec!["play".into()]).unwrap_err().to_string();
        assert!(bare_play.contains("missing --project"), "{bare_play}");
    }
}
