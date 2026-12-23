//! Extended typed AI authoring tools: keyframe animation curves (`anim_edit`),
//! node-based PBR material graphs (`material_create`), and sandboxed Wasm plugin
//! verification/execution (`plugin_run`).

use crate::state::Session;
use ferrix_anim::{AnimationClip, AnimationPlayer, Easing, Keyframe, TrackProperty};
use ferrix_bmesh::material::{MaterialGraph, MaterialNode, NodeId, TextureBinding, TextureChannel};
use ferrix_core::prelude::{Name, SceneId, Transform};
use ferrix_plugin::PluginHost;
use ferrix_render::scene::MeshAsset;
use ferrix_scene::{MeshShape, Visual};
use ferrix_terrain::{BrushKind, Heightfield, Terrain, TerrainBrushOp, TerrainPreset};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

fn safe_rel_path(raw: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(raw.trim());
    if raw.trim().is_empty() || p.is_absolute() {
        return Err("path must be non-empty and project-relative".into());
    }
    if !p
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("path must not contain '..' segments".into());
    }
    Ok(p)
}

fn sanitize_name(raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    if clean.is_empty()
        || clean.len() > 64
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("name must be 1..=64 ASCII alphanumeric, '-', '_', or '.' characters".into());
    }
    Ok(clean.to_owned())
}

// ---------------------------------------------------------------------------
// 1. Keyframe Animation Curve Editing (`anim_edit`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnimAction {
    Query,
    SetClip,
    UpsertKey,
    RemoveKey,
    Sample,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnimEditReq {
    pub action: AnimAction,
    /// Entity holding the `ferrix.anim` `AnimationPlayer` component.
    pub id: Option<u64>,
    /// Current scene revision (required for `set_clip`, `upsert_key`, `remove_key`).
    pub revision: Option<u64>,
    /// Clip name (`set_clip`).
    pub name: Option<String>,
    /// Clip duration in seconds (`set_clip`).
    pub duration: Option<f32>,
    /// Loop playback (`set_clip`).
    pub looping: Option<bool>,
    /// Playback speed multiplier (`set_clip`).
    pub speed: Option<f32>,
    /// Autoplay in Play Mode (`set_clip`).
    pub autoplay: Option<bool>,
    /// Target entity `SceneId` animated by the track (defaults to `id`).
    pub target_id: Option<u64>,
    /// Track property: `translation`, `rotation_euler_deg`, `scale`, `emissive`, `light_intensity`.
    pub property: Option<String>,
    /// Keyframe or sample time in seconds.
    pub time: Option<f32>,
    /// Keyframe 3-component value (`[x, y, z]`; scalar properties use `value[0]`).
    pub value: Option<[f32; 3]>,
    /// Interpolation curve: `step`, `linear`, `ease_in_out`.
    pub easing: Option<String>,
}

fn parse_property(raw: &str) -> Result<TrackProperty, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "translation" | "pos" | "position" => Ok(TrackProperty::Translation),
        "rotation_euler_deg" | "rotation" | "rot" => Ok(TrackProperty::RotationEulerDeg),
        "scale" => Ok(TrackProperty::Scale),
        "emissive" => Ok(TrackProperty::Emissive),
        "light_intensity" | "light" | "intensity" => Ok(TrackProperty::LightIntensity),
        other => Err(format!("unknown animation property {other:?}")),
    }
}

fn parse_easing(raw: Option<&str>) -> Result<Easing, String> {
    match raw
        .unwrap_or("ease_in_out")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "step" => Ok(Easing::Step),
        "linear" => Ok(Easing::Linear),
        "ease_in_out" | "ease" | "smooth" => Ok(Easing::EaseInOut),
        "bezier" => Ok(Easing::Bezier {
            out_tangent: [0.42, 0.0],
            in_tangent: [0.58, 1.0],
        }),
        other => Err(format!("unknown easing {other:?}")),
    }
}

fn find_entity(world: &ferrix_core::World, id: u64) -> Result<ferrix_core::Entity, String> {
    world
        .query::<SceneId>()
        .find_map(|(e, sid)| (sid.0 == id).then_some(e))
        .ok_or_else(|| format!("unknown scene id {id}"))
}

fn resolve_player(
    world: &ferrix_core::World,
    id: Option<u64>,
) -> Result<(u64, &AnimationPlayer), String> {
    if let Some(id) = id {
        let e = find_entity(world, id)?;
        let player = world
            .get::<AnimationPlayer>(e)
            .ok_or_else(|| format!("entity {id} has no ferrix.anim component"))?;
        Ok((id, player))
    } else {
        let mut items: Vec<_> = world
            .query::<AnimationPlayer>()
            .filter_map(|(e, p)| Some((world.get::<SceneId>(e)?.0, p)))
            .collect();
        items.sort_by_key(|(sid, _)| *sid);
        items
            .into_iter()
            .next()
            .ok_or_else(|| "no entity in scene has a ferrix.anim component".into())
    }
}

#[allow(clippy::too_many_lines)]
pub fn execute_anim_edit(session: &mut Session, req: AnimEditReq) -> Result<Value, String> {
    match req.action {
        AnimAction::Query => {
            let (id, player) = resolve_player(session.world(), req.id)?;
            Ok(json!({
                "id": id,
                "revision": session.revision(),
                "player": player,
            }))
        }
        AnimAction::Sample => {
            let (id, player) = resolve_player(session.world(), req.id)?;
            let time = req.time.unwrap_or(0.0);
            if !time.is_finite() {
                return Err("sample time must be finite".into());
            }
            let sample_time = player.clip.normalize_time(time);
            let tracks: Vec<Value> = player
                .clip
                .tracks
                .iter()
                .map(|t| {
                    json!({
                        "target": t.target.0,
                        "property": t.property,
                        "value": t.evaluate(sample_time),
                    })
                })
                .collect();
            Ok(json!({
                "id": id,
                "time": sample_time,
                "tracks": tracks,
            }))
        }
        AnimAction::SetClip => {
            let id = req.id.ok_or("entity id required for set_clip")?;
            let revision = req.revision.ok_or("revision required for set_clip")?;
            if let Some(d) = req.duration {
                if !d.is_finite() || d <= 0.0 {
                    return Err("duration must be positive and finite".into());
                }
            }
            if let Some(s) = req.speed {
                if !s.is_finite() {
                    return Err("speed must be finite".into());
                }
            }
            let (status, player) = session.mutate_world(revision, |_reg, world| {
                let e = find_entity(world, id)?;
                let mut player = world.get::<AnimationPlayer>(e).cloned().unwrap_or_default();
                if let Some(name) = req.name {
                    player.clip.name = name;
                }
                if let Some(duration) = req.duration {
                    player.clip.duration = duration;
                }
                if let Some(looping) = req.looping {
                    player.clip.looping = looping;
                }
                if let Some(speed) = req.speed {
                    player.speed = speed;
                }
                if let Some(autoplay) = req.autoplay {
                    player.autoplay = autoplay;
                }
                world.insert(e, player.clone());
                Ok(player)
            })?;
            Ok(json!({
                "id": id,
                "revision": status["revision"],
                "player": player,
            }))
        }
        AnimAction::UpsertKey => {
            let id = req.id.ok_or("entity id required for upsert_key")?;
            let revision = req.revision.ok_or("revision required for upsert_key")?;
            let target_id = req.target_id.unwrap_or(id);
            let prop = parse_property(req.property.as_deref().ok_or("property required")?)?;
            let time = req.time.ok_or("time required")?;
            if !time.is_finite() || time < 0.0 {
                return Err("keyframe time must be finite and >= 0".into());
            }
            let value = req.value.ok_or("value [x, y, z] required")?;
            if !value.iter().all(|v| v.is_finite()) {
                return Err("keyframe value must be finite".into());
            }
            let easing = parse_easing(req.easing.as_deref())?;
            let (status, clip) = session.mutate_world(revision, |_reg, world| {
                let host = find_entity(world, id)?;
                let _ = find_entity(world, target_id)?;
                let mut player = world
                    .get::<AnimationPlayer>(host)
                    .cloned()
                    .unwrap_or_default();
                player.clip.upsert_key(
                    SceneId(target_id),
                    prop,
                    Keyframe {
                        time,
                        value,
                        easing,
                    },
                );
                if time > player.clip.duration {
                    player.clip.duration = time;
                }
                let clip: AnimationClip = player.clip.clone();
                world.insert(host, player);
                Ok(clip)
            })?;
            Ok(json!({
                "id": id,
                "revision": status["revision"],
                "track_count": clip.tracks.len(),
                "duration": clip.duration,
                "clip": clip,
            }))
        }
        AnimAction::RemoveKey => {
            let id = req.id.ok_or("entity id required for remove_key")?;
            let revision = req.revision.ok_or("revision required for remove_key")?;
            let target_id = req.target_id.unwrap_or(id);
            let prop = parse_property(req.property.as_deref().ok_or("property required")?)?;
            let time = req.time.ok_or("time required")?;
            if !time.is_finite() {
                return Err("time must be finite".into());
            }
            let (status, removed) = session.mutate_world(revision, |_reg, world| {
                let host = find_entity(world, id)?;
                let mut player = world
                    .get::<AnimationPlayer>(host)
                    .cloned()
                    .ok_or_else(|| format!("entity {id} has no ferrix.anim component"))?;
                let mut did_remove = false;
                for track in &mut player.clip.tracks {
                    if track.target == SceneId(target_id) && track.property == prop {
                        did_remove = track.remove_keyframe_near(time, 0.01);
                    }
                }
                player.clip.tracks.retain(|t| !t.keyframes.is_empty());
                if !did_remove {
                    return Err(format!("no keyframe found near time {time}"));
                }
                world.insert(host, player);
                Ok(true)
            })?;
            Ok(json!({
                "id": id,
                "revision": status["revision"],
                "removed": removed,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 2. PBR Material Graph Authoring (`material_create`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaterialAction {
    Create,
    List,
    Compile,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaterialReq {
    pub action: MaterialAction,
    /// Material name saved under `assets/materials/<name>.mat.ron` and `.wgsl`.
    pub name: Option<String>,
    /// Preset graph builder: `"solid"` (default), `"checker"`, `"mix"`, or `"textured"`.
    pub preset: Option<String>,
    /// Primary base color `[r, g, b]` in `0.0..=1.0`.
    pub base_color: Option<[f32; 3]>,
    /// Secondary color `[r, g, b]` for `"checker"` or `"mix"` presets.
    pub secondary_color: Option<[f32; 3]>,
    /// Checker tiling scale (default `4.0`).
    pub checker_scale: Option<f32>,
    /// Mix factor in `0.0..=1.0` (default `0.5`).
    pub mix_factor: Option<f32>,
    /// PBR roughness in `0.04..=1.0` (default `0.45`).
    pub roughness: Option<f32>,
    /// PBR metallic in `0.0..=1.0` (default `0.0`).
    pub metallic: Option<f32>,
    /// Emissive intensity (default `0.0`).
    pub emissive: Option<f32>,
    /// Optional project-relative albedo/base-color texture path.
    pub albedo_texture: Option<String>,
    /// Optional project-relative tangent-space normal map texture path.
    pub normal_texture: Option<String>,
    /// Tangent-space normal map perturbation strength in `0.0..=4.0` (default `1.0`).
    pub normal_strength: Option<f32>,
    /// Optional project-relative roughness texture path (grayscale or glTF ORM `.g`).
    pub roughness_texture: Option<String>,
    /// Optional project-relative metallic texture path (grayscale or glTF ORM `.b`).
    pub metallic_texture: Option<String>,
    /// UV tiling `[u, v]` applied to textured PBR channels (default `[1.0, 1.0]`).
    pub texture_tiling: Option<[f32; 2]>,
    /// Optional explicit `MaterialGraph` JSON (`{"name":..., "nodes":{...}, "output":...}`).
    pub graph: Option<Value>,
    /// Optional entity ID whose `ferrix.visual` is updated with this material's base color/roughness/emissive.
    pub apply_entity_id: Option<u64>,
    /// Required when `apply_entity_id` is set.
    pub revision: Option<u64>,
}

fn validate_texture_rel(raw: &str) -> Result<String, String> {
    let rel = safe_rel_path(raw)?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

fn bindings_json(bindings: &[TextureBinding]) -> Vec<Value> {
    bindings
        .iter()
        .map(|b| {
            json!({
                "binding": b.binding,
                "wgsl_name": b.wgsl_name,
                "channel": b.channel.wgsl_tag(),
                "path": b.path,
                "srgb": b.srgb,
            })
        })
        .collect()
}

#[allow(clippy::too_many_lines)]
fn build_preset_graph(name: &str, req: &MaterialReq) -> Result<MaterialGraph, String> {
    let base = req.base_color.unwrap_or([0.75, 0.78, 0.82]);
    let secondary = req.secondary_color.unwrap_or([0.15, 0.18, 0.24]);
    let roughness = req.roughness.unwrap_or(0.45).clamp(0.04, 1.0);
    let metallic = req.metallic.unwrap_or(0.0).clamp(0.0, 1.0);
    let emissive_val = req.emissive.unwrap_or(0.0).max(0.0);
    let normal_strength = req.normal_strength.unwrap_or(1.0);
    let tiling = req.texture_tiling.unwrap_or([1.0, 1.0]);
    if !base
        .iter()
        .chain(&secondary)
        .chain(&tiling)
        .all(|v| v.is_finite())
        || !roughness.is_finite()
        || !metallic.is_finite()
        || !emissive_val.is_finite()
        || !normal_strength.is_finite()
    {
        return Err("material parameters must be finite".into());
    }
    let tiling = [tiling[0].clamp(0.05, 128.0), tiling[1].clamp(0.05, 128.0)];
    let normal_strength = normal_strength.clamp(0.0, 4.0);

    let albedo_tex = match &req.albedo_texture {
        Some(p) => Some(validate_texture_rel(p)?),
        None => None,
    };
    let normal_tex = match &req.normal_texture {
        Some(p) => Some(validate_texture_rel(p)?),
        None => None,
    };
    let roughness_tex = match &req.roughness_texture {
        Some(p) => Some(validate_texture_rel(p)?),
        None => None,
    };
    let metallic_tex = match &req.metallic_texture {
        Some(p) => Some(validate_texture_rel(p)?),
        None => None,
    };

    let has_any_tex = albedo_tex.is_some()
        || normal_tex.is_some()
        || roughness_tex.is_some()
        || metallic_tex.is_some();

    let mut nodes: BTreeMap<NodeId, MaterialNode> = BTreeMap::new();
    let uv_node = if has_any_tex {
        nodes.insert(9, MaterialNode::UvCoord);
        Some(9)
    } else {
        None
    };

    let color_node = match req.preset.as_deref().unwrap_or("solid") {
        "textured" => {
            let path = albedo_tex.unwrap_or_default();
            nodes.insert(
                1,
                MaterialNode::TextureSample {
                    path,
                    uv: uv_node,
                    tiling,
                    channel: TextureChannel::Albedo,
                },
            );
            1
        }
        "solid" => {
            if let Some(path) = albedo_tex {
                nodes.insert(
                    1,
                    MaterialNode::TextureSample {
                        path,
                        uv: uv_node,
                        tiling,
                        channel: TextureChannel::Albedo,
                    },
                );
            } else {
                nodes.insert(1, MaterialNode::ConstantColor(base));
            }
            1
        }
        "checker" => {
            let scale = req.checker_scale.unwrap_or(4.0).clamp(0.1, 128.0);
            nodes.insert(
                1,
                MaterialNode::CheckerPattern {
                    scale,
                    color_a: base,
                    color_b: secondary,
                },
            );
            1
        }
        "mix" => {
            let factor = req.mix_factor.unwrap_or(0.5).clamp(0.0, 1.0);
            if let Some(path) = albedo_tex {
                nodes.insert(
                    1,
                    MaterialNode::TextureSample {
                        path,
                        uv: uv_node,
                        tiling,
                        channel: TextureChannel::Albedo,
                    },
                );
            } else {
                nodes.insert(1, MaterialNode::ConstantColor(base));
            }
            nodes.insert(2, MaterialNode::ConstantColor(secondary));
            nodes.insert(3, MaterialNode::ConstantScalar(factor));
            nodes.insert(
                4,
                MaterialNode::MixColor {
                    a: 1,
                    b: 2,
                    factor: 3,
                },
            );
            4
        }
        other => return Err(format!("unknown material preset {other:?}")),
    };

    let roughness_node = if let Some(path) = roughness_tex {
        nodes.insert(
            10,
            MaterialNode::TextureSample {
                path,
                uv: uv_node,
                tiling,
                channel: TextureChannel::Roughness,
            },
        );
        if req.roughness.is_some() {
            nodes.insert(14, MaterialNode::ConstantScalar(roughness));
            nodes.insert(15, MaterialNode::MultiplyScalar { a: 10, b: 14 });
            15
        } else {
            10
        }
    } else {
        nodes.insert(10, MaterialNode::ConstantScalar(roughness));
        10
    };

    let metallic_node = if let Some(path) = metallic_tex {
        nodes.insert(
            11,
            MaterialNode::TextureSample {
                path,
                uv: uv_node,
                tiling,
                channel: TextureChannel::Metallic,
            },
        );
        if req.metallic.is_some() {
            nodes.insert(16, MaterialNode::ConstantScalar(metallic));
            nodes.insert(17, MaterialNode::MultiplyScalar { a: 11, b: 16 });
            17
        } else {
            11
        }
    } else {
        nodes.insert(11, MaterialNode::ConstantScalar(metallic));
        11
    };

    let emissive = if emissive_val > 0.0 {
        nodes.insert(
            12,
            MaterialNode::ConstantColor([
                base[0] * emissive_val,
                base[1] * emissive_val,
                base[2] * emissive_val,
            ]),
        );
        Some(12)
    } else {
        None
    };

    let output_node = if let Some(path) = normal_tex {
        nodes.insert(
            13,
            MaterialNode::NormalMap {
                path,
                source: None,
                uv: uv_node,
                tiling,
                strength: normal_strength,
            },
        );
        MaterialNode::PbrSurface {
            base_color: color_node,
            roughness: roughness_node,
            metallic: metallic_node,
            normal: Some(13),
            emissive,
        }
    } else {
        MaterialNode::PbrOutput {
            base_color: color_node,
            roughness: roughness_node,
            metallic: metallic_node,
            emissive,
        }
    };
    nodes.insert(20, output_node);
    Ok(MaterialGraph {
        name: name.to_owned(),
        nodes,
        output: Some(20),
    })
}

pub fn execute_material(session: &mut Session, req: MaterialReq) -> Result<Value, String> {
    let mat_dir = session.project_root().join("assets/materials");
    match req.action {
        MaterialAction::List => {
            let mut items = Vec::new();
            if mat_dir.is_dir() {
                for entry in fs::read_dir(&mat_dir).map_err(|e| e.to_string())? {
                    let path = entry.map_err(|e| e.to_string())?.path();
                    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                        if let Some(stem) = name.strip_suffix(".mat.ron") {
                            items.push(stem.to_owned());
                        }
                    }
                }
            }
            items.sort();
            Ok(json!({ "materials": items }))
        }
        MaterialAction::Compile => {
            let name = sanitize_name(req.name.as_deref().ok_or("material name required")?)?;
            let ron_path = mat_dir.join(format!("{name}.mat.ron"));
            let raw = fs::read_to_string(&ron_path)
                .map_err(|e| format!("{}: {e}", ron_path.display()))?;
            let graph: MaterialGraph = ron::from_str(&raw).map_err(|e| e.to_string())?;
            let bindings = graph
                .resolve_texture_bindings()
                .map_err(|e| e.to_string())?;
            let wgsl = graph.compile_wgsl().map_err(|e| e.to_string())?;
            Ok(json!({
                "name": name,
                "node_count": graph.nodes.len(),
                "textures": bindings_json(&bindings),
                "wgsl": wgsl,
            }))
        }
        MaterialAction::Create => {
            let name = sanitize_name(req.name.as_deref().ok_or("material name required")?)?;
            let graph: MaterialGraph = if let Some(val) = req.graph {
                serde_json::from_value(val).map_err(|e| e.to_string())?
            } else {
                build_preset_graph(&name, &req)?
            };
            let bindings = graph
                .resolve_texture_bindings()
                .map_err(|e| e.to_string())?;
            let wgsl = graph.compile_wgsl().map_err(|e| e.to_string())?;
            fs::create_dir_all(&mat_dir).map_err(|e| e.to_string())?;
            let ron_path = mat_dir.join(format!("{name}.mat.ron"));
            let wgsl_path = mat_dir.join(format!("{name}.wgsl"));
            let pretty = ron::ser::PrettyConfig::new()
                .new_line("\n")
                .compact_arrays(false);
            let mut ron_str =
                ron::ser::to_string_pretty(&graph, pretty).map_err(|e| e.to_string())?;
            ron_str.push('\n');
            fs::write(&ron_path, ron_str).map_err(|e| e.to_string())?;
            fs::write(&wgsl_path, &wgsl).map_err(|e| e.to_string())?;

            let mut applied_rev = None;
            if let Some(entity_id) = req.apply_entity_id {
                let revision = req
                    .revision
                    .ok_or("revision required when apply_entity_id is set")?;
                let color = req.base_color.unwrap_or([0.75, 0.78, 0.82]);
                let roughness = req.roughness.unwrap_or(0.45).clamp(0.04, 1.0);
                let emissive = req.emissive.unwrap_or(0.0).max(0.0);
                let (status, ()) = session.mutate_world(revision, |_reg, world| {
                    let e = find_entity(world, entity_id)?;
                    let mut vis = world.get::<Visual>(e).copied().unwrap_or_default();
                    vis.color = color;
                    vis.roughness = roughness;
                    vis.emissive = emissive;
                    world.insert(e, vis);
                    Ok(())
                })?;
                applied_rev = status["revision"].as_u64();
            }

            Ok(json!({
                "name": name,
                "ron_file": format!("assets/materials/{name}.mat.ron"),
                "wgsl_file": format!("assets/materials/{name}.wgsl"),
                "node_count": graph.nodes.len(),
                "textures": bindings_json(&bindings),
                "wgsl": wgsl,
                "applied_entity_id": req.apply_entity_id,
                "revision": applied_rev.unwrap_or_else(|| session.revision()),
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Sandboxed Wasm Plugin Commands (`plugin_run`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginAction {
    List,
    Verify,
    Call,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginRunReq {
    pub action: PluginAction,
    /// Installed plugin ID under `.ferrix/plugins/<id>`.
    pub id: Option<String>,
    /// Alternative project-relative plugin directory containing `plugin.ron`.
    pub dir: Option<String>,
    /// Exported Wasm function `fn(f32) -> f32` to invoke (`call`).
    pub export: Option<String>,
    /// Input `f32` argument (`call`, default `0.0`).
    #[serde(default)]
    pub arg: f32,
}

fn resolve_plugin_dir(project_root: &Path, req: &PluginRunReq) -> Result<PathBuf, String> {
    if let Some(dir) = req.dir.as_deref() {
        return Ok(project_root.join(safe_rel_path(dir)?));
    }
    let id = sanitize_name(req.id.as_deref().ok_or("plugin id or dir required")?)?;
    Ok(project_root.join(".ferrix/plugins").join(id))
}

pub fn execute_plugin_run(project_root: &Path, req: &PluginRunReq) -> Result<Value, String> {
    match req.action {
        PluginAction::List => {
            let dir = project_root.join(".ferrix/plugins");
            let mut plugins = Vec::new();
            if dir.is_dir() {
                for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
                    let path = entry.map_err(|e| e.to_string())?.path();
                    if path.is_dir() {
                        if let Ok((manifest, _)) = ferrix_plugin::read_verified_plugin(&path) {
                            plugins.push(manifest);
                        }
                    }
                }
            }
            plugins.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(json!({ "plugins": plugins }))
        }
        PluginAction::Verify => {
            let dir = resolve_plugin_dir(project_root, req)?;
            let (manifest, bytes) =
                ferrix_plugin::read_verified_plugin(&dir).map_err(|e| e.to_string())?;
            Ok(json!({
                "verified": true,
                "id": manifest.id,
                "version": manifest.version,
                "kind": manifest.kind,
                "wasm_bytes": bytes.len(),
                "sha256": ferrix_plugin::sha256_hex(&bytes),
            }))
        }
        PluginAction::Call => {
            if !req.arg.is_finite() {
                return Err("plugin argument must be finite".into());
            }
            let export = req
                .export
                .as_deref()
                .ok_or("export function name required for call")?;
            let dir = resolve_plugin_dir(project_root, req)?;
            let host = PluginHost::new().map_err(|e| e.to_string())?;
            let loaded = host.load_dir(&dir).map_err(|e| e.to_string())?;
            let (ret, out) = host
                .call_f32(&loaded, export, req.arg)
                .map_err(|e| e.to_string())?;
            let fields: Vec<Value> = out
                .fields
                .iter()
                .map(|f| json!({"field_id": f.field_id, "value": f.value, "min": f.min, "max": f.max}))
                .collect();
            let gizmos: Vec<Value> = out
                .gizmos
                .iter()
                .map(|g| json!({"start": g.start, "end": g.end, "color": g.color}))
                .collect();
            Ok(json!({
                "plugin": loaded.manifest.id,
                "export": export,
                "arg": req.arg,
                "result": ret,
                "fuel_consumed": out.fuel_consumed,
                "fields": fields,
                "gizmos": gizmos,
                "log_codes": out.log_codes,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Procedural Heightfield Terrain (`terrain_create`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerrainAction {
    Create,
    Sculpt,
    Sample,
    Meshlets,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerrainReq {
    pub action: TerrainAction,
    /// Entity ID to create, sculpt, or sample (defaults to first `ferrix.terrain` on `sample`).
    pub id: Option<u64>,
    /// Current scene revision (required for `create` and `sculpt`).
    pub revision: Option<u64>,
    /// Entity name (`create`, default `"Terrain"`).
    pub name: Option<String>,
    /// Project-relative `.glb` path (`create`, default `"assets/terrain.glb"`).
    pub file: Option<String>,
    /// Preset shape: `flat`, `hills`, `canyon`, `island`, `crater`.
    pub preset: Option<String>,
    /// Grid resolution per side (`4..=129`, default `33`).
    pub resolution: Option<u32>,
    /// World width along X in meters (default `32.0`).
    pub size_x: Option<f32>,
    /// World depth along Z in meters (default `32.0`).
    pub size_z: Option<f32>,
    /// Peak height scale in meters (default `4.5`).
    pub max_height: Option<f32>,
    /// Deterministic PRNG seed (default `42`).
    pub seed: Option<u64>,
    /// Base albedo color `[r, g, b]` (default `[0.28, 0.42, 0.24]`).
    pub color: Option<[f32; 3]>,
    /// PBR roughness (default `0.85`).
    pub roughness: Option<f32>,
    /// World translation of terrain origin (`create`, default `[0, 0, 0]`).
    pub translation: Option<[f32; 3]>,
    /// Brush kind for `sculpt`: `raise`, `lower`, `flatten`, `smooth`.
    pub brush: Option<String>,
    /// World/local XZ position `[x, z]` for `sculpt` or `sample`.
    pub position: Option<[f32; 2]>,
    /// Brush radius in meters (`sculpt`, default `4.0`).
    pub radius: Option<f32>,
    /// Brush strength (`sculpt`, default `1.5`).
    pub strength: Option<f32>,
    /// DAG LOD error tolerance for `meshlets` query (default `0.0` = full detail).
    pub tolerance: Option<f32>,
}

#[allow(clippy::too_many_lines)]
pub fn execute_terrain(session: &mut Session, req: TerrainReq) -> Result<Value, String> {
    match req.action {
        TerrainAction::Sample => {
            let [wx, wz] = req.position.ok_or("position [x, z] required for sample")?;
            if !wx.is_finite() || !wz.is_finite() {
                return Err("sample position must be finite".into());
            }
            let world = session.world();
            let (id, entity, spec) = if let Some(id) = req.id {
                let e = find_entity(world, id)?;
                let spec = world
                    .get::<Terrain>(e)
                    .ok_or_else(|| format!("entity {id} has no ferrix.terrain component"))?;
                (id, e, spec)
            } else {
                let mut items: Vec<_> = world
                    .query::<Terrain>()
                    .filter_map(|(e, t)| Some((world.get::<SceneId>(e)?.0, e, t)))
                    .collect();
                items.sort_by_key(|(sid, _, _)| *sid);
                items
                    .into_iter()
                    .next()
                    .ok_or_else(|| "no ferrix.terrain entity in scene".to_owned())?
            };
            let origin = world
                .get::<Transform>(entity)
                .map_or([0.0; 3], |tf| tf.translation.to_array());
            let hf = Heightfield::generate(spec);
            let local_x = wx - origin[0];
            let local_z = wz - origin[2];
            let h = hf
                .sample_height(local_x, local_z)
                .ok_or("position is outside terrain bounds")?;
            let normal = hf.sample_normal(local_x, local_z);
            Ok(json!({
                "id": id,
                "position": [wx, origin[1] + h, wz],
                "height": origin[1] + h,
                "normal": normal,
            }))
        }
        TerrainAction::Create => {
            let id = req.id.ok_or("entity id required for terrain create")?;
            let revision = req.revision.ok_or("revision required for terrain create")?;
            let preset = match req.preset.as_deref() {
                Some(raw) => TerrainPreset::parse(raw)
                    .ok_or_else(|| format!("unknown terrain preset {raw:?}"))?,
                None => TerrainPreset::RollingHills,
            };
            let spec = Terrain {
                resolution: req.resolution.unwrap_or(33).clamp(4, 129),
                size_x: req.size_x.unwrap_or(32.0).max(1.0),
                size_z: req.size_z.unwrap_or(32.0).max(1.0),
                max_height: req.max_height.unwrap_or(4.5).max(0.0),
                seed: req.seed.unwrap_or(42),
                preset,
                ..Terrain::default()
            };
            if !spec.size_x.is_finite() || !spec.size_z.is_finite() || !spec.max_height.is_finite()
            {
                return Err("terrain dimensions must be finite".into());
            }
            let rel = safe_rel_path(req.file.as_deref().unwrap_or("assets/terrain.glb"))?;
            if rel.extension().and_then(|e| e.to_str()) != Some("glb") {
                return Err("terrain mesh file must end with .glb".into());
            }
            let color = req.color.unwrap_or([0.28, 0.42, 0.24]);
            let roughness = req.roughness.unwrap_or(0.85).clamp(0.04, 1.0);
            let pos = req.translation.unwrap_or([0.0, 0.0, 0.0]);
            if !pos.iter().all(|v| v.is_finite()) {
                return Err("terrain translation must be finite".into());
            }

            let hf = Heightfield::generate(&spec);
            let cooked = hf.cook_meshlets().map_err(|e| e.to_string())?;
            let meshlet_stats = cooked.stats();
            let root = session.project_root().to_path_buf();
            let full_path = root.join(&rel);
            hf.export_glb(color, roughness, &full_path)?;
            let name = req.name.unwrap_or_else(|| "Terrain".into());
            let rel_clone = rel.clone();
            let (status, ()) = session.mutate_world(revision, |_reg, world| {
                let entity = if let Some((existing, _)) =
                    world.query::<SceneId>().find(|(_, sid)| sid.0 == id)
                {
                    existing
                } else {
                    world.spawn((
                        SceneId(id),
                        Name(name),
                        Transform::from_xyz(pos[0], pos[1], pos[2]),
                    ))
                };
                world.insert(entity, spec.clone());
                world.insert(entity, MeshAsset::new(&root, rel_clone));
                world.insert(
                    entity,
                    Visual {
                        shape: MeshShape::Plane,
                        color,
                        roughness,
                        emissive: 0.0,
                    },
                );
                Ok(())
            })?;
            Ok(json!({
                "id": id,
                "file": rel.to_string_lossy().replace('\\', "/"),
                "resolution": hf.resolution,
                "size": [hf.size_x, hf.size_z],
                "meshlets": meshlet_stats,
                "revision": status["revision"],
            }))
        }
        TerrainAction::Meshlets => {
            let tol = req.tolerance.unwrap_or(0.0);
            if !tol.is_finite() || tol < 0.0 {
                return Err("tolerance must be finite and >= 0".into());
            }
            let world = session.world();
            let (id, spec) = if let Some(id) = req.id {
                let e = find_entity(world, id)?;
                let spec = world
                    .get::<Terrain>(e)
                    .ok_or_else(|| format!("entity {id} has no ferrix.terrain component"))?;
                (id, spec)
            } else {
                let mut items: Vec<_> = world
                    .query::<Terrain>()
                    .filter_map(|(e, t)| Some((world.get::<SceneId>(e)?.0, t)))
                    .collect();
                items.sort_by_key(|(sid, _)| *sid);
                items
                    .into_iter()
                    .next()
                    .ok_or_else(|| "no ferrix.terrain entity in scene".to_owned())?
            };
            let hf = Heightfield::generate(spec);
            let cooked = hf.cook_meshlets().map_err(|e| e.to_string())?;
            let stats = cooked.stats();
            let (active_meshlets, active_triangles) = cooked.cut_counts(tol);
            let (_, t_fine) = cooked.cut_counts(0.0);
            let (_, t_med) = cooked.cut_counts(0.25);
            let (_, t_coarse) = cooked.cut_counts(1.0);
            Ok(json!({
                "id": id,
                "tolerance": tol,
                "active_meshlets": active_meshlets,
                "active_triangles": active_triangles,
                "stats": stats,
                "lod_triangles": {
                    "tol_0.0": t_fine,
                    "tol_0.25": t_med,
                    "tol_1.0": t_coarse,
                },
            }))
        }
        TerrainAction::Sculpt => {
            let id = req.id.ok_or("entity id required for terrain sculpt")?;
            let revision = req.revision.ok_or("revision required for terrain sculpt")?;
            let kind = BrushKind::parse(req.brush.as_deref().ok_or("brush kind required")?)
                .ok_or("unknown brush kind (use raise|lower|flatten|smooth)")?;
            let center = req.position.ok_or("position [x, z] required for sculpt")?;
            let radius = req.radius.unwrap_or(4.0);
            let strength = req.strength.unwrap_or(1.5);
            if !center.iter().all(|v| v.is_finite())
                || !radius.is_finite()
                || radius <= 0.0
                || !strength.is_finite()
            {
                return Err("sculpt parameters must be finite and radius > 0".into());
            }
            let root = session.project_root().to_path_buf();
            let (status, (file_str, edit_count)) =
                session.mutate_world(revision, |_reg, world| {
                    let e = find_entity(world, id)?;
                    let mut spec = world
                        .get::<Terrain>(e)
                        .cloned()
                        .ok_or_else(|| format!("entity {id} has no ferrix.terrain component"))?;
                    let origin = world
                        .get::<Transform>(e)
                        .map_or([0.0; 3], |tf| tf.translation.to_array());
                    spec.edits.push(TerrainBrushOp {
                        kind,
                        center: [center[0] - origin[0], center[1] - origin[2]],
                        radius,
                        strength,
                    });
                    let hf = Heightfield::generate(&spec);
                    let mesh_file = world
                        .get::<MeshAsset>(e)
                        .map_or_else(|| PathBuf::from("assets/terrain.glb"), |m| m.file.clone());
                    let vis = world.get::<Visual>(e).copied().unwrap_or(Visual {
                        shape: MeshShape::Plane,
                        color: [0.28, 0.42, 0.24],
                        roughness: 0.85,
                        emissive: 0.0,
                    });
                    hf.export_glb(vis.color, vis.roughness, &root.join(&mesh_file))?;
                    let count = spec.edits.len();
                    world.insert(e, spec);
                    Ok((mesh_file.to_string_lossy().replace('\\', "/"), count))
                })?;
            Ok(json!({
                "id": id,
                "file": file_str,
                "edits": edit_count,
                "revision": status["revision"],
            }))
        }
    }
}

#[cfg(test)]
mod material_tests {
    use super::*;

    #[test]
    fn multi_texture_preset_compiles_deduplicates_and_validates_with_naga() {
        let req: MaterialReq = serde_json::from_value(json!({
            "action": "create",
            "name": "pbr_brick",
            "preset": "textured",
            "albedo_texture": "assets/textures/brick_albedo.png",
            "normal_texture": "assets/textures/brick_normal.png",
            "normal_strength": 1.25,
            "roughness_texture": "assets/textures/brick_orm.png",
            "metallic_texture": "assets/textures/brick_orm.png",
            "texture_tiling": [2.0, 2.0]
        }))
        .expect("parse MaterialReq");

        let graph = build_preset_graph("pbr_brick", &req).expect("build graph");
        let bindings = graph.resolve_texture_bindings().expect("resolve bindings");
        // Shared ORM deduplicates to 3 bindings (albedo@1, normal@2, orm@3).
        assert_eq!(bindings.len(), 3);
        assert_eq!(bindings[0].binding, 1);
        assert_eq!(bindings[1].binding, 2);
        assert_eq!(bindings[2].binding, 3);
        assert_eq!(bindings[2].path, "assets/textures/brick_orm.png");

        let wgsl = graph.compile_wgsl().expect("compile WGSL");
        assert!(wgsl.contains("unpack_normal_ts("));
        assert!(wgsl.contains("1.250000"));

        // RON round-trip check.
        let ron_str = ron::ser::to_string_pretty(&graph, ron::ser::PrettyConfig::new())
            .expect("serialize RON");
        let round_tripped: MaterialGraph = ron::from_str(&ron_str).expect("deserialize RON");
        assert_eq!(round_tripped, graph);

        // Full Naga validation of composed scene shader.
        let composed = ferrix_render::scene::compose_material_shader(&wgsl);
        let module = wgpu::naga::front::wgsl::parse_str(&composed)
            .unwrap_or_else(|e| panic!("WGSL parse failed:\n{}", e.emit_to_string(&composed)));
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("WGSL validate failed:\n{}", e.emit_to_string(&composed)));
    }

    #[test]
    fn texture_path_traversal_is_rejected() {
        let req: MaterialReq = serde_json::from_value(json!({
            "action": "create",
            "name": "bad_path",
            "preset": "textured",
            "normal_texture": "../escape.png"
        }))
        .expect("parse MaterialReq");
        assert!(build_preset_graph("bad_path", &req).is_err());
    }
}
