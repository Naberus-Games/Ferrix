//! Node-based PBR material authoring graph compiling to native WGSL.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Node identifier inside a [`MaterialGraph`].
pub type NodeId = u32;

/// Maximum number of unique texture bindings available in `@group(2)` (`bindings 1..=4`).
pub const MAX_MATERIAL_TEXTURES: usize = 4;

const SLOT_WGSL_NAMES: [&str; MAX_MATERIAL_TEXTURES] =
    ["base_map", "normal_map", "mr_map", "ao_map"];

/// Semantic PBR texture channel determining binding slot, color space, and scalar swizzle.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum TextureChannel {
    /// Base color / albedo map (`@group(2) @binding(1)` -> `base_map`, sRGB).
    #[default]
    Albedo,
    /// Tangent-space normal map (`@group(2) @binding(2)` -> `normal_map`, linear).
    Normal,
    /// Roughness map (`@group(2) @binding(3)` -> `mr_map`, linear; samples `.g`, compatible with grayscale & ORM).
    Roughness,
    /// Metallic map (`@group(2) @binding(4)` -> `ao_map`, linear; deduplicates to `mr_map` `.b` when sharing path with Roughness).
    Metallic,
}

impl TextureChannel {
    /// All supported PBR texture channels in canonical binding order.
    pub const ALL: [Self; 4] = [Self::Albedo, Self::Normal, Self::Roughness, Self::Metallic];

    /// Human-readable channel name for UI labels.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Albedo => "Albedo",
            Self::Normal => "Normal",
            Self::Roughness => "Roughness",
            Self::Metallic => "Metallic",
        }
    }

    /// Lowercase tag emitted in WGSL texture header directives.
    #[must_use]
    pub const fn wgsl_tag(self) -> &'static str {
        match self {
            Self::Albedo => "albedo",
            Self::Normal => "normal",
            Self::Roughness => "roughness",
            Self::Metallic => "metallic",
        }
    }

    /// Compact 3-letter tag for node card previews.
    #[must_use]
    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Albedo => "ALB",
            Self::Normal => "NRM",
            Self::Roughness => "RGH",
            Self::Metallic => "MTL",
        }
    }

    /// Returns `true` if textures in this channel should be uploaded as sRGB.
    #[must_use]
    pub const fn is_srgb(self) -> bool {
        matches!(self, Self::Albedo)
    }

    /// Preferred zero-based slot index (`0..4`, mapping to `@binding(1..=4)`).
    #[must_use]
    pub const fn preferred_slot(self) -> usize {
        match self {
            Self::Albedo => 0,
            Self::Normal => 1,
            Self::Roughness => 2,
            Self::Metallic => 3,
        }
    }

    /// Default WGSL texture variable name when the texture path is empty/unbound.
    #[must_use]
    pub const fn default_wgsl_name(self) -> &'static str {
        SLOT_WGSL_NAMES[self.preferred_slot()]
    }

    /// Scalar component swizzle when sampling this channel as a single `f32`.
    ///
    /// Grayscale maps store identical values in RGB, while glTF ORM/MR packed maps store
    /// roughness in `.g` and metallic in `.b`, so `.g`/`.b` work seamlessly for both.
    #[must_use]
    pub const fn scalar_swizzle(self) -> &'static str {
        match self {
            Self::Albedo | Self::Normal => "r",
            Self::Roughness => "g",
            Self::Metallic => "b",
        }
    }
}

/// Deterministic GPU texture binding resolved from a [`MaterialGraph`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureBinding {
    /// 1-based `@group(2) @binding(<binding>)` slot index (`1..=4`).
    pub binding: u32,
    /// WGSL texture identifier in `@group(2)` (`"base_map"`, `"normal_map"`, `"mr_map"`, `"ao_map"`).
    pub wgsl_name: &'static str,
    /// Primary semantic channel bound to this slot.
    pub channel: TextureChannel,
    /// Project-relative texture asset path.
    pub path: String,
    /// Whether the texture should be uploaded as sRGB (`true` for albedo, `false` for linear maps).
    pub srgb: bool,
}

/// Authorable shader graph node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MaterialNode {
    ConstantColor([f32; 3]),
    ConstantScalar(f32),
    UvCoord,
    TextureSample {
        path: String,
        #[serde(default)]
        uv: Option<NodeId>,
        #[serde(default = "default_tiling")]
        tiling: [f32; 2],
        #[serde(default)]
        channel: TextureChannel,
    },
    /// Tangent-space normal map unpacking and strength node.
    ///
    /// Samples `path` (via its linear binding) or unpacks an upstream `source` node from
    /// `[0, 1]` into tangent-space `[-1, 1]` and scales XY perturbation by `strength`.
    NormalMap {
        #[serde(default)]
        path: String,
        #[serde(default)]
        source: Option<NodeId>,
        #[serde(default)]
        uv: Option<NodeId>,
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
        a: NodeId,
        b: NodeId,
        factor: NodeId,
    },
    MultiplyScalar {
        a: NodeId,
        b: NodeId,
    },
    PbrOutput {
        base_color: NodeId,
        roughness: NodeId,
        metallic: NodeId,
        emissive: Option<NodeId>,
    },
    /// Extended PBR surface output with optional tangent-space `normal` input alongside
    /// `base_color`, `roughness`, `metallic`, and `emissive`.
    PbrSurface {
        base_color: NodeId,
        roughness: NodeId,
        metallic: NodeId,
        #[serde(default)]
        normal: Option<NodeId>,
        #[serde(default)]
        emissive: Option<NodeId>,
    },
}

const fn default_tiling() -> [f32; 2] {
    [1.0, 1.0]
}

const fn default_normal_strength() -> f32 {
    1.0
}

/// Deterministic PBR shader node graph.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MaterialGraph {
    pub name: String,
    pub nodes: BTreeMap<NodeId, MaterialNode>,
    pub output: Option<NodeId>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum MaterialError {
    #[error("material graph has no PbrOutput node")]
    MissingOutput,
    #[error("referenced node {0} does not exist")]
    MissingNode(NodeId),
    #[error("cycle detected involving node {0}")]
    Cycle(NodeId),
    #[error(
        "material graph references {found} unique textures, exceeding the {max}-slot binding limit"
    )]
    TooManyTextures { max: usize, found: usize },
}

struct BindingTable {
    bindings: Vec<TextureBinding>,
    slot_for_key: BTreeMap<(String, bool), usize>,
}

impl BindingTable {
    fn wgsl_name_for(&self, path: &str, channel: TextureChannel) -> &'static str {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return channel.default_wgsl_name();
        }
        self.slot_for_key
            .get(&(trimmed.to_owned(), channel.is_srgb()))
            .map_or_else(|| channel.default_wgsl_name(), |&idx| SLOT_WGSL_NAMES[idx])
    }
}

impl MaterialGraph {
    /// Return a deterministic deduplicated list of texture asset paths referenced by
    /// `TextureSample` and `NormalMap` nodes in this graph.
    #[must_use]
    pub fn texture_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for node in self.nodes.values() {
            let path = match node {
                MaterialNode::TextureSample { path, .. } | MaterialNode::NormalMap { path, .. } => {
                    path.trim()
                }
                _ => "",
            };
            if !path.is_empty() && !out.iter().any(|p| p == path) {
                out.push(path.to_owned());
            }
        }
        out
    }

    /// Return the primary (albedo-preferred) texture asset path referenced by a
    /// `TextureSample` node, if any.
    #[must_use]
    pub fn primary_texture_path(&self) -> Option<&str> {
        let albedo = self.nodes.values().find_map(|node| match node {
            MaterialNode::TextureSample {
                path,
                channel: TextureChannel::Albedo,
                ..
            } => {
                let trimmed = path.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            _ => None,
        });
        albedo.or_else(|| {
            self.nodes.values().find_map(|node| match node {
                MaterialNode::TextureSample { path, .. } => {
                    let trimmed = path.trim();
                    (!trimmed.is_empty()).then_some(trimmed)
                }
                _ => None,
            })
        })
    }

    /// Resolve all unique texture references in this graph to deterministic, collision-free
    /// `@group(2)` bindings (`1..=4`).
    ///
    /// Identical `(path, srgb)` pairs (such as a packed metallic-roughness texture shared by
    /// both `Roughness` and `Metallic` nodes, or repeated albedo samples with different UV
    /// tilings) deduplicate onto a single binding slot. Distinct textures competing for the
    /// same preferred channel deterministically spill onto unused slots.
    ///
    /// # Errors
    /// Returns [`MaterialError::TooManyTextures`] if more than [`MAX_MATERIAL_TEXTURES`] unique
    /// `(path, srgb)` textures are referenced.
    pub fn resolve_texture_bindings(&self) -> Result<Vec<TextureBinding>, MaterialError> {
        Ok(self.build_binding_table()?.bindings)
    }

    fn build_binding_table(&self) -> Result<BindingTable, MaterialError> {
        // Collect unique (path, srgb) keys in deterministic NodeId order.
        let mut unique: Vec<(String, bool, TextureChannel)> = Vec::new();
        for node in self.nodes.values() {
            let entry = match node {
                MaterialNode::TextureSample { path, channel, .. } => {
                    let trimmed = path.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some((trimmed.to_owned(), channel.is_srgb(), *channel))
                    }
                }
                MaterialNode::NormalMap { path, source, .. } => {
                    let has_source = source.is_some_and(|s| s != 0);
                    let trimmed = path.trim();
                    if has_source || trimmed.is_empty() {
                        None
                    } else {
                        Some((trimmed.to_owned(), false, TextureChannel::Normal))
                    }
                }
                _ => None,
            };
            if let Some((path, srgb, channel)) = entry {
                if !unique.iter().any(|(p, s, _)| p == &path && *s == srgb) {
                    unique.push((path, srgb, channel));
                }
            }
        }

        if unique.len() > MAX_MATERIAL_TEXTURES {
            return Err(MaterialError::TooManyTextures {
                max: MAX_MATERIAL_TEXTURES,
                found: unique.len(),
            });
        }

        let mut slots: [Option<TextureBinding>; MAX_MATERIAL_TEXTURES] = [None, None, None, None];
        let mut slot_for_key: BTreeMap<(String, bool), usize> = BTreeMap::new();
        let mut spillover: Vec<(String, bool, TextureChannel)> = Vec::new();

        // Pass 1: assign each unique texture to its channel's canonical preferred slot if free.
        for (path, srgb, channel) in unique {
            let pref = channel.preferred_slot();
            if slots[pref].is_none() {
                #[allow(clippy::cast_possible_truncation)]
                let binding = (pref + 1) as u32;
                slots[pref] = Some(TextureBinding {
                    binding,
                    wgsl_name: SLOT_WGSL_NAMES[pref],
                    channel,
                    path: path.clone(),
                    srgb,
                });
                slot_for_key.insert((path, srgb), pref);
            } else {
                spillover.push((path, srgb, channel));
            }
        }

        // Pass 2: assign remaining unique textures to the first free slot deterministically.
        for (path, srgb, channel) in spillover {
            let free =
                slots
                    .iter()
                    .position(Option::is_none)
                    .ok_or(MaterialError::TooManyTextures {
                        max: MAX_MATERIAL_TEXTURES,
                        found: MAX_MATERIAL_TEXTURES + 1,
                    })?;
            #[allow(clippy::cast_possible_truncation)]
            let binding = (free + 1) as u32;
            slots[free] = Some(TextureBinding {
                binding,
                wgsl_name: SLOT_WGSL_NAMES[free],
                channel,
                path: path.clone(),
                srgb,
            });
            slot_for_key.insert((path, srgb), free);
        }

        let bindings = slots.into_iter().flatten().collect();
        Ok(BindingTable {
            bindings,
            slot_for_key,
        })
    }

    /// Compile the node graph into a self-contained WGSL PBR evaluation function.
    ///
    /// # Errors
    /// Returns [`MaterialError`] if the output node is missing, a reference is dangling,
    /// a cycle exists, or more than [`MAX_MATERIAL_TEXTURES`] unique textures are bound.
    pub fn compile_wgsl(&self) -> Result<String, MaterialError> {
        let out_id = self.output.ok_or(MaterialError::MissingOutput)?;
        let (base_color, roughness, metallic, normal, emissive) = match self.nodes.get(&out_id) {
            Some(MaterialNode::PbrOutput {
                base_color,
                roughness,
                metallic,
                emissive,
            }) => (*base_color, *roughness, *metallic, None, *emissive),
            Some(MaterialNode::PbrSurface {
                base_color,
                roughness,
                metallic,
                normal,
                emissive,
            }) => (*base_color, *roughness, *metallic, *normal, *emissive),
            _ => return Err(MaterialError::MissingOutput),
        };

        let table = self.build_binding_table()?;

        let mut visiting = Vec::new();
        let bc = self.emit_vec3(base_color, &table, &mut visiting)?;
        let r = self.emit_f32(roughness, &table, &mut visiting)?;
        let m = self.emit_f32(metallic, &table, &mut visiting)?;
        let em = match emissive {
            Some(id) if id != 0 => self.emit_vec3(id, &table, &mut visiting)?,
            _ => "vec3<f32>(0.0, 0.0, 0.0)".to_owned(),
        };
        let norm = match normal {
            Some(id) if id != 0 => self.emit_normal_ts(id, &table, &mut visiting)?,
            _ => "vec3<f32>(0.0, 0.0, 1.0)".to_owned(),
        };

        let mut tex_headers = String::new();
        if let Some(primary) = self.primary_texture_path() {
            let _ = std::fmt::Write::write_fmt(
                &mut tex_headers,
                format_args!("// Texture: {primary}\n"),
            );
        }
        for b in &table.bindings {
            let space = if b.srgb { "srgb" } else { "linear" };
            let _ = std::fmt::Write::write_fmt(
                &mut tex_headers,
                format_args!(
                    "// Texture[{}@{}:{space}]: {}\n",
                    b.channel.wgsl_tag(),
                    b.binding,
                    b.path
                ),
            );
        }

        Ok(format!(
            "// Generated by Ferrix MaterialGraph: {}\n\
             {tex_headers}\
             struct MaterialSample {{\n\
             \x20   base_color: vec3<f32>,\n\
             \x20   roughness: f32,\n\
             \x20   metallic: f32,\n\
             \x20   emissive: vec3<f32>,\n\
             \x20   normal: vec3<f32>,\n\
             }}\n\n\
             fn unpack_normal_ts(encoded: vec3<f32>, strength: f32) -> vec3<f32> {{\n\
             \x20   let ts = encoded * 2.0 - vec3<f32>(1.0, 1.0, 1.0);\n\
             \x20   return normalize(vec3<f32>(ts.x * strength, ts.y * strength, max(ts.z, 0.0001)));\n\
             }}\n\n\
             fn eval_material(uv: vec2<f32>) -> MaterialSample {{\n\
             \x20   var out: MaterialSample;\n\
             \x20   out.base_color = {bc};\n\
             \x20   out.roughness = clamp({r}, 0.04, 1.0);\n\
             \x20   out.metallic = clamp({m}, 0.0, 1.0);\n\
             \x20   out.emissive = {em};\n\
             \x20   out.normal = {norm};\n\
             \x20   return out;\n\
             }}\n",
            self.name
        ))
    }

    fn emit_normal_ts(
        &self,
        id: NodeId,
        table: &BindingTable,
        visiting: &mut Vec<NodeId>,
    ) -> Result<String, MaterialError> {
        if visiting.contains(&id) {
            return Err(MaterialError::Cycle(id));
        }
        let node = self.nodes.get(&id).ok_or(MaterialError::MissingNode(id))?;
        if let MaterialNode::NormalMap {
            path,
            source,
            uv,
            tiling,
            strength,
        } = node
        {
            visiting.push(id);
            let expr =
                self.emit_normal_map_expr(path, *source, *uv, *tiling, *strength, table, visiting)?;
            visiting.pop();
            return Ok(expr);
        }
        let encoded = self.emit_vec3(id, table, visiting)?;
        Ok(format!("unpack_normal_ts({encoded}, 1.000000)"))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_normal_map_expr(
        &self,
        path: &str,
        source: Option<NodeId>,
        uv: Option<NodeId>,
        tiling: [f32; 2],
        strength: f32,
        table: &BindingTable,
        visiting: &mut Vec<NodeId>,
    ) -> Result<String, MaterialError> {
        let clamped_strength = if strength.is_finite() {
            strength.clamp(0.0, 4.0)
        } else {
            1.0
        };
        let encoded = match source {
            Some(src_id) if src_id != 0 => self.emit_vec3(src_id, table, visiting)?,
            _ => {
                let uv_expr = match uv {
                    Some(uid) if uid != 0 => self.emit_vec2(uid, table, visiting)?,
                    _ => "uv".to_owned(),
                };
                let tex_name = table.wgsl_name_for(path, TextureChannel::Normal);
                format!(
                    "textureSample({tex_name}, linear_sampler, ({uv_expr}) * vec2<f32>({:.6}, {:.6})).rgb",
                    tiling[0], tiling[1]
                )
            }
        };
        Ok(format!(
            "unpack_normal_ts({encoded}, {clamped_strength:.6})"
        ))
    }

    fn emit_vec3(
        &self,
        id: NodeId,
        table: &BindingTable,
        visiting: &mut Vec<NodeId>,
    ) -> Result<String, MaterialError> {
        if visiting.contains(&id) {
            return Err(MaterialError::Cycle(id));
        }
        let node = self.nodes.get(&id).ok_or(MaterialError::MissingNode(id))?;
        visiting.push(id);
        let expr = match node {
            MaterialNode::ConstantColor([r, g, b]) => {
                format!("vec3<f32>({r:.6}, {g:.6}, {b:.6})")
            }
            MaterialNode::ConstantScalar(v) => format!("vec3<f32>({v:.6})"),
            MaterialNode::UvCoord => "vec3<f32>(uv.x, uv.y, 0.0)".into(),
            MaterialNode::TextureSample {
                path,
                uv,
                tiling,
                channel,
            } => {
                let uv_expr = match uv {
                    Some(uid) if *uid != 0 => self.emit_vec2(*uid, table, visiting)?,
                    _ => "uv".to_owned(),
                };
                let tex_name = table.wgsl_name_for(path, *channel);
                format!(
                    "textureSample({tex_name}, linear_sampler, ({uv_expr}) * vec2<f32>({:.6}, {:.6})).rgb",
                    tiling[0], tiling[1]
                )
            }
            MaterialNode::NormalMap {
                path,
                source,
                uv,
                tiling,
                strength,
            } => {
                self.emit_normal_map_expr(path, *source, *uv, *tiling, *strength, table, visiting)?
            }
            MaterialNode::CheckerPattern {
                scale,
                color_a,
                color_b,
            } => format!(
                "select(vec3<f32>({:.6}, {:.6}, {:.6}), vec3<f32>({:.6}, {:.6}, {:.6}), ((i32(floor(uv.x * {:.6})) + i32(floor(uv.y * {:.6}))) & 1) == 0)",
                color_b[0],
                color_b[1],
                color_b[2],
                color_a[0],
                color_a[1],
                color_a[2],
                scale,
                scale
            ),
            MaterialNode::MixColor { a, b, factor } => {
                let ea = self.emit_vec3(*a, table, visiting)?;
                let eb = self.emit_vec3(*b, table, visiting)?;
                let ef = self.emit_f32(*factor, table, visiting)?;
                format!("mix({ea}, {eb}, clamp({ef}, 0.0, 1.0))")
            }
            MaterialNode::MultiplyScalar { a, b } => {
                let ea = self.emit_f32(*a, table, visiting)?;
                let eb = self.emit_f32(*b, table, visiting)?;
                format!("vec3<f32>({ea} * {eb})")
            }
            MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. } => {
                "vec3<f32>(1.0, 1.0, 1.0)".into()
            }
        };
        visiting.pop();
        Ok(expr)
    }

    fn emit_vec2(
        &self,
        id: NodeId,
        table: &BindingTable,
        visiting: &mut Vec<NodeId>,
    ) -> Result<String, MaterialError> {
        if visiting.contains(&id) {
            return Err(MaterialError::Cycle(id));
        }
        let node = self.nodes.get(&id).ok_or(MaterialError::MissingNode(id))?;
        visiting.push(id);
        let expr = match node {
            MaterialNode::ConstantScalar(v) => format!("vec2<f32>({v:.6})"),
            MaterialNode::ConstantColor([r, g, _]) => format!("vec2<f32>({r:.6}, {g:.6})"),
            MaterialNode::TextureSample {
                path,
                uv,
                tiling,
                channel,
            } => {
                let uv_expr = match uv {
                    Some(uid) if *uid != 0 => self.emit_vec2(*uid, table, visiting)?,
                    _ => "uv".to_owned(),
                };
                let tex_name = table.wgsl_name_for(path, *channel);
                format!(
                    "textureSample({tex_name}, linear_sampler, ({uv_expr}) * vec2<f32>({:.6}, {:.6})).rg",
                    tiling[0], tiling[1]
                )
            }
            MaterialNode::MultiplyScalar { a, b } => {
                let ea = self.emit_f32(*a, table, visiting)?;
                let eb = self.emit_f32(*b, table, visiting)?;
                format!("vec2<f32>({ea} * {eb})")
            }
            MaterialNode::UvCoord
            | MaterialNode::NormalMap { .. }
            | MaterialNode::CheckerPattern { .. }
            | MaterialNode::MixColor { .. }
            | MaterialNode::PbrOutput { .. }
            | MaterialNode::PbrSurface { .. } => "uv".into(),
        };
        visiting.pop();
        Ok(expr)
    }

    fn emit_f32(
        &self,
        id: NodeId,
        table: &BindingTable,
        visiting: &mut Vec<NodeId>,
    ) -> Result<String, MaterialError> {
        if visiting.contains(&id) {
            return Err(MaterialError::Cycle(id));
        }
        let node = self.nodes.get(&id).ok_or(MaterialError::MissingNode(id))?;
        visiting.push(id);
        let expr = match node {
            MaterialNode::ConstantScalar(v) => format!("{v:.6}"),
            MaterialNode::ConstantColor([r, _, _]) => format!("{r:.6}"),
            MaterialNode::UvCoord => "uv.x".into(),
            MaterialNode::TextureSample {
                path,
                uv,
                tiling,
                channel,
            } => {
                let uv_expr = match uv {
                    Some(uid) if *uid != 0 => self.emit_vec2(*uid, table, visiting)?,
                    _ => "uv".to_owned(),
                };
                let tex_name = table.wgsl_name_for(path, *channel);
                let swizzle = channel.scalar_swizzle();
                format!(
                    "textureSample({tex_name}, linear_sampler, ({uv_expr}) * vec2<f32>({:.6}, {:.6})).{swizzle}",
                    tiling[0], tiling[1]
                )
            }
            MaterialNode::NormalMap {
                path,
                source,
                uv,
                tiling,
                strength,
            } => {
                let n = self.emit_normal_map_expr(
                    path, *source, *uv, *tiling, *strength, table, visiting,
                )?;
                format!("({n}).z")
            }
            MaterialNode::MultiplyScalar { a, b } => {
                let ea = self.emit_f32(*a, table, visiting)?;
                let eb = self.emit_f32(*b, table, visiting)?;
                format!("({ea} * {eb})")
            }
            MaterialNode::CheckerPattern { scale, .. } => format!(
                "select(0.0, 1.0, ((i32(floor(uv.x * {scale:.6})) + i32(floor(uv.y * {scale:.6}))) & 1) == 0)"
            ),
            MaterialNode::MixColor { factor, .. } => self.emit_f32(*factor, table, visiting)?,
            MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. } => "0.5".into(),
        };
        visiting.pop();
        Ok(expr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_graph_compiles_valid_wgsl_and_detects_cycles() {
        let mut graph = MaterialGraph {
            name: "ConcreteTile".into(),
            nodes: BTreeMap::new(),
            output: Some(4),
        };
        graph.nodes.insert(
            1,
            MaterialNode::CheckerPattern {
                scale: 8.0,
                color_a: [0.8, 0.8, 0.82],
                color_b: [0.2, 0.22, 0.25],
            },
        );
        graph.nodes.insert(2, MaterialNode::ConstantScalar(0.45));
        graph.nodes.insert(3, MaterialNode::ConstantScalar(0.05));
        graph.nodes.insert(
            4,
            MaterialNode::PbrOutput {
                base_color: 1,
                roughness: 2,
                metallic: 3,
                emissive: None,
            },
        );
        let wgsl = graph.compile_wgsl().unwrap();
        assert!(wgsl.contains("fn eval_material(uv: vec2<f32>) -> MaterialSample"));
        assert!(wgsl.contains("out.roughness = clamp(0.450000, 0.04, 1.0);"));
        assert!(wgsl.contains("out.normal = vec3<f32>(0.0, 0.0, 1.0);"));

        // Cycle check.
        graph.nodes.insert(
            1,
            MaterialNode::MixColor {
                a: 1,
                b: 2,
                factor: 3,
            },
        );
        assert!(matches!(graph.compile_wgsl(), Err(MaterialError::Cycle(1))));
    }

    #[test]
    fn texture_sample_node_compiles_valid_wgsl_and_reports_paths() {
        let mut graph = MaterialGraph {
            name: "BrickWall".into(),
            nodes: BTreeMap::new(),
            output: Some(5),
        };
        graph.nodes.insert(1, MaterialNode::UvCoord);
        graph.nodes.insert(
            2,
            MaterialNode::TextureSample {
                path: "assets/textures/brick.png".into(),
                uv: Some(1),
                tiling: [2.0, 2.0],
                channel: TextureChannel::Albedo,
            },
        );
        graph.nodes.insert(3, MaterialNode::ConstantScalar(0.6));
        graph.nodes.insert(4, MaterialNode::ConstantScalar(0.0));
        graph.nodes.insert(
            5,
            MaterialNode::PbrOutput {
                base_color: 2,
                roughness: 3,
                metallic: 4,
                emissive: None,
            },
        );
        let wgsl = graph.compile_wgsl().unwrap();
        assert!(wgsl.contains("textureSample(base_map, linear_sampler"));
        assert!(wgsl.contains("vec2<f32>(2.000000, 2.000000)"));
        assert_eq!(graph.texture_paths(), vec!["assets/textures/brick.png"]);
        assert_eq!(
            graph.primary_texture_path(),
            Some("assets/textures/brick.png")
        );
        assert!(wgsl.contains("// Texture: assets/textures/brick.png"));
        assert!(wgsl.contains("// Texture[albedo@1:srgb]: assets/textures/brick.png"));
    }

    #[test]
    fn multi_texture_pbr_channels_compile_with_deterministic_bindings_and_normal_unpack() {
        let mut graph = MaterialGraph {
            name: "RustyMetal".into(),
            nodes: BTreeMap::new(),
            output: Some(10),
        };
        graph.nodes.insert(1, MaterialNode::UvCoord);
        graph.nodes.insert(
            2,
            MaterialNode::TextureSample {
                path: "assets/textures/rust_albedo.png".into(),
                uv: Some(1),
                tiling: [2.0, 2.0],
                channel: TextureChannel::Albedo,
            },
        );
        graph.nodes.insert(
            3,
            MaterialNode::NormalMap {
                path: "assets/textures/rust_normal.png".into(),
                source: None,
                uv: Some(1),
                tiling: [2.0, 2.0],
                strength: 1.35,
            },
        );
        graph.nodes.insert(
            4,
            MaterialNode::TextureSample {
                path: "assets/textures/rust_rough.png".into(),
                uv: Some(1),
                tiling: [2.0, 2.0],
                channel: TextureChannel::Roughness,
            },
        );
        graph.nodes.insert(
            5,
            MaterialNode::TextureSample {
                path: "assets/textures/rust_metal.png".into(),
                uv: Some(1),
                tiling: [2.0, 2.0],
                channel: TextureChannel::Metallic,
            },
        );
        graph.nodes.insert(
            10,
            MaterialNode::PbrSurface {
                base_color: 2,
                roughness: 4,
                metallic: 5,
                normal: Some(3),
                emissive: None,
            },
        );

        let bindings = graph.resolve_texture_bindings().unwrap();
        assert_eq!(bindings.len(), 4);
        assert_eq!(bindings[0].binding, 1);
        assert_eq!(bindings[0].wgsl_name, "base_map");
        assert!(bindings[0].srgb);
        assert_eq!(bindings[1].binding, 2);
        assert_eq!(bindings[1].wgsl_name, "normal_map");
        assert!(!bindings[1].srgb);
        assert_eq!(bindings[2].binding, 3);
        assert_eq!(bindings[2].wgsl_name, "mr_map");
        assert_eq!(bindings[3].binding, 4);
        assert_eq!(bindings[3].wgsl_name, "ao_map");

        let wgsl = graph.compile_wgsl().unwrap();
        assert!(wgsl.contains("// Texture[albedo@1:srgb]: assets/textures/rust_albedo.png"));
        assert!(wgsl.contains("// Texture[normal@2:linear]: assets/textures/rust_normal.png"));
        assert!(wgsl.contains("// Texture[roughness@3:linear]: assets/textures/rust_rough.png"));
        assert!(wgsl.contains("// Texture[metallic@4:linear]: assets/textures/rust_metal.png"));
        assert!(wgsl.contains("textureSample(base_map, linear_sampler"));
        assert!(wgsl.contains("unpack_normal_ts(textureSample(normal_map, linear_sampler"));
        assert!(wgsl.contains("1.350000"));
        assert!(wgsl.contains(
            "textureSample(mr_map, linear_sampler, (uv) * vec2<f32>(2.000000, 2.000000)).g"
        ));
        assert!(wgsl.contains(
            "textureSample(ao_map, linear_sampler, (uv) * vec2<f32>(2.000000, 2.000000)).b"
        ));
    }

    #[test]
    fn shared_orm_texture_deduplicates_bindings() {
        // Packed ORM shared between Roughness and Metallic deduplicates onto binding 3 (mr_map).
        let mut orm_graph = MaterialGraph {
            name: "PackedOrm".into(),
            nodes: BTreeMap::new(),
            output: Some(6),
        };
        orm_graph.nodes.insert(
            1,
            MaterialNode::TextureSample {
                path: "assets/tex/albedo.png".into(),
                uv: None,
                tiling: [1.0, 1.0],
                channel: TextureChannel::Albedo,
            },
        );
        orm_graph.nodes.insert(
            2,
            MaterialNode::TextureSample {
                path: "assets/tex/orm.png".into(),
                uv: None,
                tiling: [1.0, 1.0],
                channel: TextureChannel::Roughness,
            },
        );
        orm_graph.nodes.insert(
            3,
            MaterialNode::TextureSample {
                path: "assets/tex/orm.png".into(),
                uv: None,
                tiling: [1.0, 1.0],
                channel: TextureChannel::Metallic,
            },
        );
        orm_graph.nodes.insert(
            4,
            MaterialNode::TextureSample {
                path: "assets/tex/albedo.png".into(),
                uv: None,
                tiling: [4.0, 4.0],
                channel: TextureChannel::Albedo,
            },
        );
        orm_graph.nodes.insert(5, MaterialNode::ConstantScalar(0.5));
        orm_graph.nodes.insert(
            7,
            MaterialNode::MixColor {
                a: 1,
                b: 4,
                factor: 5,
            },
        );
        orm_graph.nodes.insert(
            6,
            MaterialNode::PbrOutput {
                base_color: 7,
                roughness: 2,
                metallic: 3,
                emissive: None,
            },
        );

        let bindings = orm_graph.resolve_texture_bindings().unwrap();
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[0].binding, 1);
        assert_eq!(bindings[0].path, "assets/tex/albedo.png");
        assert_eq!(bindings[1].binding, 3);
        assert_eq!(bindings[1].path, "assets/tex/orm.png");

        let wgsl = orm_graph.compile_wgsl().unwrap();
        assert!(wgsl.contains(
            "textureSample(mr_map, linear_sampler, (uv) * vec2<f32>(1.000000, 1.000000)).g"
        ));
        assert!(wgsl.contains(
            "textureSample(mr_map, linear_sampler, (uv) * vec2<f32>(1.000000, 1.000000)).b"
        ));
        assert!(!wgsl.contains("ao_map"));
    }

    #[test]
    fn distinct_albedo_textures_spill_deterministically_without_collisions() {
        let mut blend = MaterialGraph {
            name: "TwoAlbedos".into(),
            nodes: BTreeMap::new(),
            output: Some(6),
        };
        blend.nodes.insert(
            1,
            MaterialNode::TextureSample {
                path: "assets/tex/rock.png".into(),
                uv: None,
                tiling: [1.0, 1.0],
                channel: TextureChannel::Albedo,
            },
        );
        blend.nodes.insert(
            2,
            MaterialNode::TextureSample {
                path: "assets/tex/moss.png".into(),
                uv: None,
                tiling: [2.0, 2.0],
                channel: TextureChannel::Albedo,
            },
        );
        blend.nodes.insert(3, MaterialNode::ConstantScalar(0.3));
        blend.nodes.insert(
            4,
            MaterialNode::MixColor {
                a: 1,
                b: 2,
                factor: 3,
            },
        );
        blend.nodes.insert(5, MaterialNode::ConstantScalar(0.5));
        blend.nodes.insert(
            6,
            MaterialNode::PbrOutput {
                base_color: 4,
                roughness: 5,
                metallic: 3,
                emissive: None,
            },
        );
        let b2 = blend.resolve_texture_bindings().unwrap();
        assert_eq!(b2.len(), 2);
        assert_eq!(b2[0].binding, 1);
        assert_eq!(b2[0].path, "assets/tex/rock.png");
        assert_eq!(b2[1].binding, 2);
        assert_eq!(b2[1].path, "assets/tex/moss.png");
        assert!(b2[1].srgb);
        let wgsl2 = blend.compile_wgsl().unwrap();
        assert!(wgsl2.contains("textureSample(base_map, linear_sampler"));
        assert!(wgsl2.contains("textureSample(normal_map, linear_sampler"));
    }

    #[test]
    fn exceeding_max_texture_slots_returns_error() {
        let mut graph = MaterialGraph {
            name: "TooMany".into(),
            nodes: BTreeMap::new(),
            output: Some(10),
        };
        for i in 1..=5_u32 {
            graph.nodes.insert(
                i,
                MaterialNode::TextureSample {
                    path: format!("assets/tex/t{i}.png"),
                    uv: None,
                    tiling: [1.0, 1.0],
                    channel: TextureChannel::Albedo,
                },
            );
        }
        graph.nodes.insert(6, MaterialNode::ConstantScalar(0.5));
        graph.nodes.insert(
            10,
            MaterialNode::PbrOutput {
                base_color: 1,
                roughness: 6,
                metallic: 6,
                emissive: None,
            },
        );
        assert_eq!(
            graph.compile_wgsl(),
            Err(MaterialError::TooManyTextures { max: 4, found: 5 })
        );
    }

    #[test]
    fn normal_map_upstream_source_and_cycle_detection() {
        let mut graph = MaterialGraph {
            name: "ChainedNormal".into(),
            nodes: BTreeMap::new(),
            output: Some(6),
        };
        graph
            .nodes
            .insert(1, MaterialNode::ConstantColor([0.6, 0.6, 0.6]));
        graph.nodes.insert(2, MaterialNode::ConstantScalar(0.5));
        graph.nodes.insert(3, MaterialNode::ConstantScalar(0.0));
        graph.nodes.insert(
            4,
            MaterialNode::TextureSample {
                path: "assets/tex/detail_nrm.png".into(),
                uv: None,
                tiling: [3.0, 3.0],
                channel: TextureChannel::Normal,
            },
        );
        graph.nodes.insert(
            5,
            MaterialNode::NormalMap {
                path: String::new(),
                source: Some(4),
                uv: None,
                tiling: [1.0, 1.0],
                strength: 0.8,
            },
        );
        graph.nodes.insert(
            6,
            MaterialNode::PbrSurface {
                base_color: 1,
                roughness: 2,
                metallic: 3,
                normal: Some(5),
                emissive: None,
            },
        );
        let wgsl = graph.compile_wgsl().unwrap();
        assert!(wgsl.contains("unpack_normal_ts(textureSample(normal_map, linear_sampler, (uv) * vec2<f32>(3.000000, 3.000000)).rgb, 0.800000)"));

        // Cycle in normal map source is rejected.
        graph.nodes.insert(
            5,
            MaterialNode::NormalMap {
                path: String::new(),
                source: Some(5),
                uv: None,
                tiling: [1.0, 1.0],
                strength: 1.0,
            },
        );
        assert_eq!(graph.compile_wgsl(), Err(MaterialError::Cycle(5)));
    }
}
