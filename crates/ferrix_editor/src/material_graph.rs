//! Headless-testable Visual Node-Graph Material Editor state backed by
//! `ferrix_bmesh::material` PBR shader graphs and live WGSL compilation.

use ferrix_bmesh::material::{MaterialGraph, MaterialNode, NodeId, TextureChannel};
use glam::Vec2;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::{Path, PathBuf},
};

/// Sentinel ID representing an unconnected required input socket.
pub const UNCONNECTED: NodeId = 0;

/// Standard node card width in graph units.
pub const NODE_WIDTH: f32 = 204.0;
/// Node header bar height in graph units.
pub const NODE_HEADER_H: f32 = 28.0;
/// Height of each socket row in graph units.
pub const SOCKET_ROW_H: f32 = 24.0;
/// Bottom padding inside a node card in graph units.
pub const NODE_PAD_BOTTOM: f32 = 10.0;
/// Hit radius around socket circles in graph units.
pub const SOCKET_HIT_RADIUS: f32 = 11.0;
/// Default grid snap step in graph units.
pub const GRID_STEP: f32 = 16.0;

/// Data type carried by a material graph socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketType {
    Color,
    Scalar,
    Uv,
    Normal,
}

impl SocketType {
    /// Human-readable socket type label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Color => "RGB",
            Self::Scalar => "f32",
            Self::Uv => "UV",
            Self::Normal => "Normal",
        }
    }

    /// Accent color (24-bit RGB) for rendering this socket and its wires.
    #[must_use]
    pub const fn color_rgb(self) -> u32 {
        match self {
            Self::Color => 0xf5_9e_0b,
            Self::Scalar => 0x38_bd_f8,
            Self::Uv => 0xa7_8b_fa,
            Self::Normal => 0x81_8c_f8,
        }
    }

    /// Returns true if an output of type `self` may connect to an input of type `target`.
    #[must_use]
    pub const fn is_compatible_with(self, target: Self) -> bool {
        match (self, target) {
            (Self::Color | Self::Normal, Self::Color | Self::Normal)
            | (Self::Scalar, Self::Scalar | Self::Color)
            | (Self::Uv, Self::Uv | Self::Color | Self::Scalar) => true,
            (Self::Color | Self::Normal, Self::Scalar | Self::Uv)
            | (Self::Scalar, Self::Uv | Self::Normal)
            | (Self::Uv, Self::Normal) => false,
        }
    }
}

/// Identifies a specific input socket on a `MaterialNode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputSlot {
    BaseColor,
    Roughness,
    Metallic,
    Normal,
    Emissive,
    ColorA,
    ColorB,
    Factor,
    ScalarA,
    ScalarB,
    Uv,
    NormalSource,
}

impl InputSlot {
    /// Display label for this input socket.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BaseColor => "Base Color",
            Self::Roughness => "Roughness",
            Self::Metallic => "Metallic",
            Self::Normal => "Normal",
            Self::Emissive => "Emissive",
            Self::ColorA => "Color A",
            Self::ColorB => "Color B",
            Self::Factor => "Factor",
            Self::ScalarA => "Value A",
            Self::ScalarB => "Value B",
            Self::Uv => "UV",
            Self::NormalSource => "Map RGB",
        }
    }

    /// Expected data type for this input socket.
    #[must_use]
    pub const fn socket_type(self) -> SocketType {
        match self {
            Self::BaseColor | Self::Emissive | Self::ColorA | Self::ColorB => SocketType::Color,
            Self::Roughness | Self::Metallic | Self::Factor | Self::ScalarA | Self::ScalarB => {
                SocketType::Scalar
            }
            Self::Uv => SocketType::Uv,
            Self::Normal | Self::NormalSource => SocketType::Normal,
        }
    }
}

/// Palette category of material node that can be spawned into the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    ConstantColor,
    ConstantScalar,
    UvCoord,
    TextureSample,
    NormalMap,
    CheckerPattern,
    MixColor,
    MultiplyScalar,
    PbrOutput,
}

impl NodeKind {
    /// All spawnable node kinds in palette order.
    pub const ALL: [Self; 9] = [
        Self::ConstantColor,
        Self::ConstantScalar,
        Self::UvCoord,
        Self::TextureSample,
        Self::NormalMap,
        Self::CheckerPattern,
        Self::MixColor,
        Self::MultiplyScalar,
        Self::PbrOutput,
    ];

    /// Display title for this node kind.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ConstantColor => "Constant Color",
            Self::ConstantScalar => "Constant Scalar",
            Self::UvCoord => "UV Coord",
            Self::TextureSample => "Texture Sample",
            Self::NormalMap => "Normal Map",
            Self::CheckerPattern => "Checker Pattern",
            Self::MixColor => "Mix Color",
            Self::MultiplyScalar => "Multiply Scalar",
            Self::PbrOutput => "PBR Output",
        }
    }

    /// Short palette button label.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::ConstantColor => "+ Color",
            Self::ConstantScalar => "+ Scalar",
            Self::UvCoord => "+ UV",
            Self::TextureSample => "+ Texture",
            Self::NormalMap => "+ Normal",
            Self::CheckerPattern => "+ Checker",
            Self::MixColor => "+ Mix",
            Self::MultiplyScalar => "+ Mul",
            Self::PbrOutput => "+ Output",
        }
    }

    /// Header tint color (24-bit RGB) for this node kind.
    #[must_use]
    pub const fn header_rgb(self) -> u32 {
        match self {
            Self::ConstantColor => 0x7c_4a_15,
            Self::ConstantScalar => 0x1e_4e_68,
            Self::UvCoord => 0x4c_33_7c,
            Self::TextureSample => 0x1d_5c_5c,
            Self::NormalMap => 0x37_30_a3,
            Self::CheckerPattern => 0x26_5c_4b,
            Self::MixColor => 0x6b_38_5b,
            Self::MultiplyScalar => 0x2b_4c_7e,
            Self::PbrOutput => 0x7f_26_26,
        }
    }

    /// Classify an existing [`MaterialNode`].
    #[must_use]
    pub const fn of(node: &MaterialNode) -> Self {
        match node {
            MaterialNode::ConstantColor(_) => Self::ConstantColor,
            MaterialNode::ConstantScalar(_) => Self::ConstantScalar,
            MaterialNode::UvCoord => Self::UvCoord,
            MaterialNode::TextureSample { .. } => Self::TextureSample,
            MaterialNode::NormalMap { .. } => Self::NormalMap,
            MaterialNode::CheckerPattern { .. } => Self::CheckerPattern,
            MaterialNode::MixColor { .. } => Self::MixColor,
            MaterialNode::MultiplyScalar { .. } => Self::MultiplyScalar,
            MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. } => Self::PbrOutput,
        }
    }
}

/// Description of an input socket on a node card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSocketDesc {
    pub slot: InputSlot,
    pub socket_type: SocketType,
    pub connected: Option<NodeId>,
}

/// Description of the output socket on a node card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSocketDesc {
    pub label: &'static str,
    pub socket_type: SocketType,
}

/// A resolved connection wire between two nodes in graph space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WireEdge {
    pub from: NodeId,
    pub to: NodeId,
    pub slot: InputSlot,
    pub start: Vec2,
    pub end: Vec2,
    pub socket_type: SocketType,
}

/// Result of hit-testing a point in graph coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphHit {
    OutputSocket(NodeId),
    InputSocket(NodeId, InputSlot),
    NodeBody(NodeId),
}

/// Validation failure when attempting to wire two sockets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkError {
    MissingNode(NodeId),
    SelfLink(NodeId),
    SourceHasNoOutput(NodeId),
    InvalidSlot(NodeId, InputSlot),
    TypeMismatch {
        from_type: SocketType,
        to_type: SocketType,
    },
    CycleDetected {
        from: NodeId,
        to: NodeId,
    },
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingNode(id) => write!(f, "node #{id} does not exist"),
            Self::SelfLink(id) => write!(f, "cannot connect node #{id} to itself"),
            Self::SourceHasNoOutput(id) => write!(f, "node #{id} has no output socket"),
            Self::InvalidSlot(id, slot) => {
                write!(f, "node #{id} has no '{}' input", slot.label())
            }
            Self::TypeMismatch { from_type, to_type } => write!(
                f,
                "incompatible socket types: {} cannot connect to {}",
                from_type.label(),
                to_type.label()
            ),
            Self::CycleDetected { from, to } => {
                write!(f, "connecting #{from} -> #{to} would create a cycle")
            }
        }
    }
}

impl std::error::Error for LinkError {}

#[derive(Clone, Debug, PartialEq)]
struct GraphSnapshot {
    graph: MaterialGraph,
    positions: BTreeMap<NodeId, Vec2>,
    selected: Option<NodeId>,
}

#[derive(Clone, Debug)]
struct NodeDrag {
    node_id: NodeId,
    start_mouse: Vec2,
    start_pos: Vec2,
    before: GraphSnapshot,
}

#[derive(Clone, Debug)]
struct WireDrag {
    from_node: NodeId,
    socket_type: SocketType,
    cursor_graph: Vec2,
}

/// Interactive headless state for the Visual Node-Graph Material Editor.
pub struct MaterialGraphEditor {
    pub graph: MaterialGraph,
    pub positions: BTreeMap<NodeId, Vec2>,
    pub pan: Vec2,
    pub zoom: f32,
    pub snap_grid: bool,
    pub grid_step: f32,
    pub selected: Option<NodeId>,
    pub active_file: String,
    pub available_materials: Vec<String>,
    pub compiled_wgsl: String,
    pub compile_error: Option<String>,
    pub notice: String,
    pub dirty: bool,
    pub draft_name: Option<String>,
    drag: Option<NodeDrag>,
    wire_drag: Option<WireDrag>,
    undo_stack: Vec<GraphSnapshot>,
    redo_stack: Vec<GraphSnapshot>,
}

impl Default for MaterialGraphEditor {
    fn default() -> Self {
        let (graph, positions) = default_pbr_graph();
        let mut editor = Self {
            active_file: sanitize_material_name(&graph.name),
            graph,
            positions,
            pan: Vec2::new(40.0, 40.0),
            zoom: 1.0,
            snap_grid: true,
            grid_step: GRID_STEP,
            selected: Some(6),
            available_materials: Vec::new(),
            compiled_wgsl: String::new(),
            compile_error: None,
            notice: "Material graph ready".into(),
            dirty: false,
            draft_name: None,
            drag: None,
            wire_drag: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        };
        let _ = editor.compile();
        editor
    }
}

impl MaterialGraphEditor {
    /// Load the first `.mat.ron` under `<project_root>/assets/materials/` if present,
    /// otherwise initialize with the starter PBR material graph.
    #[must_use]
    pub fn load_startup(project_root: &Path) -> Self {
        let mut editor = Self::default();
        editor.refresh_material_list(project_root);
        if let Some(first) = editor.available_materials.first().cloned() {
            let _ = editor.load_material(project_root, &first);
        }
        editor
    }

    /// Scan `<project_root>/assets/materials/` for `*.mat.ron` files.
    pub fn refresh_material_list(&mut self, project_root: &Path) {
        let dir = materials_dir(project_root);
        let mut names = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(file_name) = path.file_name().and_then(|s| s.to_str())
                    && let Some(stem) = file_name.strip_suffix(".mat.ron")
                {
                    names.push(stem.to_owned());
                }
            }
        }
        names.sort();
        self.available_materials = names;
    }

    /// Load a named material from `<project_root>/assets/materials/<name>.mat.ron`.
    ///
    /// # Errors
    /// Returns an error string if reading or parsing the `.mat.ron` file fails.
    pub fn load_material(&mut self, project_root: &Path, name: &str) -> Result<(), String> {
        let stem = sanitize_material_name(name);
        let ron_path = materials_dir(project_root).join(format!("{stem}.mat.ron"));
        let raw = fs::read_to_string(&ron_path)
            .map_err(|e| format!("Failed to read {}: {e}", ron_path.display()))?;
        let graph = Self::from_ron_string(&raw)?;
        self.drag = None;
        self.wire_drag = None;
        self.draft_name = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.positions = auto_layout_graph(&graph);
        self.selected = graph.output.or_else(|| graph.nodes.keys().next().copied());
        self.graph = graph;
        self.active_file = stem;
        self.dirty = false;
        self.reset_view();
        let _ = self.compile();
        self.notice = format!("Loaded assets/materials/{}.mat.ron", self.active_file);
        Ok(())
    }

    /// Create a fresh default PBR material with the given name.
    pub fn new_material(&mut self, name: &str) {
        let stem = sanitize_material_name(name);
        let (mut graph, positions) = default_pbr_graph();
        graph.name.clone_from(&stem);
        self.drag = None;
        self.wire_drag = None;
        self.draft_name = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.graph = graph;
        self.positions = positions;
        self.active_file = stem;
        self.selected = self.graph.output;
        self.dirty = true;
        self.reset_view();
        let _ = self.compile();
        self.notice = format!("Created material '{}'", self.active_file);
    }

    /// Serialize the current [`MaterialGraph`] to pretty RON matching `ferrix_mcp`.
    ///
    /// # Errors
    /// Returns an error string if RON serialization fails.
    pub fn to_ron_string(&self) -> Result<String, String> {
        let pretty = ron::ser::PrettyConfig::new()
            .new_line("\n")
            .compact_arrays(false);
        let mut ron_str =
            ron::ser::to_string_pretty(&self.graph, pretty).map_err(|e| e.to_string())?;
        ron_str.push('\n');
        Ok(ron_str)
    }

    /// Parse a [`MaterialGraph`] from a RON string.
    ///
    /// # Errors
    /// Returns an error string if RON deserialization fails.
    pub fn from_ron_string(src: &str) -> Result<MaterialGraph, String> {
        ron::from_str(src).map_err(|e| e.to_string())
    }

    /// Compile the graph to WGSL via `ferrix_bmesh::material::MaterialGraph::compile_wgsl`,
    /// updating `compiled_wgsl`, `compile_error`, and `notice`.
    ///
    /// # Errors
    /// Returns the human-readable compilation diagnostic on failure.
    pub fn compile(&mut self) -> Result<String, String> {
        match self.graph.compile_wgsl() {
            Ok(wgsl) => {
                self.compiled_wgsl.clone_from(&wgsl);
                self.compile_error = None;
                self.notice = format!(
                    "WGSL OK ({} nodes, {} lines)",
                    self.graph.nodes.len(),
                    wgsl.lines().count()
                );
                Ok(wgsl)
            }
            Err(err) => {
                let msg = err.to_string();
                self.compile_error = Some(msg.clone());
                self.notice = format!("Compile error: {msg}");
                Err(msg)
            }
        }
    }

    /// Compile and save `<project_root>/assets/materials/<name>.mat.ron` and `.wgsl`.
    ///
    /// # Errors
    /// Returns an error string if compilation, serialization, or file I/O fails.
    pub fn save(&mut self, project_root: &Path) -> Result<PathBuf, String> {
        let wgsl = self.compile()?;
        let stem = sanitize_material_name(&self.active_file);
        self.active_file.clone_from(&stem);
        self.graph.name.clone_from(&stem);

        let dir = materials_dir(project_root);
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        let ron_path = dir.join(format!("{stem}.mat.ron"));
        let wgsl_path = dir.join(format!("{stem}.wgsl"));

        let ron_str = self.to_ron_string()?;
        fs::write(&ron_path, ron_str)
            .map_err(|e| format!("Failed to write {}: {e}", ron_path.display()))?;
        fs::write(&wgsl_path, wgsl)
            .map_err(|e| format!("Failed to write {}: {e}", wgsl_path.display()))?;

        self.dirty = false;
        self.refresh_material_list(project_root);
        self.notice = format!("Saved assets/materials/{stem}.mat.ron + .wgsl");
        Ok(ron_path)
    }

    /// Pan the graph canvas by screen-space delta pixels.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan.x = (self.pan.x + dx).clamp(-2400.0, 2400.0);
        self.pan.y = (self.pan.y + dy).clamp(-2400.0, 2400.0);
    }

    /// Zoom the graph canvas around the origin.
    pub fn zoom_by(&mut self, delta_y: f32) {
        self.zoom = (self.zoom * (delta_y * 0.004).exp()).clamp(0.4, 2.25);
    }

    /// Reset pan and zoom to default framing.
    pub fn reset_view(&mut self) {
        self.pan = Vec2::new(40.0, 40.0);
        self.zoom = 1.0;
    }

    /// Convert a point from graph space to canvas-local pixel coordinates.
    #[must_use]
    pub fn graph_to_screen(&self, graph_pt: Vec2) -> Vec2 {
        graph_pt * self.zoom + self.pan
    }

    /// Convert a canvas-local pixel point to graph space.
    #[must_use]
    pub fn screen_to_graph(&self, screen_pt: Vec2) -> Vec2 {
        (screen_pt - self.pan) / self.zoom.max(0.1)
    }

    /// Returns true while dragging a node or drawing a pending wire.
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some() || self.wire_drag.is_some()
    }

    /// Cancel any active node or wire drag, restoring prior state.
    pub fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            self.restore_snapshot(drag.before);
            self.notice = "Cancelled node move".into();
        }
        if self.wire_drag.take().is_some() {
            self.notice = "Cancelled wire".into();
        }
    }

    /// Concise status bar summary for the editor chrome.
    #[must_use]
    pub fn status_text(&self) -> String {
        let dirty_mark = if self.dirty { "*" } else { "" };
        if let Some(err) = &self.compile_error {
            format!(
                "{}{dirty_mark}.mat.ron  |  WGSL Error: {err}",
                self.active_file
            )
        } else {
            format!(
                "{}{dirty_mark}.mat.ron  |  {} nodes  |  {}",
                self.active_file,
                self.graph.nodes.len(),
                self.notice
            )
        }
    }

    /// Returns the active pending wire endpoints in graph space, if dragging a wire.
    #[must_use]
    pub fn pending_wire(&self) -> Option<(Vec2, Vec2, SocketType)> {
        let drag = self.wire_drag.as_ref()?;
        let start = self.output_socket_pos(drag.from_node)?;
        Some((start, drag.cursor_graph, drag.socket_type))
    }

    /// Position of a node card's top-left corner in graph space.
    #[must_use]
    pub fn node_pos(&self, id: NodeId) -> Vec2 {
        self.positions.get(&id).copied().unwrap_or(Vec2::ZERO)
    }

    /// Compute the bounding size of a node card in graph units.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn node_size(node: &MaterialNode) -> Vec2 {
        let rows = input_slots_of(node)
            .len()
            .max(usize::from(output_socket_of(node).is_some()));
        let rows = rows.max(1) as f32;
        Vec2::new(
            NODE_WIDTH,
            NODE_HEADER_H + rows * SOCKET_ROW_H + NODE_PAD_BOTTOM,
        )
    }

    /// List the input sockets of `id` with their current connection state.
    #[must_use]
    pub fn input_sockets(&self, id: NodeId) -> Vec<InputSocketDesc> {
        let Some(node) = self.graph.nodes.get(&id) else {
            return Vec::new();
        };
        input_slots_of(node)
            .into_iter()
            .map(|(slot, target)| {
                let connected = target.filter(|src| self.graph.nodes.contains_key(src));
                InputSocketDesc {
                    slot,
                    socket_type: slot.socket_type(),
                    connected,
                }
            })
            .collect()
    }

    /// Describe the output socket of `id`, if it has one.
    #[must_use]
    pub fn output_socket(&self, id: NodeId) -> Option<OutputSocketDesc> {
        self.graph.nodes.get(&id).and_then(output_socket_of)
    }

    /// Center position of an input socket in graph space.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn input_socket_pos(&self, id: NodeId, slot: InputSlot) -> Option<Vec2> {
        let pos = self.positions.get(&id).copied()?;
        let sockets = self.input_sockets(id);
        let idx = sockets.iter().position(|s| s.slot == slot)?;
        Some(Vec2::new(
            pos.x,
            pos.y + NODE_HEADER_H + (idx as f32 + 0.5) * SOCKET_ROW_H,
        ))
    }

    /// Center position of a node's output socket in graph space.
    #[must_use]
    pub fn output_socket_pos(&self, id: NodeId) -> Option<Vec2> {
        let pos = self.positions.get(&id).copied()?;
        let _ = self.output_socket(id)?;
        Some(Vec2::new(
            pos.x + NODE_WIDTH,
            pos.y + NODE_HEADER_H + 0.5 * SOCKET_ROW_H,
        ))
    }

    /// Collect all resolved connection wires currently present in the graph.
    #[must_use]
    pub fn wires(&self) -> Vec<WireEdge> {
        let mut edges = Vec::new();
        for &to_id in self.graph.nodes.keys() {
            for sock in self.input_sockets(to_id) {
                if let Some(from_id) = sock.connected
                    && let (Some(start), Some(end)) = (
                        self.output_socket_pos(from_id),
                        self.input_socket_pos(to_id, sock.slot),
                    )
                {
                    let socket_type = self
                        .output_socket(from_id)
                        .map_or(sock.socket_type, |o| o.socket_type);
                    edges.push(WireEdge {
                        from: from_id,
                        to: to_id,
                        slot: sock.slot,
                        start,
                        end,
                        socket_type,
                    });
                }
            }
        }
        edges
    }

    /// Hit-test a graph-space point against sockets first, then node cards.
    #[must_use]
    pub fn hit_test(&self, graph_pt: Vec2) -> Option<GraphHit> {
        // Test sockets first in reverse ID order (top-most drawn nodes first).
        for &id in self.graph.nodes.keys().rev() {
            if let Some(out_pos) = self.output_socket_pos(id)
                && out_pos.distance(graph_pt) <= SOCKET_HIT_RADIUS
            {
                return Some(GraphHit::OutputSocket(id));
            }
            for sock in self.input_sockets(id) {
                if let Some(in_pos) = self.input_socket_pos(id, sock.slot)
                    && in_pos.distance(graph_pt) <= SOCKET_HIT_RADIUS
                {
                    return Some(GraphHit::InputSocket(id, sock.slot));
                }
            }
        }
        // Then test node card rectangles.
        for (&id, node) in self.graph.nodes.iter().rev() {
            let pos = self.node_pos(id);
            let size = Self::node_size(node);
            if graph_pt.x >= pos.x
                && graph_pt.x <= pos.x + size.x
                && graph_pt.y >= pos.y
                && graph_pt.y <= pos.y + size.y
            {
                return Some(GraphHit::NodeBody(id));
            }
        }
        None
    }

    /// Handle pointer down at `graph_pt`.
    pub fn press(&mut self, graph_pt: Vec2) -> bool {
        self.draft_name = None;
        match self.hit_test(graph_pt) {
            Some(GraphHit::OutputSocket(from_id)) => {
                if let Some(out) = self.output_socket(from_id) {
                    self.selected = Some(from_id);
                    self.wire_drag = Some(WireDrag {
                        from_node: from_id,
                        socket_type: out.socket_type,
                        cursor_graph: graph_pt,
                    });
                    self.notice = format!("Wiring from #{from_id} ({})", out.socket_type.label());
                    return true;
                }
                false
            }
            Some(GraphHit::InputSocket(to_id, slot)) => {
                self.selected = Some(to_id);
                // Clicking an already-connected input socket disconnects it for quick rewiring.
                self.disconnect_input(to_id, slot)
            }
            Some(GraphHit::NodeBody(id)) => {
                self.selected = Some(id);
                self.drag = Some(NodeDrag {
                    node_id: id,
                    start_mouse: graph_pt,
                    start_pos: self.node_pos(id),
                    before: self.snapshot(),
                });
                true
            }
            None => {
                self.drag = None;
                self.wire_drag = None;
                self.selected.take().is_some()
            }
        }
    }

    /// Handle pointer move at `graph_pt`.
    pub fn drag_move(&mut self, graph_pt: Vec2, invert_snap: bool) -> bool {
        if let Some(wire) = &mut self.wire_drag {
            wire.cursor_graph = graph_pt;
            return true;
        }
        let Some(drag) = self.drag.as_ref() else {
            return false;
        };
        let snap = self.snap_grid ^ invert_snap;
        let step = self.grid_step.max(1.0);
        let raw = drag.start_pos + (graph_pt - drag.start_mouse);
        let next = if snap {
            Vec2::new((raw.x / step).round() * step, (raw.y / step).round() * step)
        } else {
            raw
        };
        let node_id = drag.node_id;
        self.positions.insert(node_id, next);
        self.notice = format!(
            "Node #{node_id}  ({:.0}, {:.0}){}",
            next.x,
            next.y,
            if snap { " [snap]" } else { "" }
        );
        true
    }

    /// Handle pointer release at `graph_pt`.
    pub fn release(&mut self, graph_pt: Vec2) -> bool {
        if let Some(wire) = self.wire_drag.take() {
            if let Some(GraphHit::InputSocket(to_id, slot)) = self.hit_test(graph_pt) {
                match self.connect(wire.from_node, to_id, slot) {
                    Ok(()) => return true,
                    Err(err) => {
                        self.notice = format!("Link rejected: {err}");
                        return true;
                    }
                }
            }
            self.notice = "Wire dropped".into();
            return true;
        }
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if self.positions != drag.before.positions {
            self.undo_stack.push(drag.before);
            self.redo_stack.clear();
            self.dirty = true;
            return true;
        }
        false
    }

    /// Spawn a new node of `kind` at `pos` in graph space.
    pub fn add_node(&mut self, kind: NodeKind, pos: Vec2) -> NodeId {
        let before = self.snapshot();
        let id = self.next_node_id();
        let node = match kind {
            NodeKind::ConstantColor => MaterialNode::ConstantColor([0.75, 0.78, 0.82]),
            NodeKind::ConstantScalar => MaterialNode::ConstantScalar(0.5),
            NodeKind::UvCoord => MaterialNode::UvCoord,
            NodeKind::TextureSample => MaterialNode::TextureSample {
                path: String::new(),
                uv: None,
                tiling: [1.0, 1.0],
                channel: TextureChannel::Albedo,
            },
            NodeKind::NormalMap => MaterialNode::NormalMap {
                path: String::new(),
                source: None,
                uv: None,
                tiling: [1.0, 1.0],
                strength: 1.0,
            },
            NodeKind::CheckerPattern => MaterialNode::CheckerPattern {
                scale: 6.0,
                color_a: [0.85, 0.85, 0.88],
                color_b: [0.18, 0.20, 0.24],
            },
            NodeKind::MixColor => MaterialNode::MixColor {
                a: UNCONNECTED,
                b: UNCONNECTED,
                factor: UNCONNECTED,
            },
            NodeKind::MultiplyScalar => MaterialNode::MultiplyScalar {
                a: UNCONNECTED,
                b: UNCONNECTED,
            },
            NodeKind::PbrOutput => MaterialNode::PbrOutput {
                base_color: UNCONNECTED,
                roughness: UNCONNECTED,
                metallic: UNCONNECTED,
                emissive: None,
            },
        };
        let snapped = if self.snap_grid {
            let step = self.grid_step.max(1.0);
            Vec2::new((pos.x / step).round() * step, (pos.y / step).round() * step)
        } else {
            pos
        };
        self.graph.nodes.insert(id, node);
        self.positions.insert(id, snapped);
        if kind == NodeKind::PbrOutput && self.graph.output.is_none() {
            self.graph.output = Some(id);
        }
        self.selected = Some(id);
        self.commit_change(before, &format!("Added {} (#{id})", kind.label()));
        id
    }

    /// Spawn a `TextureSample` node pre-configured for a specific PBR texture channel
    /// (Albedo, Normal, Roughness, or Metallic).
    pub fn add_texture_channel_node(&mut self, channel: TextureChannel, pos: Vec2) -> NodeId {
        let before = self.snapshot();
        let id = self.next_node_id();
        let snapped = if self.snap_grid {
            let step = self.grid_step.max(1.0);
            Vec2::new((pos.x / step).round() * step, (pos.y / step).round() * step)
        } else {
            pos
        };
        self.graph.nodes.insert(
            id,
            MaterialNode::TextureSample {
                path: String::new(),
                uv: None,
                tiling: [1.0, 1.0],
                channel,
            },
        );
        self.positions.insert(id, snapped);
        self.selected = Some(id);
        self.commit_change(
            before,
            &format!("Added {} Texture (#{id})", channel.label()),
        );
        id
    }

    /// Spawn a `TextureSample` node for `channel` near the visible canvas center.
    #[allow(clippy::cast_precision_loss)]
    pub fn add_texture_channel_near_center(
        &mut self,
        channel: TextureChannel,
        viewport_extent: Vec2,
    ) -> NodeId {
        let center_screen = viewport_extent * 0.5;
        let offset = ((self.graph.nodes.len() % 6) as f32) * 24.0;
        let pos = self.screen_to_graph(center_screen) - Vec2::new(NODE_WIDTH * 0.5, 48.0)
            + Vec2::splat(offset);
        self.add_texture_channel_node(channel, pos)
    }

    /// Spawn a new node near the visible canvas center, cascading slightly by node count.
    #[allow(clippy::cast_precision_loss)]
    pub fn add_node_near_center(&mut self, kind: NodeKind, viewport_extent: Vec2) -> NodeId {
        let center_screen = viewport_extent * 0.5;
        let offset = ((self.graph.nodes.len() % 6) as f32) * 24.0;
        let pos = self.screen_to_graph(center_screen) - Vec2::new(NODE_WIDTH * 0.5, 48.0)
            + Vec2::splat(offset);
        self.add_node(kind, pos)
    }

    /// Delete the currently selected node and clear any references pointing to it.
    pub fn delete_selected(&mut self) -> bool {
        let Some(id) = self.selected else {
            return false;
        };
        self.delete_node(id)
    }

    /// Delete node `id` and unlink any sockets referencing it.
    pub fn delete_node(&mut self, id: NodeId) -> bool {
        if !self.graph.nodes.contains_key(&id) {
            return false;
        }
        let before = self.snapshot();
        self.graph.nodes.remove(&id);
        self.positions.remove(&id);
        if self.graph.output == Some(id) {
            self.graph.output = self.graph.nodes.iter().find_map(|(&nid, n)| {
                matches!(
                    n,
                    MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. }
                )
                .then_some(nid)
            });
        }
        for node in self.graph.nodes.values_mut() {
            clear_node_reference(node, id);
        }
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.commit_change(before, &format!("Deleted node #{id}"));
        true
    }

    /// Duplicate the currently selected node with an offset position.
    pub fn duplicate_selected(&mut self) -> Option<NodeId> {
        let sel = self.selected?;
        let node = self.graph.nodes.get(&sel)?.clone();
        let pos = self.node_pos(sel) + Vec2::new(32.0, 32.0);
        let before = self.snapshot();
        let id = self.next_node_id();
        self.graph.nodes.insert(id, node);
        self.positions.insert(id, pos);
        self.selected = Some(id);
        self.commit_change(before, &format!("Duplicated #{sel} -> #{id}"));
        Some(id)
    }

    /// Connect output of `from` to input `slot` on `to`, rejecting invalid types or cycles.
    ///
    /// # Errors
    /// Returns [`LinkError`] if either node is missing, types are incompatible, or a cycle would form.
    pub fn connect(&mut self, from: NodeId, to: NodeId, slot: InputSlot) -> Result<(), LinkError> {
        if from == to {
            return Err(LinkError::SelfLink(from));
        }
        let Some(from_node) = self.graph.nodes.get(&from) else {
            return Err(LinkError::MissingNode(from));
        };
        let Some(to_node) = self.graph.nodes.get(&to) else {
            return Err(LinkError::MissingNode(to));
        };
        let Some(out_desc) = output_socket_of(from_node) else {
            return Err(LinkError::SourceHasNoOutput(from));
        };
        if !has_input_slot(to_node, slot) {
            return Err(LinkError::InvalidSlot(to, slot));
        }
        let target_type = slot.socket_type();
        if !out_desc.socket_type.is_compatible_with(target_type) {
            return Err(LinkError::TypeMismatch {
                from_type: out_desc.socket_type,
                to_type: target_type,
            });
        }
        if self.depends_on(from, to) {
            return Err(LinkError::CycleDetected { from, to });
        }

        let before = self.snapshot();
        if let Some(target) = self.graph.nodes.get_mut(&to) {
            set_input_slot(target, slot, Some(from));
        }
        self.commit_change(
            before,
            &format!("Connected #{from} -> #{to}.{}", slot.label()),
        );
        Ok(())
    }

    /// Disconnect the wire attached to `(to, slot)`.
    pub fn disconnect_input(&mut self, to: NodeId, slot: InputSlot) -> bool {
        let Some(node) = self.graph.nodes.get(&to) else {
            return false;
        };
        let currently_connected = input_slots_of(node)
            .into_iter()
            .find(|(s, _)| *s == slot)
            .and_then(|(_, src)| src)
            .is_some_and(|src| self.graph.nodes.contains_key(&src));
        if !currently_connected {
            return false;
        }
        let before = self.snapshot();
        if let Some(target) = self.graph.nodes.get_mut(&to) {
            set_input_slot(target, slot, None);
        }
        self.commit_change(before, &format!("Disconnected #{to}.{}", slot.label()));
        true
    }

    /// Mark a `PbrOutput` / `PbrSurface` node as the active graph output.
    pub fn set_active_output(&mut self, id: NodeId) -> bool {
        if !matches!(
            self.graph.nodes.get(&id),
            Some(MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. })
        ) {
            return false;
        }
        if self.graph.output == Some(id) {
            return false;
        }
        let before = self.snapshot();
        self.graph.output = Some(id);
        self.commit_change(before, &format!("Active output -> #{id}"));
        true
    }

    /// Set RGB color on a `ConstantColor` node.
    pub fn set_constant_color(&mut self, id: NodeId, color: [f32; 3]) -> bool {
        let clamped = [
            color[0].clamp(0.0, 1.0),
            color[1].clamp(0.0, 1.0),
            color[2].clamp(0.0, 1.0),
        ];
        if !matches!(
            self.graph.nodes.get(&id),
            Some(MaterialNode::ConstantColor(_))
        ) {
            return false;
        }
        let before = self.snapshot();
        if let Some(MaterialNode::ConstantColor(c)) = self.graph.nodes.get_mut(&id) {
            *c = clamped;
        }
        self.commit_change(before, &format!("Updated color on #{id}"));
        true
    }

    /// Adjust one RGB channel (`0..3`) on `ConstantColor` or `CheckerPattern` (`secondary` selects `color_b`).
    pub fn adjust_color_channel(
        &mut self,
        id: NodeId,
        secondary: bool,
        channel: usize,
        delta: f32,
    ) -> bool {
        if channel >= 3 {
            return false;
        }
        let before = self.snapshot();
        match self.graph.nodes.get(&id) {
            Some(MaterialNode::ConstantColor(c)) if !secondary => {
                let mut next = *c;
                next[channel] = (((next[channel] + delta) * 100.0).round() / 100.0).clamp(0.0, 1.0);
                return self.set_constant_color(id, next);
            }
            Some(MaterialNode::CheckerPattern { .. }) => {}
            _ => return false,
        }
        if let Some(MaterialNode::CheckerPattern {
            color_a, color_b, ..
        }) = self.graph.nodes.get_mut(&id)
        {
            let target = if secondary { color_b } else { color_a };
            target[channel] = (((target[channel] + delta) * 100.0).round() / 100.0).clamp(0.0, 1.0);
            self.commit_change(before, &format!("Adjusted color on #{id}"));
            return true;
        }
        false
    }

    /// Set scalar value on a `ConstantScalar` node.
    pub fn set_constant_scalar(&mut self, id: NodeId, value: f32) -> bool {
        if !value.is_finite()
            || !matches!(
                self.graph.nodes.get(&id),
                Some(MaterialNode::ConstantScalar(_))
            )
        {
            return false;
        }
        let before = self.snapshot();
        if let Some(MaterialNode::ConstantScalar(v)) = self.graph.nodes.get_mut(&id) {
            *v = value.clamp(0.0, 10.0);
        }
        self.commit_change(before, &format!("Updated scalar on #{id}"));
        true
    }

    /// Adjust scalar value on a `ConstantScalar` node by `delta`.
    pub fn adjust_scalar(&mut self, id: NodeId, delta: f32) -> bool {
        let Some(MaterialNode::ConstantScalar(v)) = self.graph.nodes.get(&id) else {
            return false;
        };
        let next = (((*v + delta) * 100.0).round() / 100.0).clamp(0.0, 10.0);
        self.set_constant_scalar(id, next)
    }

    /// Set the texture asset path on a `TextureSample` or `NormalMap` node.
    pub fn set_texture_path(&mut self, id: NodeId, path: String) -> bool {
        if !matches!(
            self.graph.nodes.get(&id),
            Some(MaterialNode::TextureSample { .. } | MaterialNode::NormalMap { .. })
        ) {
            return false;
        }
        let before = self.snapshot();
        match self.graph.nodes.get_mut(&id) {
            Some(
                MaterialNode::TextureSample { path: cur, .. }
                | MaterialNode::NormalMap { path: cur, .. },
            ) => {
                if *cur == path {
                    return false;
                }
                *cur = path;
            }
            _ => return false,
        }
        self.commit_change(before, &format!("Updated texture on #{id}"));
        true
    }

    /// Set the semantic PBR channel (`Albedo`, `Normal`, `Roughness`, `Metallic`) on a
    /// `TextureSample` node.
    pub fn set_texture_channel(&mut self, id: NodeId, channel: TextureChannel) -> bool {
        let Some(MaterialNode::TextureSample { channel: cur, .. }) = self.graph.nodes.get(&id)
        else {
            return false;
        };
        if *cur == channel {
            return false;
        }
        let before = self.snapshot();
        if let Some(MaterialNode::TextureSample { channel: cur, .. }) =
            self.graph.nodes.get_mut(&id)
        {
            *cur = channel;
        }
        self.commit_change(before, &format!("Set #{id} channel -> {}", channel.label()));
        true
    }

    /// Adjust uniform UV tiling on a `TextureSample` or `NormalMap` node by `delta`.
    pub fn nudge_texture_tiling(&mut self, id: NodeId, delta: f32) -> bool {
        let cur_x = match self.graph.nodes.get(&id) {
            Some(
                MaterialNode::TextureSample { tiling, .. } | MaterialNode::NormalMap { tiling, .. },
            ) => tiling[0],
            _ => return false,
        };
        let next = (cur_x + delta).clamp(0.25, 32.0);
        let before = self.snapshot();
        match self.graph.nodes.get_mut(&id) {
            Some(
                MaterialNode::TextureSample { tiling: t, .. }
                | MaterialNode::NormalMap { tiling: t, .. },
            ) => {
                *t = [next, next];
            }
            _ => return false,
        }
        self.commit_change(before, &format!("Updated tiling on #{id}"));
        true
    }

    /// Set perturbation strength (`0.0..=4.0`) on a `NormalMap` node.
    pub fn set_normal_strength(&mut self, id: NodeId, strength: f32) -> bool {
        if !strength.is_finite()
            || !matches!(
                self.graph.nodes.get(&id),
                Some(MaterialNode::NormalMap { .. })
            )
        {
            return false;
        }
        let clamped = strength.clamp(0.0, 4.0);
        let before = self.snapshot();
        if let Some(MaterialNode::NormalMap { strength: s, .. }) = self.graph.nodes.get_mut(&id) {
            *s = clamped;
        }
        self.commit_change(before, &format!("Updated normal strength on #{id}"));
        true
    }

    /// Adjust perturbation strength on a `NormalMap` node by `delta`.
    pub fn adjust_normal_strength(&mut self, id: NodeId, delta: f32) -> bool {
        let Some(MaterialNode::NormalMap { strength, .. }) = self.graph.nodes.get(&id) else {
            return false;
        };
        let next = (((*strength + delta) * 100.0).round() / 100.0).clamp(0.0, 4.0);
        self.set_normal_strength(id, next)
    }

    /// Set tiling scale on a `CheckerPattern` node.
    pub fn set_checker_scale(&mut self, id: NodeId, scale: f32) -> bool {
        if !scale.is_finite()
            || !matches!(
                self.graph.nodes.get(&id),
                Some(MaterialNode::CheckerPattern { .. })
            )
        {
            return false;
        }
        let before = self.snapshot();
        if let Some(MaterialNode::CheckerPattern { scale: s, .. }) = self.graph.nodes.get_mut(&id) {
            *s = scale.clamp(1.0, 64.0);
        }
        self.commit_change(before, &format!("Updated checker scale on #{id}"));
        true
    }

    /// Adjust tiling scale on a `CheckerPattern` node by `delta`.
    pub fn adjust_checker_scale(&mut self, id: NodeId, delta: f32) -> bool {
        let Some(MaterialNode::CheckerPattern { scale, .. }) = self.graph.nodes.get(&id) else {
            return false;
        };
        self.set_checker_scale(id, (*scale + delta).clamp(1.0, 64.0))
    }

    /// Rename the active material graph.
    pub fn set_material_name(&mut self, name: &str) -> bool {
        let stem = sanitize_material_name(name);
        if stem == self.active_file && stem == self.graph.name {
            return false;
        }
        let before = self.snapshot();
        self.active_file.clone_from(&stem);
        self.graph.name = stem;
        self.commit_change(
            before,
            &format!("Renamed material to '{}'", self.active_file),
        );
        true
    }

    /// Undo the previous graph mutation.
    pub fn undo(&mut self) -> bool {
        self.cancel_drag();
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.redo_stack.push(current);
        self.restore_snapshot(prev);
        self.dirty = true;
        let _ = self.compile();
        self.notice = "Material Undone".into();
        true
    }

    /// Redo the last undone graph mutation.
    pub fn redo(&mut self) -> bool {
        self.cancel_drag();
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.undo_stack.push(current);
        self.restore_snapshot(next);
        self.dirty = true;
        let _ = self.compile();
        self.notice = "Material Redone".into();
        true
    }

    /// Returns true if `node` transitively depends on `candidate_ancestor`.
    fn depends_on(&self, node: NodeId, candidate_ancestor: NodeId) -> bool {
        let mut stack = vec![node];
        let mut visited = BTreeSet::new();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(n) = self.graph.nodes.get(&cur) {
                for (_, src) in input_slots_of(n) {
                    if let Some(src_id) = src {
                        if src_id == candidate_ancestor {
                            return true;
                        }
                        if self.graph.nodes.contains_key(&src_id) {
                            stack.push(src_id);
                        }
                    }
                }
            }
        }
        false
    }

    fn next_node_id(&self) -> NodeId {
        self.graph
            .nodes
            .keys()
            .next_back()
            .map_or(1, |max_id| max_id.saturating_add(1).max(1))
    }

    fn snapshot(&self) -> GraphSnapshot {
        GraphSnapshot {
            graph: self.graph.clone(),
            positions: self.positions.clone(),
            selected: self.selected,
        }
    }

    fn restore_snapshot(&mut self, snap: GraphSnapshot) {
        self.graph = snap.graph;
        self.positions = snap.positions;
        self.selected = snap.selected;
    }

    fn commit_change(&mut self, before: GraphSnapshot, message: &str) {
        if self.graph == before.graph && self.positions == before.positions {
            return;
        }
        self.undo_stack.push(before);
        self.redo_stack.clear();
        self.dirty = true;
        let _ = self.compile();
        if self.compile_error.is_none() {
            message.clone_into(&mut self.notice);
        }
    }
}

fn materials_dir(project_root: &Path) -> PathBuf {
    project_root.join("assets").join("materials")
}

/// Sanitize a material stem name for safe filenames under `assets/materials/`.
#[must_use]
pub fn sanitize_material_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "default_pbr".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn input_slots_of(node: &MaterialNode) -> Vec<(InputSlot, Option<NodeId>)> {
    match node {
        MaterialNode::ConstantColor(_)
        | MaterialNode::ConstantScalar(_)
        | MaterialNode::UvCoord
        | MaterialNode::CheckerPattern { .. } => Vec::new(),
        MaterialNode::TextureSample { uv, .. } => vec![(InputSlot::Uv, *uv)],
        MaterialNode::NormalMap { source, uv, .. } => {
            vec![(InputSlot::NormalSource, *source), (InputSlot::Uv, *uv)]
        }
        MaterialNode::MixColor { a, b, factor } => vec![
            (InputSlot::ColorA, Some(*a)),
            (InputSlot::ColorB, Some(*b)),
            (InputSlot::Factor, Some(*factor)),
        ],
        MaterialNode::MultiplyScalar { a, b } => {
            vec![
                (InputSlot::ScalarA, Some(*a)),
                (InputSlot::ScalarB, Some(*b)),
            ]
        }
        MaterialNode::PbrOutput {
            base_color,
            roughness,
            metallic,
            emissive,
        } => vec![
            (InputSlot::BaseColor, Some(*base_color)),
            (InputSlot::Roughness, Some(*roughness)),
            (InputSlot::Metallic, Some(*metallic)),
            (InputSlot::Normal, None),
            (InputSlot::Emissive, *emissive),
        ],
        MaterialNode::PbrSurface {
            base_color,
            roughness,
            metallic,
            normal,
            emissive,
        } => vec![
            (InputSlot::BaseColor, Some(*base_color)),
            (InputSlot::Roughness, Some(*roughness)),
            (InputSlot::Metallic, Some(*metallic)),
            (InputSlot::Normal, *normal),
            (InputSlot::Emissive, *emissive),
        ],
    }
}

fn output_socket_of(node: &MaterialNode) -> Option<OutputSocketDesc> {
    match node {
        MaterialNode::ConstantColor(_)
        | MaterialNode::CheckerPattern { .. }
        | MaterialNode::MixColor { .. } => Some(OutputSocketDesc {
            label: "Color",
            socket_type: SocketType::Color,
        }),
        MaterialNode::TextureSample { channel, .. } => Some(match channel {
            TextureChannel::Albedo => OutputSocketDesc {
                label: "Color",
                socket_type: SocketType::Color,
            },
            TextureChannel::Normal => OutputSocketDesc {
                label: "Normal",
                socket_type: SocketType::Normal,
            },
            TextureChannel::Roughness => OutputSocketDesc {
                label: "Roughness",
                socket_type: SocketType::Scalar,
            },
            TextureChannel::Metallic => OutputSocketDesc {
                label: "Metallic",
                socket_type: SocketType::Scalar,
            },
        }),
        MaterialNode::NormalMap { .. } => Some(OutputSocketDesc {
            label: "Normal",
            socket_type: SocketType::Normal,
        }),
        MaterialNode::ConstantScalar(_) | MaterialNode::MultiplyScalar { .. } => {
            Some(OutputSocketDesc {
                label: "Value",
                socket_type: SocketType::Scalar,
            })
        }
        MaterialNode::UvCoord => Some(OutputSocketDesc {
            label: "UV",
            socket_type: SocketType::Uv,
        }),
        MaterialNode::PbrOutput { .. } | MaterialNode::PbrSurface { .. } => None,
    }
}

fn has_input_slot(node: &MaterialNode, slot: InputSlot) -> bool {
    input_slots_of(node).iter().any(|(s, _)| *s == slot)
}

fn set_input_slot(node: &mut MaterialNode, slot: InputSlot, value: Option<NodeId>) {
    let target = value.unwrap_or(UNCONNECTED);
    match (node, slot) {
        (MaterialNode::MixColor { a, .. }, InputSlot::ColorA)
        | (MaterialNode::MultiplyScalar { a, .. }, InputSlot::ScalarA) => *a = target,
        (MaterialNode::MixColor { b, .. }, InputSlot::ColorB)
        | (MaterialNode::MultiplyScalar { b, .. }, InputSlot::ScalarB) => *b = target,
        (MaterialNode::MixColor { factor, .. }, InputSlot::Factor) => *factor = target,
        (
            MaterialNode::PbrOutput { base_color, .. }
            | MaterialNode::PbrSurface { base_color, .. },
            InputSlot::BaseColor,
        ) => *base_color = target,
        (
            MaterialNode::PbrOutput { roughness, .. } | MaterialNode::PbrSurface { roughness, .. },
            InputSlot::Roughness,
        ) => *roughness = target,
        (
            MaterialNode::PbrOutput { metallic, .. } | MaterialNode::PbrSurface { metallic, .. },
            InputSlot::Metallic,
        ) => *metallic = target,
        (
            MaterialNode::PbrOutput { emissive, .. } | MaterialNode::PbrSurface { emissive, .. },
            InputSlot::Emissive,
        ) => *emissive = value,
        (MaterialNode::PbrSurface { normal, .. }, InputSlot::Normal) => *normal = value,
        (node @ MaterialNode::PbrOutput { .. }, InputSlot::Normal) => {
            if let Some(norm_id) = value
                && let MaterialNode::PbrOutput {
                    base_color,
                    roughness,
                    metallic,
                    emissive,
                } = *node
            {
                *node = MaterialNode::PbrSurface {
                    base_color,
                    roughness,
                    metallic,
                    normal: Some(norm_id),
                    emissive,
                };
            }
        }
        (
            MaterialNode::TextureSample { uv, .. } | MaterialNode::NormalMap { uv, .. },
            InputSlot::Uv,
        ) => *uv = value,
        (MaterialNode::NormalMap { source, .. }, InputSlot::NormalSource) => *source = value,
        _ => {}
    }
}

fn clear_node_reference(node: &mut MaterialNode, removed: NodeId) {
    match node {
        MaterialNode::MixColor { a, b, factor } => {
            if *a == removed {
                *a = UNCONNECTED;
            }
            if *b == removed {
                *b = UNCONNECTED;
            }
            if *factor == removed {
                *factor = UNCONNECTED;
            }
        }
        MaterialNode::MultiplyScalar { a, b } => {
            if *a == removed {
                *a = UNCONNECTED;
            }
            if *b == removed {
                *b = UNCONNECTED;
            }
        }
        MaterialNode::PbrOutput {
            base_color,
            roughness,
            metallic,
            emissive,
        } => {
            if *base_color == removed {
                *base_color = UNCONNECTED;
            }
            if *roughness == removed {
                *roughness = UNCONNECTED;
            }
            if *metallic == removed {
                *metallic = UNCONNECTED;
            }
            if *emissive == Some(removed) {
                *emissive = None;
            }
        }
        MaterialNode::PbrSurface {
            base_color,
            roughness,
            metallic,
            normal,
            emissive,
        } => {
            if *base_color == removed {
                *base_color = UNCONNECTED;
            }
            if *roughness == removed {
                *roughness = UNCONNECTED;
            }
            if *metallic == removed {
                *metallic = UNCONNECTED;
            }
            if *normal == Some(removed) {
                *normal = None;
            }
            if *emissive == Some(removed) {
                *emissive = None;
            }
        }
        MaterialNode::TextureSample { uv, .. } => {
            if *uv == Some(removed) {
                *uv = None;
            }
        }
        MaterialNode::NormalMap { source, uv, .. } => {
            if *source == Some(removed) {
                *source = None;
            }
            if *uv == Some(removed) {
                *uv = None;
            }
        }
        MaterialNode::ConstantColor(_)
        | MaterialNode::ConstantScalar(_)
        | MaterialNode::UvCoord
        | MaterialNode::CheckerPattern { .. } => {}
    }
}

fn default_pbr_graph() -> (MaterialGraph, BTreeMap<NodeId, Vec2>) {
    let mut nodes = BTreeMap::new();
    nodes.insert(
        1,
        MaterialNode::CheckerPattern {
            scale: 6.0,
            color_a: [0.80, 0.82, 0.86],
            color_b: [0.22, 0.25, 0.30],
        },
    );
    nodes.insert(2, MaterialNode::ConstantColor([0.32, 0.56, 0.78]));
    nodes.insert(3, MaterialNode::ConstantScalar(0.25));
    nodes.insert(
        4,
        MaterialNode::MixColor {
            a: 1,
            b: 2,
            factor: 3,
        },
    );
    nodes.insert(5, MaterialNode::ConstantScalar(0.45));
    nodes.insert(7, MaterialNode::ConstantScalar(0.10));
    nodes.insert(
        6,
        MaterialNode::PbrOutput {
            base_color: 4,
            roughness: 5,
            metallic: 7,
            emissive: None,
        },
    );

    let mut positions = BTreeMap::new();
    positions.insert(1, Vec2::new(32.0, 32.0));
    positions.insert(2, Vec2::new(32.0, 128.0));
    positions.insert(3, Vec2::new(32.0, 224.0));
    positions.insert(4, Vec2::new(304.0, 64.0));
    positions.insert(5, Vec2::new(304.0, 224.0));
    positions.insert(7, Vec2::new(304.0, 320.0));
    positions.insert(6, Vec2::new(592.0, 128.0));

    (
        MaterialGraph {
            name: "default_pbr".into(),
            nodes,
            output: Some(6),
        },
        positions,
    )
}

#[allow(clippy::cast_precision_loss)]
fn auto_layout_graph(graph: &MaterialGraph) -> BTreeMap<NodeId, Vec2> {
    let mut depth: BTreeMap<NodeId, usize> = BTreeMap::new();
    for &id in graph.nodes.keys() {
        let mut visited = BTreeSet::new();
        let d = compute_depth(graph, id, &mut visited);
        depth.insert(id, d);
    }

    let mut columns: BTreeMap<usize, Vec<NodeId>> = BTreeMap::new();
    for (&id, &d) in &depth {
        columns.entry(d).or_default().push(id);
    }

    let mut positions = BTreeMap::new();
    for (col, ids) in columns {
        let x = 32.0 + col as f32 * (NODE_WIDTH + 80.0);
        let mut y = 32.0;
        for id in ids {
            positions.insert(id, Vec2::new(x, y));
            let h = graph
                .nodes
                .get(&id)
                .map_or(80.0, |n| MaterialGraphEditor::node_size(n).y);
            y += h + 32.0;
        }
    }
    positions
}

fn compute_depth(graph: &MaterialGraph, id: NodeId, visited: &mut BTreeSet<NodeId>) -> usize {
    if !visited.insert(id) {
        return 0;
    }
    let Some(node) = graph.nodes.get(&id) else {
        return 0;
    };
    let mut max_parent = 0;
    let mut has_parent = false;
    for (_, src) in input_slots_of(node) {
        if let Some(src_id) = src
            && graph.nodes.contains_key(&src_id)
        {
            has_parent = true;
            max_parent = max_parent.max(compute_depth(graph, src_id, visited));
        }
    }
    visited.remove(&id);
    if has_parent { max_parent + 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_graph_compiles_valid_wgsl_and_reports_wires() {
        let editor = MaterialGraphEditor::default();
        assert!(editor.compile_error.is_none());
        assert!(
            editor
                .compiled_wgsl
                .contains("fn eval_material(uv: vec2<f32>) -> MaterialSample")
        );
        assert!(editor.wires().len() >= 5);
    }

    #[test]
    fn add_duplicate_delete_nodes_and_undo_redo() {
        let mut editor = MaterialGraphEditor::default();
        let initial_count = editor.graph.nodes.len();

        let color_id = editor.add_node(NodeKind::ConstantColor, Vec2::new(100.0, 200.0));
        assert_eq!(editor.graph.nodes.len(), initial_count + 1);
        assert_eq!(editor.selected, Some(color_id));

        let dup_id = editor.duplicate_selected().expect("duplicate node");
        assert_ne!(dup_id, color_id);
        assert_eq!(editor.graph.nodes.len(), initial_count + 2);

        assert!(editor.delete_selected());
        assert_eq!(editor.graph.nodes.len(), initial_count + 1);

        // Undo delete -> restores duplicate.
        assert!(editor.undo());
        assert!(editor.graph.nodes.contains_key(&dup_id));
        // Undo duplicate -> back to single added node.
        assert!(editor.undo());
        assert!(!editor.graph.nodes.contains_key(&dup_id));
        // Redo duplicate -> duplicate returns.
        assert!(editor.redo());
        assert!(editor.graph.nodes.contains_key(&dup_id));
    }

    #[test]
    fn node_drag_snaps_to_grid_and_supports_cancel_and_undo() {
        let mut editor = MaterialGraphEditor::default();
        let start = editor.node_pos(1);
        let body_pt = start + Vec2::new(40.0, 20.0);

        assert!(editor.press(body_pt));
        assert!(editor.drag_move(body_pt + Vec2::new(25.0, 10.0), false));
        assert!(editor.release(body_pt + Vec2::new(25.0, 10.0)));

        // 25 snaps to 32, 10 snaps to 16 on 16px grid.
        let moved = editor.node_pos(1);
        assert_eq!(moved, start + Vec2::new(32.0, 16.0));

        // Cancel drag restores position without touching undo stack.
        assert!(editor.press(moved + Vec2::new(20.0, 20.0)));
        assert!(editor.drag_move(moved + Vec2::new(100.0, 80.0), true));
        editor.cancel_drag();
        assert_eq!(editor.node_pos(1), moved);

        // Undo restores original position.
        assert!(editor.undo());
        assert_eq!(editor.node_pos(1), start);
    }

    #[test]
    fn wiring_validates_types_and_rejects_cycles() {
        let mut editor = MaterialGraphEditor::default();
        let mix_a = editor.add_node(NodeKind::MixColor, Vec2::new(160.0, 400.0));
        let mix_b = editor.add_node(NodeKind::MixColor, Vec2::new(400.0, 400.0));
        let color_id = editor.add_node(NodeKind::ConstantColor, Vec2::new(32.0, 400.0));
        let scalar_id = editor.add_node(NodeKind::ConstantScalar, Vec2::new(32.0, 480.0));

        // Valid links.
        assert!(editor.connect(color_id, mix_a, InputSlot::ColorA).is_ok());
        assert!(editor.connect(scalar_id, mix_a, InputSlot::Factor).is_ok());
        assert!(editor.connect(mix_a, mix_b, InputSlot::ColorA).is_ok());

        // Self-loop rejected.
        assert_eq!(
            editor.connect(mix_a, mix_a, InputSlot::ColorB),
            Err(LinkError::SelfLink(mix_a))
        );

        // Indirect cycle mix_b -> mix_a rejected (mix_b already depends on mix_a).
        assert_eq!(
            editor.connect(mix_b, mix_a, InputSlot::ColorB),
            Err(LinkError::CycleDetected {
                from: mix_b,
                to: mix_a
            })
        );

        // Type mismatch: Color -> Scalar rejected.
        assert_eq!(
            editor.connect(color_id, mix_a, InputSlot::Factor),
            Err(LinkError::TypeMismatch {
                from_type: SocketType::Color,
                to_type: SocketType::Scalar
            })
        );

        // Source without output (PbrOutput) rejected.
        assert_eq!(
            editor.connect(6, mix_a, InputSlot::ColorB),
            Err(LinkError::SourceHasNoOutput(6))
        );

        // Interactive socket drag-wire works end-to-end.
        let out_pos = editor.output_socket_pos(color_id).unwrap();
        let in_pos = editor.input_socket_pos(mix_b, InputSlot::ColorB).unwrap();
        assert!(editor.press(out_pos));
        assert!(editor.pending_wire().is_some());
        assert!(editor.drag_move(in_pos, false));
        assert!(editor.release(in_pos));
        assert!(editor.pending_wire().is_none());
        assert!(
            editor
                .wires()
                .iter()
                .any(|w| w.from == color_id && w.to == mix_b && w.slot == InputSlot::ColorB)
        );
    }

    #[test]
    fn parameter_editing_and_disconnect_recompile_wgsl() {
        let mut editor = MaterialGraphEditor::default();
        assert!(editor.set_constant_scalar(5, 0.72));
        assert!(editor.compiled_wgsl.contains("0.720000"));

        assert!(editor.adjust_color_channel(2, false, 0, 0.1));
        assert!(editor.set_checker_scale(1, 12.0));
        assert!(editor.compiled_wgsl.contains("12.000000"));

        // Disconnecting a required output input surfaces a diagnostic cleanly.
        assert!(editor.disconnect_input(6, InputSlot::Roughness));
        assert!(editor.compile_error.is_some());

        // Undo restores valid compilation.
        assert!(editor.undo());
        assert!(editor.compile_error.is_none());
    }

    #[test]
    fn ron_round_trip_and_disk_save_load() {
        let mut editor = MaterialGraphEditor::default();
        assert!(editor.set_material_name("Hazard Tile"));
        assert!(editor.set_constant_scalar(5, 0.35));

        let ron_str = editor.to_ron_string().expect("serialize RON");
        let parsed = MaterialGraphEditor::from_ron_string(&ron_str).expect("parse RON");
        assert_eq!(parsed, editor.graph);

        let dir =
            std::env::temp_dir().join(format!("ferrix_mat_graph_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let saved_path = editor.save(&dir).expect("save material");
        assert!(saved_path.exists());
        assert!(dir.join("assets/materials/hazard_tile.wgsl").exists());

        let reloaded = MaterialGraphEditor::load_startup(&dir);
        assert_eq!(reloaded.active_file, "hazard_tile");
        assert_eq!(reloaded.graph, editor.graph);
        assert!(reloaded.compile_error.is_none());
        assert!(reloaded.compiled_wgsl.contains("0.350000"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pan_zoom_reset_and_uv_multiply_nodes_compile() {
        let mut editor = MaterialGraphEditor::default();
        editor.pan_by(50.0, -30.0);
        editor.zoom_by(80.0);
        assert!(editor.zoom > 1.0);
        let pt = Vec2::new(120.0, 80.0);
        let screen = editor.graph_to_screen(pt);
        assert!(editor.screen_to_graph(screen).distance(pt) < 1e-3);
        editor.reset_view();
        assert_eq!(editor.zoom, 1.0);

        let uv_id = editor.add_node(NodeKind::UvCoord, Vec2::new(32.0, 400.0));
        let mul_id = editor.add_node(NodeKind::MultiplyScalar, Vec2::new(280.0, 400.0));
        assert!(editor.connect(uv_id, mul_id, InputSlot::ScalarA).is_ok());
        assert!(editor.connect(5, mul_id, InputSlot::ScalarB).is_ok());
        assert!(editor.connect(mul_id, 6, InputSlot::Metallic).is_ok());
        assert!(editor.compile_error.is_none());
        assert!(editor.compiled_wgsl.contains("uv.x"));
        assert!(editor.status_text().contains("default_pbr*"));
    }

    #[test]
    fn multi_texture_and_normal_map_editor_wiring_compiles_validates_and_round_trips() {
        let mut editor = MaterialGraphEditor::default();
        let uv_id = editor.add_node(NodeKind::UvCoord, Vec2::new(32.0, 400.0));
        let albedo_id =
            editor.add_texture_channel_node(TextureChannel::Albedo, Vec2::new(160.0, 320.0));
        let rough_id =
            editor.add_texture_channel_node(TextureChannel::Roughness, Vec2::new(160.0, 420.0));
        let metal_id =
            editor.add_texture_channel_node(TextureChannel::Metallic, Vec2::new(160.0, 520.0));
        let normal_id = editor.add_node(NodeKind::NormalMap, Vec2::new(160.0, 620.0));

        assert_eq!(
            editor.output_socket(albedo_id).unwrap().socket_type,
            SocketType::Color
        );
        assert_eq!(
            editor.output_socket(rough_id).unwrap().socket_type,
            SocketType::Scalar
        );
        assert_eq!(
            editor.output_socket(metal_id).unwrap().socket_type,
            SocketType::Scalar
        );
        assert_eq!(
            editor.output_socket(normal_id).unwrap().socket_type,
            SocketType::Normal
        );

        assert!(editor.set_texture_path(albedo_id, "assets/tex/brick_albedo.png".into()));
        assert!(editor.set_texture_path(rough_id, "assets/tex/brick_rough.png".into()));
        assert!(editor.set_texture_path(metal_id, "assets/tex/brick_metal.png".into()));
        assert!(editor.set_texture_path(normal_id, "assets/tex/brick_normal.png".into()));
        assert!(editor.set_normal_strength(normal_id, 1.4));
        assert!(editor.nudge_texture_tiling(normal_id, 1.0));

        // Wire UVs and all 4 PBR texture channels into output #6 (auto-upgrades PbrOutput -> PbrSurface).
        assert!(editor.connect(uv_id, albedo_id, InputSlot::Uv).is_ok());
        assert!(editor.connect(uv_id, normal_id, InputSlot::Uv).is_ok());
        assert!(editor.connect(albedo_id, 6, InputSlot::BaseColor).is_ok());
        assert!(editor.connect(rough_id, 6, InputSlot::Roughness).is_ok());
        assert!(editor.connect(metal_id, 6, InputSlot::Metallic).is_ok());
        assert!(editor.connect(normal_id, 6, InputSlot::Normal).is_ok());

        assert!(editor.compile_error.is_none());
        assert!(matches!(
            editor.graph.nodes.get(&6),
            Some(MaterialNode::PbrSurface { normal: Some(n), .. }) if *n == normal_id
        ));

        // Composed WGSL passes full Naga validation.
        let composed = ferrix_render::scene::compose_material_shader(&editor.compiled_wgsl);
        let module = wgpu::naga::front::wgsl::parse_str(&composed)
            .unwrap_or_else(|e| panic!("WGSL parse failed:\n{}", e.emit_to_string(&composed)));
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("WGSL validate failed:\n{}", e.emit_to_string(&composed)));

        // RON round-trip preserves all texture channels, normal strength, and PbrSurface wiring.
        let ron_str = editor.to_ron_string().expect("serialize RON");
        let parsed = MaterialGraphEditor::from_ron_string(&ron_str).expect("parse RON");
        assert_eq!(parsed, editor.graph);

        // Switching channel dynamically updates socket type and binding.
        assert!(editor.set_texture_channel(metal_id, TextureChannel::Normal));
        assert_eq!(
            editor.output_socket(metal_id).unwrap().socket_type,
            SocketType::Normal
        );
        assert!(editor.undo());
        assert_eq!(
            editor.output_socket(metal_id).unwrap().socket_type,
            SocketType::Scalar
        );
    }
}
