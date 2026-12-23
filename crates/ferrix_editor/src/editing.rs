use super::{
    Camera, Editor, MeshShape, Name, PointLight, Scene, SceneId, SceneRegistry, Script, ScriptKind,
    Selection, Transform, Visual,
};
use crate::transform::{Change, Constraint, Edit, Input, Screen, Space, Tool, gizmo_axes};
use ferrix_core::prelude::DocumentKind;
use ferrix_render::scene::MeshAsset;
use glam::{Vec2, Vec3};
use gpui::{KeyDownEvent, Pixels, Point, Window};
use std::path::Path;

impl Scene {
    pub fn registry() -> Result<SceneRegistry, String> {
        ferrix_scene::registry()
    }
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut world = Self::registry()?.load(path).map_err(|e| e.to_string())?;
        MeshAsset::resolve_world(&mut world, path);
        let cube = world
            .query::<SceneId>()
            .find(|(_, id)| **id == SceneId(2))
            .map(|(id, _)| id)
            .filter(|&id| world.get::<Transform>(id).is_some())
            .or_else(|| {
                let mut items: Vec<_> = world.query::<SceneId>().collect();
                items.sort_by_key(|(_, id)| **id);
                items
                    .into_iter()
                    .find(|(e, _)| world.get::<Transform>(*e).is_some())
                    .map(|(e, _)| e)
            });
        Ok(Self { world, cube })
    }
    pub fn startup_at(scene_path: &Path, smoke: bool) -> Result<Self, String> {
        if !smoke && scene_path.try_exists().map_err(|e| e.to_string())? {
            Self::open(scene_path)
        } else {
            Self::load()
        }
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.save_kind(path, DocumentKind::Scene)
    }

    pub fn save_kind(&self, path: &Path, kind: DocumentKind) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        Self::registry()?
            .save(&self.world, kind, path)
            .map_err(|e| e.to_string())
    }

    pub fn open_document(path: &Path) -> Result<(Self, DocumentKind), String> {
        let reg = Self::registry()?;
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let (mut world, kind) = match reg.from_ron(&text) {
            Ok(w) => (w, DocumentKind::Scene),
            Err(ferrix_core::prelude::SceneError::Kind(DocumentKind::Scene)) => {
                let mut w = ferrix_core::World::new();
                reg.instantiate(&mut w, &text).map_err(|e| e.to_string())?;
                (w, DocumentKind::Prefab)
            }
            Err(err) => return Err(err.to_string()),
        };
        MeshAsset::resolve_world(&mut world, path);
        let cube = world
            .query::<SceneId>()
            .find(|(_, id)| **id == SceneId(2))
            .map(|(id, _)| id)
            .filter(|&id| world.get::<Transform>(id).is_some())
            .or_else(|| {
                let mut items: Vec<_> = world.query::<SceneId>().collect();
                items.sort_by_key(|(_, id)| **id);
                items
                    .into_iter()
                    .find(|(e, _)| world.get::<Transform>(*e).is_some())
                    .map(|(e, _)| e)
            });
        Ok((Self { world, cube }, kind))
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
    pub notice: String,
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
                self.notice = "Modified".into();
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
#[derive(Clone, Copy)]
pub enum BMeshAction {
    Subdivide,
    MirrorX,
    UnwrapUv,
    ExportUsda,
}

#[derive(Clone, Copy)]
pub enum NavAction {
    Toggle,
    Chase,
    Speed,
    StopDist,
}

#[derive(Clone, Copy)]
pub enum AudioAction {
    File,
    Autoplay,
    Loop,
    Remove,
    Volume,
    Range,
    Zone,
    Mix,
}
impl Editor {
    pub fn edit_audio(&mut self, id: ferrix_core::Entity, action: AudioAction) {
        use ferrix_audio::{Emitter, ReverbZone};
        let world = &mut self.scene.world;
        match action {
            AudioAction::File => {
                let mut files = self
                    .assets
                    .iter()
                    .filter(|a| a.kind == super::AssetKind::Audio)
                    .filter_map(|a| a.path.strip_prefix(&self.project_root).ok());
                let Some(first) = files.next() else {
                    self.controls.notice =
                        "Expand a folder with WAV, OGG, FLAC or MP3 files in Assets".into();
                    return;
                };
                let mut clip = world.get::<Emitter>(id).cloned().unwrap_or_default();
                let mut next = first;
                let mut previous = first;
                for path in files {
                    if previous == clip.file {
                        next = path;
                        break;
                    }
                    previous = path;
                }
                next.clone_into(&mut clip.file);
                world.insert(id, clip);
            }
            AudioAction::Remove => {
                world.remove::<Emitter>(id);
            }
            AudioAction::Zone => {
                if world.remove::<ReverbZone>(id).is_none() {
                    world.insert(id, ReverbZone::default());
                }
            }
            AudioAction::Mix => {
                if let Some(z) = world.get_mut::<ReverbZone>(id) {
                    z.mix = if z.mix >= 0.75 { 0.15 } else { z.mix + 0.1 };
                }
            }
            _ => {
                if let Some(c) = world.get_mut::<Emitter>(id) {
                    match action {
                        AudioAction::Autoplay => c.autoplay = !c.autoplay,
                        AudioAction::Loop => c.looping = !c.looping,
                        AudioAction::Range => {
                            c.range = if c.range >= 50. { 5. } else { c.range + 5. }
                        }
                        AudioAction::Volume => {
                            c.volume_db = if c.volume_db >= 0. {
                                -36.
                            } else {
                                (c.volume_db + 3.).min(0.)
                            }
                        }
                        _ => return,
                    }
                }
            }
        }
        self.controls.notice = "Audio updated".into();
        self.auto_save_scene();
    }

    pub fn cycle_parent(&mut self, id: ferrix_core::Entity) {
        use ferrix_core::hierarchy::{Parent, set_parent_preserving_world, would_create_cycle};
        let Some(&child_sid) = self.scene.world.get::<SceneId>(id) else {
            return;
        };
        let current = self.scene.world.get::<Parent>(id).map(|p| p.0);
        let mut candidates: Vec<Option<SceneId>> = vec![None];
        let mut ids: Vec<SceneId> = self
            .scene
            .world
            .query::<SceneId>()
            .map(|(_, &sid)| sid)
            .filter(|&sid| {
                sid != child_sid && !would_create_cycle(&self.scene.world, child_sid, sid)
            })
            .collect();
        ids.sort_unstable();
        candidates.extend(ids.into_iter().map(Some));
        let pos = candidates.iter().position(|c| *c == current).unwrap_or(0);
        let next = candidates[(pos + 1) % candidates.len()];
        if set_parent_preserving_world(&mut self.scene.world, id, next) {
            self.controls.notice = match next {
                Some(pid) => format!("Parented to #{}", pid.0),
                None => "Moved to Root".into(),
            };
            self.auto_save_scene();
        }
    }

    pub fn edit_nav_agent(&mut self, id: ferrix_core::Entity, action: NavAction) {
        use ferrix_nav::NavAgent;
        let world = &mut self.scene.world;
        match action {
            NavAction::Toggle => {
                if world.remove::<NavAgent>(id).is_none() {
                    world.insert(id, NavAgent::default());
                }
            }
            NavAction::Chase => {
                if let Some(a) = world.get_mut::<NavAgent>(id) {
                    a.chase_player = !a.chase_player;
                }
            }
            NavAction::Speed => {
                if let Some(a) = world.get_mut::<NavAgent>(id) {
                    a.speed = if a.speed >= 6.0 { 1.5 } else { a.speed + 0.5 };
                }
            }
            NavAction::StopDist => {
                if let Some(a) = world.get_mut::<NavAgent>(id) {
                    a.stopping_distance = if a.stopping_distance >= 3.0 {
                        0.5
                    } else {
                        a.stopping_distance + 0.5
                    };
                }
            }
        }
        self.controls.notice = "NavAgent updated".into();
        self.auto_save_scene();
    }

    pub fn active_anim_entity(&self) -> Option<ferrix_core::Entity> {
        if let Some(Selection::Entity(id)) = self.selection
            && self
                .scene
                .world
                .get::<ferrix_anim::AnimationPlayer>(id)
                .is_some()
        {
            return Some(id);
        }
        let mut players: Vec<_> = self
            .scene
            .world
            .query::<ferrix_anim::AnimationPlayer>()
            .filter_map(|(e, _)| Some((self.scene.world.get::<SceneId>(e)?.0, e)))
            .collect();
        players.sort_unstable_by_key(|(sid, _)| *sid);
        players.first().map(|(_, e)| *e)
    }

    pub fn anim_selected_target_sid(&self) -> Option<SceneId> {
        let Some(Selection::Entity(id)) = self.selection else {
            return None;
        };
        self.scene.world.get::<SceneId>(id).copied()
    }

    #[allow(dead_code)]
    pub fn anim_selected_transform(&self) -> Option<Transform> {
        let Some(Selection::Entity(id)) = self.selection else {
            return None;
        };
        self.scene.world.get::<Transform>(id).copied()
    }

    pub fn anim_sync_from_scene(&mut self) {
        if let Some(host) = self.active_anim_entity()
            && let Some(player) = self.scene.world.get::<ferrix_anim::AnimationPlayer>(host)
        {
            self.anim_editor.sync_clip_if_changed(&player.clip);
        }
    }

    pub fn anim_commit_to_scene(&mut self) {
        let clip = self.anim_editor.clip.clone();
        self.timeline_time = self.anim_editor.current_time;
        self.timeline_playing = self.anim_editor.playing;
        if self.timeline_playing && self.timeline_last_tick.is_none() {
            self.timeline_last_tick = Some(std::time::Instant::now());
        } else if !self.timeline_playing {
            self.timeline_last_tick = None;
        }
        let host = self.active_anim_entity().or(match self.selection {
            Some(Selection::Entity(id)) => Some(id),
            _ => self.scene.first_entity(),
        });
        if let Some(host) = host {
            if let Some(player) = self
                .scene
                .world
                .get_mut::<ferrix_anim::AnimationPlayer>(host)
            {
                player.clip = clip.clone();
                player.time = self.timeline_time;
                player.playing = self.timeline_playing;
            } else if !clip.tracks.is_empty() {
                self.scene.world.insert(
                    host,
                    ferrix_anim::AnimationPlayer {
                        clip: clip.clone(),
                        time: self.timeline_time,
                        playing: self.timeline_playing,
                        ..ferrix_anim::AnimationPlayer::default()
                    },
                );
            }
        }
        ferrix_anim::apply_clip(&mut self.scene.world, &clip, self.timeline_time);
        if !self.anim_editor.notice.is_empty() {
            self.controls.notice.clone_from(&self.anim_editor.notice);
        }
        self.auto_save_scene();
    }

    pub fn anim_capture_selected_key(&mut self) {
        let Some(Selection::Entity(target_e)) = self.selection else {
            self.controls.notice = "Select an entity to keyframe".into();
            return;
        };
        let Some(&target_sid) = self.scene.world.get::<SceneId>(target_e) else {
            return;
        };
        let Some(&tf) = self.scene.world.get::<Transform>(target_e) else {
            return;
        };
        let host = self.active_anim_entity().unwrap_or(target_e);
        if self
            .scene
            .world
            .get::<ferrix_anim::AnimationPlayer>(host)
            .is_none()
        {
            self.scene
                .world
                .insert(host, ferrix_anim::AnimationPlayer::default());
        }
        let t = self.anim_editor.current_time;
        if let Some(player) = self
            .scene
            .world
            .get_mut::<ferrix_anim::AnimationPlayer>(host)
        {
            player.clip.capture_transform(target_sid, t, tf);
            self.anim_editor.load_clip(player.clip.clone());
            self.anim_editor.set_time(t);
        }
        self.timeline_time = self.anim_editor.current_time;
        self.controls.notice = format!("Keyframed #{0} at {t:.2}s", target_sid.0);
        self.auto_save_scene();
    }

    pub fn run_bmesh_action(&mut self, id: ferrix_core::Entity, action: BMeshAction) {
        use ferrix_bmesh::{
            BMesh,
            modifiers::{MirrorAxis, Modifier, apply_stack},
            usda::export_usda,
            uv::unwrap_conformal,
        };
        let name = self
            .scene
            .world
            .get::<Name>(id)
            .map_or_else(|| "Mesh".to_owned(), |n| n.0.clone());
        let mut mesh = BMesh::cube(1.0);
        match action {
            BMeshAction::Subdivide => {
                mesh = apply_stack(&mesh, &[Modifier::Subdivide { levels: 1 }]);
                self.controls.notice = format!(
                    "BMesh Subdivide ({name}): {} verts, {} quads",
                    mesh.vertices.len(),
                    mesh.faces.len()
                );
            }
            BMeshAction::MirrorX => {
                mesh = apply_stack(
                    &mesh,
                    &[Modifier::Mirror {
                        axis: MirrorAxis::X,
                        offset: 0.6,
                    }],
                );
                self.controls.notice = format!(
                    "BMesh Mirror X ({name}): {} verts, {} faces",
                    mesh.vertices.len(),
                    mesh.faces.len()
                );
            }
            BMeshAction::UnwrapUv => {
                let rep = unwrap_conformal(&mut mesh, 45.0);
                self.controls.notice = format!(
                    "BMesh UV Unwrap ({name}): {} seams, {} verts",
                    rep.seam_edges, rep.unwrapped_vertices
                );
            }
            BMeshAction::ExportUsda => {
                unwrap_conformal(&mut mesh, 45.0);
                let slug: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let dir = self.project_root.join("assets");
                let _ = std::fs::create_dir_all(&dir);
                let out_path = dir.join(format!("{slug}.usda"));
                let text = export_usda(&mesh, &name);
                match std::fs::write(&out_path, text) {
                    Ok(()) => {
                        self.controls.notice = format!("Exported {}", out_path.display());
                    }
                    Err(err) => {
                        self.controls.notice = format!("USDA export failed: {err}");
                    }
                }
            }
        }
    }

    pub fn find_runtime_binary() -> Option<std::path::PathBuf> {
        let bin_name = format!("horror_kit{}", std::env::consts::EXE_SUFFIX);
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(&bin_name)))
            .filter(|p| p.is_file())
    }

    pub fn open_export_modal(&mut self) {
        self.open_modal = false;
        self.settings_open = false;
        let host_bin = Self::find_runtime_binary();
        self.export_mgr.open_dialog(
            &self.project_root,
            &self.project_name,
            self.export_target,
            self.settings.game_icon.as_deref(),
            host_bin,
        );
    }

    pub fn export_refresh_preview(&mut self) {
        let host_bin = Self::find_runtime_binary();
        self.export_mgr.refresh_preview(
            &self.project_root,
            self.settings.game_icon.as_deref(),
            host_bin,
        );
    }

    pub fn export_select_preset(&mut self, idx: usize) {
        self.export_mgr.select_preset(idx);
        self.export_target = self.export_mgr.active_target();
        self.export_refresh_preview();
    }

    pub fn export_add_preset(&mut self, target: ferrix_hub::ExportTarget) {
        self.export_mgr.add_preset(
            target,
            &self.project_name,
            self.settings.game_icon.as_deref(),
        );
        self.export_target = self.export_mgr.active_target();
        self.export_refresh_preview();
    }

    pub fn export_duplicate_preset(&mut self) {
        if self.export_mgr.duplicate_selected().is_some() {
            self.export_target = self.export_mgr.active_target();
            self.export_refresh_preview();
        }
    }

    pub fn export_delete_preset(&mut self) {
        if self.export_mgr.delete_selected() {
            self.export_target = self.export_mgr.active_target();
            self.export_refresh_preview();
        }
    }

    pub fn export_set_target(&mut self, target: ferrix_hub::ExportTarget) {
        self.export_mgr.set_active_target(target);
        self.export_target = target;
        self.settings.export_target = target;
        self.export_refresh_preview();
    }

    pub fn export_cycle_preset_icon(&mut self) {
        let candidates = self.discover_project_icons();
        let current = self
            .export_mgr
            .active_preset()
            .and_then(|p| p.icon_path.clone());
        let pos = candidates.iter().position(|c| *c == current).unwrap_or(0);
        let next = candidates[(pos + 1) % candidates.len()].clone();
        self.export_mgr.set_active_icon(next);
        self.export_refresh_preview();
    }

    pub fn export_save_presets(&mut self) {
        match self.export_mgr.save_presets(&self.project_root) {
            Ok(()) => {
                let msg = format!(
                    "Saved {} export preset(s) to .ferrix/export.ron",
                    self.export_mgr.presets.len()
                );
                self.log_console(super::LogLevel::Info, msg.clone());
                self.controls.notice = msg;
                self.export_refresh_preview();
            }
            Err(err) => {
                let msg = format!("Save presets failed: {err}");
                self.log_console(super::LogLevel::Error, msg.clone());
                self.controls.notice = msg;
            }
        }
    }

    pub fn export_active_project(&mut self) {
        self.save();
        let host_bin = Self::find_runtime_binary();
        match self.export_mgr.export_selected(
            &self.project_root,
            self.settings.game_icon.as_deref(),
            host_bin,
        ) {
            Ok(report) => {
                let msg = format!(
                    "Exported {} ({} files, {}) -> {}",
                    report.target.label(),
                    report.file_count,
                    crate::export_modal::format_bytes(report.total_bytes),
                    report.bundle_root.display()
                );
                self.log_console(super::LogLevel::Info, msg.clone());
                self.controls.notice = msg;
            }
            Err(err) => {
                let msg = format!("Export failed: {err}");
                self.log_console(super::LogLevel::Error, msg.clone());
                self.controls.notice = msg;
            }
        }
    }

    pub fn export_all_presets(&mut self) {
        self.save();
        let host_bin = Self::find_runtime_binary();
        match self.export_mgr.export_all(
            &self.project_root,
            self.settings.game_icon.as_deref(),
            host_bin,
        ) {
            Ok(reports) => {
                let msg = format!("Exported all {} presets", reports.len());
                self.log_console(super::LogLevel::Info, msg.clone());
                self.controls.notice = msg;
            }
            Err(err) => {
                let msg = format!("Export All failed: {err}");
                self.log_console(super::LogLevel::Error, msg.clone());
                self.controls.notice = msg;
            }
        }
    }

    pub fn reveal_export_path(&mut self, path: &std::path::Path) {
        if let Err(err) = ferrix_hub::reveal_in_file_manager(path) {
            let msg = format!("Could not open folder: {err}");
            self.log_console(super::LogLevel::Warn, msg.clone());
            self.controls.notice = msg;
        }
    }

    pub fn log_console(&mut self, level: super::LogLevel, message: impl Into<String>) {
        let message = message.into();
        if message.is_empty() {
            return;
        }
        if self
            .console_log
            .last()
            .is_some_and(|last| last.level == level && last.message == message)
        {
            return;
        }
        if self.console_log.len() >= 200 {
            self.console_log.remove(0);
        }
        self.console_log
            .push(super::ConsoleEntry { level, message });
    }

    pub fn clear_console(&mut self) {
        self.console_log.clear();
    }

    pub fn select_bottom_tab(&mut self, tab: super::BottomTab) {
        if self.bottom_open && self.bottom_tab == tab {
            self.bottom_open = false;
            self.timeline_open = false;
            self.timeline_focused = false;
        } else {
            self.bottom_tab = tab;
            self.bottom_open = true;
            self.timeline_open = tab == super::BottomTab::Timeline;
            self.timeline_focused = self.timeline_open;
            if self.timeline_open {
                self.anim_sync_from_scene();
            }
        }
    }

    pub fn open_timeline_dock(&mut self) {
        self.bottom_tab = super::BottomTab::Timeline;
        self.bottom_open = true;
        self.timeline_open = true;
        self.timeline_focused = true;
        self.anim_sync_from_scene();
    }

    pub fn toggle_timeline_dock(&mut self) {
        self.select_bottom_tab(super::BottomTab::Timeline);
    }

    pub fn toggle_inspector_section(&mut self, key: &'static str) {
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key);
        }
    }

    pub fn is_section_open(&self, key: &'static str) -> bool {
        !self.collapsed_sections.contains(key)
    }

    pub const fn desktop_menu_height() -> f32 {
        #[cfg(not(target_os = "macos"))]
        {
            26.
        }
        #[cfg(target_os = "macos")]
        {
            0.
        }
    }

    pub fn toolbar_height(&self) -> f32 {
        if !self.scene_preview && self.workspace.layout.toolbar {
            44.
        } else {
            0.
        }
    }

    pub fn scene_tabs_height(&self) -> f32 {
        if !self.code_mode && !self.canvas_mode && !self.material_mode {
            30.
        } else {
            0.
        }
    }

    pub fn bottom_dock_visible(&self) -> bool {
        !self.scene_preview && !self.code_mode && !self.canvas_mode && !self.material_mode
    }

    pub fn bottom_dock_total_height(&self) -> f32 {
        if !self.bottom_dock_visible() {
            return 0.;
        }
        if self.bottom_open {
            super::ui::DIVIDER + self.bottom_height + 6.
        } else {
            28. + 4.
        }
    }

    pub fn selected(&self) -> Option<Transform> {
        let Some(Selection::Entity(id)) = self.selection else {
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
    pub fn top_offset(&self) -> f32 {
        // Desktop menu (non-macOS) + top bar + body top padding (8) + center border (1)
        // + viewport header (36) + optional scene tab bar (30).
        Self::desktop_menu_height()
            + self.toolbar_height()
            + 8.
            + 1.
            + 36.
            + self.scene_tabs_height()
    }
    pub fn left_offset(&self) -> f32 {
        // Body left padding (8) + optional left hierarchy dock + splitter + center border (1).
        let base = 8. + 1.;
        if self.panels && self.workspace.layout.browser {
            base + self.left + super::ui::DIVIDER
        } else {
            base
        }
    }
    pub fn right_offset(&self) -> f32 {
        // Body right padding (8) + optional right inspector dock + splitter + center border (1).
        let base = 8. + 1.;
        if self.panels && self.workspace.layout.inspector {
            base + self.right + super::ui::DIVIDER
        } else {
            base
        }
    }
    pub fn bottom_offset(&self) -> f32 {
        // Body bottom padding (8) + center border (1) + bottom dock + status bar (26).
        let status = if self.workspace.layout.status {
            26.
        } else {
            0.
        };
        8. + 1. + self.bottom_dock_total_height() + status
    }
    pub fn local(&self, p: Point<Pixels>) -> Vec2 {
        if !self.canvas_mode
            && !self.code_mode
            && !self.material_mode
            && let Some(bounds) = self.viewport_bounds.get()
        {
            return Vec2::new(
                f32::from(p.x - bounds.origin.x),
                f32::from(p.y - bounds.origin.y),
            );
        }
        Vec2::new(
            f32::from(p.x) - self.left_offset(),
            f32::from(p.y) - self.top_offset(),
        )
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
        let Some(Selection::Entity(id)) = self.selection else {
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
        let had_edit = self.controls.edit.is_some();
        self.controls.commit_in(&mut self.scene.world, screen);
        if had_edit && self.controls.edit.is_none() {
            self.auto_save_scene();
        }
    }
    pub fn history(&mut self, redo: bool) {
        if self.material_mode {
            if redo {
                self.material_graph.redo();
            } else {
                self.material_graph.undo();
            }
            return;
        }
        if self.canvas_mode {
            self.canvas.history(redo);
            return;
        }
        if self.dcc.is_active() {
            if redo {
                self.dcc.redo();
            } else {
                self.dcc.undo();
            }
            return;
        }
        if self.bottom_open
            && self.bottom_tab == super::BottomTab::Timeline
            && self.timeline_focused
        {
            let changed = if redo {
                self.anim_editor.redo()
            } else {
                self.anim_editor.undo()
            };
            if changed {
                self.anim_commit_to_scene();
                return;
            }
        }
        if let Some(id) = self.controls.step_history(&mut self.scene.world, redo) {
            self.playing = None;
            self.angle = 0.;
            self.selection = Some(Selection::Entity(id));
            self.auto_save_scene();
        }
    }

    pub fn auto_save_scene(&mut self) {
        if let Some(tab) = self.scene_tabs.get_mut(self.active_tab) {
            tab.dirty = true;
        }
        if self.smoke.is_some() || self.bench.is_some() || !self.settings.auto_save {
            return;
        }
        let (path, kind) = self.active_tab_target();
        if self.scene.save_kind(&path, kind).is_ok() {
            if let Some(tab) = self.scene_tabs.get_mut(self.active_tab) {
                tab.dirty = false;
            }
            self.last_scene_mtime = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok());
        }
    }

    pub fn active_tab_target(&self) -> (std::path::PathBuf, DocumentKind) {
        self.scene_tabs.get(self.active_tab).map_or_else(
            || {
                (
                    ferrix_hub::resolve_main_scene(&self.project_root),
                    DocumentKind::Scene,
                )
            },
            |t| (t.path.clone(), t.kind),
        )
    }

    pub fn switch_scene_tab(&mut self, index: usize) {
        if index >= self.scene_tabs.len() || index == self.active_tab {
            return;
        }
        self.commit();
        self.canvas_mode = false;
        self.material_mode = false;
        self.code_mode = false;
        let outgoing = std::mem::replace(
            &mut self.scene,
            Scene {
                world: ferrix_core::World::new(),
                cube: None,
            },
        );
        if let Some(prev) = self.scene_tabs.get_mut(self.active_tab) {
            prev.inactive_scene = Some(outgoing);
            prev.selection = self.selection;
        }
        self.active_tab = index;
        if let Some(next) = self.scene_tabs.get_mut(index) {
            if let Some(scene) = next.inactive_scene.take() {
                self.scene = scene;
            }
            self.selection = next
                .selection
                .or_else(|| self.scene.first_entity().map(Selection::Entity));
            self.controls.notice = format!("Switched to {} ({:?})", next.title, next.kind);
        }
    }

    pub fn new_scene_tab(&mut self) {
        let idx = self.scene_tabs.len() + 1;
        let title = format!("scene_{idx}.ron");
        let path = self.project_root.join("scenes").join(&title);
        let mut world = ferrix_core::World::new();
        let cube = world.spawn((
            SceneId(1),
            Name("Cube".into()),
            Transform::from_xyz(0.0, 0.5, 0.0),
            Visual::default(),
        ));
        world.spawn((
            SceneId(2),
            Name("Floor".into()),
            Transform {
                translation: Vec3::ZERO,
                rotation: glam::Quat::IDENTITY,
                scale: Vec3::new(16.0, 1.0, 16.0),
            },
            Visual {
                shape: MeshShape::Plane,
                color: [0.22, 0.24, 0.28],
                roughness: 0.75,
                emissive: 0.0,
            },
        ));
        let new_scene = Scene {
            world,
            cube: Some(cube),
        };
        self.scene_tabs.push(super::SceneTab {
            title: title.clone(),
            path,
            kind: DocumentKind::Scene,
            dirty: true,
            inactive_scene: Some(new_scene),
            selection: Some(Selection::Entity(cube)),
        });
        let target = self.scene_tabs.len() - 1;
        self.switch_scene_tab(target);
        self.controls.notice = format!("Created new scene tab {title}");
    }

    pub fn open_scene_or_prefab_path(&mut self, path: &Path) {
        if let Some(existing) = self.scene_tabs.iter().position(|t| t.path == path) {
            self.switch_scene_tab(existing);
            return;
        }
        match Scene::open_document(path) {
            Ok((loaded, kind)) => {
                let first = loaded.first_entity().map(Selection::Entity);
                let title = path.file_name().map_or_else(
                    || "scene.ron".to_owned(),
                    |n| n.to_string_lossy().into_owned(),
                );
                self.scene_tabs.push(super::SceneTab {
                    title: title.clone(),
                    path: path.to_path_buf(),
                    kind,
                    dirty: false,
                    inactive_scene: Some(loaded),
                    selection: first,
                });
                let idx = self.scene_tabs.len() - 1;
                self.switch_scene_tab(idx);
                self.controls.notice = format!("Opened {kind:?} · {title}");
            }
            Err(err) => {
                self.controls.notice = format!("Open failed · {err}");
            }
        }
    }

    pub fn close_scene_tab(&mut self, index: usize) {
        if self.scene_tabs.len() <= 1 || index >= self.scene_tabs.len() {
            return;
        }
        if index == self.active_tab {
            let next = if index > 0 { index - 1 } else { 1 };
            self.switch_scene_tab(next);
            let remove_at = if index < self.active_tab {
                self.active_tab -= 1;
                index
            } else {
                index
            };
            self.scene_tabs.remove(remove_at);
        } else {
            self.scene_tabs.remove(index);
            if index < self.active_tab {
                self.active_tab -= 1;
            }
        }
    }

    pub fn save_selected_as_prefab(&mut self) {
        let base_name = if let Some(Selection::Entity(id)) = self.selection
            && let Some(n) = self.scene.world.get::<Name>(id)
        {
            n.0.clone()
        } else {
            "custom_prefab".to_owned()
        };
        let slug: String = base_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let path = self
            .project_root
            .join("prefabs")
            .join(format!("{slug}.prefab.ron"));
        match self.scene.save_kind(&path, DocumentKind::Prefab) {
            Ok(()) => {
                self.open_scene_or_prefab_path(&path);
                self.controls.notice = format!("Saved Prefab · {}", path.display());
            }
            Err(err) => {
                self.controls.notice = format!("Prefab save failed · {err}");
            }
        }
    }

    pub fn discover_project_documents(&self) -> Vec<(String, std::path::PathBuf, DocumentKind)> {
        let mut out = Vec::new();
        let mut scan_dirs = vec![
            self.ferrix_dir(),
            self.project_root.join("scenes"),
            self.project_root.join("prefabs"),
            self.project_root.join("assets"),
        ];
        while let Some(dir) = scan_dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    scan_dirs.push(p);
                    continue;
                }
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ron"))
                    || matches!(
                        name.as_str(),
                        "hud.ron"
                            | "project.ron"
                            | "editor.ron"
                            | "editor_settings.ron"
                            | "export_manifest.ron"
                    )
                {
                    continue;
                }
                let kind = if name.contains("prefab") {
                    DocumentKind::Prefab
                } else {
                    DocumentKind::Scene
                };
                out.push((name, p, kind));
            }
        }
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out.dedup_by(|a, b| a.1 == b.1);
        out
    }

    pub fn discover_project_textures(&self) -> Vec<String> {
        let mut scan_dirs = vec![self.project_root.join("assets")];
        let mut found = Vec::new();
        while let Some(dir) = scan_dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    scan_dirs.push(p);
                    continue;
                }
                let is_tex = p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("png")
                        || e.eq_ignore_ascii_case("jpg")
                        || e.eq_ignore_ascii_case("jpeg")
                });
                if is_tex && let Ok(rel) = p.strip_prefix(&self.project_root) {
                    found.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    pub fn discover_project_materials(&self) -> Vec<String> {
        let mut scan_dirs = vec![self.project_root.join("assets/materials")];
        let mut found = Vec::new();
        while let Some(dir) = scan_dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    scan_dirs.push(p);
                    continue;
                }
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.ends_with(".mat.ron")
                    && let Ok(rel) = p.strip_prefix(&self.project_root)
                {
                    found.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    pub fn cycle_material_node_texture(&mut self, id: ferrix_bmesh::material::NodeId) {
        let textures = self.discover_project_textures();
        if textures.is_empty() {
            self.controls.notice =
                "No .png/.jpg textures found under assets/ — add one to sample it".into();
            return;
        }
        let current = match self.material_graph.graph.nodes.get(&id) {
            Some(ferrix_bmesh::material::MaterialNode::TextureSample { path, .. }) => path.as_str(),
            _ => "",
        };
        let pos = textures.iter().position(|t| t == current);
        let next = pos.map_or_else(
            || textures[0].clone(),
            |i| textures[(i + 1) % textures.len()].clone(),
        );
        if self.material_graph.set_texture_path(id, next.clone()) {
            self.controls.notice = format!("Texture sample -> {next}");
            self.sync_material_preview();
        }
    }

    pub fn ensure_material_slot_uploaded(&mut self, key: &str) {
        if self.loaded_material_slots.contains(key) {
            return;
        }
        self.loaded_material_slots.insert(key.to_owned());
        let full = self.project_root.join(key);
        let wgsl = if key.ends_with(".mat.ron") {
            std::fs::read_to_string(&full)
                .ok()
                .and_then(|raw| ron::from_str::<ferrix_bmesh::material::MaterialGraph>(&raw).ok())
                .and_then(|g| g.compile_wgsl().ok())
                .or_else(|| {
                    let stem = key.strip_suffix(".mat.ron").unwrap_or(key);
                    std::fs::read_to_string(self.project_root.join(format!("{stem}.wgsl"))).ok()
                })
        } else {
            std::fs::read_to_string(&full).ok()
        };
        if let Some(wgsl) = wgsl {
            let tex = ferrix_render::scene::extract_material_texture_path(&wgsl).and_then(|rel| {
                ferrix_render::scene::load_rgba8_texture(&self.project_root.join(rel)).ok()
            });
            self.viewport.set_material_slot(key.to_owned(), wgsl, tex);
        }
    }

    pub fn cycle_entity_material_slot(&mut self) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        let mats = self.discover_project_materials();
        if mats.is_empty() {
            self.controls.notice =
                "No .mat.ron files in assets/materials/ — save one from the Materials tab".into();
            return;
        }
        let current = self
            .scene
            .world
            .get::<ferrix_scene::MaterialSlots>(id)
            .and_then(|s| s.slot(0))
            .map(str::to_owned);
        let next = match current
            .as_deref()
            .and_then(|c| mats.iter().position(|m| m == c))
        {
            Some(i) => mats[(i + 1) % mats.len()].clone(),
            None => mats[0].clone(),
        };
        self.scene
            .world
            .insert(id, ferrix_scene::MaterialSlots::from_primary(next.clone()));
        self.loaded_material_slots.remove(&next);
        self.ensure_material_slot_uploaded(&next);
        self.controls.notice = format!("Bound material slot -> {next}");
        self.auto_save_scene();
    }

    pub fn clear_entity_material_slot(&mut self) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        if self
            .scene
            .world
            .remove::<ferrix_scene::MaterialSlots>(id)
            .is_some()
        {
            self.controls.notice = "Cleared material slot (default PBR)".into();
            self.auto_save_scene();
        }
    }

    pub fn discover_project_icons(&self) -> Vec<Option<String>> {
        let mut candidates: Vec<Option<String>> = vec![None];
        let mut scan_dirs = vec![self.project_root.join("assets"), self.project_root.clone()];
        let mut found = Vec::new();
        while let Some(dir) = scan_dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if dir != self.project_root {
                        scan_dirs.push(p);
                    }
                    continue;
                }
                let is_icon = p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("png")
                        || e.eq_ignore_ascii_case("icns")
                        || e.eq_ignore_ascii_case("ico")
                });
                if is_icon && let Ok(rel) = p.strip_prefix(&self.project_root) {
                    found.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        found.sort();
        found.dedup();
        candidates.extend(found.into_iter().map(Some));
        candidates
    }

    pub fn cycle_game_icon(&mut self) {
        let candidates = self.discover_project_icons();
        let pos = candidates
            .iter()
            .position(|c| *c == self.settings.game_icon)
            .unwrap_or(0);
        self.settings
            .game_icon
            .clone_from(&candidates[(pos + 1) % candidates.len()]);
        let _ =
            ferrix_hub::set_project_icon(&self.project_root, self.settings.game_icon.as_deref());
        self.apply_and_save_settings();
        self.controls.notice = match &self.settings.game_icon {
            Some(path) => format!("Game icon set to {path}"),
            None => "Game icon reset to default Ferrix icon".into(),
        };
    }

    pub fn reset_game_icon(&mut self) {
        self.settings.game_icon = None;
        let _ = ferrix_hub::set_project_icon(&self.project_root, None);
        self.apply_and_save_settings();
        self.controls.notice = "Game icon reset to default Ferrix icon".into();
    }

    pub fn apply_and_save_settings(&mut self) {
        self.workspace.palette = self.settings.theme.palette();
        self.export_target = self.settings.export_target;
        self.controls.snap = self.settings.grid_snap;
        let path = self.ferrix_dir().join("editor_settings.ron");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) =
            ron::ser::to_string_pretty(&self.settings, ron::ser::PrettyConfig::default())
        {
            let _ = std::fs::write(&path, format!("{text}\n"));
        }
        self.controls.notice = format!("Settings saved · {} theme", self.settings.theme.label());
    }

    pub fn poll_live_project(&mut self) -> bool {
        let mut changed = false;
        if !self.scene_preview || self.panels {
            let fresh_assets = super::scan_asset_tree(&self.project_root, &self.expanded_dirs);
            if fresh_assets != self.assets {
                self.assets = fresh_assets;
                if let Some(Selection::Asset(idx)) = self.selection
                    && idx >= self.assets.len()
                {
                    self.selection = self.scene.first_entity().map(Selection::Entity);
                }
                changed = true;
            }
        }
        if self.controls.edit.is_none() && self.renaming_entity.is_none() {
            let (path, _) = self.active_tab_target();
            let mtime = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok());
            if mtime.is_some() && mtime != self.last_scene_mtime {
                self.last_scene_mtime = mtime;
                if let Ok(reloaded) = Scene::open(&path) {
                    let prev_sid = match self.selection {
                        Some(Selection::Entity(id)) => self.scene.world.get::<SceneId>(id).copied(),
                        _ => None,
                    };
                    self.scene = reloaded;
                    self.selection = prev_sid
                        .and_then(|sid| {
                            self.scene
                                .world
                                .query::<SceneId>()
                                .find(|(_, s)| **s == sid)
                                .map(|(e, _)| Selection::Entity(e))
                        })
                        .or_else(|| self.scene.first_entity().map(Selection::Entity));
                    self.controls.notice = "Reloaded scene live from disk".into();
                    changed = true;
                }
            }
        }
        if self.material_preview.enabled {
            let name = self
                .material_preview
                .active_material
                .clone()
                .unwrap_or_else(|| self.material_graph.active_file.clone());
            if let Some(res) = self
                .material_preview
                .poll_disk_material(&self.project_root, &name)
            {
                match res {
                    Ok(true) => {
                        self.controls.notice = format!("Hot-reloaded material '{name}' on GPU");
                        changed = true;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.controls.notice = format!("Material hot-reload error: {err}");
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub fn sync_material_preview(&mut self) {
        if self.material_graph.compile_error.is_some()
            || self.material_graph.compiled_wgsl.is_empty()
        {
            if let Some(err) = &self.material_graph.compile_error {
                self.material_preview.last_error = Some(err.clone());
            }
            return;
        }
        let name = self.material_graph.active_file.clone();
        let wgsl = self.material_graph.compiled_wgsl.clone();
        if let Err(err) = self.material_preview.update_from_wgsl(&name, &wgsl) {
            self.controls.notice = format!("Material preview error: {err}");
        }
    }

    pub fn toggle_material_preview(&mut self) {
        let next = !self.material_preview.enabled;
        if next {
            let _ = self.material_graph.compile();
            self.sync_material_preview();
        }
        self.material_preview.set_enabled(next);
        self.controls.notice = self.material_preview.status_text();
    }

    pub fn apply_material_to_selected(&mut self) {
        let _ = self.material_graph.compile();
        self.sync_material_preview();
        self.material_preview
            .set_target(crate::material_preview::PreviewTarget::SelectedOnly);
        self.material_preview.set_enabled(true);
        self.controls.notice = self.material_preview.status_text();
    }

    pub fn toggle_material_preview_target(&mut self) {
        let next = match self.material_preview.target {
            crate::material_preview::PreviewTarget::SelectedOnly => {
                crate::material_preview::PreviewTarget::All
            }
            crate::material_preview::PreviewTarget::All => {
                crate::material_preview::PreviewTarget::SelectedOnly
            }
        };
        self.material_preview.set_target(next);
        self.controls.notice = self.material_preview.status_text();
    }
    pub fn spawn_entity(&mut self) -> ferrix_core::Entity {
        self.spawn_primitive(MeshShape::Box)
    }

    pub fn spawn_primitive(&mut self, shape: MeshShape) -> ferrix_core::Entity {
        self.cancel();
        self.renaming_entity = None;
        let next_id = self
            .scene
            .world
            .query::<SceneId>()
            .map(|(_, id)| id.0)
            .max()
            .unwrap_or(0)
            + 1;
        #[allow(clippy::cast_precision_loss)]
        let offset_x = if next_id <= 1 {
            0.0
        } else {
            ((next_id % 5) as f32 - 2.0) * 1.4
        };
        let scale = if shape == MeshShape::Plane {
            Vec3::new(4.0, 1.0, 4.0)
        } else {
            Vec3::ONE
        };
        let y = if shape == MeshShape::Plane { 0.05 } else { 1.0 };
        let entity = self.scene.world.spawn((
            SceneId(next_id),
            Name(format!("{} {next_id}", shape.label())),
            Transform {
                translation: Vec3::new(offset_x, y, 0.0),
                rotation: super::Quat::IDENTITY,
                scale,
            },
            Visual {
                shape,
                ..Visual::default()
            },
        ));
        if self.scene.cube.is_none() {
            self.scene.cube = Some(entity);
        }
        self.selection = Some(Selection::Entity(entity));
        self.controls.notice = format!("Spawned {} {next_id}", shape.label());
        self.auto_save_scene();
        entity
    }

    pub fn spawn_point_light(&mut self) -> ferrix_core::Entity {
        self.cancel();
        self.renaming_entity = None;
        let next_id = self
            .scene
            .world
            .query::<SceneId>()
            .map(|(_, id)| id.0)
            .max()
            .unwrap_or(0)
            + 1;
        let entity = self.scene.world.spawn((
            SceneId(next_id),
            Name(format!("Point Light {next_id}")),
            Transform::from_xyz(0.0, 2.5, 0.0),
            PointLight::default(),
        ));
        self.selection = Some(Selection::Entity(entity));
        self.controls.notice = format!("Spawned Point Light {next_id}");
        self.auto_save_scene();
        entity
    }

    pub fn set_selected_shape(&mut self, shape: MeshShape) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        let mut vis = self
            .scene
            .world
            .get::<Visual>(id)
            .copied()
            .unwrap_or_default();
        self.scene.world.remove::<MeshAsset>(id);
        vis.shape = shape;
        self.scene.world.insert(id, vis);
        self.auto_save_scene();
    }

    pub fn set_selected_color(&mut self, color: [f32; 3]) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        let mut vis = self
            .scene
            .world
            .get::<Visual>(id)
            .copied()
            .unwrap_or_default();
        vis.color = color;
        self.scene.world.insert(id, vis);
        if let Some(mut light) = self.scene.world.get::<PointLight>(id).copied() {
            light.color = color;
            self.scene.world.insert(id, light);
        }
        self.auto_save_scene();
    }

    pub fn adjust_selected_emissive(&mut self, delta: f32) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        let mut vis = self
            .scene
            .world
            .get::<Visual>(id)
            .copied()
            .unwrap_or_default();
        vis.emissive = (vis.emissive + delta).clamp(0.0, 4.0);
        self.scene.world.insert(id, vis);
        self.auto_save_scene();
    }

    pub fn toggle_selected_light(&mut self) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        if self.scene.world.get::<PointLight>(id).is_some() {
            self.scene.world.remove::<PointLight>(id);
            self.controls.notice = "Removed Point Light".into();
        } else {
            self.scene.world.insert(id, PointLight::default());
            self.controls.notice = "Added Point Light".into();
        }
        self.auto_save_scene();
    }

    pub fn adjust_selected_light(&mut self, intensity_delta: f32, range_delta: f32) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        if let Some(mut light) = self.scene.world.get::<PointLight>(id).copied() {
            light.intensity = (light.intensity + intensity_delta).clamp(0.2, 20.0);
            light.range = (light.range + range_delta).clamp(1.0, 40.0);
            self.scene.world.insert(id, light);
            self.auto_save_scene();
        }
    }

    pub fn toggle_selected_script(&mut self) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        if self.scene.world.get::<Script>(id).is_some() {
            self.scene.world.remove::<Script>(id);
            self.controls.notice = "Removed Script".into();
        } else {
            self.scene.world.insert(id, Script::default());
            self.controls.notice = "Attached Spin Script (runs at 120 Hz in Play Mode)".into();
        }
        self.auto_save_scene();
    }

    pub fn set_selected_script_kind(&mut self, kind: ScriptKind) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        let mut script = self
            .scene
            .world
            .get::<Script>(id)
            .cloned()
            .unwrap_or_default();
        script.kind = kind;
        script.speed = match kind {
            ScriptKind::Spin => 45.0,
            ScriptKind::Bob | ScriptKind::Pickup => 2.5,
            ScriptKind::Flicker => 1.8,
            ScriptKind::Patrol => 1.4,
            ScriptKind::Custom => 1.0,
        };
        script.amplitude = match kind {
            ScriptKind::Patrol => 1.8,
            ScriptKind::Bob | ScriptKind::Pickup => 0.18,
            _ => 0.25,
        };
        self.scene.world.insert(id, script);
        self.controls.notice = format!("Script set to {}", kind.label());
        self.auto_save_scene();
    }

    pub fn create_new_script(&mut self) {
        let dir = if self.asset_dir == self.project_root {
            self.project_root.join("scripts")
        } else {
            self.asset_dir.clone()
        };
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.controls.notice = format!("Script folder error: {err}");
            return;
        }
        let mut idx = 1u32;
        let path = loop {
            let candidate = dir.join(format!("behavior_{idx}.fx"));
            if !candidate.exists() {
                break candidate;
            }
            idx += 1;
        };
        let body = ferrix_script::default_script_template(&format!("Behavior {idx}"));
        if let Err(err) = std::fs::write(&path, body) {
            self.controls.notice = format!("Failed to create script: {err}");
            return;
        }
        self.asset_dir = dir;
        self.refresh_assets();
        self.open_in_code_editor(&path);
    }

    pub fn create_or_edit_selected_script(&mut self) {
        let Some(Selection::Entity(id)) = self.selection else {
            return;
        };
        let existing_file = self
            .scene
            .world
            .get::<Script>(id)
            .map(|s| s.file.clone())
            .filter(|f| !f.is_empty());
        if let Some(rel) = existing_file {
            let full = self.project_root.join(&rel);
            if full.exists() {
                self.open_in_code_editor(&full);
                return;
            }
        }
        let entity_name = self
            .scene
            .world
            .get::<Name>(id)
            .map_or_else(|| "entity".into(), |n| n.0.clone());
        let slug: String = entity_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let slug = slug.trim_matches('_');
        let stem = if slug.is_empty() { "entity" } else { slug };
        let dir = self.project_root.join("scripts");
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.controls.notice = format!("Script folder error: {err}");
            return;
        }
        let path = dir.join(format!("{stem}.fx"));
        if !path.exists() {
            let body = ferrix_script::default_script_template(&entity_name);
            if let Err(err) = std::fs::write(&path, body) {
                self.controls.notice = format!("Failed to create script: {err}");
                return;
            }
        }
        let rel = format!("scripts/{stem}.fx");
        let mut script = self
            .scene
            .world
            .get::<Script>(id)
            .cloned()
            .unwrap_or_default();
        script.kind = ScriptKind::Custom;
        script.file = rel;
        self.scene.world.insert(id, script);
        self.auto_save_scene();
        self.refresh_assets();
        self.open_in_code_editor(&path);
    }

    pub fn attach_script_asset(&mut self, asset_idx: usize) {
        let Some(asset) = self.assets.get(asset_idx).cloned() else {
            return;
        };
        let Some(target) = self.scene.first_entity() else {
            self.controls.notice = "Add an entity first to attach a script".into();
            return;
        };
        let rel = asset
            .path
            .strip_prefix(&self.project_root)
            .unwrap_or(&asset.path)
            .to_string_lossy()
            .into_owned();
        let script = std::fs::read_to_string(&asset.path)
            .ok()
            .and_then(|s| ron::from_str::<Script>(&s).ok())
            .map_or_else(
                || Script {
                    file: rel.clone(),
                    ..Script::default()
                },
                |mut s| {
                    s.file.clone_from(&rel);
                    s
                },
            );
        self.scene.world.insert(target, script);
        self.selection = Some(Selection::Entity(target));
        self.controls.notice = format!("Attached {} to entity", asset.name);
        self.auto_save_scene();
    }

    pub fn duplicate_selected(&mut self) -> Option<ferrix_core::Entity> {
        self.cancel();
        self.renaming_entity = None;
        let Some(Selection::Entity(source)) = self.selection else {
            return None;
        };
        let mut tf = self.scene.world.get::<Transform>(source).copied()?;
        let base_name = self
            .scene
            .world
            .get::<Name>(source)
            .map_or_else(|| "Entity".to_owned(), |n| n.0.clone());
        let vis = self.scene.world.get::<Visual>(source).copied();
        let light = self.scene.world.get::<PointLight>(source).copied();
        let script = self.scene.world.get::<Script>(source).cloned();
        tf.translation.x += 1.5;
        let next_id = self
            .scene
            .world
            .query::<SceneId>()
            .map(|(_, id)| id.0)
            .max()
            .unwrap_or(0)
            + 1;
        let copy =
            self.scene
                .world
                .spawn((SceneId(next_id), Name(format!("{base_name} Copy")), tf));
        if let Some(clip) = self
            .scene
            .world
            .get::<ferrix_audio::Emitter>(source)
            .cloned()
        {
            self.scene.world.insert(copy, clip);
        }
        if let Some(zone) = self
            .scene
            .world
            .get::<ferrix_audio::ReverbZone>(source)
            .copied()
        {
            self.scene.world.insert(copy, zone);
        }
        if let Some(body) = self
            .scene
            .world
            .get::<ferrix_physics::Body>(source)
            .copied()
        {
            self.scene.world.insert(copy, body);
        }
        if let Some(joint) = self
            .scene
            .world
            .get::<ferrix_physics::Joint>(source)
            .copied()
        {
            self.scene.world.insert(copy, joint);
        }
        if let Some(mesh) = self.scene.world.get::<MeshAsset>(source).cloned() {
            self.scene.world.insert(copy, mesh);
        }
        if let Some(v) = vis {
            self.scene.world.insert(copy, v);
        }
        if let Some(l) = light {
            self.scene.world.insert(copy, l);
        }
        if let Some(s) = script {
            self.scene.world.insert(copy, s);
        }
        self.selection = Some(Selection::Entity(copy));
        self.controls.notice = format!("Duplicated {base_name}");
        self.auto_save_scene();
        Some(copy)
    }

    pub fn refresh_assets(&mut self) {
        self.assets = super::scan_asset_tree(&self.project_root, &self.expanded_dirs);
    }

    pub fn toggle_asset_folder(&mut self, path: std::path::PathBuf) {
        if self.expanded_dirs.contains(&path) {
            self.expanded_dirs.remove(&path);
        } else {
            self.expanded_dirs.insert(path.clone());
        }
        self.asset_dir = path;
        self.refresh_assets();
    }

    pub fn create_new_folder(&mut self) {
        let mut idx = 1u32;
        let path = loop {
            let candidate = self.asset_dir.join(format!("Folder_{idx}"));
            if !candidate.exists() {
                break candidate;
            }
            idx += 1;
        };
        if let Err(err) = std::fs::create_dir_all(&path) {
            self.controls.notice = format!("Folder create failed: {err}");
            return;
        }
        self.refresh_assets();
        self.controls.notice = format!("Created folder Folder_{idx}");
    }

    pub fn create_new_asset(&mut self) {
        let dir = self.asset_dir.clone();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.controls.notice = format!("Asset folder error: {err}");
            return;
        }
        let mut idx = 1u32;
        let path = loop {
            let candidate = dir.join(format!("prop_{idx}.prefab.ron"));
            if !candidate.exists() {
                break candidate;
            }
            idx += 1;
        };
        let label = format!("Prop {idx}");
        let body = format!(
            "(\n    version: 1,\n    kind: Prefab,\n    entities: [\n        (\n            id: 1,\n            name: Some(\"{label}\"),\n            transform: Some((\n                translation: (0.0, 1.0, 0.0),\n                rotation: (0.0, 0.0, 0.0, 1.0),\n                scale: (1.0, 1.0, 1.0),\n            )),\n        ),\n    ],\n)\n"
        );
        if let Err(err) = std::fs::write(&path, body) {
            self.controls.notice = format!("Failed to create asset: {err}");
            return;
        }
        self.refresh_assets();
        if let Some(pos) = self.assets.iter().position(|a| a.path == path) {
            self.selection = Some(Selection::Asset(pos));
        }
        self.controls.notice = format!(
            "Created {} (drag into viewport to place)",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
    }

    pub fn delete_asset(&mut self, idx: usize) {
        let Some(asset) = self.assets.get(idx).cloned() else {
            return;
        };
        let res = if asset.kind == super::AssetKind::Folder {
            std::fs::remove_dir_all(&asset.path)
        } else {
            std::fs::remove_file(&asset.path)
        };
        match res {
            Ok(()) => {
                self.refresh_assets();
                self.selection = self.scene.first_entity().map(Selection::Entity);
                self.controls.notice = format!("Deleted {}", asset.name);
            }
            Err(err) => {
                self.controls.notice = format!("Delete failed: {err}");
            }
        }
    }

    pub fn reveal_asset(&mut self, idx: usize) {
        let Some(asset) = self.assets.get(idx) else {
            return;
        };
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(&asset.path)
            .spawn();
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("explorer")
            .arg(&asset.path)
            .spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let _ = std::process::Command::new("xdg-open")
            .arg(asset.path.parent().unwrap_or(&asset.path))
            .spawn();
        self.controls.notice = format!("Revealed {}", asset.name);
    }

    pub fn is_over_viewport(&self, cursor: Point<Pixels>) -> bool {
        if self.canvas_mode {
            return false;
        }
        let local = self.local(cursor);
        local.x >= 0.0 && local.y >= 0.0 && local.x <= self.extent.x && local.y <= self.extent.y
    }

    pub fn spawn_asset_at(&mut self, asset_idx: usize, pos: Vec3) -> Option<ferrix_core::Entity> {
        let asset = self.assets.get(asset_idx)?.clone();
        if asset.kind == super::AssetKind::Folder {
            return None;
        }
        self.cancel();
        self.renaming_entity = None;
        let next_id = self
            .scene
            .world
            .query::<SceneId>()
            .map(|(_, id)| id.0)
            .max()
            .unwrap_or(0)
            + 1;
        let display_name = asset
            .name
            .trim_end_matches(".prefab.ron")
            .trim_end_matches(".ron")
            .to_owned();
        let entity = self.scene.world.spawn((
            SceneId(next_id),
            Name(display_name.clone()),
            Transform::from_xyz(pos.x, pos.y, pos.z),
        ));
        if asset.kind == super::AssetKind::Audio {
            let file = asset
                .path
                .strip_prefix(&self.project_root)
                .unwrap_or(&asset.path)
                .to_owned();
            self.scene.world.insert(
                entity,
                ferrix_audio::Emitter {
                    file,
                    ..ferrix_audio::Emitter::default()
                },
            );
        }
        if asset.kind == super::AssetKind::Model
            && asset.name.to_ascii_lowercase().ends_with(".glb")
        {
            let file = asset
                .path
                .strip_prefix(&self.project_root)
                .unwrap_or(&asset.path)
                .to_owned();
            self.scene
                .world
                .insert(entity, MeshAsset::new(&self.project_root, file));
            self.scene.world.insert(
                entity,
                Visual {
                    color: [1.; 3],
                    roughness: 1.,
                    ..Visual::default()
                },
            );
        }
        if self.scene.cube.is_none() {
            self.scene.cube = Some(entity);
        }
        self.selection = Some(Selection::Entity(entity));
        self.controls.notice = format!(
            "Placed {display_name} at ({:.1}, {:.1}, {:.1})",
            pos.x, pos.y, pos.z
        );
        self.auto_save_scene();
        Some(entity)
    }

    pub fn drop_asset_at_point(&mut self, asset_idx: usize, cursor: Point<Pixels>) -> bool {
        if !self.is_over_viewport(cursor) {
            return false;
        }
        let local = self.local(cursor);
        let (origin, dir) = self.screen().ray(local);
        let pos = if dir.y.abs() > 1e-4 {
            let t = -origin.y / dir.y;
            if t > 0.1 && t < 40.0 {
                let hit = origin + dir * t;
                Vec3::new(hit.x.clamp(-16.0, 16.0), 1.0, hit.z.clamp(-16.0, 16.0))
            } else {
                Vec3::new(self.camera.center.x, 1.0, self.camera.center.z)
            }
        } else {
            Vec3::new(self.camera.center.x, 1.0, self.camera.center.z)
        };
        self.spawn_asset_at(asset_idx, pos).is_some()
    }

    pub fn delete_selected_entity(&mut self) -> bool {
        self.cancel();
        self.renaming_entity = None;
        let Some(Selection::Entity(target)) = self.selection else {
            return false;
        };
        self.scene.detach_joints(target);
        if self.scene.world.despawn(target) {
            if self.scene.cube == Some(target) {
                self.scene.cube = self.scene.first_entity();
            }
            self.selection = self.scene.first_entity().map(Selection::Entity);
            self.controls.notice = "Deleted entity".into();
            self.auto_save_scene();
            return true;
        }
        false
    }

    pub fn start_rename_selected(&mut self) {
        self.cancel();
        let Some(Selection::Entity(target)) = self.selection else {
            return;
        };
        let current = self
            .scene
            .world
            .get::<Name>(target)
            .map_or_else(|| "Entity".to_owned(), |n| n.0.clone());
        self.renaming_entity = Some((target, current));
        self.controls.notice = "Type new name, Enter to save, Esc to cancel".into();
    }

    pub fn commit_rename(&mut self) {
        let Some((target, draft)) = self.renaming_entity.take() else {
            return;
        };
        let clean = draft.trim();
        if clean.is_empty() {
            self.controls.notice = "Rename cancelled (empty name)".into();
            return;
        }
        self.scene.world.insert(target, Name(clean.to_owned()));
        self.controls.notice = format!("Renamed to {clean}");
        self.auto_save_scene();
    }

    pub fn reset_selected_transform(&mut self) -> bool {
        self.cancel();
        let Some(Selection::Entity(target)) = self.selection else {
            return false;
        };
        let Some(before) = self.scene.world.get::<Transform>(target).copied() else {
            return false;
        };
        let after = Transform::from_xyz(0.0, 1.0, 0.0);
        if before == after {
            return false;
        }
        self.scene.world.insert(target, after);
        self.controls.undo.push(Change {
            id: target,
            before,
            after,
        });
        self.controls.redo.clear();
        self.controls.notice = "Reset Transform".into();
        self.auto_save_scene();
        true
    }

    pub fn focus_selected(&mut self) {
        if let Some(t) = self.selected() {
            self.camera.center = t.translation;
            self.camera.distance = 4.6;
            self.controls.notice = "Focused on selected entity".into();
        }
    }

    pub fn save(&mut self) {
        if self.code_mode {
            if let Err(err) = self.code_editor.save() {
                self.code_editor.notice = format!("Save failed · {err}");
            }
            return;
        }
        if self.material_mode {
            match self.material_graph.save(&self.project_root) {
                Ok(_) => {
                    self.sync_material_preview();
                    self.controls.notice = self.material_graph.notice.clone();
                }
                Err(err) => {
                    self.controls.notice = format!("Material save failed · {err}");
                }
            }
            return;
        }
        let dir = self.ferrix_dir();
        if self.canvas_mode {
            if let Err(err) = self.canvas.save_sync(&dir) {
                self.canvas.notice = format!("Sync failed · {err}");
            }
            return;
        }
        if self.dcc.is_active() {
            self.controls.notice = match self.dcc.save_glb(&self.project_root) {
                Ok(path) => format!("Exported DCC mesh · {}", path.display()),
                Err(err) => format!("DCC export failed · {err}"),
            };
            return;
        }
        self.commit();
        if self.controls.edit.is_none() {
            let (path, kind) = self.active_tab_target();
            match self.scene.save_kind(&path, kind) {
                Ok(()) => {
                    if let Some(tab) = self.scene_tabs.get_mut(self.active_tab) {
                        tab.dirty = false;
                    }
                    let msg = format!("Saved {:?}  ·  {}", kind, path.display());
                    self.log_console(super::LogLevel::Info, msg.clone());
                    self.controls.notice = msg;
                }
                Err(e) => {
                    let msg = format!("Save failed · {e}");
                    self.log_console(super::LogLevel::Error, msg.clone());
                    self.controls.notice = msg;
                }
            }
        }
    }
    pub fn status(&self) -> String {
        if self.material_mode {
            return self.material_graph.status_text();
        }
        if self.canvas_mode {
            if !self.canvas.notice.is_empty() {
                return self.canvas.notice.clone();
            }
            return "UI Canvas · Two-finger swipe Pan · Cmd/Ctrl+Scroll Zoom · Drag to move · 8 handles to resize"
                .into();
        }
        if self.dcc.is_active() {
            return self.dcc.status_text();
        }
        if self.fly_mode || self.fly_drag.is_some() {
            return "Fly Camera · WASD Move · Q/E Down/Up · Shift Boost · Drag or Two-finger Swipe Look · Esc Exit"
                .into();
        }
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
        let k = &self.workspace.keys;
        format!(
            "{} Move · {} Rotate · {} Scale · Two-finger Orbit (Shift Pan, Cmd/Ctrl Zoom) · Right-drag or Fly Cam WASD",
            k.move_tool, k.rotate, k.scale
        )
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
        let eye = self.camera.eye();
        let spin = self.rotation();
        let mut best: Option<(f32, ferrix_core::Entity)> = None;
        for (id, t) in self.scene.world.query::<Transform>() {
            let mut tf = *t;
            if Some(id) == self.scene.cube && spin != 0.0 {
                tf.rotation = super::Quat::from_rotation_y(spin) * tf.rotation;
            }
            if screen.hits(pos, tf) {
                let dist = (tf.translation - eye).length_squared();
                if best.is_none_or(|(d, _)| dist < d) {
                    best = Some((dist, id));
                }
            }
        }
        if let Some((_, id)) = best {
            self.selection = Some(Selection::Entity(id));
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

    fn rename_key(&mut self, event: &KeyDownEvent) -> bool {
        let Some((_, draft)) = &mut self.renaming_entity else {
            return false;
        };
        match event.keystroke.key.as_str() {
            "escape" => {
                self.renaming_entity = None;
                self.controls.notice = "Rename cancelled".into();
                true
            }
            "enter" | "return" => {
                self.commit_rename();
                true
            }
            "backspace" => {
                draft.pop();
                true
            }
            "space" => {
                if draft.len() < 80 {
                    draft.push(' ');
                }
                true
            }
            _ => {
                if let Some(text) = &event.keystroke.key_char {
                    for ch in text.chars() {
                        if !ch.is_control() && draft.len() < 80 {
                            draft.push(ch);
                        }
                    }
                    true
                } else {
                    false
                }
            }
        }
    }

    fn canvas_key(&mut self, key: &str, command: bool, shift: bool) -> bool {
        if command {
            match self.workspace.keys.action(key, true).unwrap_or_default() {
                "z" => return self.canvas.history(shift),
                "y" => return self.canvas.history(true),
                "s" => {
                    let dir = self.ferrix_dir();
                    if let Err(err) = self.canvas.save_sync(&dir) {
                        self.canvas.notice = format!("Sync failed: {err}");
                    }
                    return true;
                }
                _ => return false,
            }
        }
        match key {
            "escape" => self.canvas.cancel_drag(),
            "backspace" | "delete" => self.canvas.delete_selected(),
            _ => false,
        }
    }

    fn canvas_input(&mut self, event: &KeyDownEvent, command: bool) -> bool {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let shift = stroke.modifiers.shift;
        if let Some((_, draft)) = &mut self.canvas.draft {
            match key {
                "escape" => self.canvas.draft = None,
                "return" | "enter" => {
                    if self.canvas.finish_field() {
                        self.auto_save_hud();
                    }
                }
                "backspace" => {
                    draft.pop();
                }
                "a" if command => draft.clear(),
                "space" => draft.push(' '),
                _ if !command => {
                    if let Some(text) = &stroke.key_char {
                        draft.extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
                _ => {}
            }
            return true;
        }
        let changed = self.canvas_key(key, command, shift);
        if changed && key != "s" {
            self.auto_save_hud();
        }
        changed
    }

    #[allow(clippy::too_many_lines)]
    pub fn key(&mut self, event: &KeyDownEvent, window: &Window) -> bool {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let shift = stroke.modifiers.shift;
        let command = stroke.modifiers.control || stroke.modifiers.platform;
        if self.renaming_entity.is_some() {
            return self.rename_key(event);
        }
        if self.export_mgr.open {
            match self
                .export_mgr
                .handle_key_input(key, stroke.key_char.as_deref(), command)
            {
                crate::export_modal::ExportKeyOutcome::NeedsPreviewRefresh => {
                    self.export_refresh_preview();
                    return true;
                }
                crate::export_modal::ExportKeyOutcome::Consumed
                | crate::export_modal::ExportKeyOutcome::Closed => return true,
                crate::export_modal::ExportKeyOutcome::Ignored => {}
            }
        }
        if key == "escape" {
            if self.context_menu.take().is_some() {
                return true;
            }
            if self.open_modal || self.settings_open {
                self.open_modal = false;
                self.settings_open = false;
                return true;
            }
        }
        if self.filtering_hierarchy {
            match key {
                "escape" => {
                    self.hierarchy_filter.clear();
                    self.filtering_hierarchy = false;
                }
                "enter" | "return" => {
                    self.filtering_hierarchy = false;
                }
                "backspace" => {
                    self.hierarchy_filter.pop();
                }
                "space" => {
                    if self.hierarchy_filter.len() < 48 {
                        self.hierarchy_filter.push(' ');
                    }
                }
                _ if !command => {
                    if let Some(text) = &stroke.key_char {
                        for ch in text.chars() {
                            if !ch.is_control() && self.hierarchy_filter.len() < 48 {
                                self.hierarchy_filter.push(ch);
                            }
                        }
                    }
                }
                _ => return false,
            }
            return true;
        }
        if self.code_mode {
            return self.code_editor.handle_key(event);
        }
        if self.material_mode {
            if command {
                match self.workspace.keys.action(key, true).unwrap_or_default() {
                    "z" => {
                        return if shift {
                            self.material_graph.redo()
                        } else {
                            self.material_graph.undo()
                        };
                    }
                    "y" => return self.material_graph.redo(),
                    "s" => {
                        self.save();
                        return true;
                    }
                    _ => {}
                }
            }
            return self.material_key_down(event);
        }
        if self.canvas_mode {
            return self.canvas_input(event, command);
        }
        if self.bottom_open
            && self.bottom_tab == super::BottomTab::Timeline
            && self.timeline_focused
            && self.controls.edit.is_none()
            && self.anim_key_down(key, command, shift)
        {
            return true;
        }
        if key == "f2" && self.controls.edit.is_none() {
            self.start_rename_selected();
            return true;
        }
        if (self.fly_mode || self.fly_drag.is_some()) && self.controls.edit.is_none() {
            if key == "escape" {
                self.fly_mode = false;
                self.fly_keys.clear();
                self.fly_drag = None;
                return true;
            }
            if matches!(key, "w" | "a" | "s" | "d" | "q" | "e") {
                self.fly_keys.insert(key.to_owned());
                if shift {
                    self.fly_keys.insert("shift".into());
                } else {
                    self.fly_keys.remove("shift");
                }
                return true;
            }
        }
        if command {
            match key {
                "d" => {
                    self.duplicate_selected();
                    return true;
                }
                _ => match self.workspace.keys.action(key, true).unwrap_or_default() {
                    "z" => self.history(shift),
                    "y" => self.history(true),
                    "s" => self.save(),
                    "`" | "~" => self.controls.space = self.controls.space.toggle(),
                    _ => return false,
                },
            }
            return true;
        }
        if self.dcc.is_active() && self.dcc_key_down(key, shift) {
            return true;
        }
        if self.controls.edit.is_none() && matches!(key, "backspace" | "delete") {
            return self.delete_selected_entity();
        }
        if self.controls.edit.is_some() {
            match key {
                "escape" => self.cancel(),
                "enter" | "return" => self.commit(),
                _ => self.edit_key(key, shift),
            }
            return true;
        }
        let action = if key == "escape" {
            key
        } else {
            self.workspace.keys.action(key, false).unwrap_or_default()
        };
        match action {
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
        let cube = scene.cube.unwrap();
        let original = *scene.world.get::<Transform>(cube).unwrap();
        let screen = Screen {
            camera: Camera::default(),
            size: Vec2::new(800., 600.),
        };
        let mut controls = Controls {
            edit: Some(Edit {
                id: cube,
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
        assert!((scene.world.get::<Transform>(cube).unwrap().translation.x - 3.0).abs() < 0.0001);
        controls.cancel_in(&mut scene.world);
        assert_eq!(*scene.world.get::<Transform>(cube).unwrap(), original);
        assert!(controls.undo.is_empty());

        controls.edit = Some(Edit {
            id: cube,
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
        let rotated = *scene.world.get::<Transform>(cube).unwrap();
        assert!(
            rotated
                .rotation
                .abs_diff_eq(Quat::from_rotation_y(30.0_f32.to_radians()), 0.0001)
        );

        assert_eq!(controls.step_history(&mut scene.world, false), Some(cube));
        assert_eq!(*scene.world.get::<Transform>(cube).unwrap(), original);

        assert_eq!(controls.step_history(&mut scene.world, true), Some(cube));
        assert_eq!(*scene.world.get::<Transform>(cube).unwrap(), rotated);

        // A new committed edit clears the redo stack after undo.
        assert_eq!(controls.step_history(&mut scene.world, false), Some(cube));
        controls.edit = Some(Edit {
            id: cube,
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
                .get::<Transform>(cube)
                .unwrap()
                .scale
                .abs_diff_eq(Vec3::splat(2.0), 0.0001)
        );
    }

    #[test]
    fn save_and_reload_preserves_committed_edits() {
        let mut scene = Scene::load().unwrap();
        let cube = scene.cube.unwrap();
        let edited = Transform {
            translation: Vec3::new(1.5, 2.25, -0.75),
            rotation: Quat::from_rotation_y(45.0_f32.to_radians()),
            scale: Vec3::new(1.2, 0.8, 1.5),
        };
        scene.world.insert(cube, edited);

        let path =
            std::env::temp_dir().join(format!("ferrix-editor-m13-test-{}.ron", std::process::id()));
        scene.save_to(&path).unwrap();
        let reloaded = Scene::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let reloaded_cube = reloaded.cube.unwrap();
        let loaded = *reloaded.world.get::<Transform>(reloaded_cube).unwrap();
        assert!(loaded.translation.abs_diff_eq(edited.translation, 0.0001));
        assert!(loaded.rotation.abs_diff_eq(edited.rotation, 0.0001));
        assert!(loaded.scale.abs_diff_eq(edited.scale, 0.0001));

        // Bundled sandbox remains untouched.
        let fresh = Scene::load().unwrap();
        assert!(
            fresh
                .world
                .get::<Transform>(fresh.cube.unwrap())
                .unwrap()
                .translation
                .abs_diff_eq(Vec3::Y, 0.0001)
        );
    }

    #[test]
    fn mesh_reference_survives_move_to_another_project() {
        let mut scene = Scene::load().unwrap();
        let file = std::path::PathBuf::from("assets/room.glb");
        scene.world.insert(
            scene.cube.unwrap(),
            MeshAsset::new(Path::new("old"), file.clone()),
        );
        let root = std::env::temp_dir().join(format!("ferrix-mesh-{}", std::process::id()));
        let path = root.join(".ferrix/sandbox.ron");
        scene.save_to(&path).unwrap();
        let saved = std::fs::read(&path).unwrap();
        let loaded = Scene::open(&path).unwrap();
        let mesh = loaded.world.get::<MeshAsset>(loaded.cube.unwrap()).unwrap();
        assert_eq!(mesh.file, file);
        assert_eq!(*mesh.path, root.join(file));
        loaded.save_to(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        std::fs::remove_file(path).unwrap();
        let _ = std::fs::remove_dir(root.join(".ferrix"));
        let _ = std::fs::remove_dir(root);
    }

    #[test]
    fn empty_scene_loads_without_forced_cube() {
        let path = std::env::temp_dir().join(format!(
            "ferrix-editor-empty-scene-{}.ron",
            std::process::id()
        ));
        std::fs::write(
            &path,
            "(\n    version: 1,\n    kind: Scene,\n    entities: [],\n)\n",
        )
        .unwrap();
        let scene = Scene::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(scene.cube.is_none());
        assert_eq!(scene.world.len(), 0);
        assert!(scene.first_entity().is_none());
    }
}
