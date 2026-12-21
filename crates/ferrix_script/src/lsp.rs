//! LSP-grade intelligence for `.fx` Ferrix Scripts: structured diagnostics,
//! context-aware completions (`node.`, globals, user symbols), hover docs, and outline symbols.

use crate::ScriptVm;

/// Kind of completion item shown in the editor popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Property,
    Method,
    Function,
    Keyword,
    Hook,
}

impl CompletionKind {
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Property => "prop",
            Self::Method => "mtd",
            Self::Function => "fn",
            Self::Keyword => "kw",
            Self::Hook => "hook",
        }
    }
}

/// A single autocomplete suggestion with signature and documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub insert_text: String,
    pub kind: CompletionKind,
    pub detail: String,
    pub doc: String,
}

/// Structured syntax diagnostic with 0-based line and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

/// Signature & documentation info for the symbol under the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    pub signature: String,
    pub doc: String,
}

/// Top-level function symbol for document outline / jump-to-definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSymbol {
    pub name: String,
    pub line: usize,
}

const NODE_MEMBERS: [(&str, &str, CompletionKind, &str, &str); 29] = [
    (
        "play_audio",
        "play_audio()",
        CompletionKind::Method,
        "fn()",
        "Start or restart this entity's spatial audio clip.",
    ),
    (
        "play_anim",
        "play_anim()",
        CompletionKind::Method,
        "fn()",
        "Start or resume this entity's AnimationPlayer clip.",
    ),
    (
        "stop_anim",
        "stop_anim()",
        CompletionKind::Method,
        "fn()",
        "Pause this entity's AnimationPlayer clip.",
    ),
    (
        "nav_set_target",
        "nav_set_target(x, y, z)",
        CompletionKind::Method,
        "fn(f32, f32, f32)",
        "Set a world-space NavMesh destination for this entity's NavAgent.",
    ),
    (
        "nav_stop",
        "nav_stop()",
        CompletionKind::Method,
        "fn()",
        "Stop this entity's NavAgent navigation.",
    ),
    (
        "stop_audio",
        "stop_audio()",
        CompletionKind::Method,
        "fn()",
        "Fade out this entity's spatial audio clip.",
    ),
    (
        "scene_id",
        "scene_id",
        CompletionKind::Property,
        "string (ro)",
        "Stable decimal scene ID.",
    ),
    (
        "raycast",
        "raycast(",
        CompletionKind::Method,
        "fn(x, y, z, range) -> map",
        "Cast from this node in world space. Check hit before reading id, distance or nx, ny, nz.",
    ),
    (
        "vel_x",
        "vel_x",
        CompletionKind::Property,
        "f32",
        "Dynamic velocity on X in m/s.",
    ),
    (
        "vel_y",
        "vel_y",
        CompletionKind::Property,
        "f32",
        "Dynamic velocity on Y in m/s.",
    ),
    (
        "vel_z",
        "vel_z",
        CompletionKind::Property,
        "f32",
        "Dynamic velocity on Z in m/s.",
    ),
    (
        "pos_x",
        "pos_x",
        CompletionKind::Property,
        "f32",
        "World X position of this entity.",
    ),
    (
        "pos_y",
        "pos_y",
        CompletionKind::Property,
        "f32",
        "World Y position of this entity.",
    ),
    (
        "pos_z",
        "pos_z",
        CompletionKind::Property,
        "f32",
        "World Z position of this entity.",
    ),
    (
        "base_x",
        "base_x",
        CompletionKind::Property,
        "f32 (ro)",
        "Initial X spawn position.",
    ),
    (
        "base_y",
        "base_y",
        CompletionKind::Property,
        "f32 (ro)",
        "Initial Y spawn position.",
    ),
    (
        "base_z",
        "base_z",
        CompletionKind::Property,
        "f32 (ro)",
        "Initial Z spawn position.",
    ),
    (
        "rot_y",
        "rot_y",
        CompletionKind::Property,
        "f32",
        "Y-axis yaw rotation in radians.",
    ),
    (
        "scale_x",
        "scale_x",
        CompletionKind::Property,
        "f32",
        "Entity X scale factor.",
    ),
    (
        "scale_y",
        "scale_y",
        CompletionKind::Property,
        "f32",
        "Entity Y scale factor.",
    ),
    (
        "scale_z",
        "scale_z",
        CompletionKind::Property,
        "f32",
        "Entity Z scale factor.",
    ),
    (
        "emissive",
        "emissive",
        CompletionKind::Property,
        "f32",
        "Material emissive glow strength.",
    ),
    (
        "light_intensity",
        "light_intensity",
        CompletionKind::Property,
        "f32",
        "Attached PointLight intensity.",
    ),
    (
        "time",
        "time",
        CompletionKind::Property,
        "f32 (ro)",
        "Elapsed play time in seconds.",
    ),
    (
        "player_dist",
        "player_dist",
        CompletionKind::Property,
        "f32 (ro)",
        "Distance in meters from this entity to the player.",
    ),
    (
        "set_pos",
        "set_pos(0.0, 1.0, 0.0)",
        CompletionKind::Method,
        "fn(x: f32, y: f32, z: f32)",
        "Set world position directly.",
    ),
    (
        "translate",
        "translate(0.0, 0.0, 0.0)",
        CompletionKind::Method,
        "fn(dx: f32, dy: f32, dz: f32)",
        "Offset world position by delta.",
    ),
    (
        "rotate_y",
        "rotate_y(dt * 1.5)",
        CompletionKind::Method,
        "fn(rad: f32)",
        "Rotate around the Y axis by radians.",
    ),
    (
        "collect",
        "collect()",
        CompletionKind::Method,
        "fn()",
        "Collect this pickup and recharge player flashlight.",
    ),
];

const GLOBAL_ITEMS: [(&str, &str, CompletionKind, &str, &str); 18] = [
    (
        "_physics_process",
        "fn _physics_process(node, dt) {\n    node\n}",
        CompletionKind::Hook,
        "(node, dt) -> Node",
        "Runs before each physics step.",
    ),
    (
        "_on_collision_enter",
        "fn _on_collision_enter(node, other) {\n    node\n}",
        CompletionKind::Hook,
        "(node, other: string) -> Node",
        "Receives the other scene ID, player or ground.",
    ),
    (
        "_on_collision_exit",
        "fn _on_collision_exit(node, other) {\n    node\n}",
        CompletionKind::Hook,
        "(node, other: string) -> Node",
        "Receives the other scene ID, player or ground.",
    ),
    (
        "_on_trigger_enter",
        "fn _on_trigger_enter(node, other) {\n    node\n}",
        CompletionKind::Hook,
        "(node, other: string) -> Node",
        "Receives the other scene ID, player or ground.",
    ),
    (
        "_on_trigger_exit",
        "fn _on_trigger_exit(node, other) {\n    node\n}",
        CompletionKind::Hook,
        "(node, other: string) -> Node",
        "Receives the other scene ID, player or ground.",
    ),
    (
        "_ready",
        "fn _ready(node) {\n    node\n}",
        CompletionKind::Hook,
        "lifecycle(node) -> Node",
        "Called once when the entity enters Play Mode.",
    ),
    (
        "_process",
        "fn _process(node, dt) {\n    node\n}",
        CompletionKind::Hook,
        "lifecycle(node, dt: f32) -> Node",
        "Called at 120 Hz fixed timestep during Play Mode.",
    ),
    (
        "node",
        "node",
        CompletionKind::Property,
        "Node",
        "Current entity handle.",
    ),
    (
        "sin",
        "sin(",
        CompletionKind::Function,
        "fn(x: f32) -> f32",
        "Sine of angle in radians.",
    ),
    (
        "cos",
        "cos(",
        CompletionKind::Function,
        "fn(x: f32) -> f32",
        "Cosine of angle in radians.",
    ),
    (
        "abs",
        "abs(",
        CompletionKind::Function,
        "fn(x: f32) -> f32",
        "Absolute value.",
    ),
    (
        "clamp",
        "clamp(x, 0.0, 1.0)",
        CompletionKind::Function,
        "fn(x: f32, lo: f32, hi: f32) -> f32",
        "Clamp value between lo and hi.",
    ),
    (
        "lerp",
        "lerp(a, b, t)",
        CompletionKind::Function,
        "fn(a: f32, b: f32, t: f32) -> f32",
        "Linear interpolation from a to b by t.",
    ),
    (
        "fn",
        "fn ",
        CompletionKind::Keyword,
        "keyword",
        "Declare a function.",
    ),
    (
        "let",
        "let ",
        CompletionKind::Keyword,
        "keyword",
        "Declare a local variable.",
    ),
    (
        "if",
        "if ",
        CompletionKind::Keyword,
        "keyword",
        "Conditional branch.",
    ),
    (
        "for",
        "for ",
        CompletionKind::Keyword,
        "keyword",
        "Loop over a range or collection.",
    ),
    (
        "while",
        "while ",
        CompletionKind::Keyword,
        "keyword",
        "Loop while condition is true.",
    ),
];

/// Validate `.fx` source and return a structured [`Diagnostic`] with 0-based line/column.
#[must_use]
pub fn diagnose(vm: &ScriptVm, source: &str) -> Option<Diagnostic> {
    match vm.engine.compile(source) {
        Ok(_) => None,
        Err(err) => {
            let pos = err.position();
            let line = pos.line().map_or(0, |l| l.saturating_sub(1));
            let col = pos.position().map_or(0, |c| c.saturating_sub(1));
            Some(Diagnostic {
                line,
                col,
                message: err.err_type().to_string(),
            })
        }
    }
}

/// Extract all `fn <name>` symbols and their 0-based line numbers for outline navigation.
#[must_use]
pub fn symbols(source: &str) -> Vec<DocumentSymbol> {
    let mut out = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("fn ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                out.push(DocumentSymbol { name, line: idx });
            }
        }
    }
    out
}

/// Compute context-aware completions at `(line, col)` (0-based).
/// Returns `(prefix_len_in_chars, items)`.
#[must_use]
pub fn complete_at(source: &str, line: usize, col: usize) -> (usize, Vec<CompletionItem>) {
    let Some(cur_line) = source.lines().nth(line) else {
        return (0, Vec::new());
    };
    let before: String = cur_line.chars().take(col).collect();
    let ident_len = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .count();
    let prefix: String = before
        .chars()
        .skip(before.chars().count().saturating_sub(ident_len))
        .collect();
    let before_ident: String = before
        .chars()
        .take(before.chars().count().saturating_sub(ident_len))
        .collect();

    let mut items = Vec::new();
    if before_ident.ends_with("node.") {
        let p_low = prefix.to_ascii_lowercase();
        for (label, insert, kind, detail, doc) in NODE_MEMBERS {
            if p_low.is_empty() || label.to_ascii_lowercase().starts_with(&p_low) {
                items.push(CompletionItem {
                    label: label.into(),
                    insert_text: insert.into(),
                    kind,
                    detail: detail.into(),
                    doc: doc.into(),
                });
            }
        }
        return (ident_len, items);
    }

    if ident_len == 0 {
        return (0, Vec::new());
    }
    let p_low = prefix.to_ascii_lowercase();
    for (label, insert, kind, detail, doc) in GLOBAL_ITEMS {
        if label.to_ascii_lowercase().starts_with(&p_low) && label != prefix {
            items.push(CompletionItem {
                label: label.into(),
                insert_text: insert.into(),
                kind,
                detail: detail.into(),
                doc: doc.into(),
            });
        }
    }
    for sym in symbols(source) {
        if sym.name.to_ascii_lowercase().starts_with(&p_low)
            && sym.name != prefix
            && !items.iter().any(|i| i.label == sym.name)
        {
            items.push(CompletionItem {
                label: sym.name.clone(),
                insert_text: format!("{}(", sym.name),
                kind: CompletionKind::Function,
                detail: format!("fn (line {})", sym.line + 1),
                doc: "User-defined function in this script.".into(),
            });
        }
    }
    (ident_len, items)
}

/// Return hover signature & doc for the identifier under `(line, col)`.
#[must_use]
pub fn hover_at(source: &str, line: usize, col: usize) -> Option<HoverInfo> {
    let cur_line = source.lines().nth(line)?;
    let chars: Vec<char> = cur_line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !is_ident(chars[idx]) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while end + 1 < chars.len() && is_ident(chars[end + 1]) {
        end += 1;
    }
    let word: String = chars[start..=end].iter().collect();
    let dot_before = start >= 5 && chars[start - 5..start].iter().collect::<String>() == "node.";
    if dot_before {
        for (label, _, _, detail, doc) in NODE_MEMBERS {
            if label == word {
                return Some(HoverInfo {
                    signature: format!("node.{label}: {detail}"),
                    doc: doc.into(),
                });
            }
        }
    }
    for (label, _, _, detail, doc) in GLOBAL_ITEMS {
        if label == word {
            return Some(HoverInfo {
                signature: format!("{label} — {detail}"),
                doc: doc.into(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_node_members_and_reports_structured_diagnostics() {
        let vm = ScriptVm::new();
        let src = "fn _process(node, dt) {\n    node.ro\n    node\n}\n";
        let (plen, items) = complete_at(src, 1, 11);
        assert_eq!(plen, 2);
        assert!(items.iter().any(|i| i.label == "rot_y"));
        assert!(items.iter().any(|i| i.label == "rotate_y"));

        let hover = hover_at("    node.rotate_y(dt);", 0, 12).unwrap();
        assert!(hover.signature.contains("rotate_y"));

        let syms = symbols(src);
        assert_eq!(syms.len(), 1);
        assert_eq!(syms[0].name, "_process");

        let diag = diagnose(&vm, "fn _process(node, dt {\n    node\n}\n").unwrap();
        assert_eq!(diag.line, 0);
    }
}
