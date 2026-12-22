use ferrix_core::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

pub type Result<T> = std::result::Result<T, String>;
use ferrix_scene::Velocity;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Query {
    id: Option<u64>,
    name: Option<String>,
    component: Option<Component>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Component {
    Name,
    Transform,
    Velocity,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Transaction {
    revision: u64,
    #[schemars(length(min = 1, max = 128))]
    operations: Vec<Edit>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Spawn {
        id: u64,
        name: String,
        translation: [f32; 3],
    },
    Despawn {
        id: u64,
    },
    Rename {
        id: u64,
        name: String,
    },
    SetComponent {
        id: u64,
        key: String,
        ron: String,
    },
    RemoveComponent {
        id: u64,
        key: String,
    },
    Move {
        id: u64,
        translation: [f32; 3],
    },
    Transform {
        id: u64,
        translation: [f32; 3],
        rotation: [f32; 4],
        scale: [f32; 3],
    },
    Velocity {
        id: u64,
        value: [f32; 3],
    },
    RemoveVelocity {
        id: u64,
    },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    revision: u64,
    #[schemars(range(min = 1, max = 600))]
    ticks: u16,
    /// Optional velocity input applied to the sandbox cube at the first tick.
    cube_velocity: Option<[f32; 3]>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    pub action: Action,
    pub revision: Option<u64>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Diff,
    Save,
    Reload,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct History {
    revision: u64,
    action: Direction,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Undo,
    Redo,
}

#[derive(Deserialize, JsonSchema, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    id: String,
    /// Parent-relative x, y, width and height in capture pixels.
    pub rect: [u16; 4],
    pub rgb: [u8; 3],
    #[serde(default)]
    pub children: Vec<Panel>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    revision: u64,
    panels: Vec<Panel>,
}

fn validate_panels<'a>(
    panels: &'a [Panel],
    size: [u16; 2],
    depth: u8,
    ids: &mut BTreeSet<&'a str>,
) -> Result<()> {
    for p in panels {
        let [x, y, w, h] = p.rect;
        if depth > 8
            || ids.len() >= 128
            || p.id.trim().is_empty()
            || p.id.len() > 64
            || !ids.insert(&p.id)
            || w == 0
            || h == 0
            || x.checked_add(w).is_none_or(|r| r > size[0])
            || y.checked_add(h).is_none_or(|b| b > size[1])
        {
            return Err("duplicate/invalid panel, out of bounds, or tree limit exceeded".into());
        }
        validate_panels(&p.children, [w, h], depth + 1, ids)?;
    }
    Ok(())
}

fn find(world: &World, id: u64) -> Result<Entity> {
    world
        .query::<SceneId>()
        .find_map(|(e, key)| (key.0 == id).then_some(e))
        .ok_or_else(|| format!("unknown scene id {id}"))
}

fn rows(registry: &SceneRegistry, world: &World) -> Result<BTreeMap<u64, Value>> {
    world
        .query::<SceneId>()
        .map(|(e, id)| {
            let row = json!({
                "id": id.0,
                "components": registry.extras(world,e).map_err(|e|e.to_string())?,
                "name": world.get::<Name>(e),
                "transform": world.get::<Transform>(e),
                "sandbox.velocity": world.get::<Velocity>(e).map(|v| v.0)
            });
            Ok((id.0, row))
        })
        .collect()
}

fn verify(world: &World) -> Result<()> {
    ferrix_core::hierarchy::validate_hierarchy(world).map_err(|e| e.to_string())?;
    if world.len() > 4096
        || world
            .query::<SceneId>()
            .any(|(_, id)| id.0 == 0 || id.0 > 9_007_199_254_740_991)
        || world
            .query::<Name>()
            .any(|(_, s)| s.0.trim().is_empty() || s.0.len() > 256)
        || world.query::<Velocity>().any(|(_, v)| !v.0.is_finite())
    {
        return Err("invalid id, name, velocity or scene size".into());
    }
    Ok(())
}

fn apply(registry: &SceneRegistry, world: &mut World, edit: Edit) -> Result<()> {
    match edit {
        Edit::Spawn {
            id,
            name,
            translation,
        } => {
            if find(world, id).is_ok() {
                return Err("duplicate scene id".into());
            }
            world.spawn((
                SceneId(id),
                Name(name),
                Transform {
                    translation: translation.into(),
                    ..Transform::IDENTITY
                },
            ));
        }
        Edit::Despawn { id } => {
            world.despawn(find(world, id)?);
        }
        Edit::Rename { id, name } => {
            world.insert(find(world, id)?, Name(name));
        }
        Edit::SetComponent { id, key, ron } => registry
            .edit_extra(world, find(world, id)?, &key, Some(&ron))
            .map_err(|e| e.to_string())?,
        Edit::RemoveComponent { id, key } => registry
            .edit_extra(world, find(world, id)?, &key, None)
            .map_err(|e| e.to_string())?,
        Edit::Move { id, translation } => {
            world
                .get_mut::<Transform>(find(world, id)?)
                .ok_or("missing transform")?
                .translation = translation.into();
        }
        Edit::Transform {
            id,
            translation,
            rotation,
            scale,
        } => {
            world.insert(
                find(world, id)?,
                Transform {
                    translation: translation.into(),
                    rotation: Quat::from_array(rotation),
                    scale: scale.into(),
                },
            );
        }
        Edit::Velocity { id, value } => {
            world.insert(find(world, id)?, Velocity(value.into()));
        }
        Edit::RemoveVelocity { id } => {
            world
                .remove::<Velocity>(find(world, id)?)
                .ok_or("missing velocity")?;
        }
    }
    Ok(())
}

struct Frame {
    world: World,
    tick: u64,
    panels: Vec<Panel>,
}

pub struct Session {
    project_root: PathBuf,
    registry: SceneRegistry,
    path: PathBuf,
    baseline: Option<String>,
    revision: u64,
    current: Frame,
    undo: Option<Frame>,
    redo: Option<Frame>,
}

fn read(path: &PathBuf) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
fn decode(registry: &SceneRegistry, source: Option<&str>) -> Result<World> {
    let world = if let Some(text) = source {
        registry.from_ron(text).map_err(|e| e.to_string())?
    } else {
        let mut world = registry
            .from_ron(include_str!("../../../examples/sandbox/assets/start.ron"))
            .map_err(|e| e.to_string())?;
        registry
            .instantiate(
                &mut world,
                include_str!("../../../examples/sandbox/assets/cube.prefab.ron"),
            )
            .map_err(|e| e.to_string())?;
        world
    };
    verify(&world)?;
    Ok(world)
}

impl Session {
    pub fn open_scene(project_root: PathBuf, path: PathBuf) -> Result<Self> {
        let registry = ferrix_scene::registry()?;
        let baseline = read(&path)?;
        let world = decode(&registry, baseline.as_deref())?;
        Ok(Self {
            project_root,
            registry,
            path,
            baseline,
            revision: 0,
            current: Frame {
                world,
                tick: 0,
                panels: vec![],
            },
            undo: None,
            redo: None,
        })
    }

    pub fn project_root(&self) -> &std::path::Path {
        &self.project_root
    }

    pub fn scene_path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn registry(&self) -> &SceneRegistry {
        &self.registry
    }

    pub fn world(&self) -> &World {
        &self.current.world
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn panels(&self) -> &[Panel] {
        &self.current.panels
    }

    pub fn has_scene_visuals(&self) -> bool {
        let w = &self.current.world;
        w.query::<ferrix_scene::Visual>().next().is_some()
            || w.query::<ferrix_render::scene::MeshAsset>()
                .next()
                .is_some()
            || w.query::<ferrix_scene::PointLight>().next().is_some()
    }

    pub fn mutate_world<T, F>(&mut self, revision: u64, f: F) -> Result<(Value, T)>
    where
        F: FnOnce(&SceneRegistry, &mut World) -> Result<T>,
    {
        let mut next = self.stage(revision)?;
        let out = f(&self.registry, &mut next.world)?;
        verify(&next.world)?;
        let status = self.commit(next)?;
        Ok((status, out))
    }

    pub fn inspect_scene(
        &self,
        focus_id: Option<u64>,
        width: u32,
        height: u32,
    ) -> Result<(Value, Option<Vec3>)> {
        let world = &self.current.world;
        let focus = if let Some(id) = focus_id {
            let e = find(world, id)?;
            world.get::<Transform>(e).map(|tf| tf.translation)
        } else {
            None
        };
        Ok((
            json!({
                "revision": self.revision,
                "tick": self.current.tick,
                "mode": "scene",
                "focus_id": focus_id,
                "entities": rows(&self.registry, world)?.into_values().collect::<Vec<_>>(),
                "width": width,
                "height": height
            }),
            focus,
        ))
    }

    fn check(&self, revision: u64) -> Result<()> {
        if revision != self.revision {
            return Err(format!("stale revision, current is {}", self.revision));
        }
        Ok(())
    }
    fn status(&self) -> Value {
        json!({
            "revision": self.revision,
            "tick": self.current.tick,
            "count": self.current.world.len(),
            "undo": self.undo.is_some(),
            "redo": self.redo.is_some()
        })
    }
    pub fn query(&self, q: &Query) -> Result<Value> {
        let mut out = self.status();
        let records: Vec<_> = rows(&self.registry, &self.current.world)?
            .into_iter()
            .filter(|(id, v)| {
                q.id.is_none_or(|i| i == *id)
                    && q.name
                        .as_ref()
                        .is_none_or(|s| v["name"].as_str() == Some(s))
                    && match q.component {
                        None => true,
                        Some(Component::Name) => !v["name"].is_null(),
                        Some(Component::Transform) => !v["transform"].is_null(),
                        Some(Component::Velocity) => !v["sandbox.velocity"].is_null(),
                    }
            })
            .map(|(_, v)| v)
            .collect();
        out["entities"] = Value::Array(records);
        out["panels"] = json!(self.current.panels);
        Ok(out)
    }

    fn commit(&mut self, next: Frame) -> Result<Value> {
        verify(&next.world)?;
        self.registry
            .to_ron(&next.world, DocumentKind::Scene)
            .map_err(|e| e.to_string())?;
        self.undo = Some(std::mem::replace(&mut self.current, next));
        self.redo = None;
        self.revision += 1;
        Ok(self.status())
    }
    fn stage(&self, revision: u64) -> Result<Frame> {
        self.check(revision)?;
        let text = self
            .registry
            .to_ron(&self.current.world, DocumentKind::Scene)
            .map_err(|e| e.to_string())?;
        let world = self.registry.from_ron(&text).map_err(|e| e.to_string())?;
        Ok(Frame {
            world,
            tick: self.current.tick,
            panels: self.current.panels.clone(),
        })
    }
    pub fn edit(&mut self, t: Transaction) -> Result<Value> {
        if !(1..=128).contains(&t.operations.len()) {
            return Err("expected 1 to 128 edits".into());
        }
        let mut next = self.stage(t.revision)?;
        for op in t.operations {
            if self.baseline.is_none() && matches!(op, Edit::Despawn { id: 2 }) {
                return Err("starter cube is required".into());
            }
            apply(&self.registry, &mut next.world, op)?;
        }
        self.commit(next)
    }
    pub fn layout(&mut self, t: Layout) -> Result<Value> {
        let mut next = self.stage(t.revision)?;
        validate_panels(&t.panels, [768, 512], 1, &mut BTreeSet::new())?;
        next.panels = t.panels;
        self.commit(next)
    }
    pub fn step(&mut self, t: &Step) -> Result<Value> {
        if !(1..=600).contains(&t.ticks) {
            return Err("expected 1 to 600 ticks".into());
        }
        let mut next = self.stage(t.revision)?;
        if let Some(value) = t.cube_velocity {
            apply(
                &self.registry,
                &mut next.world,
                Edit::Velocity { id: 2, value },
            )?;
        }
        for _ in 0..t.ticks {
            for (_, velocity, transform) in next.world.query_pair_mut::<Velocity, Transform>() {
                transform.translation += velocity.0 * (1. / 60.);
            }
        }
        next.tick += u64::from(t.ticks);
        self.commit(next)
    }
    pub fn history(&mut self, h: &History) -> Result<Value> {
        self.check(h.revision)?;
        let (src, dst) = match h.action {
            Direction::Undo => (&mut self.undo, &mut self.redo),
            Direction::Redo => (&mut self.redo, &mut self.undo),
        };
        let next = src.take().ok_or("history unavailable")?;
        *dst = Some(std::mem::replace(&mut self.current, next));
        self.revision += 1;
        Ok(self.status())
    }
    pub fn sync(&mut self, req: &Sync) -> Result<Value> {
        let disk = read(&self.path)?;
        if matches!(req.action, Action::Diff) {
            let a = rows(&self.registry, &decode(&self.registry, disk.as_deref())?)?;
            let b = rows(&self.registry, &self.current.world)?;
            let ids: BTreeSet<_> = a.keys().chain(b.keys()).collect();
            let diff: Vec<_> = ids
                .into_iter()
                .filter(|id| a.get(id) != b.get(id))
                .map(|id| json!({"id":id,"disk":a.get(id),"runtime":b.get(id)}))
                .collect();
            return Ok(json!({
                "revision": self.revision,
                "external_change": disk != self.baseline,
                "saved": disk.is_some(),
                "changes": diff
            }));
        }
        self.check(req.revision.ok_or("revision required")?)?;
        if matches!(req.action, Action::Reload) {
            let world = decode(&self.registry, disk.as_deref())?;
            let result = self.commit(Frame {
                world,
                tick: 0,
                panels: self.current.panels.clone(),
            })?;
            self.baseline = disk;
            return Ok(result);
        }
        if disk != self.baseline {
            return Err("scene changed on disk, inspect diff and reload".into());
        }
        let text = self
            .registry
            .to_ron(&self.current.world, DocumentKind::Scene)
            .map_err(|e| e.to_string())?;
        fs::create_dir_all(self.path.parent().ok_or("invalid scene path")?)
            .map_err(|e| e.to_string())?;
        self.registry
            .save(&self.current.world, DocumentKind::Scene, &self.path)
            .map_err(|e| e.to_string())?;
        self.baseline = Some(text);
        self.revision += 1;
        Ok(self.status())
    }
    pub fn inspect(&self) -> Result<(Value, Mat4, Vec<Panel>)> {
        let world = &self.current.world;
        let model = world
            .get::<Transform>(find(world, 2)?)
            .ok_or("missing cube")?
            .matrix();
        Ok((
            json!({
                "revision": self.revision,
                "tick": self.current.tick,
                "rendered_id": 2,
                "entities": rows(&self.registry,world)?.into_values().collect::<Vec<_>>(),
                "width": 768,
                "height": 512
            }),
            model,
            self.current.panels.clone(),
        ))
    }
}
