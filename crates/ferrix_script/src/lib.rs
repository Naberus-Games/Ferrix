//! Godot-style embedded scripting engine (`.fx`) for Ferrix, powered by Rhai.
//! Supports `_ready(node)` and `_process(node, dt)` lifecycle callbacks,
//! pre-compiled AST execution at 120 Hz, and live syntax validation.

pub mod lsp;

use rhai::{AST, CustomType, Engine, EvalAltResult, Scope, TypeBuilder};

/// Live mutable node handle exposed to Godot-style `.fx` scripts as `node`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptNode {
    pub scene_id: u64,
    pub velocity: [f32; 3],
    pub audio_request: Option<bool>,
    pub anim_request: Option<bool>,
    pub nav_target: Option<[f32; 3]>,
    pub nav_stop: bool,
    pub pos_x: f32,
    pub pos_y: f32,
    pub pos_z: f32,
    pub base_x: f32,
    pub base_y: f32,
    pub base_z: f32,
    pub rot_y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub scale_z: f32,
    pub emissive: f32,
    pub light_intensity: f32,
    pub time: f32,
    pub player_dist: f32,
    pub collected: bool,
}

impl Default for ScriptNode {
    fn default() -> Self {
        Self {
            scene_id: 0,
            velocity: [0.; 3],
            audio_request: None,
            anim_request: None,
            nav_target: None,
            nav_stop: false,
            pos_x: 0.0,
            pos_y: 0.0,
            pos_z: 0.0,
            base_x: 0.0,
            base_y: 0.0,
            base_z: 0.0,
            rot_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            scale_z: 1.0,
            emissive: 0.0,
            light_intensity: 0.0,
            time: 0.0,
            player_dist: 999.0,
            collected: false,
        }
    }
}

impl CustomType for ScriptNode {
    fn build(mut builder: TypeBuilder<Self>) {
        builder
            .with_name("Node")
            .with_fn("play_audio", |n: &mut Self| n.audio_request = Some(true))
            .with_fn("stop_audio", |n: &mut Self| n.audio_request = Some(false))
            .with_fn("play_anim", |n: &mut Self| n.anim_request = Some(true))
            .with_fn("stop_anim", |n: &mut Self| n.anim_request = Some(false))
            .with_fn("nav_set_target", |n: &mut Self, x: f32, y: f32, z: f32| {
                n.nav_target = Some([x, y, z]);
                n.nav_stop = false;
            })
            .with_fn("nav_stop", |n: &mut Self| {
                n.nav_stop = true;
                n.nav_target = None;
            })
            .with_get("scene_id", |n: &mut Self| n.scene_id.to_string())
            .with_get_set(
                "vel_x",
                |n: &mut Self| n.velocity[0],
                |n: &mut Self, v: f32| n.velocity[0] = v,
            )
            .with_get_set(
                "vel_y",
                |n: &mut Self| n.velocity[1],
                |n: &mut Self, v: f32| n.velocity[1] = v,
            )
            .with_get_set(
                "vel_z",
                |n: &mut Self| n.velocity[2],
                |n: &mut Self, v: f32| n.velocity[2] = v,
            )
            .with_get_set(
                "pos_x",
                |n: &mut Self| n.pos_x,
                |n: &mut Self, v: f32| n.pos_x = v,
            )
            .with_get_set(
                "pos_y",
                |n: &mut Self| n.pos_y,
                |n: &mut Self, v: f32| n.pos_y = v,
            )
            .with_get_set(
                "pos_z",
                |n: &mut Self| n.pos_z,
                |n: &mut Self, v: f32| n.pos_z = v,
            )
            .with_get("base_x", |n: &mut Self| n.base_x)
            .with_get("base_y", |n: &mut Self| n.base_y)
            .with_get("base_z", |n: &mut Self| n.base_z)
            .with_get_set(
                "rot_y",
                |n: &mut Self| n.rot_y,
                |n: &mut Self, v: f32| n.rot_y = v,
            )
            .with_get_set(
                "scale_x",
                |n: &mut Self| n.scale_x,
                |n: &mut Self, v: f32| n.scale_x = v,
            )
            .with_get_set(
                "scale_y",
                |n: &mut Self| n.scale_y,
                |n: &mut Self, v: f32| n.scale_y = v,
            )
            .with_get_set(
                "scale_z",
                |n: &mut Self| n.scale_z,
                |n: &mut Self, v: f32| n.scale_z = v,
            )
            .with_get_set(
                "emissive",
                |n: &mut Self| n.emissive,
                |n: &mut Self, v: f32| n.emissive = v,
            )
            .with_get_set(
                "light_intensity",
                |n: &mut Self| n.light_intensity,
                |n: &mut Self, v: f32| n.light_intensity = v,
            )
            .with_get("time", |n: &mut Self| n.time)
            .with_get("player_dist", |n: &mut Self| n.player_dist)
            .with_fn("set_pos", |n: &mut Self, x: f32, y: f32, z: f32| {
                n.pos_x = x;
                n.pos_y = y;
                n.pos_z = z;
            })
            .with_fn("translate", |n: &mut Self, dx: f32, dy: f32, dz: f32| {
                n.pos_x += dx;
                n.pos_y += dy;
                n.pos_z += dz;
            })
            .with_fn("rotate_y", |n: &mut Self, rad: f32| {
                n.rot_y += rad;
            })
            .with_fn("collect", |n: &mut Self| {
                n.collected = true;
            });
    }
}

/// Physics hook names are resolved once per script compilation.
#[derive(Clone, Copy, Debug)]
pub enum Hook {
    CollisionEnter,
    CollisionExit,
    TriggerEnter,
    TriggerExit,
}
const HOOKS: [&str; 4] = [
    "_on_collision_enter",
    "_on_collision_exit",
    "_on_trigger_enter",
    "_on_trigger_exit",
];

pub struct RayHit {
    pub id: String,
    pub distance: f32,
    pub normal: [f32; 3],
}

/// Pre-compiled `.fx` script AST ready for zero-parse 120 Hz execution.
#[derive(Clone, Debug)]
pub struct CompiledScript {
    ast: AST,
    has_ready: bool,
    has_process: bool,
    physics: bool,
    hooks: [bool; 4],
}

/// Shared Rhai scripting VM configured with Ferrix node types and math helpers.
pub struct ScriptVm {
    pub(crate) engine: Engine,
}

impl Default for ScriptVm {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptVm {
    /// Construct a sandboxed `ScriptVm` with safe operation limits and math helpers.
    #[must_use]
    pub fn new() -> Self {
        let mut engine = Engine::new();
        engine.set_max_operations(50_000);
        engine.set_max_call_levels(16);
        engine.build_type::<ScriptNode>();
        engine.register_fn("sin", f32::sin);
        engine.register_fn("cos", f32::cos);
        engine.register_fn("abs", f32::abs);
        engine.register_fn("clamp", |x: f32, lo: f32, hi: f32| x.clamp(lo, hi));
        engine.register_fn("lerp", |a: f32, b: f32, t: f32| a + (b - a) * t);
        Self { engine }
    }

    /// Bind the host query without introducing a dependency on a particular solver.
    pub fn bind_raycast(
        &mut self,
        query: impl Fn(&ScriptNode, [f32; 3], f32) -> Option<RayHit> + 'static,
    ) {
        self.engine.register_fn(
            "raycast",
            move |node: &mut ScriptNode, x: f32, y: f32, z: f32, range: f32| {
                let mut map = rhai::Map::new();
                let hit = query(node, [x, y, z], range);
                map.insert("hit".into(), hit.is_some().into());
                if let Some(h) = hit {
                    map.insert("id".into(), h.id.into());
                    map.insert("distance".into(), h.distance.into());
                    for (name, v) in ["nx", "ny", "nz"].into_iter().zip(h.normal) {
                        map.insert(name.into(), v.into());
                    }
                }
                map
            },
        );
    }

    /// Invoke the fixed-step physics hook before integration.
    /// # Errors
    /// Returns the Rhai runtime diagnostic on failure.
    pub fn call_physics(
        &self,
        script: &CompiledScript,
        node: &mut ScriptNode,
        dt: f32,
    ) -> Result<(), String> {
        if script.physics {
            *node = self
                .engine
                .call_fn(
                    &mut Scope::new(),
                    &script.ast,
                    "_physics_process",
                    (node.clone(), dt),
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    /// Deliver one contact or trigger transition.
    /// # Errors
    /// Returns the Rhai runtime diagnostic on failure.
    pub fn call_event(
        &self,
        script: &CompiledScript,
        node: &mut ScriptNode,
        hook: Hook,
        other: impl FnOnce() -> String,
    ) -> Result<(), String> {
        if script.hooks[hook as usize] {
            *node = self
                .engine
                .call_fn(
                    &mut Scope::new(),
                    &script.ast,
                    HOOKS[hook as usize],
                    (node.clone(), other()),
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Compile a `.fx` script source string into an executable [`CompiledScript`].
    /// # Errors
    /// Returns the human-readable Rhai parse diagnostic on syntax errors.
    pub fn compile(&self, source: &str) -> Result<CompiledScript, String> {
        let ast = self.engine.compile(source).map_err(|e| e.to_string())?;
        let has_ready = ast.iter_functions().any(|f| f.name == "_ready");
        let has_process = ast.iter_functions().any(|f| f.name == "_process");
        let physics = ast.iter_functions().any(|f| f.name == "_physics_process");
        let hooks = HOOKS.map(|name| ast.iter_functions().any(|f| f.name == name));
        Ok(CompiledScript {
            ast,
            has_ready,
            has_process,
            physics,
            hooks,
        })
    }

    /// Validate script syntax without executing it (used by the in-engine Code Editor).
    /// # Errors
    /// Returns the parse error string if invalid.
    pub fn validate(&self, source: &str) -> Result<(), String> {
        self.engine
            .compile(source)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Invoke `_ready(node)` once when a script starts.
    /// # Errors
    /// Returns a runtime error string if the script fails.
    pub fn call_ready(&self, script: &CompiledScript, node: &mut ScriptNode) -> Result<(), String> {
        if !script.has_ready {
            return Ok(());
        }
        let mut scope = Scope::new();
        let updated: ScriptNode = self
            .engine
            .call_fn(&mut scope, &script.ast, "_ready", (node.clone(),))
            .or_else(|e| {
                // Allow void `_ready(node)` that mutates `node` without returning it.
                if matches!(*e, EvalAltResult::ErrorMismatchOutputType(..)) {
                    Ok(node.clone())
                } else {
                    Err(e)
                }
            })
            .map_err(|e| e.to_string())?;
        *node = updated;
        Ok(())
    }

    /// Invoke `_process(node, dt)` on each fixed simulation tick.
    /// The script may return the modified `node` (`return node;`).
    /// # Errors
    /// Returns a runtime error string if the script fails.
    pub fn call_process(
        &self,
        script: &CompiledScript,
        node: &mut ScriptNode,
        dt: f32,
    ) -> Result<(), String> {
        if !script.has_process {
            return Ok(());
        }
        let mut scope = Scope::new();
        let updated: ScriptNode = self
            .engine
            .call_fn(&mut scope, &script.ast, "_process", (node.clone(), dt))
            .map_err(|e| e.to_string())?;
        *node = updated;
        Ok(())
    }
}

/// Starter template for newly created `.fx` scripts in the editor.
#[must_use]
pub fn default_script_template(entity_name: &str) -> String {
    format!(
        "// {entity_name} — Ferrix Script (.fx)\n\
         // Runs at 120 Hz in Play Mode. Edit and press Cmd+S to hot-reload live.\n\n\
         fn _ready(node) {{\n    \
             node\n\
         }}\n\n\
         fn _process(node, dt) {{\n    \
             node.rotate_y(dt * 1.2);\n    \
             node.pos_y = node.base_y + sin(node.time * 2.5) * 0.15;\n    \
             node\n\
         }}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_methods_work_from_contact_and_lifecycle_hooks() {
        let vm = ScriptVm::new();
        let script=vm.compile("fn _on_collision_enter(node, other) {node.play_audio();node} fn _process(node,dt){node.stop_audio();node}").unwrap();
        let mut node = ScriptNode::default();
        vm.call_event(&script, &mut node, Hook::CollisionEnter, || "1".into())
            .unwrap();
        assert_eq!(node.audio_request, Some(true));
        vm.call_process(&script, &mut node, 0.01).unwrap();
        assert_eq!(node.audio_request, Some(false));
    }

    #[test]
    fn compiles_and_runs_ready_and_process() {
        let vm = ScriptVm::new();
        let src = r"
            fn _ready(node) {
                node.emissive = 2.0;
                node
            }
            fn _process(node, dt) {
                node.rotate_y(dt * 2.0);
                node.pos_y = node.base_y + sin(node.time * 3.0) * 0.5;
                if node.player_dist < 1.5 {
                    node.collect();
                }
                node
            }
        ";
        let compiled = vm.compile(src).unwrap();
        let mut node = ScriptNode {
            base_y: 1.0,
            pos_y: 1.0,
            time: std::f32::consts::FRAC_PI_2 / 3.0,
            player_dist: 1.0,
            ..ScriptNode::default()
        };
        vm.call_ready(&compiled, &mut node).unwrap();
        assert!((node.emissive - 2.0).abs() < 0.001);

        vm.call_process(&compiled, &mut node, 0.5).unwrap();
        assert!((node.rot_y - 1.0).abs() < 0.001);
        assert!((node.pos_y - 1.5).abs() < 0.01);
        assert!(node.collected);
    }

    #[test]
    fn rejects_invalid_syntax() {
        let vm = ScriptVm::new();
        assert!(vm.validate("fn _process(node, dt { broken").is_err());
    }
}
