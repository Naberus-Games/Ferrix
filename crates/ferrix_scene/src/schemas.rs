//! JSON Schema 2020-12 generation for Ferrix declarative RON/JSON documents,
//! plus test-flag loading for `ferrix play --flags`.

use crate::markers::{
    AudioMarker, CollisionProxy, LightClass, NavMarker, PackId, QualityTier, SpawnPoint,
    TimelineState, TriggerVolume,
};
use crate::overrides::SceneOverrides;
use crate::{MaterialSlots, PointLight, Script, Visual};
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Canonical JSON Schema 2020-12 dialect URI emitted on every generated schema.
pub const JSON_SCHEMA_DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Canonical schema filenames emitted by [`generate_all_schemas`] and [`write_all_schemas`].
pub const SCHEMA_FILES: [&str; 6] = [
    "scene.schema.json",
    "overrides.schema.json",
    "hud.schema.json",
    "material.schema.json",
    "save.schema.json",
    "manifest.schema.json",
];

// ---------------------------------------------------------------------------
// 1. scene.schema.json
// ---------------------------------------------------------------------------

/// Scene document classification matching `ferrix_core::scene::DocumentKind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SceneDocumentKind {
    #[default]
    Scene,
    Prefab,
}

/// Local right-handed transform (`+Y` up, `-Z` forward, unit XYZW quaternion).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SceneTransformSchema {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl Default for SceneTransformSchema {
    fn default() -> Self {
        Self {
            translation: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        }
    }
}

/// Project-relative `.glb` static mesh reference (`"ferrix.mesh"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeshAssetSchema {
    pub file: String,
}

/// Runtime spatial audio emitter (`"ferrix.audio"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RuntimeAudioEmitterSchema {
    pub file: String,
    pub volume_db: f32,
    pub range: f32,
    pub autoplay: bool,
    pub looping: bool,
}

impl Default for RuntimeAudioEmitterSchema {
    fn default() -> Self {
        Self {
            file: String::new(),
            volume_db: -12.0,
            range: 20.0,
            autoplay: true,
            looping: false,
        }
    }
}

/// Reverb zone (`"ferrix.reverb"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ReverbZoneSchema {
    pub mix: f32,
    pub fade: f32,
}

impl Default for ReverbZoneSchema {
    fn default() -> Self {
        Self {
            mix: 0.35,
            fade: 0.5,
        }
    }
}

/// Typed component payload union embedded in [`SceneDocumentSchema`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SceneComponentValue {
    Timeline(TimelineState),
    Pack(PackId),
    QualityTier(QualityTier),
    LightClass(LightClass),
    Trigger(TriggerVolume),
    AudioMarker(AudioMarker),
    Collider(CollisionProxy),
    Spawn(SpawnPoint),
    NavMarker(NavMarker),
    Visual(Visual),
    PointLight(PointLight),
    Script(Script),
    MaterialSlots(MaterialSlots),
    MeshAsset(MeshAssetSchema),
    RuntimeAudio(RuntimeAudioEmitterSchema),
    ReverbZone(ReverbZoneSchema),
    Custom(serde_json::Value),
}

/// Keyed extra component entry on a scene entity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SceneComponentSchema {
    /// Stable component registration key (e.g. `"ferrix.visual"`, `"ferrix.timeline"`).
    pub key: String,
    /// Serialized component payload.
    pub value: SceneComponentValue,
}

/// Persistent scene entity record ordered by ascending `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SceneEntitySchema {
    /// Stable positive `SceneId(u64)`.
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<SceneTransformSchema>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<SceneComponentSchema>,
}

/// Versioned `.ron` scene or prefab document (`scenes/<level>.ron`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SceneDocumentSchema {
    /// Scene document format version (currently `1`).
    pub version: u32,
    pub kind: SceneDocumentKind,
    pub entities: Vec<SceneEntitySchema>,
}

// ---------------------------------------------------------------------------
// 3. hud.schema.json
// ---------------------------------------------------------------------------

/// Flex container main-axis direction (`ferrix_ui::Direction`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HudDirectionSchema {
    #[default]
    Row,
    Column,
}

/// Positioning mode (`ferrix_ui::Position`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HudPositionSchema {
    #[default]
    Relative,
    Absolute,
}

/// Main-axis justification (`ferrix_ui::Justify`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HudJustifySchema {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// Cross-axis alignment (`ferrix_ui::Align`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HudAlignSchema {
    Start,
    Center,
    End,
    #[default]
    Stretch,
}

/// Dimension in logical pixels, percentage, or automatic (`ferrix_ui::Dim`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum HudDimSchema {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
}

/// Four-sided spacing or inset (`ferrix_ui::Edges`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HudEdgesSchema {
    pub left: Option<f32>,
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
}

/// Flexbox layout style (`ferrix_ui::LayoutStyle`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HudLayoutStyleSchema {
    pub direction: HudDirectionSchema,
    pub position: HudPositionSchema,
    pub width: HudDimSchema,
    pub height: HudDimSchema,
    pub min_width: HudDimSchema,
    pub min_height: HudDimSchema,
    pub margin: HudEdgesSchema,
    pub padding: HudEdgesSchema,
    pub inset: HudEdgesSchema,
    pub gap: [f32; 2],
    pub justify: HudJustifySchema,
    pub align: HudAlignSchema,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub clip: bool,
}

impl Default for HudLayoutStyleSchema {
    fn default() -> Self {
        Self {
            direction: HudDirectionSchema::Row,
            position: HudPositionSchema::Relative,
            width: HudDimSchema::Auto,
            height: HudDimSchema::Auto,
            min_width: HudDimSchema::Auto,
            min_height: HudDimSchema::Auto,
            margin: HudEdgesSchema::default(),
            padding: HudEdgesSchema::default(),
            inset: HudEdgesSchema::default(),
            gap: [0.0, 0.0],
            justify: HudJustifySchema::Start,
            align: HudAlignSchema::Stretch,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            clip: false,
        }
    }
}

/// Paint parameters (`ferrix_ui::PaintStyle`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HudPaintStyleSchema {
    pub fill: Option<[f32; 4]>,
    pub border_color: Option<[f32; 4]>,
    pub border_width: f32,
    pub radius: f32,
    pub opacity: f32,
}

impl Default for HudPaintStyleSchema {
    fn default() -> Self {
        Self {
            fill: None,
            border_color: None,
            border_width: 0.0,
            radius: 0.0,
            opacity: 1.0,
        }
    }
}

/// Interactive or visual HUD widget payload (`ferrix_ui::Widget`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum HudWidgetSchema {
    #[default]
    Panel,
    Label(String),
    Button(String),
    Slider(f32),
    Menu(Vec<String>),
}

/// Accessibility semantic role (`ferrix_ui::A11yRole`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HudA11yRoleSchema {
    #[default]
    None,
    Button,
    Checkbox,
    Slider,
    TextInput,
    Heading,
    Region,
    List,
    ListItem,
    Menu,
    MenuItem,
    Alert,
    Status,
    Label,
    Dialog,
}

/// Declarative HUD tree node (`ferrix_ui::UiNode`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HudNodeSchema {
    pub id: String,
    pub layout: HudLayoutStyleSchema,
    pub style: HudPaintStyleSchema,
    pub widget: HudWidgetSchema,
    pub font_size: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_key: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub text_args: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_count: Option<i64>,
    pub a11y_role: HudA11yRoleSchema,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a11y_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_index: Option<i32>,
    pub disabled: bool,
    pub hidden: bool,
    pub children: Vec<Self>,
}

impl Default for HudNodeSchema {
    fn default() -> Self {
        Self {
            id: "node".into(),
            layout: HudLayoutStyleSchema::default(),
            style: HudPaintStyleSchema::default(),
            widget: HudWidgetSchema::Panel,
            font_size: 16.0,
            text_key: None,
            text_args: BTreeMap::new(),
            text_count: None,
            a11y_role: HudA11yRoleSchema::None,
            a11y_label: None,
            tab_index: None,
            disabled: false,
            hidden: false,
            children: Vec::new(),
        }
    }
}

/// Versioned declarative HUD document (`.ferrix/hud.ron` and `.ferrix/hud.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HudDocumentSchema {
    /// HUD format version (currently `1`).
    pub version: u32,
    pub root: HudNodeSchema,
}

// ---------------------------------------------------------------------------
// 4. material.schema.json
// ---------------------------------------------------------------------------

/// Semantic PBR texture channel (`ferrix_bmesh::material::TextureChannel`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum TextureChannelSchema {
    #[default]
    Albedo,
    Normal,
    Roughness,
    Metallic,
}

/// Node in a PBR material shader graph (`ferrix_bmesh::material::MaterialNode`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum MaterialNodeSchema {
    ConstantColor([f32; 3]),
    ConstantScalar(f32),
    UvCoord,
    TextureSample {
        path: String,
        #[serde(default)]
        uv: Option<u32>,
        #[serde(default = "default_tiling")]
        tiling: [f32; 2],
        #[serde(default)]
        channel: TextureChannelSchema,
    },
    NormalMap {
        #[serde(default)]
        path: String,
        #[serde(default)]
        source: Option<u32>,
        #[serde(default)]
        uv: Option<u32>,
        #[serde(default = "default_tiling")]
        tiling: [f32; 2],
        #[serde(default = "default_normal_strength")]
        strength: f32,
    },
    CheckerPattern {
        scale: f32,
        color_a: [f32; 3],
        color_b: [f32; 3],
    },
    MixColor {
        a: u32,
        b: u32,
        factor: u32,
    },
    MultiplyScalar {
        a: u32,
        b: u32,
    },
    PbrOutput {
        base_color: u32,
        roughness: u32,
        metallic: u32,
        emissive: Option<u32>,
    },
    PbrSurface {
        base_color: u32,
        roughness: u32,
        metallic: u32,
        #[serde(default)]
        normal: Option<u32>,
        #[serde(default)]
        emissive: Option<u32>,
    },
}

const fn default_tiling() -> [f32; 2] {
    [1.0, 1.0]
}

const fn default_normal_strength() -> f32 {
    1.0
}

/// Deterministic PBR material graph document (`assets/materials/<name>.mat.ron`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MaterialGraphSchema {
    pub name: String,
    pub nodes: BTreeMap<u32, MaterialNodeSchema>,
    pub output: Option<u32>,
}

// ---------------------------------------------------------------------------
// 5. save.schema.json + TestFlags loader
// ---------------------------------------------------------------------------

/// Versioned gameplay save / narrative test-flag document (`data/saves/*.ron`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SaveFileSchema {
    /// Save document schema version (currently `1`).
    pub version: u32,
    /// Save slot or test-profile identifier (e.g. `"slot_01"`, `"test_ep02"`).
    pub slot: String,
    /// Boolean narrative and progression flags (e.g. `ch1_completed: true`).
    pub flags: BTreeMap<String, bool>,
    /// Integer progression counters (e.g. `batteries_collected: 3`).
    pub counters: BTreeMap<String, i64>,
    /// Named string state values (e.g. `active_objective: "barn_loft"`).
    pub strings: BTreeMap<String, String>,
}

impl Default for SaveFileSchema {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            slot: String::new(),
            flags: BTreeMap::new(),
            counters: BTreeMap::new(),
            strings: BTreeMap::new(),
        }
    }
}

impl SaveFileSchema {
    /// Current save / test-flags document version.
    pub const VERSION: u32 = 1;

    /// Validate save document invariants.
    ///
    /// # Errors
    /// Returns an error if `version == 0`.
    pub fn validate(&self) -> Result<(), String> {
        if self.version == 0 {
            return Err("save file version must be >= 1".into());
        }
        Ok(())
    }

    /// Parse a save / test-flags RON document.
    ///
    /// # Errors
    /// Returns an error on malformed RON or invalid version.
    pub fn from_ron(text: &str) -> Result<Self, String> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        let parsed: Self = options
            .from_str(text)
            .map_err(|e| format!("invalid test flags RON: {e}"))?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Serialize to deterministic pretty-printed RON with LF (`\n`) line endings.
    ///
    /// # Errors
    /// Returns an error on validation or RON encoding failure.
    pub fn to_ron(&self) -> Result<String, String> {
        self.validate()?;
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .compact_arrays(false);
        let mut out = ron::ser::to_string_pretty(self, config)
            .map_err(|e| format!("failed to serialize test flags RON: {e}"))?;
        out.push('\n');
        Ok(out)
    }
}

/// Alias used by `ferrix play --flags <path>` to preload narrative test flags.
pub type TestFlags = SaveFileSchema;

/// Load narrative test flags from a `.ron` (or `.json`) file for `ferrix play --flags`.
///
/// # Errors
/// Returns an error if the file cannot be read, cannot be parsed, or has `version == 0`.
pub fn load_test_flags(path: &Path) -> Result<TestFlags, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read test flags {}: {e}", path.display()))?;
    let is_json = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if is_json {
        let parsed: TestFlags = serde_json::from_str(&text)
            .map_err(|e| format!("invalid test flags JSON {}: {e}", path.display()))?;
        parsed.validate()?;
        return Ok(parsed);
    }
    match TestFlags::from_ron(&text) {
        Ok(parsed) => Ok(parsed),
        Err(ron_err) => {
            if let Ok(parsed) = serde_json::from_str::<TestFlags>(&text) {
                parsed.validate()?;
                Ok(parsed)
            } else {
                Err(format!(
                    "failed to parse test flags {}: {ron_err}",
                    path.display()
                ))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 6. manifest.schema.json
// ---------------------------------------------------------------------------

/// Project template selector (`ferrix_cli::ProjectTemplate`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ProjectTemplateSchema {
    #[default]
    Starter,
    HorrorSlice,
    Empty,
}

/// Project / episodic depot manifest document (`.ferrix/project.ron` or `data/manifests/*.ron`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ManifestSchema {
    /// Manifest format version (currently `1`).
    pub version: u32,
    /// Human-readable project or depot name.
    pub name: String,
    /// Pinned Ferrix engine version string.
    pub engine_version: String,
    /// Project starter template.
    pub template: ProjectTemplateSchema,
    /// Optional public remote URL for sparse asset pulls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_remote: Option<String>,
    /// Optional project-relative or absolute application icon path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Project-relative entry scene path (e.g. `"scenes/main.ron"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_scene: Option<String>,
    /// Optional episodic pack tag for depot packaging.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackId>,
    /// Optional rendering quality tier target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality_tier: Option<QualityTier>,
    /// Optional ordered list of project-relative scenes included in this manifest.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<String>,
}

impl Default for ManifestSchema {
    fn default() -> Self {
        Self {
            version: 1,
            name: String::new(),
            engine_version: "0.1.0".into(),
            template: ProjectTemplateSchema::Starter,
            asset_remote: None,
            icon: None,
            main_scene: Some("scenes/main.ron".into()),
            pack: None,
            quality_tier: None,
            scenes: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Schema generation & emission
// ---------------------------------------------------------------------------

fn generate_schema_2020_12<T: JsonSchema>() -> serde_json::Value {
    SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}

/// Generate all 6 Ferrix JSON Schema 2020-12 documents keyed by filename.
#[must_use]
pub fn generate_all_schemas() -> BTreeMap<&'static str, serde_json::Value> {
    let mut schemas = BTreeMap::new();
    schemas.insert(
        "scene.schema.json",
        generate_schema_2020_12::<SceneDocumentSchema>(),
    );
    schemas.insert(
        "overrides.schema.json",
        generate_schema_2020_12::<SceneOverrides>(),
    );
    schemas.insert(
        "hud.schema.json",
        generate_schema_2020_12::<HudDocumentSchema>(),
    );
    schemas.insert(
        "material.schema.json",
        generate_schema_2020_12::<MaterialGraphSchema>(),
    );
    schemas.insert(
        "save.schema.json",
        generate_schema_2020_12::<SaveFileSchema>(),
    );
    schemas.insert(
        "manifest.schema.json",
        generate_schema_2020_12::<ManifestSchema>(),
    );
    schemas
}

/// Write all 6 JSON Schema 2020-12 files atomically into `out_dir`.
///
/// Returns the written file paths in canonical [`SCHEMA_FILES`] order.
///
/// # Errors
/// Returns an error if `out_dir` cannot be created or any schema file fails to write.
pub fn write_all_schemas(out_dir: &Path) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(out_dir).map_err(|e| {
        format!(
            "failed to create schema output directory {}: {e}",
            out_dir.display()
        )
    })?;
    let schemas = generate_all_schemas();
    let mut written = Vec::with_capacity(SCHEMA_FILES.len());
    for file in SCHEMA_FILES {
        let Some(value) = schemas.get(file) else {
            return Err(format!("missing generated schema entry {file:?}"));
        };
        let mut json = serde_json::to_string_pretty(value)
            .map_err(|e| format!("failed to serialize schema {file}: {e}"))?;
        json.push('\n');
        let dest = out_dir.join(file);
        let mut temp = tempfile::NamedTempFile::new_in(out_dir)
            .map_err(|e| format!("failed to stage schema {file}: {e}"))?;
        temp.write_all(json.as_bytes())
            .map_err(|e| format!("failed to write schema {file}: {e}"))?;
        temp.flush()
            .map_err(|e| format!("failed to flush schema {file}: {e}"))?;
        temp.persist(&dest)
            .map_err(|e| format!("failed to persist schema {}: {}", dest.display(), e.error))?;
        written.push(dest);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_six_schemas_emit_draft_2020_12_and_valid_json() {
        let schemas = generate_all_schemas();
        assert_eq!(schemas.len(), SCHEMA_FILES.len());
        for file in SCHEMA_FILES {
            let value = schemas
                .get(file)
                .unwrap_or_else(|| panic!("missing schema {file}"));
            let obj = value
                .as_object()
                .unwrap_or_else(|| panic!("schema {file} must be a JSON object"));
            assert_eq!(
                obj.get("$schema").and_then(serde_json::Value::as_str),
                Some(JSON_SCHEMA_DRAFT_2020_12),
                "schema {file} must advertise JSON Schema Draft 2020-12"
            );
            assert!(
                obj.contains_key("properties"),
                "schema {file} must define top-level properties"
            );
            let serialized = serde_json::to_string_pretty(value).unwrap();
            let reparsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
            assert_eq!(&reparsed, value);
        }

        // Verify scene schema embeds the marker definitions.
        let scene_text = serde_json::to_string(schemas.get("scene.schema.json").unwrap()).unwrap();
        for marker in [
            "TimelineState",
            "PackId",
            "QualityTier",
            "LightClass",
            "TriggerVolume",
            "AudioMarker",
            "CollisionProxy",
            "SpawnPoint",
            "NavMarker",
        ] {
            assert!(
                scene_text.contains(marker),
                "scene.schema.json missing marker definition {marker}"
            );
        }
    }

    #[test]
    fn write_all_schemas_creates_all_six_files_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join("schemas");
        let paths = write_all_schemas(&out_dir).unwrap();
        assert_eq!(paths.len(), SCHEMA_FILES.len());
        for (path, expected_name) in paths.iter().zip(SCHEMA_FILES.iter()) {
            assert_eq!(
                path.file_name().and_then(|n| n.to_str()),
                Some(*expected_name)
            );
            let raw = fs::read_to_string(path).unwrap();
            assert!(!raw.contains('\r'));
            let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                parsed.get("$schema").and_then(serde_json::Value::as_str),
                Some(JSON_SCHEMA_DRAFT_2020_12)
            );
        }
    }

    #[test]
    fn load_test_flags_supports_full_and_partial_ron_and_json() {
        let dir = tempfile::tempdir().unwrap();

        let ron_path = dir.path().join("test_ep02.ron");
        let mut expected = TestFlags {
            version: SaveFileSchema::VERSION,
            slot: "test_ep02".into(),
            flags: BTreeMap::new(),
            counters: BTreeMap::new(),
            strings: BTreeMap::new(),
        };
        expected.flags.insert("ch1_completed".into(), true);
        expected.flags.insert("barn_unlocked".into(), true);
        expected.counters.insert("batteries_collected".into(), 3);
        expected
            .strings
            .insert("active_objective".into(), "check_loft".into());
        fs::write(&ron_path, expected.to_ron().unwrap()).unwrap();
        assert_eq!(load_test_flags(&ron_path).unwrap(), expected);

        let partial_path = dir.path().join("partial.ron");
        fs::write(&partial_path, "(flags: {\"demo_done\": true})\n").unwrap();
        let partial = load_test_flags(&partial_path).unwrap();
        assert_eq!(partial.version, SaveFileSchema::VERSION);
        assert_eq!(partial.flags.get("demo_done"), Some(&true));

        let json_path = dir.path().join("flags.json");
        fs::write(&json_path, serde_json::to_string_pretty(&expected).unwrap()).unwrap();
        assert_eq!(load_test_flags(&json_path).unwrap(), expected);

        let bad_ver = dir.path().join("bad_version.ron");
        fs::write(&bad_ver, "(version: 0, flags: {})\n").unwrap();
        assert!(load_test_flags(&bad_ver).is_err());
    }
}
