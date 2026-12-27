//! Deterministic `.overrides.ron` sidecar layering for live engine tuning.
//!
//! Base `scenes/<level>.ron` files remain owned by the Blender exporter while
//! `scenes/<level>.overrides.ron` stores live environment and per-`SceneId`
//! entity tuning edited inside `dev-overlay` or CLI tooling.

use crate::markers::{AudioMarker, LightClass, SpawnPoint, TimelineState, TriggerVolume};
use ferrix_core::prelude::{Entity, SceneId, SceneRegistry, Transform, Vec3, World};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Live environment rendering overrides persisted alongside a scene.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EnvironmentOverrides {
    /// Linear RGB volumetric fog tint override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fog_color: Option<[f32; 3]>,
    /// Exponential fog density override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fog_density: Option<f32>,
    /// Camera exposure multiplier override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure: Option<f32>,
    /// Directional sun intensity override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sun_intensity: Option<f32>,
    /// Player flashlight/spotlight intensity override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spotlight_intensity: Option<f32>,
    /// Player flashlight/spotlight reach in meters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spotlight_range: Option<f32>,
    /// Spotlight inner cone half-angle in degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spotlight_inner_deg: Option<f32>,
    /// Spotlight outer cone half-angle in degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spotlight_outer_deg: Option<f32>,
}

impl EnvironmentOverrides {
    /// Returns `true` when no environment field is overridden.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.fog_color.is_none()
            && self.fog_density.is_none()
            && self.exposure.is_none()
            && self.sun_intensity.is_none()
            && self.spotlight_intensity.is_none()
            && self.spotlight_range.is_none()
            && self.spotlight_inner_deg.is_none()
            && self.spotlight_outer_deg.is_none()
    }

    fn validate(&self) -> Result<(), String> {
        check_opt_vec3(self.fog_color, "environment.fog_color")?;
        check_opt_f32(self.fog_density, "environment.fog_density")?;
        check_opt_f32(self.exposure, "environment.exposure")?;
        check_opt_f32(self.sun_intensity, "environment.sun_intensity")?;
        check_opt_f32(self.spotlight_intensity, "environment.spotlight_intensity")?;
        check_opt_f32(self.spotlight_range, "environment.spotlight_range")?;
        check_opt_f32(self.spotlight_inner_deg, "environment.spotlight_inner_deg")?;
        check_opt_f32(self.spotlight_outer_deg, "environment.spotlight_outer_deg")?;
        Ok(())
    }
}

/// Per-entity tuning overrides keyed by stable [`SceneId`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EntityOverride {
    /// Local translation `[x, y, z]` override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation: Option<[f32; 3]>,
    /// `Visual` base color `[r, g, b]` override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    /// `Visual` roughness override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roughness: Option<f32>,
    /// `Visual` emissive intensity override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emissive: Option<f32>,
    /// `PointLight` RGB color override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_color: Option<[f32; 3]>,
    /// `PointLight` intensity override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_intensity: Option<f32>,
    /// `PointLight` range override in meters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_range: Option<f32>,
    /// Gameplay light classification override (`ColdLight` vs. `FlameAsh`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_class: Option<LightClass>,
    /// `AudioMarker` inner attenuation radius in meters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_inner_radius: Option<f32>,
    /// `AudioMarker` outer attenuation radius (and `ferrix_audio::Emitter::range`) in meters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_outer_radius: Option<f32>,
    /// `AudioMarker` occlusion attenuation weight.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_occlusion_weight: Option<f32>,
    /// `ferrix_audio::Emitter` gain override in decibels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_volume_db: Option<f32>,
    /// Narrative [`TimelineState`] assignment override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeline: Option<TimelineState>,
}

impl EntityOverride {
    /// Returns `true` when no entity field is overridden.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.translation.is_none()
            && self.color.is_none()
            && self.roughness.is_none()
            && self.emissive.is_none()
            && self.light_color.is_none()
            && self.light_intensity.is_none()
            && self.light_range.is_none()
            && self.light_class.is_none()
            && self.audio_inner_radius.is_none()
            && self.audio_outer_radius.is_none()
            && self.audio_occlusion_weight.is_none()
            && self.audio_volume_db.is_none()
            && self.timeline.is_none()
    }

    fn validate(&self, scene_id: u64) -> Result<(), String> {
        check_opt_vec3(
            self.translation,
            &format!("entities[{scene_id}].translation"),
        )?;
        check_opt_vec3(self.color, &format!("entities[{scene_id}].color"))?;
        check_opt_f32(self.roughness, &format!("entities[{scene_id}].roughness"))?;
        check_opt_f32(self.emissive, &format!("entities[{scene_id}].emissive"))?;
        check_opt_vec3(
            self.light_color,
            &format!("entities[{scene_id}].light_color"),
        )?;
        check_opt_f32(
            self.light_intensity,
            &format!("entities[{scene_id}].light_intensity"),
        )?;
        check_opt_f32(
            self.light_range,
            &format!("entities[{scene_id}].light_range"),
        )?;
        check_opt_f32(
            self.audio_inner_radius,
            &format!("entities[{scene_id}].audio_inner_radius"),
        )?;
        check_opt_f32(
            self.audio_outer_radius,
            &format!("entities[{scene_id}].audio_outer_radius"),
        )?;
        check_opt_f32(
            self.audio_occlusion_weight,
            &format!("entities[{scene_id}].audio_occlusion_weight"),
        )?;
        check_opt_f32(
            self.audio_volume_db,
            &format!("entities[{scene_id}].audio_volume_db"),
        )?;
        Ok(())
    }
}

/// Deterministic sidecar overrides document (`scenes/<level>.overrides.ron`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SceneOverrides {
    /// Schema format version (must be [`SceneOverrides::VERSION`]).
    pub version: u32,
    /// Global scene environment tuning overrides.
    pub environment: EnvironmentOverrides,
    /// Per-entity overrides keyed by stable positive [`SceneId`] in ascending order.
    pub entities: BTreeMap<u64, EntityOverride>,
}

impl Default for SceneOverrides {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            environment: EnvironmentOverrides::default(),
            entities: BTreeMap::new(),
        }
    }
}

impl SceneOverrides {
    /// Current sidecar overrides format version.
    pub const VERSION: u32 = 1;

    /// Returns `true` when neither environment nor entity overrides contain entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.environment.is_empty() && self.entities.values().all(EntityOverride::is_empty)
    }

    /// Borrow or insert the mutable [`EntityOverride`] record for `scene_id`.
    pub fn entity_mut(&mut self, scene_id: u64) -> &mut EntityOverride {
        self.entities.entry(scene_id).or_default()
    }

    /// Drop entity entries that have no active override fields.
    pub fn prune_empty(&mut self) {
        self.entities.retain(|_, patch| !patch.is_empty());
    }

    /// Validate version and ensure all numeric override fields are finite.
    ///
    /// # Errors
    /// Returns an error if `version != Self::VERSION` or any float field is NaN/infinite.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != Self::VERSION {
            return Err(format!(
                "unsupported scene overrides version {} (expected {})",
                self.version,
                Self::VERSION
            ));
        }
        self.environment.validate()?;
        for (&scene_id, patch) in &self.entities {
            patch.validate(scene_id)?;
        }
        Ok(())
    }

    /// Parse and validate a `.overrides.ron` document from text.
    ///
    /// Accepts both explicit `Some(...)` syntax and implicit-some RON values.
    ///
    /// # Errors
    /// Returns an error on malformed RON, unsupported version, or non-finite numbers.
    pub fn from_ron(text: &str) -> Result<Self, String> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        let parsed: Self = options
            .from_str(text)
            .map_err(|e| format!("invalid overrides RON: {e}"))?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Serialize to deterministic pretty-printed RON with LF (`\n`) line endings
    /// and ascending `BTreeMap` `SceneId` ordering.
    ///
    /// # Errors
    /// Returns an error if validation or RON encoding fails.
    pub fn to_ron(&self) -> Result<String, String> {
        self.validate()?;
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .compact_arrays(false);
        let mut out = ron::ser::to_string_pretty(self, config)
            .map_err(|e| format!("failed to serialize overrides RON: {e}"))?;
        out.push('\n');
        Ok(out)
    }

    /// Load and validate a `.overrides.ron` file from disk.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or fails RON parsing/validation.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("failed to read overrides {}: {e}", path.display()))?;
        Self::from_ron(&text)
    }

    /// Load a `.overrides.ron` file if present, or return [`SceneOverrides::default()`]
    /// if the file does not exist.
    ///
    /// # Errors
    /// Returns an error if checking existence fails, or if an existing file is unreadable/invalid.
    pub fn load_or_default(path: &Path) -> Result<Self, String> {
        let exists = path
            .try_exists()
            .map_err(|e| format!("failed to stat overrides {}: {e}", path.display()))?;
        if !exists {
            return Ok(Self::default());
        }
        Self::load(path)
    }

    /// Atomically serialize and replace `path` via a temporary file in the same directory.
    ///
    /// # Errors
    /// Returns an error if validation, serialization, directory creation, or atomic persist fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        let output = self.to_ron()?;
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir).map_err(|e| {
            format!(
                "failed to create overrides directory {}: {e}",
                dir.display()
            )
        })?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)
            .map_err(|e| format!("failed to create temp file in {}: {e}", dir.display()))?;
        temp.write_all(output.as_bytes())
            .map_err(|e| format!("failed to write temp overrides file: {e}"))?;
        temp.flush()
            .map_err(|e| format!("failed to flush temp overrides file: {e}"))?;
        temp.persist(path).map_err(|e| {
            format!(
                "failed to persist overrides {}: {}",
                path.display(),
                e.error
            )
        })?;
        Ok(())
    }
}

/// Compute the canonical sidecar `.overrides.ron` path for a scene `.ron` path.
///
/// For example, `scenes/wilson_barn.ron` maps to `scenes/wilson_barn.overrides.ron`.
#[must_use]
pub fn overrides_path_for_scene(scene_path: &Path) -> PathBuf {
    if let Some(name) = scene_path.file_name().and_then(|n| n.to_str()) {
        if name.ends_with(".overrides.ron") {
            return scene_path.to_path_buf();
        }
    }
    scene_path.with_extension("overrides.ron")
}

/// Layer per-entity overrides from `overrides` onto matching [`SceneId`] entities in `world`.
///
/// Updates `Transform::translation`, [`crate::Visual`], [`crate::PointLight`], [`LightClass`],
/// [`AudioMarker`], [`ferrix_audio::Emitter`], and [`TimelineState`]. Returns a sorted list
/// of orphan `SceneId` values present in `overrides` that do not exist in `world`.
#[must_use]
pub fn apply_overrides(world: &mut World, overrides: &SceneOverrides) -> Vec<u64> {
    let mut by_id: BTreeMap<u64, Entity> = BTreeMap::new();
    for (entity, sid) in world.query::<SceneId>() {
        by_id.insert(sid.0, entity);
    }

    let mut orphans = Vec::new();
    for (&scene_id, patch) in &overrides.entities {
        let Some(&entity) = by_id.get(&scene_id) else {
            orphans.push(scene_id);
            continue;
        };
        apply_entity_override(world, entity, patch);
    }
    orphans
}

fn apply_entity_override(world: &mut World, entity: Entity, patch: &EntityOverride) {
    if let Some([x, y, z]) = patch.translation {
        if let Some(tf) = world.get_mut::<Transform>(entity) {
            tf.translation = Vec3::new(x, y, z);
        } else {
            world.insert(entity, Transform::from_xyz(x, y, z));
        }
    }

    if patch.color.is_some() || patch.roughness.is_some() || patch.emissive.is_some() {
        let mut vis = world
            .get::<crate::Visual>(entity)
            .copied()
            .unwrap_or_default();
        if let Some(color) = patch.color {
            vis.color = color;
        }
        if let Some(roughness) = patch.roughness {
            vis.roughness = roughness;
        }
        if let Some(emissive) = patch.emissive {
            vis.emissive = emissive;
        }
        world.insert(entity, vis);
    }

    if patch.light_color.is_some() || patch.light_intensity.is_some() || patch.light_range.is_some()
    {
        let mut light = world
            .get::<crate::PointLight>(entity)
            .copied()
            .unwrap_or_default();
        if let Some(color) = patch.light_color {
            light.color = color;
        }
        if let Some(intensity) = patch.light_intensity {
            light.intensity = intensity;
        }
        if let Some(range) = patch.light_range {
            light.range = range;
        }
        world.insert(entity, light);
    }

    if let Some(class) = patch.light_class {
        world.insert(entity, class);
    }

    apply_audio_override(world, entity, patch);

    if let Some(timeline) = patch.timeline {
        world.insert(entity, timeline);
        if let Some(marker) = world.get_mut::<AudioMarker>(entity) {
            marker.timeline = timeline;
        }
        if let Some(trigger) = world.get_mut::<TriggerVolume>(entity) {
            trigger.timeline = timeline;
        }
        if let Some(spawn) = world.get_mut::<SpawnPoint>(entity) {
            spawn.timeline = timeline;
        }
    }
}

fn apply_audio_override(world: &mut World, entity: Entity, patch: &EntityOverride) {
    let has_marker_patch = patch.audio_inner_radius.is_some()
        || patch.audio_outer_radius.is_some()
        || patch.audio_occlusion_weight.is_some();
    let has_emitter_patch = patch.audio_outer_radius.is_some() || patch.audio_volume_db.is_some();

    let had_marker = world.get::<AudioMarker>(entity).is_some();
    let had_emitter = world.get::<ferrix_audio::Emitter>(entity).is_some();

    if has_marker_patch && (had_marker || !had_emitter) {
        let mut marker = world
            .get::<AudioMarker>(entity)
            .cloned()
            .unwrap_or_default();
        if let Some(inner) = patch.audio_inner_radius {
            marker.inner_radius = inner;
        }
        if let Some(outer) = patch.audio_outer_radius {
            marker.outer_radius = outer;
        }
        if let Some(weight) = patch.audio_occlusion_weight {
            marker.occlusion_weight = weight;
        }
        world.insert(entity, marker);
    }

    if has_emitter_patch && (had_emitter || patch.audio_volume_db.is_some()) {
        let mut emitter = world
            .get::<ferrix_audio::Emitter>(entity)
            .cloned()
            .unwrap_or_default();
        if let Some(outer) = patch.audio_outer_radius {
            emitter.range = outer;
        }
        if let Some(volume_db) = patch.audio_volume_db {
            emitter.volume_db = volume_db;
        }
        world.insert(entity, emitter);
    }
}

/// Load a base `.ron` scene and automatically layer its sibling `.overrides.ron`
/// (if present) without mutating the base scene file on disk.
///
/// Returns `(world, overrides, orphan_scene_ids)`.
///
/// # Errors
/// Returns an error if loading the base scene or parsing an existing sidecar overrides file fails.
pub fn load_world_with_overrides(
    registry: &SceneRegistry,
    scene_path: &Path,
) -> Result<(World, SceneOverrides, Vec<u64>), String> {
    let mut world = registry
        .load(scene_path)
        .map_err(|e| format!("failed to load scene {}: {e}", scene_path.display()))?;
    let sidecar = overrides_path_for_scene(scene_path);
    let overrides = SceneOverrides::load_or_default(&sidecar)?;
    let orphans = apply_overrides(&mut world, &overrides);
    Ok((world, overrides, orphans))
}

fn check_opt_f32(value: Option<f32>, field: &str) -> Result<(), String> {
    if let Some(v) = value {
        if !v.is_finite() {
            return Err(format!("override field {field} must be finite"));
        }
    }
    Ok(())
}

fn check_opt_vec3(value: Option<[f32; 3]>, field: &str) -> Result<(), String> {
    if let Some(arr) = value {
        if !arr.iter().all(|v| v.is_finite()) {
            return Err(format!("override field {field} must contain finite values"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MeshShape, PointLight, Visual, registry};
    use ferrix_core::prelude::{DocumentKind, Name};

    #[test]
    fn overrides_path_derivation_handles_standard_and_sidecar_paths() {
        assert_eq!(
            overrides_path_for_scene(Path::new("scenes/wilson_barn.ron")),
            PathBuf::from("scenes/wilson_barn.overrides.ron")
        );
        assert_eq!(
            overrides_path_for_scene(Path::new("scenes/wilson_barn.overrides.ron")),
            PathBuf::from("scenes/wilson_barn.overrides.ron")
        );
        assert_eq!(
            overrides_path_for_scene(Path::new(".ferrix/sandbox.ron")),
            PathBuf::from(".ferrix/sandbox.overrides.ron")
        );
    }

    #[test]
    fn deterministic_ron_roundtrip_and_atomic_save() {
        let mut overrides = SceneOverrides {
            version: SceneOverrides::VERSION,
            environment: EnvironmentOverrides {
                fog_color: Some([0.08, 0.11, 0.14]),
                fog_density: Some(0.045),
                exposure: Some(1.15),
                sun_intensity: Some(0.35),
                spotlight_intensity: Some(14.0),
                spotlight_range: Some(26.0),
                spotlight_inner_deg: Some(12.0),
                spotlight_outer_deg: Some(24.0),
            },
            entities: BTreeMap::new(),
        };
        overrides.entities.insert(
            42,
            EntityOverride {
                translation: Some([1.5, 2.0, -3.5]),
                color: Some([0.9, 0.2, 0.1]),
                roughness: Some(0.35),
                emissive: Some(1.8),
                light_color: Some([1.0, 0.72, 0.42]),
                light_intensity: Some(6.5),
                light_range: Some(15.0),
                light_class: Some(LightClass::FlameAsh),
                audio_inner_radius: Some(1.5),
                audio_outer_radius: Some(18.0),
                audio_occlusion_weight: Some(0.8),
                audio_volume_db: Some(-6.0),
                timeline: Some(TimelineState::Ash),
            },
        );
        overrides.entities.insert(
            7,
            EntityOverride {
                light_intensity: Some(2.2),
                ..EntityOverride::default()
            },
        );

        let ron_a = overrides.to_ron().unwrap();
        assert!(!ron_a.contains('\r'), "RON must use LF line endings");
        let idx_7 = ron_a.find("7:").unwrap();
        let idx_42 = ron_a.find("42:").unwrap();
        assert!(
            idx_7 < idx_42,
            "entities must be emitted in ascending SceneId order"
        );

        let parsed = SceneOverrides::from_ron(&ron_a).unwrap();
        assert_eq!(parsed, overrides);
        assert_eq!(parsed.to_ron().unwrap(), ron_a);

        // Verify atomic save & reload on disk.
        let dir = tempfile::tempdir().unwrap();
        let sidecar = dir.path().join("scenes/wilson_barn.overrides.ron");
        overrides.save_atomic(&sidecar).unwrap();
        let reloaded = SceneOverrides::load(&sidecar).unwrap();
        assert_eq!(reloaded, overrides);

        // Missing file loads as default via load_or_default, fails via load.
        let missing = dir.path().join("scenes/missing.overrides.ron");
        assert_eq!(
            SceneOverrides::load_or_default(&missing).unwrap(),
            SceneOverrides::default()
        );
        assert!(SceneOverrides::load(&missing).is_err());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn layering_applies_overrides_without_mutating_base_scene_and_reports_orphans() {
        let reg = registry().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let scene_path = dir.path().join("wilson_barn.ron");

        let mut base_world = World::new();
        base_world.spawn((
            SceneId(10),
            Name("Lantern".into()),
            Transform::from_xyz(0.0, 2.0, -1.0),
            Visual {
                shape: MeshShape::Sphere,
                color: [0.2, 0.3, 0.4],
                roughness: 0.6,
                emissive: 0.1,
            },
            PointLight {
                color: [0.6, 0.8, 1.0],
                intensity: 2.0,
                range: 8.0,
            },
            LightClass::ColdLight,
            TimelineState::Present,
        ));
        base_world.spawn((
            SceneId(20),
            Name("MimicSource".into()),
            Transform::from_xyz(-3.0, 1.5, -6.0),
            AudioMarker {
                id: "mimic_01".into(),
                cue_id: "vo_mary".into(),
                mimic_slot: Some("mary".into()),
                inner_radius: 2.0,
                outer_radius: 10.0,
                occlusion_weight: 0.4,
                timeline: TimelineState::Present,
            },
            ferrix_audio::Emitter {
                file: PathBuf::from("assets/audio/mary.ogg"),
                volume_db: -12.0,
                range: 10.0,
                autoplay: true,
                looping: true,
            },
        ));
        reg.save(&base_world, DocumentKind::Scene, &scene_path)
            .unwrap();
        let base_bytes_before = fs::read(&scene_path).unwrap();

        let mut overrides = SceneOverrides::default();
        overrides.environment.fog_density = Some(0.07);
        overrides.environment.exposure = Some(1.3);
        overrides.entities.insert(
            10,
            EntityOverride {
                translation: Some([4.0, 2.5, -2.0]),
                color: Some([1.0, 0.5, 0.2]),
                roughness: Some(0.25),
                emissive: Some(2.5),
                light_color: Some([1.0, 0.65, 0.3]),
                light_intensity: Some(5.5),
                light_range: Some(14.0),
                light_class: Some(LightClass::FlameAsh),
                timeline: Some(TimelineState::Ash),
                ..EntityOverride::default()
            },
        );
        overrides.entities.insert(
            20,
            EntityOverride {
                audio_inner_radius: Some(3.0),
                audio_outer_radius: Some(22.0),
                audio_occlusion_weight: Some(0.9),
                audio_volume_db: Some(-3.5),
                timeline: Some(TimelineState::DoubleExposure),
                ..EntityOverride::default()
            },
        );
        // Deleted/orphan SceneIds out of insertion order to verify sorted output.
        overrides.entities.insert(
            999,
            EntityOverride {
                emissive: Some(1.0),
                ..EntityOverride::default()
            },
        );
        overrides.entities.insert(
            500,
            EntityOverride {
                light_intensity: Some(3.0),
                ..EntityOverride::default()
            },
        );

        let sidecar = overrides_path_for_scene(&scene_path);
        overrides.save_atomic(&sidecar).unwrap();

        let (layered, loaded_overrides, orphans) =
            load_world_with_overrides(&reg, &scene_path).unwrap();
        assert_eq!(loaded_overrides.environment.fog_density, Some(0.07));
        assert_eq!(loaded_overrides.environment.exposure, Some(1.3));
        assert_eq!(orphans, vec![500, 999]);

        // Base .ron file on disk was NOT mutated.
        assert_eq!(fs::read(&scene_path).unwrap(), base_bytes_before);

        let find_entity = |target: u64| {
            layered
                .query::<SceneId>()
                .find(|(_, sid)| sid.0 == target)
                .map(|(e, _)| e)
                .unwrap()
        };

        let e10 = find_entity(10);
        assert_eq!(
            layered.get::<Transform>(e10).unwrap().translation,
            Vec3::new(4.0, 2.5, -2.0)
        );
        let vis10 = layered.get::<Visual>(e10).unwrap();
        assert_eq!(vis10.color, [1.0, 0.5, 0.2]);
        assert!((vis10.roughness - 0.25).abs() < 1e-6);
        assert!((vis10.emissive - 2.5).abs() < 1e-6);
        let light10 = layered.get::<PointLight>(e10).unwrap();
        assert_eq!(light10.color, [1.0, 0.65, 0.3]);
        assert!((light10.intensity - 5.5).abs() < 1e-6);
        assert!((light10.range - 14.0).abs() < 1e-6);
        assert_eq!(layered.get::<LightClass>(e10), Some(&LightClass::FlameAsh));
        assert_eq!(layered.get::<TimelineState>(e10), Some(&TimelineState::Ash));

        let e20 = find_entity(20);
        let marker20 = layered.get::<AudioMarker>(e20).unwrap();
        assert!((marker20.inner_radius - 3.0).abs() < 1e-6);
        assert!((marker20.outer_radius - 22.0).abs() < 1e-6);
        assert!((marker20.occlusion_weight - 0.9).abs() < 1e-6);
        assert_eq!(marker20.timeline, TimelineState::DoubleExposure);
        let emitter20 = layered.get::<ferrix_audio::Emitter>(e20).unwrap();
        assert!((emitter20.range - 22.0).abs() < 1e-6);
        assert!((emitter20.volume_db - (-3.5)).abs() < 1e-6);
        assert_eq!(
            layered.get::<TimelineState>(e20),
            Some(&TimelineState::DoubleExposure)
        );
    }

    #[test]
    fn rejects_unsupported_version_and_non_finite_values() {
        let bad_ver = SceneOverrides {
            version: 99,
            ..SceneOverrides::default()
        };
        assert!(bad_ver.validate().is_err());

        let bad_nan = SceneOverrides {
            environment: EnvironmentOverrides {
                fog_density: Some(f32::NAN),
                ..EnvironmentOverrides::default()
            },
            ..SceneOverrides::default()
        };
        assert!(bad_nan.validate().is_err());
    }
}
