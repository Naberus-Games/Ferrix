//! Blender-authored level metadata and gameplay marker scene components.
//!
//! These codecs are registered in both [`crate::registry`] and `horror_kit`
//! so multi-timeline levels, episodic packs, quality tiers, light classes,
//! triggers, spatial audio markers, collision proxies, spawn points, and
//! navigation markers round-trip deterministically through `.ron` scenes.

use ferrix_core::prelude::{Entity, SceneRegistry, World};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const TIMELINE_KEY: &str = "ferrix.timeline";
pub const PACK_KEY: &str = "ferrix.pack";
pub const QUALITY_TIER_KEY: &str = "ferrix.quality_tier";
pub const LIGHT_CLASS_KEY: &str = "ferrix.light_class";
pub const TRIGGER_KEY: &str = "ferrix.trigger";
pub const AUDIO_MARKER_KEY: &str = "ferrix.audio_marker";
pub const COLLIDER_KEY: &str = "ferrix.collider";
pub const SPAWN_KEY: &str = "ferrix.spawn";
pub const NAV_MARKER_KEY: &str = "ferrix.nav_marker";

/// Narrative timeline layer visibility (`"ferrix.timeline"`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
pub enum TimelineState {
    #[default]
    All,
    Past,
    Present,
    Ash,
    DoubleExposure,
}

impl TimelineState {
    /// All timeline layers in canonical display order.
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Past,
        Self::Present,
        Self::Ash,
        Self::DoubleExposure,
    ];

    /// Parse a timeline layer name case-insensitively (`all`, `past`, `present`,
    /// `ash`, `double_exposure`, `doubleexposure`, `double-exposure`, or `bleed`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "past" => Some(Self::Past),
            "present" => Some(Self::Present),
            "ash" => Some(Self::Ash),
            "double_exposure" | "doubleexposure" | "double-exposure" | "double exposure"
            | "bleed" => Some(Self::DoubleExposure),
            _ => None,
        }
    }

    /// Canonical display label for CLI, overlay, and HUD readouts.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Past => "Past",
            Self::Present => "Present",
            Self::Ash => "Ash",
            Self::DoubleExposure => "DoubleExposure",
        }
    }

    /// Returns `true` when an entity tagged with `self` should be visible/active
    /// under the currently active `TimelineState`.
    ///
    /// - `All` entities are always visible.
    /// - When `active` is `All`, every entity is visible.
    /// - When `active` is `DoubleExposure`, `All`, `Past`, `Present`, and
    ///   `DoubleExposure` entities are visible (excluding `Ash`).
    /// - Otherwise, only exact matches (`self == active`) are visible.
    #[must_use]
    pub const fn is_visible_in(self, active: Self) -> bool {
        matches!(
            (self, active),
            (Self::All, _)
                | (_, Self::All)
                | (
                    Self::Past | Self::Present | Self::DoubleExposure,
                    Self::DoubleExposure
                )
                | (Self::Past, Self::Past)
                | (Self::Present, Self::Present)
                | (Self::Ash, Self::Ash)
        )
    }
}

/// Episodic asset pack assignment (`"ferrix.pack"`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
pub enum PackId {
    #[default]
    Core,
    Ep01,
    Ep02,
    Ep03,
    Ep04,
    Ep05,
    Ep06,
}

/// Rendering quality tier filter (`"ferrix.quality_tier"`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
pub enum QualityTier {
    #[default]
    All,
    RtOnly,
    FallbackBaked,
}

/// Gameplay light classification (`"ferrix.light_class"`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
pub enum LightClass {
    #[default]
    ColdLight,
    FlameAsh,
}

/// Non-rendered gameplay/scare trigger volume (`"ferrix.trigger"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TriggerVolume {
    pub id: String,
    pub bounds: [f32; 3],
    pub timeline: TimelineState,
    pub once: bool,
    pub script_hook: String,
}

impl Default for TriggerVolume {
    fn default() -> Self {
        Self {
            id: String::new(),
            bounds: [1.0, 1.0, 1.0],
            timeline: TimelineState::All,
            once: false,
            script_hook: String::new(),
        }
    }
}

/// Non-rendered spatial audio and voice-mimicry marker (`"ferrix.audio_marker"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AudioMarker {
    pub id: String,
    pub cue_id: String,
    pub mimic_slot: Option<String>,
    pub inner_radius: f32,
    pub outer_radius: f32,
    pub occlusion_weight: f32,
    pub timeline: TimelineState,
}

/// Alias matching the Phase 3 roadmap name for spatial audio markers.
pub type AudioEmitter = AudioMarker;

impl Default for AudioMarker {
    fn default() -> Self {
        Self {
            id: String::new(),
            cue_id: String::new(),
            mimic_slot: None,
            inner_radius: 2.0,
            outer_radius: 12.0,
            occlusion_weight: 0.5,
            timeline: TimelineState::All,
        }
    }
}

/// Collision proxy geometry shape (`"ferrix.collider"`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
pub enum ColliderShape {
    #[default]
    Box,
    Capsule,
    ConvexHull,
    TriMesh,
}

/// Non-rendered collision proxy marker (`"ferrix.collider"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CollisionProxy {
    pub shape: ColliderShape,
}

/// Non-rendered player or NPC spawn marker (`"ferrix.spawn"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SpawnPoint {
    pub id: String,
    pub timeline: TimelineState,
    pub yaw: f32,
}

impl Default for SpawnPoint {
    fn default() -> Self {
        Self {
            id: String::new(),
            timeline: TimelineState::All,
            yaw: 0.0,
        }
    }
}

/// Navigation mesh marker classification (`"ferrix.nav_marker"`).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
pub enum NavMarkerKind {
    #[default]
    Walkable,
    Obstacle,
}

/// Non-rendered navigation surface/obstacle tag (`"ferrix.nav_marker"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NavMarker {
    pub kind: NavMarkerKind,
}

/// Returns `true` when `entity` carries a non-visual gameplay marker
/// (`ferrix.collider`, `ferrix.trigger`, `ferrix.audio_marker`, `ferrix.spawn`,
/// or `ferrix.nav_marker`) or audio-only component (`ferrix.audio`, `ferrix.reverb`)
/// without any renderable visual, mesh, or point light component.
#[must_use]
pub fn is_non_visual_marker(world: &World, entity: Entity) -> bool {
    let has_non_visual_tag = world.get::<CollisionProxy>(entity).is_some()
        || world.get::<TriggerVolume>(entity).is_some()
        || world.get::<AudioMarker>(entity).is_some()
        || world.get::<SpawnPoint>(entity).is_some()
        || world.get::<NavMarker>(entity).is_some()
        || world.get::<ferrix_audio::Emitter>(entity).is_some()
        || world.get::<ferrix_audio::ReverbZone>(entity).is_some();
    has_non_visual_tag
        && world.get::<crate::Visual>(entity).is_none()
        && world
            .get::<ferrix_render::scene::MeshAsset>(entity)
            .is_none()
        && world.get::<crate::PointLight>(entity).is_none()
}

/// Register all 9 Blender metadata and gameplay marker components on `registry`.
///
/// # Errors
/// Returns an error if any component key or type conflicts with an existing registration.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<TimelineState>(TIMELINE_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<PackId>(PACK_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<QualityTier>(QUALITY_TIER_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<LightClass>(LIGHT_CLASS_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<TriggerVolume>(TRIGGER_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<AudioMarker>(AUDIO_MARKER_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<CollisionProxy>(COLLIDER_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<SpawnPoint>(SPAWN_KEY)
        .map_err(|e| e.to_string())?;
    registry
        .register::<NavMarker>(NAV_MARKER_KEY)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry;
    use ferrix_core::prelude::{DocumentKind, Name, SceneId, Transform, World};

    #[test]
    #[allow(clippy::too_many_lines)]
    fn all_nine_marker_components_roundtrip_deterministically() {
        let reg = registry().unwrap();
        let mut world = World::new();

        let trigger = TriggerVolume {
            id: "trig_rafter_ambush".into(),
            bounds: [2.5, 3.0, 4.0],
            timeline: TimelineState::Ash,
            once: true,
            script_hook: "scripts/barn_ambush.fx".into(),
        };
        let audio = AudioMarker {
            id: "aud_mimic_01".into(),
            cue_id: "ent_mimic_mary_01".into(),
            mimic_slot: Some("mary".into()),
            inner_radius: 1.5,
            outer_radius: 14.0,
            occlusion_weight: 0.75,
            timeline: TimelineState::DoubleExposure,
        };
        let collider = CollisionProxy {
            shape: ColliderShape::ConvexHull,
        };
        let spawn = SpawnPoint {
            id: "player_start".into(),
            timeline: TimelineState::Past,
            yaw: 1.57,
        };
        let nav = NavMarker {
            kind: NavMarkerKind::Obstacle,
        };

        world.spawn((
            SceneId(1),
            Name("PastLight".into()),
            Transform::from_xyz(1.0, 2.5, -3.0),
            TimelineState::Past,
            PackId::Ep01,
            QualityTier::RtOnly,
            LightClass::FlameAsh,
        ));
        world.spawn((
            SceneId(2),
            Name("AmbushTrigger".into()),
            Transform::from_xyz(0.0, 1.0, -5.0),
            trigger.clone(),
        ));
        world.spawn((
            SceneId(3),
            Name("MimicEmitter".into()),
            Transform::from_xyz(-2.0, 1.8, -4.0),
            audio.clone(),
        ));
        world.spawn((
            SceneId(4),
            Name("RafterCollider".into()),
            Transform::IDENTITY,
            collider,
            PackId::Ep06,
            QualityTier::FallbackBaked,
        ));
        world.spawn((
            SceneId(5),
            Name("PlayerSpawn".into()),
            Transform::from_xyz(0.0, 0.0, 2.0),
            spawn.clone(),
        ));
        world.spawn((
            SceneId(6),
            Name("DebrisBlocker".into()),
            Transform::from_xyz(3.0, 0.5, 0.0),
            nav,
            TimelineState::Present,
        ));

        let ron_first = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        for key in [
            TIMELINE_KEY,
            PACK_KEY,
            QUALITY_TIER_KEY,
            LIGHT_CLASS_KEY,
            TRIGGER_KEY,
            AUDIO_MARKER_KEY,
            COLLIDER_KEY,
            SPAWN_KEY,
            NAV_MARKER_KEY,
        ] {
            assert!(
                ron_first.contains(key),
                "missing key {key} in:\n{ron_first}"
            );
        }

        let loaded = reg.from_ron(&ron_first).unwrap();
        let ron_second = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(
            ron_first, ron_second,
            "RON round-trip must be byte-identical"
        );

        let by_id = |target: u64| {
            loaded
                .query::<SceneId>()
                .find(|(_, sid)| sid.0 == target)
                .map(|(e, _)| e)
                .unwrap()
        };
        let e1 = by_id(1);
        assert_eq!(loaded.get::<TimelineState>(e1), Some(&TimelineState::Past));
        assert_eq!(loaded.get::<PackId>(e1), Some(&PackId::Ep01));
        assert_eq!(loaded.get::<QualityTier>(e1), Some(&QualityTier::RtOnly));
        assert_eq!(loaded.get::<LightClass>(e1), Some(&LightClass::FlameAsh));

        assert_eq!(loaded.get::<TriggerVolume>(by_id(2)), Some(&trigger));
        assert_eq!(loaded.get::<AudioMarker>(by_id(3)), Some(&audio));
        assert_eq!(loaded.get::<CollisionProxy>(by_id(4)), Some(&collider));
        assert_eq!(loaded.get::<PackId>(by_id(4)), Some(&PackId::Ep06));
        assert_eq!(
            loaded.get::<QualityTier>(by_id(4)),
            Some(&QualityTier::FallbackBaked)
        );
        assert_eq!(loaded.get::<SpawnPoint>(by_id(5)), Some(&spawn));
        assert_eq!(loaded.get::<NavMarker>(by_id(6)), Some(&nav));
        assert_eq!(
            loaded.get::<TimelineState>(by_id(6)),
            Some(&TimelineState::Present)
        );
    }

    #[test]
    fn parses_blender_exporter_ron_syntax_and_defaults() {
        let reg = registry().unwrap();
        let doc = r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 10,
            name: Some("Lantern"),
            transform: Some((
                translation: (0.0, 2.0, -1.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.light", value: (color: (1.0, 0.8, 0.5), intensity: 4.0, range: 10.0)),
                (key: "ferrix.light_class", value: ColdLight),
                (key: "ferrix.timeline", value: All),
                (key: "ferrix.pack", value: Core),
                (key: "ferrix.quality_tier", value: All),
            ],
        ),
        (
            id: 11,
            name: Some("DoorTrigger"),
            transform: Some((
                translation: (1.0, 0.0, -2.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (2.0, 2.0, 1.0),
            )),
            components: [
                (key: "ferrix.trigger", value: (id: "door_01", bounds: (2.0, 2.0, 1.0), timeline: All, once: false, script_hook: "")),
                (key: "ferrix.audio_marker", value: (id: "hum_01", cue_id: "sfx_hum", mimic_slot: None, inner_radius: 2.0, outer_radius: 12.0, occlusion_weight: 0.5, timeline: All)),
                (key: "ferrix.collider", value: (shape: Box)),
                (key: "ferrix.spawn", value: (id: "spawn_01", timeline: All, yaw: 0.0)),
                (key: "ferrix.nav_marker", value: (kind: Walkable)),
            ],
        ),
        (
            id: 12,
            name: Some("PartialDefaults"),
            components: [
                (key: "ferrix.trigger", value: ()),
                (key: "ferrix.audio_marker", value: ()),
                (key: "ferrix.collider", value: ()),
                (key: "ferrix.spawn", value: ()),
                (key: "ferrix.nav_marker", value: ()),
            ],
        ),
    ],
)"#;
        let world = reg.from_ron(doc).unwrap();
        let e10 = world.query::<SceneId>().find(|(_, s)| s.0 == 10).unwrap().0;
        assert_eq!(world.get::<LightClass>(e10), Some(&LightClass::ColdLight));
        assert_eq!(world.get::<TimelineState>(e10), Some(&TimelineState::All));
        assert_eq!(world.get::<PackId>(e10), Some(&PackId::Core));
        assert_eq!(world.get::<QualityTier>(e10), Some(&QualityTier::All));

        let e11 = world.query::<SceneId>().find(|(_, s)| s.0 == 11).unwrap().0;
        assert_eq!(world.get::<TriggerVolume>(e11).unwrap().id, "door_01");
        assert_eq!(world.get::<AudioMarker>(e11).unwrap().mimic_slot, None);
        assert_eq!(
            world.get::<CollisionProxy>(e11),
            Some(&CollisionProxy {
                shape: ColliderShape::Box
            })
        );
        assert_eq!(world.get::<SpawnPoint>(e11).unwrap().id, "spawn_01");
        assert_eq!(
            world.get::<NavMarker>(e11),
            Some(&NavMarker {
                kind: NavMarkerKind::Walkable
            })
        );

        let e12 = world.query::<SceneId>().find(|(_, s)| s.0 == 12).unwrap().0;
        assert_eq!(
            world.get::<TriggerVolume>(e12),
            Some(&TriggerVolume::default())
        );
        assert_eq!(world.get::<AudioMarker>(e12), Some(&AudioMarker::default()));
        assert_eq!(
            world.get::<CollisionProxy>(e12),
            Some(&CollisionProxy::default())
        );
        assert_eq!(world.get::<SpawnPoint>(e12), Some(&SpawnPoint::default()));
        assert_eq!(world.get::<NavMarker>(e12), Some(&NavMarker::default()));
    }

    #[test]
    fn timeline_state_parse_label_and_visibility_matrix() {
        assert_eq!(
            TimelineState::ALL,
            [
                TimelineState::All,
                TimelineState::Past,
                TimelineState::Present,
                TimelineState::Ash,
                TimelineState::DoubleExposure,
            ]
        );
        for state in TimelineState::ALL {
            assert_eq!(TimelineState::parse(state.label()), Some(state));
        }
        assert_eq!(TimelineState::parse("  PAST "), Some(TimelineState::Past));
        assert_eq!(
            TimelineState::parse("double_exposure"),
            Some(TimelineState::DoubleExposure)
        );
        assert_eq!(
            TimelineState::parse("DoubleExposure"),
            Some(TimelineState::DoubleExposure)
        );
        assert_eq!(
            TimelineState::parse("BLEED"),
            Some(TimelineState::DoubleExposure)
        );
        assert_eq!(TimelineState::parse("future"), None);

        // Full 5x5 visibility truth table.
        for entity_tl in TimelineState::ALL {
            assert!(entity_tl.is_visible_in(TimelineState::All));
            assert!(TimelineState::All.is_visible_in(entity_tl));
        }
        assert!(TimelineState::Past.is_visible_in(TimelineState::Past));
        assert!(!TimelineState::Present.is_visible_in(TimelineState::Past));
        assert!(!TimelineState::Ash.is_visible_in(TimelineState::Past));
        assert!(!TimelineState::DoubleExposure.is_visible_in(TimelineState::Past));

        assert!(!TimelineState::Past.is_visible_in(TimelineState::Present));
        assert!(TimelineState::Present.is_visible_in(TimelineState::Present));
        assert!(!TimelineState::Ash.is_visible_in(TimelineState::Present));
        assert!(!TimelineState::DoubleExposure.is_visible_in(TimelineState::Present));

        assert!(!TimelineState::Past.is_visible_in(TimelineState::Ash));
        assert!(!TimelineState::Present.is_visible_in(TimelineState::Ash));
        assert!(TimelineState::Ash.is_visible_in(TimelineState::Ash));
        assert!(!TimelineState::DoubleExposure.is_visible_in(TimelineState::Ash));

        assert!(TimelineState::All.is_visible_in(TimelineState::DoubleExposure));
        assert!(TimelineState::Past.is_visible_in(TimelineState::DoubleExposure));
        assert!(TimelineState::Present.is_visible_in(TimelineState::DoubleExposure));
        assert!(TimelineState::DoubleExposure.is_visible_in(TimelineState::DoubleExposure));
        assert!(!TimelineState::Ash.is_visible_in(TimelineState::DoubleExposure));
    }

    #[test]
    fn marker_types_derive_json_schema_and_audio_emitter_alias() {
        let emitter: AudioEmitter = AudioMarker::default();
        assert_eq!(emitter, AudioMarker::default());

        let assert_schema = |schema: schemars::Schema| {
            let val = schema.to_value();
            assert!(val.is_object(), "expected schema object: {val}");
        };
        assert_schema(schemars::schema_for!(TimelineState));
        assert_schema(schemars::schema_for!(PackId));
        assert_schema(schemars::schema_for!(QualityTier));
        assert_schema(schemars::schema_for!(LightClass));
        assert_schema(schemars::schema_for!(TriggerVolume));
        assert_schema(schemars::schema_for!(AudioMarker));
        assert_schema(schemars::schema_for!(ColliderShape));
        assert_schema(schemars::schema_for!(CollisionProxy));
        assert_schema(schemars::schema_for!(SpawnPoint));
        assert_schema(schemars::schema_for!(NavMarkerKind));
        assert_schema(schemars::schema_for!(NavMarker));
    }
}
