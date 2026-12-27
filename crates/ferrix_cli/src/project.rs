//! Project manifest (`.ferrix/project.ron`), scaffolding, discovery, and asset sync.
use ferrix_storage::{AssetCache, AssetLock, PullReport, StorageError};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use thiserror::Error;

/// Default Ferrix engine version pinned into newly created projects.
pub const DEFAULT_ENGINE_VERSION: &str = "0.1.0";

/// Default project-relative entry scene for newly created projects.
pub const DEFAULT_MAIN_SCENE: &str = "scenes/main.ron";

/// Legacy entry scene path supported for backward compatibility with older projects.
pub const LEGACY_MAIN_SCENE: &str = ".ferrix/sandbox.ron";

/// Errors returned by Ferrix CLI project and toolchain operations.
#[derive(Debug, Error)]
pub enum CliError {
    #[error(
        "project name must be non-blank and contain only ASCII letters, digits, '-', '_' or spaces"
    )]
    InvalidProjectName,
    #[error("invalid engine version {0:?}")]
    InvalidVersion(String),
    #[error("target directory {0:?} already contains a Ferrix project")]
    AlreadyExists(PathBuf),
    #[error("no Ferrix project manifest found at {0:?}")]
    NotAProject(PathBuf),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("RON parse error: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("RON write error: {0}")]
    RonWrite(#[from] ron::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Starter templates supported by `ferrix new`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProjectTemplate {
    #[default]
    Starter,
    HorrorSlice,
    Empty,
}

impl ProjectTemplate {
    /// Parse a template name from CLI input.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "starter" => Some(Self::Starter),
            "horror" | "horror_slice" | "horror-slice" => Some(Self::HorrorSlice),
            "empty" => Some(Self::Empty),
            _ => None,
        }
    }

    /// Human-readable label for UI display.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Starter => "Starter 3D",
            Self::HorrorSlice => "Horror Vertical Slice",
            Self::Empty => "Empty Workspace",
        }
    }
}

/// Versioned `.ferrix/project.ron` project manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectManifest {
    pub version: u32,
    pub name: String,
    pub engine_version: String,
    pub template: ProjectTemplate,
    /// Optional public R2/S3 base URL for anonymous remote asset pulls.
    pub asset_remote: Option<String>,
    /// Optional project-relative or absolute custom game icon (`.png`, `.icns`, or `.ico`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Project-relative entry scene path (defaults to `scenes/main.ron`, falling back to
    /// `.ferrix/sandbox.ron` for older projects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_scene: Option<String>,
}

impl ProjectManifest {
    pub const VERSION: u32 = 1;

    /// Validate manifest invariants.
    /// # Errors
    /// Returns [`CliError`] if name or engine version is invalid.
    pub fn validate(&self) -> Result<(), CliError> {
        validate_name(&self.name)?;
        validate_version(&self.engine_version)?;
        Ok(())
    }

    /// Parse and validate a manifest from RON text.
    /// # Errors
    /// Returns [`CliError`] on parse or validation failure.
    pub fn from_ron(source: &str) -> Result<Self, CliError> {
        let m: Self = ron::from_str(source)?;
        m.validate()?;
        Ok(m)
    }

    /// Serialize to deterministic pretty-printed RON.
    /// # Errors
    /// Returns [`CliError`] on validation or serialization failure.
    pub fn to_ron(&self) -> Result<String, CliError> {
        self.validate()?;
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        Ok(ron::ser::to_string_pretty(self, config)?)
    }
}

/// Summary of a discovered local Ferrix project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredProject {
    pub root: PathBuf,
    pub manifest: ProjectManifest,
    pub locked_assets: usize,
    pub locked_bytes: u64,
}

/// Summary of the shared content-addressed `~/.cache/ferrix_assets` directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheSummary {
    pub root: PathBuf,
    pub object_count: usize,
    pub total_bytes: u64,
}

/// Resolve the project-relative entry scene path for `project_dir`.
///
/// Checks `.ferrix/project.ron`'s `main_scene`, then `scenes/main.ron`, then the
/// legacy `.ferrix/sandbox.ron` fallback.
#[must_use]
pub fn resolve_main_scene_rel(project_dir: &Path) -> String {
    let manifest_path = project_dir.join(".ferrix/project.ron");
    if let Ok(raw) = fs::read_to_string(&manifest_path) {
        if let Ok(manifest) = ProjectManifest::from_ron(&raw) {
            if let Some(configured) = manifest
                .main_scene
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if project_dir.join(configured).is_file() {
                    return configured.replace('\\', "/");
                }
                if project_dir.join(LEGACY_MAIN_SCENE).is_file() {
                    return LEGACY_MAIN_SCENE.into();
                }
                return configured.replace('\\', "/");
            }
        }
    }
    if project_dir.join(DEFAULT_MAIN_SCENE).is_file() {
        return DEFAULT_MAIN_SCENE.into();
    }
    if project_dir.join(LEGACY_MAIN_SCENE).is_file() {
        return LEGACY_MAIN_SCENE.into();
    }
    DEFAULT_MAIN_SCENE.into()
}

/// Resolve the full filesystem path to the project's entry scene.
#[must_use]
pub fn resolve_main_scene(project_dir: &Path) -> PathBuf {
    project_dir.join(resolve_main_scene_rel(project_dir))
}

/// Scaffold a new Ferrix project at `dir`.
/// # Errors
/// Returns [`CliError`] if the name/version is invalid, a project already exists at `dir`,
/// or writing files fails.
pub fn create_project(
    dir: &Path,
    name: &str,
    template: ProjectTemplate,
    engine_version: &str,
) -> Result<ProjectManifest, CliError> {
    let manifest = ProjectManifest {
        version: ProjectManifest::VERSION,
        name: name.trim().to_owned(),
        engine_version: engine_version.trim().to_owned(),
        template,
        asset_remote: None,
        icon: None,
        main_scene: Some(DEFAULT_MAIN_SCENE.into()),
    };
    manifest.validate()?;

    let manifest_path = dir.join(".ferrix/project.ron");
    if manifest_path.exists() {
        return Err(CliError::AlreadyExists(dir.to_path_buf()));
    }
    fs::create_dir_all(dir.join(".ferrix"))?;
    fs::create_dir_all(dir.join("scenes"))?;
    fs::create_dir_all(dir.join("assets"))?;
    fs::create_dir_all(dir.join("scripts"))?;

    atomic_write(&manifest_path, &manifest.to_ron()?)?;
    atomic_write(&dir.join(DEFAULT_MAIN_SCENE), template_scene_ron(template))?;
    if let Some((file, body)) = template_starter_prefab(template) {
        atomic_write(&dir.join("assets").join(file), body)?;
    }
    if template == ProjectTemplate::HorrorSlice {
        populate_horror_assets(dir)?;
    }
    let lock = AssetLock::new();
    atomic_write(&dir.join("assets.lock"), &lock.to_ron()?)?;
    Ok(manifest)
}

#[allow(clippy::too_many_lines)]
fn populate_horror_assets(dir: &Path) -> Result<(), CliError> {
    use ferrix_bmesh::{
        BMesh,
        glb::{GlbMaterial, write_glb},
        material::{MaterialGraph, MaterialNode},
        modifiers::{Modifier, apply_stack},
        uv::unwrap_conformal,
    };
    use ferrix_terrain::{Heightfield, Terrain, TerrainPreset};
    use ferrix_ui::{Dim, Edges, LayoutStyle, PaintStyle, Position, UiNode, UiTree, Widget};

    atomic_write(
        &dir.join("scripts/battery_pickup.fx"),
        "// Battery Cell — Godot-style Ferrix Script (.fx)\n\
         fn _ready(node) {\n    node.emissive = 1.5;\n    node\n}\n\n\
         fn _process(node, dt) {\n    node.pos_y = node.base_y + sin(node.time * 2.5) * 0.14;\n    node.rotate_y(dt * 1.4);\n    if node.player_dist < 1.5 {\n        node.collect();\n    }\n    node\n}\n",
    )?;
    atomic_write(
        &dir.join("scripts/beacon_flicker.fx"),
        "// Corridor Beacon — Godot-style Ferrix Script (.fx)\n\
         fn _process(node, dt) {\n    let pulse = sin(node.time * 5.0) * cos(node.time * 11.0);\n    let mult = clamp(0.68 + 0.32 * pulse, 0.2, 1.3);\n    node.light_intensity = 5.2 * mult;\n    node.emissive = 2.8 * mult;\n    node\n}\n",
    )?;

    // 1. Procedural B-Rep GLB hero prop (subdivided so it exercises GPU meshlet culling).
    let base_pod = BMesh::cylinder(0.65, 2.1, 16);
    let mut pod = apply_stack(&base_pod, &[Modifier::Subdivide { levels: 1 }]);
    let _ = unwrap_conformal(&mut pod, 60.0);
    write_glb(
        &pod,
        GlbMaterial {
            base_color: [0.28, 0.34, 0.42, 1.0],
            roughness: 0.38,
            metallic: 0.35,
        },
        &dir.join("assets/containment_pod.glb"),
    )
    .map_err(|e| CliError::Io(std::io::Error::other(e)))?;

    // 2. Procedural heightfield crater terrain baked to GLB for GPU meshlet culling & collision.
    let terrain = Terrain {
        resolution: 25,
        size_x: 28.0,
        size_z: 28.0,
        max_height: 3.5,
        seed: 13,
        preset: TerrainPreset::Crater,
        ..Terrain::default()
    };
    let hf = Heightfield::generate(&terrain);
    hf.export_glb(
        [0.14, 0.16, 0.18],
        0.88,
        &dir.join("assets/courtyard_terrain.glb"),
    )
    .map_err(|e| CliError::Io(std::io::Error::other(e)))?;

    // 3. Authorable PBR material graph (.mat.ron + compiled .wgsl).
    fs::create_dir_all(dir.join("assets/materials"))?;
    let mut nodes = std::collections::BTreeMap::new();
    nodes.insert(
        1,
        MaterialNode::CheckerPattern {
            scale: 6.0,
            color_a: [0.16, 0.18, 0.22],
            color_b: [0.10, 0.12, 0.15],
        },
    );
    nodes.insert(2, MaterialNode::ConstantScalar(0.76));
    nodes.insert(3, MaterialNode::ConstantScalar(0.08));
    nodes.insert(
        4,
        MaterialNode::PbrOutput {
            base_color: 1,
            roughness: 2,
            metallic: 3,
            emissive: None,
        },
    );
    let graph = MaterialGraph {
        name: "corridor_concrete".into(),
        nodes,
        output: Some(4),
    };
    let pretty = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut mat_ron = ron::ser::to_string_pretty(&graph, pretty)?;
    mat_ron.push('\n');
    atomic_write(
        &dir.join("assets/materials/corridor_concrete.mat.ron"),
        &mat_ron,
    )?;
    if let Ok(wgsl) = graph.compile_wgsl() {
        atomic_write(&dir.join("assets/materials/corridor_concrete.wgsl"), &wgsl)?;
    }

    // 4. Reusable prefab under prefabs/ for `ferrix prefab spawn`.
    fs::create_dir_all(dir.join("prefabs"))?;
    atomic_write(
        &dir.join("prefabs/battery_cell.ron"),
        "(\n    version: 1,\n    kind: Prefab,\n    entities: [\n        (\n            id: 1,\n            name: Some(\"Battery Cell\"),\n            transform: Some((translation: (0.0, 0.55, 0.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.28, 0.45, 0.28))),\n            components: [\n                (key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.95, 0.68, 0.18), roughness: 0.3, emissive: 1.4)),\n                (key: \"ferrix.light\", value: (color: (0.98, 0.70, 0.22), intensity: 1.6, range: 4.5)),\n                (key: \"ferrix.script\", value: (kind: Custom, speed: 2.5, amplitude: 0.14, file: \"scripts/battery_pickup.fx\")),\n            ],\n        ),\n    ],\n)\n",
    )?;

    // 5. Runtime HUD (.ferrix/hud.ron + .ferrix/hud.json).
    let mut root_node = UiNode::new("hud_root");
    root_node.children.push(
        UiNode::new("sector_title")
            .with_widget(Widget::Label("SECTOR 04 // CONTAINMENT".into()))
            .with_layout(LayoutStyle {
                position: Position::Absolute,
                inset: Edges {
                    left: Some(24.0),
                    top: Some(20.0),
                    right: None,
                    bottom: None,
                },
                width: Dim::Px(280.0),
                height: Dim::Px(32.0),
                ..LayoutStyle::default()
            })
            .with_style(PaintStyle {
                fill: Some([0.04, 0.06, 0.10, 0.78]),
                border_color: Some([0.35, 0.55, 0.78, 0.45]),
                border_width: 1.0,
                radius: 6.0,
                opacity: 1.0,
            }),
    );
    let tree = UiTree::new(root_node);
    if let Ok(hud_ron) = tree.to_ron() {
        atomic_write(&dir.join(".ferrix/hud.ron"), &hud_ron)?;
    }
    if let Ok(hud_json) = serde_json::to_string_pretty(&tree) {
        atomic_write(&dir.join(".ferrix/hud.json"), &hud_json)?;
    }

    // 6. Default reusable export preset (.ferrix/export.ron).
    let _ = crate::upsert_export_preset(
        dir,
        crate::ExportPreset {
            name: "release".into(),
            target: crate::ExportTarget::host_default(),
            app_name: "FerrixHorror".into(),
            bundle_id: "com.ferrix.horror".into(),
            version: "0.1.0".into(),
            out_dir: "dist/release".into(),
            debug: false,
            include_runtime: true,
            icon_path: None,
            custom: crate::CustomExport::default(),
        },
    );
    Ok(())
}

fn template_starter_prefab(template: ProjectTemplate) -> Option<(&'static str, &'static str)> {
    match template {
        ProjectTemplate::Empty => None,
        ProjectTemplate::Starter => Some((
            "cube.prefab.ron",
            "(\n    version: 1,\n    kind: Prefab,\n    entities: [\n        (\n            id: 1,\n            name: Some(\"Cube\"),\n            transform: Some((\n                translation: (0.0, 1.0, 0.0),\n                rotation: (0.0, 0.0, 0.0, 1.0),\n                scale: (1.0, 1.0, 1.0),\n            )),\n        ),\n    ],\n)\n",
        )),
        ProjectTemplate::HorrorSlice => Some((
            "battery.prefab.ron",
            "(\n    version: 1,\n    kind: Prefab,\n    entities: [\n        (\n            id: 1,\n            name: Some(\"Battery Cell\"),\n            transform: Some((\n                translation: (0.0, 0.9, 0.0),\n                rotation: (0.0, 0.0, 0.0, 1.0),\n                scale: (0.35, 0.35, 0.35),\n            )),\n        ),\n    ],\n)\n",
        )),
    }
}

/// Rename an existing Ferrix project in `.ferrix/project.ron`.
/// # Errors
/// Returns [`CliError`] if the project manifest is missing or `new_name` is invalid.
pub fn rename_project(project_dir: &Path, new_name: &str) -> Result<ProjectManifest, CliError> {
    validate_name(new_name)?;
    let path = project_dir.join(".ferrix/project.ron");
    if !path.exists() {
        return Err(CliError::NotAProject(project_dir.to_path_buf()));
    }
    let mut manifest = ProjectManifest::from_ron(&fs::read_to_string(&path)?)?;
    new_name.trim().clone_into(&mut manifest.name);
    atomic_write(&path, &manifest.to_ron()?)?;
    Ok(manifest)
}

fn template_scene_ron(template: ProjectTemplate) -> &'static str {
    match template {
        ProjectTemplate::Empty => "(\n    version: 1,\n    kind: Scene,\n    entities: [],\n)\n",
        ProjectTemplate::Starter => {
            "(\n    version: 1,\n    kind: Scene,\n    entities: [\n        (\n            id: 1,\n            name: Some(\"Origin\"),\n            transform: Some((\n                translation: (0.0, 0.0, 0.0),\n                rotation: (0.0, 0.0, 0.0, 1.0),\n                scale: (1.0, 1.0, 1.0),\n            )),\n        ),\n        (\n            id: 2,\n            name: Some(\"Cube\"),\n            transform: Some((\n                translation: (0.0, 1.0, 0.0),\n                rotation: (0.0, 0.0, 0.0, 1.0),\n                scale: (1.0, 1.0, 1.0),\n            )),\n        ),\n    ],\n)\n"
        }
        ProjectTemplate::HorrorSlice => {
            concat!(
                "(\n    version: 1,\n    kind: Scene,\n    entities: [\n",
                "        (\n            id: 1,\n            name: Some(\"Corridor Floor\"),\n",
                "            transform: Some((translation: (0.0, -0.1, -7.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (4.6, 0.2, 20.0))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.14, 0.15, 0.18), roughness: 0.72, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 2,\n            name: Some(\"Corridor Ceiling\"),\n",
                "            transform: Some((translation: (0.0, 3.3, -7.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (4.6, 0.2, 20.0))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.10, 0.11, 0.14), roughness: 0.85, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 3,\n            name: Some(\"Left Wall\"),\n",
                "            transform: Some((translation: (-2.3, 1.6, -7.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.25, 3.4, 20.0))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.22, 0.23, 0.26), roughness: 0.80, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 4,\n            name: Some(\"Right Wall\"),\n",
                "            transform: Some((translation: (2.3, 1.6, -7.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.25, 3.4, 20.0))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.22, 0.23, 0.26), roughness: 0.80, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 5,\n            name: Some(\"End Wall\"),\n",
                "            transform: Some((translation: (0.0, 1.6, -17.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (4.8, 3.4, 0.3))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.19, 0.20, 0.24), roughness: 0.82, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 15,\n            name: Some(\"Entry Wall\"),\n",
                "            transform: Some((translation: (0.0, 1.6, 2.6), rotation: (0.0, 0.0, 0.0, 1.0), scale: (4.8, 3.4, 0.3))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.18, 0.19, 0.22), roughness: 0.85, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 6,\n            name: Some(\"Pillar Left Front\"),\n",
                "            transform: Some((translation: (-1.95, 1.6, -4.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.36, 3.2, 0.36))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.16, 0.18, 0.22), roughness: 0.55, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 7,\n            name: Some(\"Pillar Right Front\"),\n",
                "            transform: Some((translation: (1.95, 1.6, -4.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.36, 3.2, 0.36))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.16, 0.18, 0.22), roughness: 0.55, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 8,\n            name: Some(\"Pillar Left Back\"),\n",
                "            transform: Some((translation: (-1.95, 1.6, -11.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.36, 3.2, 0.36))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.16, 0.18, 0.22), roughness: 0.55, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 9,\n            name: Some(\"Pillar Right Back\"),\n",
                "            transform: Some((translation: (1.95, 1.6, -11.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.36, 3.2, 0.36))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.16, 0.18, 0.22), roughness: 0.55, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 10,\n            name: Some(\"Overhead Light\"),\n",
                "            transform: Some((translation: (0.0, 3.05, -5.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.2, 0.08, 0.28))),\n",
                "            components: [\n",
                "                (key: \"ferrix.visual\", value: (shape: Box, color: (0.65, 0.78, 0.92), roughness: 0.2, emissive: 1.2)),\n",
                "                (key: \"ferrix.light\", value: (color: (0.65, 0.78, 0.95), intensity: 1.4, range: 7.5)),\n",
                "                (key: \"ferrix.anim\", value: (clip: (name: \"EmergencyPulse\", duration: 3.0, looping: true, tracks: [(target: 10, property: LightIntensity, keyframes: [(time: 0.0, value: (1.4, 0.0, 0.0), easing: EaseInOut), (time: 1.5, value: (0.35, 0.0, 0.0), easing: EaseInOut), (time: 3.0, value: (1.4, 0.0, 0.0), easing: EaseInOut)])]), speed: 1.0, autoplay: true, time: 0.0, playing: false)),\n",
                "            ],\n",
                "        ),\n",
                "        (\n            id: 11,\n            name: Some(\"Battery Cell\"),\n",
                "            transform: Some((translation: (-1.3, 0.55, -6.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.28, 0.45, 0.28))),\n",
                "            components: [\n",
                "                (key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.95, 0.68, 0.18), roughness: 0.3, emissive: 1.4)),\n",
                "                (key: \"ferrix.light\", value: (color: (0.98, 0.70, 0.22), intensity: 1.6, range: 4.5)),\n",
                "                (key: \"ferrix.script\", value: (kind: Custom, speed: 2.5, amplitude: 0.14, file: \"scripts/battery_pickup.fx\")),\n",
                "            ],\n",
                "        ),\n",
                "        (\n            id: 12,\n            name: Some(\"Emergency Fuse Box\"),\n",
                "            transform: Some((translation: (1.98, 1.35, -14.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.24, 0.72, 0.52))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Box, color: (0.34, 0.38, 0.44), roughness: 0.42, emissive: 0.0))],\n",
                "        ),\n",
                "        (\n            id: 13,\n            name: Some(\"Corridor Beacon\"),\n",
                "            transform: Some((translation: (0.0, 2.75, -16.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.32, 0.32, 0.32))),\n",
                "            components: [\n",
                "                (key: \"ferrix.visual\", value: (shape: Sphere, color: (1.0, 0.16, 0.14), roughness: 0.15, emissive: 2.8)),\n",
                "                (key: \"ferrix.light\", value: (color: (1.0, 0.18, 0.14), intensity: 5.2, range: 13.0)),\n",
                "                (key: \"ferrix.script\", value: (kind: Custom, speed: 1.8, amplitude: 0.25, file: \"scripts/beacon_flicker.fx\")),\n",
                "            ],\n",
                "        ),\n",
                "        (\n            id: 14,\n            name: Some(\"Player Spawn\"),\n",
                "            transform: Some((translation: (0.0, 0.6, 1.2), rotation: (0.0, 0.0, 0.0, 1.0), scale: (0.4, 1.2, 0.4))),\n",
                "            components: [(key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.22, 0.68, 0.95), roughness: 0.35, emissive: 0.35))],\n",
                "        ),\n",
                "        (\n            id: 16,\n            name: Some(\"Containment Pod\"),\n",
                "            transform: Some((translation: (0.0, 1.05, -10.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0))),\n",
                "            components: [\n",
                "                (key: \"ferrix.mesh\", value: (file: \"assets/containment_pod.glb\")),\n",
                "                (key: \"ferrix.visual\", value: (shape: Cylinder, color: (0.28, 0.34, 0.42), roughness: 0.38, emissive: 0.0)),\n",
                "            ],\n",
                "        ),\n",
                "        (\n            id: 17,\n            name: Some(\"Courtyard Terrain\"),\n",
                "            transform: Some((translation: (0.0, -0.35, -34.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0))),\n",
                "            components: [\n",
                "                (key: \"ferrix.terrain\", value: (resolution: 25, size_x: 28.0, size_z: 28.0, max_height: 3.5, seed: 13, preset: Crater, octaves: 4, frequency: 2.5, edits: [])),\n",
                "                (key: \"ferrix.mesh\", value: (file: \"assets/courtyard_terrain.glb\")),\n",
                "                (key: \"ferrix.visual\", value: (shape: Plane, color: (0.14, 0.16, 0.18), roughness: 0.88, emissive: 0.0)),\n",
                "            ],\n",
                "        ),\n",
                "    ],\n)\n",
            )
        }
    }
}

/// Safely delete a Ferrix project directory after verifying `.ferrix/project.ron` exists.
/// # Errors
/// Returns [`CliError`] if `project_dir` is not a Ferrix project or removal fails.
pub fn delete_project(project_dir: &Path) -> Result<(), CliError> {
    let manifest_path = project_dir.join(".ferrix/project.ron");
    if !manifest_path.exists() {
        return Err(CliError::NotAProject(project_dir.to_path_buf()));
    }
    fs::remove_dir_all(project_dir)?;
    Ok(())
}

/// Reveal `path` in the OS native file manager (Finder on macOS, Explorer on Windows, xdg-open on Linux).
/// # Errors
/// Returns [`CliError`] if spawning the native file manager fails.
pub fn reveal_in_file_manager(path: &Path) -> Result<(), CliError> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer").arg(path).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
    }
    Ok(())
}

/// Persist or clear the custom game icon path in `.ferrix/project.ron`.
/// # Errors
/// Returns [`CliError`] if the project manifest does not exist or cannot be written.
pub fn set_project_icon(
    project_dir: &Path,
    icon: Option<&str>,
) -> Result<ProjectManifest, CliError> {
    let manifest_path = project_dir.join(".ferrix/project.ron");
    if !manifest_path.is_file() {
        return Err(CliError::NotAProject(project_dir.to_path_buf()));
    }
    let mut manifest = ProjectManifest::from_ron(&fs::read_to_string(&manifest_path)?)?;
    manifest.icon = icon
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    atomic_write(&manifest_path, &manifest.to_ron()?)?;
    Ok(manifest)
}

/// Update the pinned `engine_version` in `<project_dir>/.ferrix/project.ron` atomically.
/// # Errors
/// Returns [`CliError`] if the project manifest is missing or `version` is invalid.
pub fn pin_engine_version(project_dir: &Path, version: &str) -> Result<ProjectManifest, CliError> {
    validate_version(version)?;
    let path = project_dir.join(".ferrix/project.ron");
    if !path.exists() {
        return Err(CliError::NotAProject(project_dir.to_path_buf()));
    }
    let mut manifest = ProjectManifest::from_ron(&fs::read_to_string(&path)?)?;
    version.trim().clone_into(&mut manifest.engine_version);
    atomic_write(&path, &manifest.to_ron()?)?;
    Ok(manifest)
}

/// Discover Ferrix projects under `roots` (checking each root and its immediate children).
#[must_use]
pub fn discover_projects(roots: &[PathBuf]) -> Vec<DiscoveredProject> {
    let mut found = Vec::new();
    let mut visited = std::collections::BTreeSet::new();

    for root in roots {
        let mut candidates = vec![root.clone()];
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    candidates.push(p);
                }
            }
        }
        for dir in candidates {
            let manifest_path = dir.join(".ferrix/project.ron");
            if !manifest_path.exists() {
                continue;
            }
            let canonical = fs::canonicalize(&dir).unwrap_or(dir);
            if !visited.insert(canonical.clone()) {
                continue;
            }
            let Ok(src) = fs::read_to_string(canonical.join(".ferrix/project.ron")) else {
                continue;
            };
            let Ok(manifest) = ProjectManifest::from_ron(&src) else {
                continue;
            };
            let (locked_assets, locked_bytes) = fs::read_to_string(canonical.join("assets.lock"))
                .ok()
                .and_then(|s| AssetLock::from_ron(&s).ok())
                .map_or((0, 0), |l| (l.assets.len(), l.total_bytes(None)));
            found.push(DiscoveredProject {
                root: canonical,
                manifest,
                locked_assets,
                locked_bytes,
            });
        }
    }
    found.sort_by(|a, b| {
        a.manifest
            .name
            .cmp(&b.manifest.name)
            .then_with(|| a.root.cmp(&b.root))
    });
    found
}

/// Pull a sparse scene's locked assets into `project_dir` from `cache`.
/// # Errors
/// Returns [`CliError`] if `assets.lock` is missing/invalid or cache materialization fails.
pub fn pull_project_scene(
    project_dir: &Path,
    scene_id: &str,
    cache: &AssetCache,
) -> Result<PullReport, CliError> {
    let lock_path = project_dir.join("assets.lock");
    let lock = AssetLock::from_ron(&fs::read_to_string(&lock_path)?)?;
    Ok(cache.pull_scene(&lock, scene_id, project_dir)?)
}

/// Verify all locked assets in `project_dir` against `assets.lock`.
/// # Errors
/// Returns [`CliError`] if any asset is missing or fails SHA-256 verification.
pub fn verify_project_assets(
    project_dir: &Path,
    scene_id: Option<&str>,
) -> Result<usize, CliError> {
    let lock_path = project_dir.join("assets.lock");
    let lock = AssetLock::from_ron(&fs::read_to_string(&lock_path)?)?;
    Ok(AssetCache::verify_workdir(&lock, project_dir, scene_id)?)
}

/// Inspect the shared `AssetCache` directory for object count and deduplicated byte footprint.
#[must_use]
pub fn summarize_cache(cache: &AssetCache) -> CacheSummary {
    let mut summary = CacheSummary {
        root: cache.root().to_path_buf(),
        object_count: 0,
        total_bytes: 0,
    };
    if let Ok(entries) = fs::read_dir(cache.root()) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    summary.object_count += 1;
                    summary.total_bytes += meta.len();
                }
            }
        }
    }
    summary
}

fn validate_name(name: &str) -> Result<(), CliError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b' '))
    {
        return Err(CliError::InvalidProjectName);
    }
    Ok(())
}

fn validate_version(version: &str) -> Result<(), CliError> {
    let trimmed = version.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(CliError::InvalidVersion(version.to_owned()));
    }
    Ok(())
}

fn atomic_write(path: &Path, contents: &str) -> Result<(), CliError> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)?;
    Ok(())
}
