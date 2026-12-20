use super::{Camera, Editor, Name, Scene, SceneId, SceneRegistry, Selection, Transform, Velocity};
use crate::transform::{Change, Constraint, Edit, Input, Screen, Space, Tool, gizmo_axes};
use ferrix_core::prelude::DocumentKind;
use glam::Vec2;
use gpui::{KeyDownEvent, Pixels, Point, Window};
use std::path::Path;

const SAVE: &str = ".ferrix/sandbox.ron";

impl Scene {
    pub fn registry() -> Result<SceneRegistry, String> {
        let mut registry = SceneRegistry::default();
        registry
            .register::<Velocity>("sandbox.velocity")
            .map_err(|e| e.to_string())?;
        Ok(registry)
    }
    pub fn open(path: &Path) -> Result<Self, String> {
        let world = Self::registry()?.load(path).map_err(|e| e.to_string())?;
        let cube = world
            .query::<SceneId>()
            .find(|(_, id)| **id == SceneId(2))
            .map(|(id, _)| id)
            .ok_or("Missing sandbox cube")?;
        if world.get::<Transform>(cube).is_none() || world.get::<Name>(cube).is_none() {
            return Err("Invalid sandbox cube".into());
        }
        Ok(Self { world, cube })
    }
    pub fn startup(smoke: bool) -> Result<Self, String> {
        if !smoke && Path::new(SAVE).try_exists().map_err(|e| e.to_string())? {
            Self::open(Path::new(SAVE))
        } else {
            Self::load()
        }
    }
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        Self::registry()?
            .save(&self.world, DocumentKind::Scene, path)
            .map_err(|e| e.to_string())
    }
    fn save(&self) -> Result<(), String> {
        self.save_to(Path::new(SAVE))
    }
}

#[derive(Default)]
pub struct Controls {
    pub tool: Tool,
    pub space: Space,
    pub snap: bool,
    pub hover: Option<Constraint>,
    pub edit: Option<Edit>,
    undo: Vec<Change>,
    redo: Vec<Change>,
    notice: String,
}

impl Controls {
    fn cancel_in(&mut self, world: &mut super::World) {
        if let Some(edit) = self.edit.take() {
            world.insert(edit.id, edit.before);
        }
        self.notice.clear();
    }

    fn preview_in(&mut self, world: &mut super::World, screen: Screen) -> bool {
        let Some(edit) = &self.edit else {
            return true;
        };
        let result = edit.result(screen);
        world.insert(edit.id, result.unwrap_or(edit.before));
        result.is_some()
    }

    fn commit_in(&mut self, world: &mut super::World, screen: Screen) {
        if !self.preview_in(world, screen) {
            return;
        }
        if let Some(edit) = self.edit.take() {
            let Some(after) = world.get::<Transform>(edit.id).copied() else {
                return;
            };
            if after != edit.before {
                self.undo.push(Change {
                    id: edit.id,
                    before: edit.before,
                    after,
                });
                self.redo.clear();
                self.notice = "Modified   ·   Ctrl/Cmd+S to save".into();
            }
        }
    }

    fn step_history(
        &mut self,
        world: &mut super::World,
        redo: bool,
    ) -> Option<ferrix_core::Entity> {
        self.cancel_in(world);
        let (source, dest) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let change = source.pop()?;
        let id = change.id;
        world.insert(id, if redo { change.after } else { change.before });
        dest.push(change);
        Some(id)
    }
}
impl Editor {
    pub fn selected(&self) -> Option<Transform> {
        let Selection::Entity(id) = self.selection else {
            return None;
        };
        self.scene.world.get::<Transform>(id).copied()
    }
    pub fn screen(&self) -> Screen {
        Screen {
            camera: self.camera,
            size: self.extent,
        }
    }
    pub fn local(&self, p: Point<Pixels>) -> Vec2 {
        let left = if self.panels {
            self.left + super::ui::DIVIDER
        } else {
            0.
        };
        Vec2::new(f32::from(p.x) - left, f32::from(p.y) - super::ui::TOP)
    }
    pub fn set_tool(&mut self, tool: Tool) {
        self.cancel();
        self.playing = None;
        self.angle = 0.;
        self.controls.tool = tool;
        self.controls.hover = None;
    }

    pub fn begin(&mut self, tool: Tool, input: Input, lock: Constraint, p: Vec2) {
        self.cancel();
        let Selection::Entity(id) = self.selection else {
            return;
        };
        let Some(before) = self.selected() else {
            return;
        };
        self.playing = None;
        self.angle = 0.;
        self.drag = None;
        self.controls.tool = tool;
        self.controls.hover = None;
        self.controls.notice.clear();
        self.controls.edit = Some(Edit {
            id,
            before,
            tool,
            axes: gizmo_axes(before, tool, self.controls.space),
            lock,
            input,
            snap: self.controls.snap,
            number: String::new(),
            from: p,
            to: p,
        });
    }
    pub fn cancel(&mut self) {
        self.controls.cancel_in(&mut self.scene.world);
    }
    fn preview(&mut self) -> bool {
        let screen = self.screen();
        self.controls.preview_in(&mut self.scene.world, screen)
    }
    pub fn commit(&mut self) {
        let screen = self.screen();
        self.controls.commit_in(&mut self.scene.world, screen);
    }
    fn history(&mut self, redo: bool) {
        if let Some(id) = self.controls.step_history(&mut self.scene.world, redo) {
            self.playing = None;
            self.angle = 0.;
            self.selection = Selection::Entity(id);
        }
    }
    pub fn save(&mut self) {
        self.commit();
        if self.controls.edit.is_none() {
            self.controls.notice = self.scene.save().map_or_else(
                |e| format!("Save failed · {e}"),
                |()| format!("Saved  ·  {SAVE}"),
            );
        }
    }
    pub fn status(&self) -> String {
        if let Some(edit) = &self.controls.edit {
            let input = if matches!(edit.input, Input::Field(_)) {
                "Enter value"
            } else {
                edit.tool.name()
            };
            let hint = if edit.result(self.screen()).is_none() {
                "Invalid value"
            } else if edit.input == Input::Handle {
                "Release to apply"
            } else {
                "Enter to apply"
            };
            return format!(
                "{input}   ·   {}   {}     {hint}   ·   Esc to cancel",
                edit.lock.name(),
                edit.number
            );
        }
        if !self.controls.notice.is_empty() {
            return self.controls.notice.clone();
        }
        "W Move · E Rotate · R Scale · Middle-drag Orbit (Shift+Middle Pan) · Ctrl/Cmd+Z Undo · Ctrl/Cmd+S Save".into()
    }

    pub fn hover_view(&mut self, p: Point<Pixels>) -> bool {
        let hit = if self.playing.is_none() && self.controls.edit.is_none() {
            let pos = self.local(p);
            let screen = self.screen();
            self.selected()
                .and_then(|t| screen.hit_gizmo(pos, t, self.controls.tool, self.controls.space))
        } else {
            None
        };
        if hit != self.controls.hover {
            self.controls.hover = hit;
            return true;
        }
        false
    }

    pub fn press_view(&mut self, p: Point<Pixels>) {
        if self.controls.edit.is_some() {
            self.commit();
            return;
        }
        let pos = self.local(p);
        let screen = self.screen();
        let tool = self.controls.tool;
        if self.playing.is_none() {
            if let Some(lock) = self
                .selected()
                .and_then(|t| screen.hit_gizmo(pos, t, tool, self.controls.space))
            {
                self.begin(tool, Input::Handle, lock, pos);
                return;
            }
        }
        let cube = self.scene.cube;
        if let Some(mut t) = self.scene.world.get::<Transform>(cube).copied() {
            t.rotation = super::Quat::from_rotation_y(self.rotation()) * t.rotation;
            if screen.hits(pos, t) {
                self.selection = Selection::Entity(cube);
            } else if let Some((id, _)) = self.scene.world.query::<Transform>().find(|(id, t)| {
                *id != cube
                    && screen
                        .project(t.translation)
                        .is_some_and(|v| v.distance(pos) < 12.)
            }) {
                self.selection = Selection::Entity(id);
            }
        }
    }

    pub fn motion(&mut self, p: Point<Pixels>, snap_mod: bool) -> bool {
        let pos = self.local(p);
        let base_snap = self.controls.snap;
        if let Some(edit) = &mut self.controls.edit {
            if !matches!(edit.input, Input::Field(_)) {
                edit.to = pos;
                edit.snap = base_snap ^ snap_mod;
                self.preview();
                return true;
            }
        }
        false
    }

    pub fn key(&mut self, event: &KeyDownEvent, window: &Window) -> bool {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let shift = stroke.modifiers.shift;
        if stroke.modifiers.control || stroke.modifiers.platform {
            match key {
                "z" => self.history(shift),
                "y" => self.history(true),
                "s" => self.save(),
                "`" | "~" => self.controls.space = self.controls.space.toggle(),
                _ => return false,
            }
            return true;
        }
        if self.controls.edit.is_some() {
            match key {
                "escape" => self.cancel(),
                "enter" | "return" => self.commit(),
                _ => self.edit_key(key, shift),
            }
            return true;
        }
        match key {
            "w" => self.set_tool(Tool::Move),
            "e" => self.set_tool(Tool::Rotate),
            "r" => self.set_tool(Tool::Scale),
            "g" => self.begin(
                Tool::Move,
                Input::Key,
                Constraint::Free,
                self.local(window.mouse_position()),
            ),
            "space" => self.toggle(),
            "f" => {
                self.camera = Camera::default();
                if let Some(t) = self.selected() {
                    self.camera.center = t.translation;
                    self.camera.distance *= t.scale.max_element();
                }
            }
            "escape" => self.reset(),
            "tab" => self.panels = !self.panels,
            _ => return false,
        }
        true
    }

    fn edit_key(&mut self, key: &str, shift: bool) {
        let Some(edit) = &mut self.controls.edit else {
            return;
        };
        match key {
            "x" | "y" | "z" if edit.input == Input::Key => {
                let i = match key {
                    "x" => 0,
                    "y" => 1,
                    _ => 2,
                };
                let lock = if shift {
                    Constraint::Plane(i)
                } else {
                    Constraint::Axis(i)
                };
                edit.lock = if edit.lock == lock {
                    Constraint::Free
                } else {
                    lock
                };
            }
            "backspace" => {
                edit.number.pop();
            }
            "-" => {
                if edit.number.starts_with('-') {
                    edit.number.remove(0);
                } else if edit.number.len() < 12 {
                    edit.number.insert(0, '-');
                }
            }
            "." if !edit.number.contains('.') => edit.number.push('.'),
            s if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() && edit.number.len() < 12 => {
                edit.number.push_str(s);
            }
            _ => return,
        }
        self.preview();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_core::prelude::{Quat, Vec3};

    #[test]
    fn cancel_restores_original_and_history_undoes_and_redoes() {
        let mut scene = Scene::load().unwrap();
        let original = *scene.world.get::<Transform>(scene.cube).unwrap();
        let screen = Screen {
            camera: Camera::default(),
            size: Vec2::new(800., 600.),
        };
        let mut controls = Controls {
            edit: Some(Edit {
                id: scene.cube,
                before: original,
                tool: Tool::Move,
                axes: gizmo_axes(original, Tool::Move, Space::World),
                lock: Constraint::Axis(0),
                input: Input::Key,
                snap: false,
                number: "3".into(),
                from: Vec2::ZERO,
                to: Vec2::ZERO,
            }),
            ..Controls::default()
        };
        assert!(controls.preview_in(&mut scene.world, screen));
        assert!(
            (scene
                .world
                .get::<Transform>(scene.cube)
                .unwrap()
                .translation
                .x
                - 3.0)
                .abs()
                < 0.0001
        );
        controls.cancel_in(&mut scene.world);
        assert_eq!(*scene.world.get::<Transform>(scene.cube).unwrap(), original);
        assert!(controls.undo.is_empty());

        controls.edit = Some(Edit {
            id: scene.cube,
            before: original,
            tool: Tool::Rotate,
            axes: gizmo_axes(original, Tool::Rotate, Space::World),
            lock: Constraint::Axis(1),
            input: Input::Key,
            snap: false,
            number: "30".into(),
            from: Vec2::ZERO,
            to: Vec2::ZERO,
        });
        controls.commit_in(&mut scene.world, screen);
        let rotated = *scene.world.get::<Transform>(scene.cube).unwrap();
        assert!(
            rotated
                .rotation
                .abs_diff_eq(Quat::from_rotation_y(30.0_f32.to_radians()), 0.0001)
        );

        assert_eq!(
            controls.step_history(&mut scene.world, false),
            Some(scene.cube)
        );
        assert_eq!(*scene.world.get::<Transform>(scene.cube).unwrap(), original);

        assert_eq!(
            controls.step_history(&mut scene.world, true),
            Some(scene.cube)
        );
        assert_eq!(*scene.world.get::<Transform>(scene.cube).unwrap(), rotated);

        // A new committed edit clears the redo stack after undo.
        assert_eq!(
            controls.step_history(&mut scene.world, false),
            Some(scene.cube)
        );
        controls.edit = Some(Edit {
            id: scene.cube,
            before: original,
            tool: Tool::Scale,
            axes: gizmo_axes(original, Tool::Scale, Space::World),
            lock: Constraint::Free,
            input: Input::Key,
            snap: false,
            number: "2".into(),
            from: Vec2::ZERO,
            to: Vec2::ZERO,
        });
        controls.commit_in(&mut scene.world, screen);
        assert!(controls.step_history(&mut scene.world, true).is_none());
        assert!(
            scene
                .world
                .get::<Transform>(scene.cube)
                .unwrap()
                .scale
                .abs_diff_eq(Vec3::splat(2.0), 0.0001)
        );
    }

    #[test]
    fn save_and_reload_preserves_committed_edits() {
        let mut scene = Scene::load().unwrap();
        let edited = Transform {
            translation: Vec3::new(1.5, 2.25, -0.75),
            rotation: Quat::from_rotation_y(45.0_f32.to_radians()),
            scale: Vec3::new(1.2, 0.8, 1.5),
        };
        scene.world.insert(scene.cube, edited);

        let path =
            std::env::temp_dir().join(format!("ferrix-editor-m13-test-{}.ron", std::process::id()));
        scene.save_to(&path).unwrap();
        let reloaded = Scene::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let loaded = *reloaded.world.get::<Transform>(reloaded.cube).unwrap();
        assert!(loaded.translation.abs_diff_eq(edited.translation, 0.0001));
        assert!(loaded.rotation.abs_diff_eq(edited.rotation, 0.0001));
        assert!(loaded.scale.abs_diff_eq(edited.scale, 0.0001));

        // Bundled sandbox remains untouched.
        let fresh = Scene::load().unwrap();
        assert!(
            fresh
                .world
                .get::<Transform>(fresh.cube)
                .unwrap()
                .translation
                .abs_diff_eq(Vec3::Y, 0.0001)
        );
    }
}
