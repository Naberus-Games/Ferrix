//! Typed individual HUD widget transactions for `ferrix_ui::UiTree`.
//!
//! Lets agents and CLI commands add, update, move, or remove individual HUD widgets
//! without replacing the entire tree, validating before committing.

use ferrix_ui::{Dim, Edges, LayoutStyle, PaintStyle, Position, UiNode, UiTree, Widget};
use serde::Deserialize;

/// One atomic edit against a `ferrix_ui::UiTree`.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum HudOp {
    /// Add a new widget under `parent_id` (defaults to the tree root if omitted).
    Add {
        id: String,
        #[serde(default)]
        parent_id: Option<String>,
        /// Optional kind: `"panel"`, `"label"` (or `"text"`), `"button"`, `"slider"`, `"menu"`.
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        value: Option<f32>,
        #[serde(default)]
        items: Option<Vec<String>>,
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        height: Option<f32>,
        #[serde(default)]
        fill: Option<[f32; 4]>,
        #[serde(default)]
        border_color: Option<[f32; 4]>,
        #[serde(default)]
        border_width: Option<f32>,
        #[serde(default)]
        radius: Option<f32>,
        #[serde(default)]
        font_size: Option<f32>,
    },
    /// Update text, value, position, size, or paint style of an existing widget by `id`.
    Update {
        id: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        value: Option<f32>,
        #[serde(default)]
        items: Option<Vec<String>>,
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        height: Option<f32>,
        #[serde(default)]
        fill: Option<[f32; 4]>,
        #[serde(default)]
        border_color: Option<[f32; 4]>,
        #[serde(default)]
        border_width: Option<f32>,
        #[serde(default)]
        radius: Option<f32>,
        #[serde(default)]
        opacity: Option<f32>,
        #[serde(default)]
        font_size: Option<f32>,
    },
    /// Remove a widget (and its descendants) by `id`. Cannot remove the root node.
    Remove { id: String },
}

/// Apply a batch of [`HudOp`] edits atomically to a cloned tree and validate the result.
///
/// # Errors
/// Returns an error if any target ID is missing/duplicate or the resulting tree is invalid.
pub fn apply_hud_ops(tree: &UiTree, ops: &[HudOp]) -> Result<UiTree, String> {
    if ops.is_empty() {
        return Err("hud transaction requires at least one operation".into());
    }
    let mut next = tree.clone();
    for op in ops {
        apply_one(&mut next, op)?;
    }
    next.validate().map_err(|e| e.to_string())?;
    Ok(next)
}

fn find_mut<'a>(node: &'a mut UiNode, id: &str) -> Option<&'a mut UiNode> {
    if node.id == id {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = find_mut(child, id) {
            return Some(found);
        }
    }
    None
}

fn remove_child(node: &mut UiNode, id: &str) -> bool {
    if let Some(pos) = node.children.iter().position(|c| c.id == id) {
        node.children.remove(pos);
        return true;
    }
    node.children.iter_mut().any(|c| remove_child(c, id))
}

fn make_widget(
    kind: Option<&str>,
    text: Option<String>,
    value: Option<f32>,
    items: Option<Vec<String>>,
) -> Result<Widget, String> {
    let label = text.unwrap_or_default();
    match kind.unwrap_or(if items.is_some() {
        "menu"
    } else if value.is_some() {
        "slider"
    } else if !label.is_empty() {
        "label"
    } else {
        "panel"
    }) {
        "panel" => Ok(Widget::Panel),
        "label" | "text" => Ok(Widget::Label(label)),
        "button" => Ok(Widget::Button(label)),
        "slider" => Ok(Widget::Slider(value.unwrap_or(0.5))),
        "menu" => Ok(Widget::Menu(items.unwrap_or_else(|| vec!["Item".into()]))),
        other => Err(format!("unknown widget kind {other:?}")),
    }
}

#[allow(clippy::too_many_lines)]
fn apply_one(tree: &mut UiTree, op: &HudOp) -> Result<(), String> {
    match op {
        HudOp::Add {
            id,
            parent_id,
            kind,
            text,
            value,
            items,
            x,
            y,
            width,
            height,
            fill,
            border_color,
            border_width,
            radius,
            font_size,
        } => {
            if find_mut(&mut tree.root, id).is_some() {
                return Err(format!("duplicate widget id {id:?}"));
            }
            let target_parent = parent_id.as_deref().unwrap_or(&tree.root.id).to_owned();
            let widget = make_widget(kind.as_deref(), text.clone(), *value, items.clone())?;
            let is_positioned = x.is_some() || y.is_some();
            let layout = LayoutStyle {
                position: if is_positioned {
                    Position::Absolute
                } else {
                    Position::Relative
                },
                inset: Edges {
                    left: *x,
                    top: *y,
                    right: None,
                    bottom: None,
                },
                width: width.map_or(Dim::Auto, Dim::Px),
                height: height.map_or(Dim::Auto, Dim::Px),
                ..LayoutStyle::default()
            };
            let style = PaintStyle {
                fill: *fill,
                border_color: *border_color,
                border_width: border_width.unwrap_or(0.0),
                radius: radius.unwrap_or(0.0),
                opacity: 1.0,
            };
            let mut node = UiNode::new(id.clone())
                .with_widget(widget)
                .with_layout(layout)
                .with_style(style);
            if let Some(fs) = font_size {
                node.font_size = *fs;
            }
            let parent = find_mut(&mut tree.root, &target_parent)
                .ok_or_else(|| format!("unknown parent widget id {target_parent:?}"))?;
            parent.children.push(node);
            Ok(())
        }
        HudOp::Update {
            id,
            text,
            value,
            items,
            x,
            y,
            width,
            height,
            fill,
            border_color,
            border_width,
            radius,
            opacity,
            font_size,
        } => {
            let node = find_mut(&mut tree.root, id)
                .ok_or_else(|| format!("unknown widget id {id:?}"))?;
            if let Some(t) = text {
                match &mut node.widget {
                    Widget::Label(cur) | Widget::Button(cur) => cur.clone_from(t),
                    _ => node.widget = Widget::Label(t.clone()),
                }
            }
            if let Some(v) = value {
                node.widget = Widget::Slider(*v);
            }
            if let Some(list) = items {
                node.widget = Widget::Menu(list.clone());
            }
            if x.is_some() || y.is_some() {
                node.layout.position = Position::Absolute;
                if let Some(vx) = x {
                    node.layout.inset.left = Some(*vx);
                }
                if let Some(vy) = y {
                    node.layout.inset.top = Some(*vy);
                }
            }
            if let Some(w) = width {
                node.layout.width = Dim::Px(*w);
            }
            if let Some(h) = height {
                node.layout.height = Dim::Px(*h);
            }
            if let Some(f) = fill {
                node.style.fill = Some(*f);
            }
            if let Some(bc) = border_color {
                node.style.border_color = Some(*bc);
            }
            if let Some(bw) = border_width {
                node.style.border_width = *bw;
            }
            if let Some(r) = radius {
                node.style.radius = *r;
            }
            if let Some(o) = opacity {
                node.style.opacity = *o;
            }
            if let Some(fs) = font_size {
                node.font_size = *fs;
            }
            Ok(())
        }
        HudOp::Remove { id } => {
            if tree.root.id == *id {
                return Err("cannot remove HUD root node".into());
            }
            if !remove_child(&mut tree.root, id) {
                return Err(format!("unknown widget id {id:?}"));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_ops_add_update_and_remove_widgets() {
        let tree = UiTree::new(UiNode::new("hud_root"));
        let ops: Vec<HudOp> = serde_json::from_str(
            r#"[
                {"op":"add","id":"score","kind":"text","text":"Score: 0","x":24,"y":20,"width":180,"height":32,"fill":[0.05,0.07,0.1,0.8],"radius":6},
                {"op":"update","id":"score","text":"Score: 42","y":28}
            ]"#,
        )
        .unwrap();
        let next = apply_hud_ops(&tree, &ops).unwrap();
        assert_eq!(next.root.children.len(), 1);
        assert_eq!(next.root.children[0].id, "score");
        assert_eq!(next.root.children[0].layout.inset.top, Some(28.0));

        let removed = apply_hud_ops(&next, &[HudOp::Remove { id: "score".into() }]).unwrap();
        assert_eq!(removed.root.children.len(), 0);
    }
}
