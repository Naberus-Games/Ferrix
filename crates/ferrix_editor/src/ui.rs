use super::{Editor, MouseButton, Name, SceneId, Selection, Transform, ViewportDisplay};
use crate::transform::{Constraint, Input, Tool};
use gpui::{
    Div, FontWeight, KeyDownEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    ScrollEvent, Window, div, img, prelude::*, px, rgb, svg,
};
pub const DIVIDER: f32 = 4.;
#[derive(Clone, Copy)]
pub enum Side {
    Left,
    Right,
}
pub const TOP: f32 = 50. + 38.;
pub const CHROME: f32 = TOP + 28.;
const PANEL: u32 = 0x19_1c_23;
const BAR: u32 = 0x1f_23_2c;
const BORDER: u32 = 0x32_37_42;
const MUTED: u32 = 0xa1_ab_ba;
const ACCENT: u32 = 0x6c_de_cc;
macro_rules! svg_icon {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d=""#,
            $path,
            r#"" fill="none" stroke="white" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
        )
        .as_bytes()
    };
}

const LOGO: &[u8] = svg_icon!("M3 5h18l-3 4H7l-4-4M7 12h10l-3 4H7v5l-4-4v-5z");
const CUBE: &[u8] = svg_icon!("M12 2 3 7v10l9 5 9-5V7z M3 7l9 5 9-5M12 12v10");
const FILE: &[u8] = svg_icon!("M5 3h9l5 5v13H5z M14 3v6h5 M9 13h6 M9 17h4");
const RESET: &[u8] = svg_icon!("M4 10a8 8 0 1 1 2 8M4 4v6h6");
const PANEL_ICON: &[u8] = svg_icon!("M3 4h18v16H3z M8 4v16 M16 4v16");
const PLAY: &[u8] = svg_icon!("M6 4v16l13-8z");
const PAUSE: &[u8] = svg_icon!("M8 5v14 M16 5v14");
const AXES: &[u8] =
    svg_icon!("M12 12V2m-3 3 3-3 3 3M12 12l9 5m-1-4 1 4-4 1M12 12l-9 5m1-4-1 4 4 1");
const CHEVRON_DOWN: &[u8] = svg_icon!("M6 9l6 6 6-6");
const CHEVRON_RIGHT: &[u8] = svg_icon!("M9 6l6 6-6 6");

const FIELD_IDS: [[&str; 3]; 3] = [
    ["pos-x", "pos-y", "pos-z"],
    ["rot-x", "rot-y", "rot-z"],
    ["scl-x", "scl-y", "scl-z"],
];

fn icon(data: &'static [u8], color: u32) -> impl IntoElement {
    svg().data(data).size(px(16.)).text_color(rgb(color))
}
fn row() -> Div {
    div().flex().items_center().gap(px(8.))
}
fn line() -> Div {
    row()
        .h(px(38.))
        .px(px(14.))
        .flex_none()
        .bg(rgb(BAR))
        .border_b_1()
        .border_color(rgb(BORDER))
}
fn title(text: &'static str) -> Div {
    line().font_weight(FontWeight::SEMIBOLD).child(text)
}
fn spacer() -> Div {
    div().flex_1()
}
fn field(label: &'static str, value: impl IntoElement) -> Div {
    row()
        .justify_between()
        .h(px(32.))
        .child(div().text_color(rgb(MUTED)).child(label))
        .child(value)
}

fn transform_row(
    editor: &Editor,
    cx: &mut Context<Editor>,
    tool: Tool,
    label: &'static str,
    ids: [&'static str; 3],
    values: [f32; 3],
) -> Div {
    let mut fields = row().gap(px(4.));
    for (i, (((axis, color), id), v)) in crate::gizmo::AXES
        .into_iter()
        .zip(ids)
        .zip(values)
        .enumerate()
    {
        let active = editor
            .controls
            .edit
            .as_ref()
            .filter(|e| e.input == Input::Field(i) && e.tool == tool);
        let v = if v.abs() < 0.005 { 0.0 } else { v };
        fields = fields.child(
            row()
                .id(id)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(BORDER)))
                .when(active.is_some(), |s| s.border_1().border_color(rgb(ACCENT)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if matches!(
                        this.controls.edit,
                        Some(crate::transform::Edit {
                            input: Input::Field(_),
                            ..
                        })
                    ) {
                        this.commit();
                    }
                    this.begin(tool, Input::Field(i), Constraint::Axis(i), glam::Vec2::ZERO);
                    cx.notify();
                }))
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .justify_between()
                .rounded(px(4.))
                .bg(rgb(0x11_14_1a))
                .px(px(7.))
                .h(px(28.))
                .child(div().text_color(rgb(color)).child(axis))
                .child(active.map_or_else(|| format!("{v:.2}"), |e| format!("{}|", e.number))),
        );
    }

    div()
        .pt(px(14.))
        .px(px(14.))
        .child(div().mb(px(7.)).text_color(rgb(MUTED)).child(label))
        .child(fields)
}

impl Editor {
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let running = self.playing.is_some();
        row()
            .h(px(50.))
            .flex_none()
            .bg(rgb(0x14_17_1d))
            .px(px(16.))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(icon(LOGO, ACCENT))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(16.))
                    .child("Ferrix"),
            )
            .child(div().text_color(rgb(MUTED)).ml(px(12.)).child("/"))
            .child("Sandbox")
            .child(
                row()
                    .id("save")
                    .cursor_pointer()
                    .h(px(30.))
                    .ml(px(10.))
                    .px(px(8.))
                    .rounded(px(4.))
                    .hover(|s| s.bg(rgb(BORDER)))
                    .child(icon(FILE, MUTED))
                    .child("Save")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save();
                        cx.notify();
                    })),
            )
            .child(spacer())
            .child(
                row()
                    .id("play")
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(14.))
                    .h(px(30.))
                    .bg(rgb(ACCENT))
                    .text_color(rgb(0x10_24_22))
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(|s| s.bg(rgb(0x98_ed_df)))
                    .child(icon(if running { PAUSE } else { PLAY }, 0x10_24_22))
                    .child(if running { "Pause" } else { "Play" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle();
                        cx.notify();
                    })),
            )
            .child(
                row()
                    .id("reset")
                    .cursor_pointer()
                    .px(px(10.))
                    .rounded(px(5.))
                    .h(px(30.))
                    .hover(|s| s.bg(rgb(BORDER)))
                    .child(icon(RESET, MUTED))
                    .child("Reset")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reset();
                        cx.notify();
                    })),
            )
            .child(spacer())
            .child(
                row()
                    .id("panels")
                    .cursor_pointer()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(BORDER)))
                    .child(icon(PANEL_ICON, MUTED))
                    .child(if self.panels {
                        "Hide panels"
                    } else {
                        "Show panels"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.panels = !this.panels;
                        cx.notify();
                    })),
            )
    }

    fn item(
        &self,
        label: gpui::SharedString,
        selection: Selection,
        svg_bytes: &'static [u8],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.selection == selection;
        row()
            .id(label.clone())
            .mx(px(8.))
            .px(px(12.))
            .h(px(31.))
            .rounded(px(4.))
            .cursor_pointer()
            .when(active, |s| s.bg(rgb(0x21_40_3f)).text_color(rgb(ACCENT)))
            .when(!active, |s| s.hover(|s| s.bg(rgb(BORDER))))
            .child(icon(svg_bytes, if active { ACCENT } else { MUTED }))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cancel();
                this.selection = selection;
                cx.notify();
            }))
    }

    fn browser(&self, cx: &mut Context<Self>) -> Div {
        let mut objects: Vec<_> = self.scene.world.query::<SceneId>().collect();
        objects.sort_by_key(|(_, id)| **id);
        let mut scene = div()
            .flex()
            .flex_col()
            .flex_1()
            .child(title("Scene"))
            .child(
                row()
                    .id("root")
                    .cursor_pointer()
                    .px(px(14.))
                    .h(px(36.))
                    .child(icon(
                        if self.expanded {
                            CHEVRON_DOWN
                        } else {
                            CHEVRON_RIGHT
                        },
                        MUTED,
                    ))
                    .child("Sandbox")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expanded = !this.expanded;
                        cx.notify();
                    })),
            );
        if self.expanded {
            for (entity, _) in objects {
                let name = self.scene.world.get::<Name>(entity).map_or_else(
                    || gpui::SharedString::new_static("Entity"),
                    |n| gpui::SharedString::from(n.0.clone()),
                );
                scene = scene.child(div().pl(px(18.)).child(self.item(
                    name,
                    Selection::Entity(entity),
                    if entity == self.scene.cube {
                        CUBE
                    } else {
                        AXES
                    },
                    cx,
                )));
            }
        }
        div()
            .flex()
            .flex_col()
            .w(px(self.left))
            .flex_none()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(scene)
            .child(
                div()
                    .h(px(204.))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(title("Assets"))
                    .child(
                        div()
                            .px(px(18.))
                            .py(px(10.))
                            .text_color(rgb(MUTED))
                            .child("sandbox  /  assets"),
                    )
                    .child(self.item(
                        gpui::SharedString::new_static("start.ron"),
                        Selection::Asset("start.ron"),
                        FILE,
                        cx,
                    ))
                    .child(self.item(
                        gpui::SharedString::new_static("cube.prefab.ron"),
                        Selection::Asset("cube.prefab.ron"),
                        CUBE,
                        cx,
                    )),
            )
    }
    fn inspector(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div()
            .flex()
            .flex_col()
            .w(px(self.right))
            .flex_none()
            .bg(rgb(PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(title("Inspector"));
        let world = &self.scene.world;
        match self.selection {
            Selection::Entity(id) => {
                let name = world
                    .get::<Name>(id)
                    .map_or_else(|| "Entity".into(), |n| n.0.clone());
                let cube = id == self.scene.cube;
                panel = panel.child(
                    row()
                        .p(px(16.))
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(icon(if cube { CUBE } else { AXES }, ACCENT))
                        .child(name),
                );
                if let Some(scene_id) = world.get::<SceneId>(id) {
                    panel = panel.child(
                        div()
                            .px(px(16.))
                            .pb(px(10.))
                            .child(field("Scene ID", scene_id.0.to_string())),
                    );
                }
                if let Some(t) = world.get::<Transform>(id) {
                    panel = panel.child(line().child(icon(AXES, MUTED)).child("Transform"));
                    let (x, y, z) = t.rotation.to_euler(glam::EulerRot::XYZ);
                    for ((tool, ids), (label, values)) in
                        Tool::ALL.into_iter().zip(FIELD_IDS).zip([
                            ("Position", t.translation.to_array()),
                            (
                                "Rotation (deg)",
                                [x.to_degrees(), y.to_degrees(), z.to_degrees()],
                            ),
                            ("Scale", t.scale.to_array()),
                        ])
                    {
                        panel = panel.child(transform_row(self, cx, tool, label, ids, values));
                    }
                }
                if cube {
                    panel = panel.child(
                        div()
                            .mt(px(20.))
                            .px(px(14.))
                            .child(field("Prefab", "cube.prefab.ron")),
                    );
                }
            }
            Selection::Asset(file) => {
                let source = if file == "start.ron" {
                    super::SCENE
                } else {
                    super::PREFAB
                };
                panel = panel
                    .child(row().p(px(16.)).child(icon(FILE, ACCENT)).child(file))
                    .child(
                        div()
                            .px(px(16.))
                            .child(field("Size", format!("{} bytes", source.len()))),
                    )
                    .child(title("Source"))
                    .child(
                        div()
                            .id("source")
                            .overflow_y_scroll()
                            .flex_1()
                            .p(px(12.))
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(source),
                    );
            }
        }
        panel
    }

    fn viewport_surface(&self, view: Div) -> Div {
        if let Some(message) = &self.error {
            view.child(div().p(px(20.)).child(message.clone()))
        } else if let Some(display) = &self.display {
            match display {
                #[cfg(target_os = "macos")]
                ViewportDisplay::Surface(shared) => view.child(
                    gpui::surface(shared.pixel_buffer().clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                ),
                ViewportDisplay::Image(frame) => view.child(
                    img(frame.clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                ),
            }
        } else {
            view.child(div().p(px(20.)).child("Preparing viewport…"))
        }
    }

    fn center(&self, cx: &mut Context<Self>) -> Div {
        let grabbing = self.drag.is_some()
            || self
                .controls
                .edit
                .as_ref()
                .is_some_and(|e| !matches!(e.input, Input::Field(_)));
        let view = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(0x15_1e_2b))
            .when(grabbing, gpui::Styled::cursor_grabbing)
            .when(
                !grabbing && self.controls.hover.is_some(),
                gpui::Styled::cursor_pointer,
            )
            .when(
                !grabbing && self.controls.hover.is_none(),
                gpui::Styled::cursor_crosshair,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.press_view(e.position);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if this.controls.edit.is_none() {
                        this.controls.hover = None;
                        this.drag = Some(e.position);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.cancel();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button.is_none() && this.drag.is_none() && this.hover_view(e.position)
                {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                if this.controls.edit.is_some() {
                    return;
                }
                let delta = f32::from(e.delta.pixel_delta(px(20.)).y);
                this.camera.distance =
                    (this.camera.distance * (-delta * 0.003).exp()).clamp(1.7, 16.);
                cx.notify();
            }));
        let view = self.overlay(self.viewport_surface(view));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                line()
                    .child(icon(CUBE, ACCENT))
                    .child(self.tools(cx))
                    .child(spacer())
                    .when(self.extent.x > 520., |s| {
                        s.child(div().text_color(rgb(MUTED)).child("Perspective"))
                    }),
            )
            .child(view)
    }

    fn divider(side: Side, cx: &mut Context<Self>) -> Div {
        div()
            .w(px(DIVIDER))
            .flex_none()
            .bg(rgb(PANEL))
            .cursor_col_resize()
            .hover(|s| s.bg(rgb(ACCENT)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    this.drag = None;
                    this.resizing = Some(side);
                }),
            )
    }

    fn handle_mouse_move(&mut self, e: &MouseMoveEvent, window: &Window) -> bool {
        if self.controls.edit.is_some() {
            let snap_mod = e.modifiers.control || e.modifiers.platform;
            return self.motion(e.position, snap_mod);
        }
        if e.pressed_button == Some(MouseButton::Middle) {
            if let Some(last) = self.drag {
                let dx = f32::from(e.position.x - last.x);
                let dy = f32::from(e.position.y - last.y);
                if e.modifiers.shift {
                    self.camera.pan(dx, dy, self.extent.x, self.extent.y);
                } else {
                    self.camera.yaw -= dx * 0.008;
                    self.camera.pitch = (self.camera.pitch + dy * 0.008).clamp(0.04, 1.5);
                }
                self.drag = Some(e.position);
                return true;
            }
            return false;
        }
        let mut changed = self.drag.take().is_some();
        if e.pressed_button != Some(MouseButton::Left) {
            self.resizing = None;
            return changed;
        }
        if let Some(side) = self.resizing {
            let x = f32::from(e.position.x);
            match side {
                Side::Left => self.left = x.clamp(190., 320.),
                Side::Right => {
                    self.right = (f32::from(window.viewport_size().width) - x).clamp(250., 360.);
                }
            }
            changed = true;
        }
        changed
    }

    pub fn layout(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_1().min_h_0();
        if self.panels {
            body = body
                .child(self.browser(cx))
                .child(Self::divider(Side::Left, cx));
        }
        body = body.child(self.center(cx));
        if self.panels {
            body = body
                .child(Self::divider(Side::Right, cx))
                .child(self.inspector(cx));
        }
        let status = row()
            .flex_none()
            .h(px(28.))
            .px(px(14.))
            .text_size(px(11.))
            .text_color(rgb(MUTED))
            .bg(rgb(0x14_17_1d))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(self.status())
            .child(spacer())
            .child(
                div()
                    .rounded_full()
                    .size(px(6.))
                    .bg(rgb(if self.error.is_some() {
                        0xf3_8e_92
                    } else {
                        ACCENT
                    })),
            )
            .child(self.viewport.adapter.clone());
        div()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&self.focus)
            .bg(rgb(PANEL))
            .text_color(rgb(0xe1_e6_ed))
            .text_size(px(13.))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this
                        .controls
                        .edit
                        .as_ref()
                        .is_some_and(|e| e.input == Input::Handle)
                    {
                        this.commit();
                        cx.notify();
                    }
                    this.resizing = None;
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                if this.handle_mouse_move(e, window) {
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let repeat = !event.is_held || event.keystroke.key == "backspace";
                if repeat && this.key(event, window) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(self.toolbar(cx))
            .child(body)
            .child(status)
    }
}
