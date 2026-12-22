use serde_json::json;
use std::{
    env,
    error::Error,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn cargo(action: &str, package: &str) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([action, "--quiet", "--locked", "-p", package]);
    cmd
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

fn empty(args: &[String]) -> Result<()> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("unexpected arguments {args:?}").into())
    }
}

fn scene(root: &Path, mut args: Vec<String>) -> Result<()> {
    let mut cmd = cargo("run", "ferrix_mcp");
    cmd.arg("--").arg(root).arg("--batch");
    let save = take(&mut args, "--save");
    let mut requests = match args.as_slice() {
        [action] if action == "batch" && !save => return run(&mut cmd),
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
        _ => return Err("expected scene query | batch | move ID X Y Z [--save]".into()),
    };
    requests.push(json!({"name":"ecs_query","arguments":{}}));
    if save {
        requests.push(json!({"name":"scene_diff_sync","arguments":{"action":"save","revision":1}}));
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let sent = child
        .stdin
        .take()
        .ok_or("missing stdin")?
        .write_all(&serde_json::to_vec(&requests)?);
    let status = child.wait()?;
    sent?;
    if !status.success() {
        return Err("scene operation failed".into());
    }
    Ok(())
}

pub fn execute(mut args: Vec<String>) -> Result<()> {
    let action = args.remove(0);
    if action == "tools" {
        empty(&args)?;
        return run(cargo("run", "ferrix_mcp").args(["--", ".", "--tools"]));
    }
    let root = PathBuf::from(option(&mut args, "--project")?.ok_or("missing --project")?)
        .canonicalize()?;
    let path = root.join(".ferrix/sandbox.ron");
    if !path.is_file() {
        return Err(format!("missing {}", path.display()).into());
    }
    match action.as_str() {
        "hud" => {
            let save = take(&mut args, "--save");
            let mode = match args.as_slice() {
                [a] if a == "query" && !save => "--hud-query",
                [a] if a == "apply" && save => "--hud-save",
                [a] if a == "apply" => "--hud-check",
                _ => return Err("expected hud query or hud apply [--save]".into()),
            };
            run(cargo("run", "ferrix_mcp").arg("--").arg(root).arg(mode))
        }
        "check" => {
            empty(&args)?;
            run(cargo("run", "ferrix_mcp")
                .arg("--")
                .arg(root)
                .arg("--validate"))
        }
        "scene" => scene(&root, args),
        "mcp" => {
            empty(&args)?;
            run(cargo("run", "ferrix_mcp").arg("--").arg(root))
        }
        "open" => {
            let selected = option(&mut args, "--select")?
                .map(|s| s.parse::<u64>())
                .transpose()?;
            let [view] = args.as_slice() else {
                return Err("expected one view".into());
            };
            if !matches!(
                view.as_str(),
                "scene" | "ui" | "code" | "assets" | "timeline" | "editor"
            ) {
                return Err("unknown view".into());
            }
            let mut cmd = cargo("run", "ferrix_editor");
            cmd.args(["--features", "editor", "--", "--project"])
                .arg(root)
                .args(["--view", view]);
            if let Some(id) = selected {
                cmd.arg("--select").arg(id.to_string());
            }
            run(&mut cmd)
        }
        "play" => {
            if !args.iter().all(|a| {
                matches!(
                    a.as_str(),
                    "--mute"
                        | "--smoke-test"
                        | "--upscale"
                        | "--horror"
                        | "--uncapped"
                        | "--bench-frames"
                )
            }) {
                return Err("unknown play option".into());
            }
            run(cargo("run", "horror_kit")
                .args(["--", "--scene"])
                .arg(path)
                .args(args))
        }
        "build" => build_project(&root, args),
        _ => Err("unknown workflow".into()),
    }
}

fn build_project(root: &Path, mut args: Vec<String>) -> Result<()> {
    let output = option(&mut args, "--out")?.ok_or("missing --out (new directory)")?;
    let debug = take(&mut args, "--debug");
    empty(&args)?;
    let out = env::current_dir()?.join(output);
    if out.try_exists()? {
        return Err("choose a new output directory".into());
    }
    run(cargo("run", "ferrix_mcp")
        .arg("--")
        .arg(root)
        .arg("--validate"))?;
    let mut build = cargo("build", "horror_kit");
    build.args([
        "--no-default-features",
        "--message-format=json-render-diagnostics",
    ]);
    if !debug {
        build.arg("--release");
    }
    let result = build.output()?;
    std::io::stderr().write_all(&result.stderr)?;
    if !result.status.success() {
        return Err("runtime build failed".into());
    }
    let binary = result
        .stdout
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .find(|v| v["target"]["name"] == "horror_kit" && v["executable"].is_string())
        .and_then(|v| v["executable"].as_str().map(String::from))
        .ok_or("missing runtime artifact")?;
    std::fs::create_dir_all(out.parent().ok_or("invalid output")?)?;
    std::fs::create_dir(&out)?;
    super::cmd_export(&[
        "export".into(),
        "--project".into(),
        root.to_str().ok_or("invalid project path")?.into(),
        "--out".into(),
        out.to_str().ok_or("invalid output path")?.into(),
        "--name".into(),
        "FerrixGame".into(),
        "--binary".into(),
        binary,
    ])
}
