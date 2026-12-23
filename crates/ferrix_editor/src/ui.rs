use super::{Editor, MouseButton, Name, SceneId, Selection, Transform, ViewportDisplay};
use crate::transform::{Constraint, Input, Tool};
use gpui::{
    Div, FontWeight, KeyDownEvent, KeyUpEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, ScrollEvent, Window, div, img, prelude::*, px, rgb, svg,
};
pub const DIVIDER: f32 = 4.;
#[derive(Clone, Copy)]
pub enum Side {
    Left,
    Right,
    Bottom,
}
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

const LOGO: &[u8] = svg_icon!("M12 2.5 21 7.5 12 12.5 3 7.5z M3 7.5v9l9 5v-9 M12 17l7.5-4.2");
const CUBE: &[u8] = svg_icon!("M12 2 3 7v10l9 5 9-5V7z M3 7l9 5 9-5M12 12v10");
const FOLDER: &[u8] =
    svg_icon!("M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z");
const LAYERS: &[u8] = svg_icon!("M12 2 2 7l10 5 10-5-10-5z M2 17l10 5 10-5 M2 12l10 5 10-5");
const FILE: &[u8] = svg_icon!("M5 3h9l5 5v13H5z M14 3v6h5 M9 13h6 M9 17h4");
const PANEL_ICON: &[u8] = svg_icon!("M3 4h18v16H3z M8 4v16 M16 4v16");
const PLAY: &[u8] = svg_icon!("M6 4v16l13-8z");
const PAUSE: &[u8] = svg_icon!("M8 5v14 M16 5v14");
const AXES: &[u8] =
    svg_icon!("M12 12V2m-3 3 3-3 3 3M12 12l9 5m-1-4 1 4-4 1M12 12l-9 5m1-4-1 4 4 1");
const CHEVRON_DOWN: &[u8] = svg_icon!("M6 9l6 6 6-6");
const CHEVRON_UP: &[u8] = svg_icon!("M18 15l-6-6-6 6");
const CHEVRON_RIGHT: &[u8] = svg_icon!("M9 6l6 6-6 6");
const UNDO_ICON: &[u8] = svg_icon!("M9 14L4 9l5-5 M4 9h10.5a5.5 5.5 0 0 1 0 11H11");
const REDO_ICON: &[u8] = svg_icon!("M15 14l5-5-5-5 M20 9H9.5a5.5 5.5 0 0 0 0 11H13");
const CONSOLE_ICON: &[u8] = svg_icon!("M4 17l6-6-6-6 M12 19h8");
const SEARCH_ICON: &[u8] = svg_icon!("M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16z M21 21l-4.35-4.35");
const FRAME_ICON: &[u8] = svg_icon!(
    "M4 9V5a1 1 0 0 1 1-1h4 M20 9V5a1 1 0 0 0-1-1h-4 M4 15v4a1 1 0 0 0 1 1h4 M20 15v4a1 1 0 0 1-1 1h-4 M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z"
);
const SETTINGS_ICON: &[u8] = svg_icon!(
    "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"
);
const TIMELINE_ICON: &[u8] =
    svg_icon!("M3 6h18v12H3z M7 6v12 M17 6v12 M3 10h4 M17 10h4 M3 14h4 M17 14h4");
const EXPORT_ICON: &[u8] =
    svg_icon!("M12 3v12 M8 7l4-4 4 4 M4 15v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4");
const OPEN_ICON: &[u8] =
    svg_icon!("M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v1H3z M3 10h18l-2 9H5z");
const PREFAB_ICON: &[u8] = svg_icon!("M12 2l9 5-9 5-9-5 9-5z M3 12l9 5 9-5 M3 17l9 5 9-5");
const SCENE_ICON: &[u8] = svg_icon!("M4 6h16v12H4z M4 10h16 M8 6l2 4 M14 6l2 4");
const LIGHT_ICON: &[u8] = svg_icon!(
    "M12 2v2 M12 20v2 M4.93 4.93l1.41 1.41 M17.66 17.66l1.41 1.41 M2 12h2 M20 12h2 M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8z"
);
const AUDIO_ICON: &[u8] = svg_icon!(
    "M11 5L6 9H2v6h4l5 4V5z M15.54 8.46a5 5 0 0 1 0 7.07 M19.07 4.93a10 10 0 0 1 0 14.14"
);
const NAV_ICON: &[u8] = svg_icon!(
    "M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20z M16.24 7.76l-2.12 6.36-6.36 2.12 2.12-6.36z"
);
const CODE_ICON: &[u8] = svg_icon!("M8 9l-4 3 4 3 M16 9l4 3-4 3 M13 6l-2 12");
const PLUS_ICON: &[u8] = svg_icon!("M12 5v14 M5 12h14");
const CLOSE_ICON: &[u8] = svg_icon!("M18 6L6 18 M6 6l12 12");
const SAVE_ICON: &[u8] = svg_icon!(
    "M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z M17 21v-8H7v8 M7 3v5h8"
);

fn icon_sm(data: &'static [u8], color: u32) -> impl IntoElement {
    svg().data(data).size(px(14.)).text_color(rgb(color))
}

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
fn line(theme: crate::workspace::Palette) -> Div {
    row()
        .h(px(40.))
        .px(px(14.))
        .flex_none()
        .bg(rgb(theme.panel))
        .border_b_1()
        .border_color(rgb(theme.border))
}
fn title(theme: crate::workspace::Palette, text: &'static str) -> Div {
    row()
        .h(px(36.))
        .px(px(14.))
        .flex_none()
        .text_size(px(12.))
        .text_color(rgb(theme.text))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}
fn spacer() -> Div {
    div().flex_1()
}
fn field(theme: crate::workspace::Palette, label: &'static str, value: impl IntoElement) -> Div {
    row()
        .justify_between()
        .h(px(32.))
        .child(div().text_color(rgb(theme.muted)).child(label))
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
        fields =
            fields.child(
                row()
                    .id(id)
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(editor.workspace.palette.border)))
                    .when(active.is_some(), |s| {
                        s.border_1()
                            .border_color(rgb(editor.workspace.palette.accent))
                    })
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
                    .gap(px(3.))
                    .rounded(px(6.))
                    .bg(rgb(0x1c_1c_22))
                    .border_1()
                    .border_color(rgb(if active.is_some() {
                        editor.workspace.palette.accent
                    } else {
                        0x27_27_2f
                    }))
                    .px(px(5.))
                    .h(px(26.))
                    .text_size(px(11.))
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(color))
                            .child(axis),
                    )
                    .child(div().overflow_hidden().whitespace_nowrap().child(
                        active.map_or_else(|| format!("{v:.2}"), |e| format!("{}|", e.number)),
                    )),
            );
    }

    div()
        .pt(px(8.))
        .px(px(12.))
        .child(
            div()
                .mb(px(4.))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(editor.workspace.palette.muted))
                .child(label),
        )
        .child(fields)
}

impl Editor {
    fn transport_bar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let seg = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .rounded(px(6.))
                .px(px(10.))
                .py(px(3.))
                .text_size(px(11.5))
                .whitespace_nowrap()
                .when(active, |s| {
                    s.bg(rgb(theme.accent))
                        .text_color(rgb(0xff_ff_ff))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!active, |s| {
                    s.text_color(rgb(theme.muted))
                        .hover(|s| s.text_color(rgb(theme.text)))
                })
                .child(label)
        };
        row()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(9.))
            .bg(rgb(theme.panel))
            .border_1()
            .border_color(rgb(theme.border))
            .child(
                seg(
                    "top-3d",
                    "Scene",
                    !self.canvas_mode && !self.code_mode && !self.material_mode,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cancel();
                    this.canvas.cancel_drag();
                    this.material_graph.cancel_drag();
                    this.canvas_mode = false;
                    this.code_mode = false;
                    this.material_mode = false;
                    cx.notify();
                })),
            )
            .child(
                seg("top-ui", "UI", self.canvas_mode).on_click(cx.listener(|this, _, _, cx| {
                    this.cancel();
                    this.canvas.cancel_drag();
                    this.material_graph.cancel_drag();
                    this.canvas_mode = true;
                    this.code_mode = false;
                    this.material_mode = false;
                    cx.notify();
                })),
            )
            .child(
                seg("top-code", "Code", self.code_mode).on_click(cx.listener(|this, _, _, cx| {
                    this.cancel();
                    this.canvas.cancel_drag();
                    this.material_graph.cancel_drag();
                    this.canvas_mode = false;
                    this.code_mode = true;
                    this.material_mode = false;
                    cx.notify();
                })),
            )
            .child(
                seg("top-materials", "Materials", self.material_mode).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.cancel();
                        this.canvas.cancel_drag();
                        this.material_graph.cancel_drag();
                        this.canvas_mode = false;
                        this.code_mode = false;
                        this.material_mode = true;
                        cx.notify();
                    },
                )),
            )
    }

    fn play_btn(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let running = self.is_play_active();
        div()
            .id("play")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .cursor_pointer()
            .h(px(28.))
            .rounded(px(7.))
            .px(px(10.))
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .when(running, |s| {
                s.bg(rgb(0xe1_1d_48))
                    .text_color(rgb(0xff_ff_ff))
                    .hover(|s| s.bg(rgb(0xf4_3f_5e)))
            })
            .when(!running, |s| {
                s.bg(rgb(0x16_a3_4a))
                    .text_color(rgb(0xff_ff_ff))
                    .hover(|s| s.bg(rgb(0x22_c5_5e)))
            })
            .child(icon_sm(if running { PAUSE } else { PLAY }, 0xff_ff_ff))
            .child(if running { "Stop" } else { "Play" })
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_play_game();
                cx.notify();
            }))
    }

    fn toolbar_btn(&self, id: &'static str, svg_bytes: &'static [u8]) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        row()
            .id(id)
            .flex_none()
            .cursor_pointer()
            .h(px(28.))
            .px(px(8.))
            .gap(px(5.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(theme.border))
            .bg(rgb(theme.panel))
            .text_size(px(11.5))
            .text_color(rgb(theme.muted))
            .whitespace_nowrap()
            .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
            .child(icon_sm(svg_bytes, theme.muted))
    }

    #[allow(clippy::too_many_lines)]
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        row()
            .h(px(44.))
            .flex_none()
            .overflow_hidden()
            .bg(rgb(theme.chrome))
            .px(px(12.))
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(0x1b_1b_21))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(7.))
                    .bg(rgb(0x18_22_34))
                    .border_1()
                    .border_color(rgb(0x28_3b_5e))
                    .child(icon_sm(LOGO, 0x38_bd_f8)),
            )
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(14.))
                    .whitespace_nowrap()
                    .child("Ferrix"),
            )
            .child(
                row()
                    .id("project-pill")
                    .flex_none()
                    .max_w(px(140.))
                    .overflow_hidden()
                    .cursor_pointer()
                    .ml(px(4.))
                    .rounded(px(7.))
                    .bg(rgb(theme.panel))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .px(px(9.))
                    .h(px(26.))
                    .text_size(px(11.5))
                    .text_color(rgb(theme.text))
                    .whitespace_nowrap()
                    .hover(|s| s.bg(rgb(theme.bar)))
                    .child(self.project_name.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let root = this.project_root.clone();
                        #[cfg(target_os = "macos")]
                        let _ = std::process::Command::new("open")
                            .arg("-R")
                            .arg(&root)
                            .spawn();
                        #[cfg(target_os = "windows")]
                        let _ = std::process::Command::new("explorer").arg(&root).spawn();
                        #[cfg(all(unix, not(target_os = "macos")))]
                        let _ = std::process::Command::new("xdg-open").arg(&root).spawn();
                        this.controls.notice = format!("Revealed {}", root.display());
                        cx.notify();
                    })),
            )
            .child(spacer())
            .child(self.transport_bar(cx))
            .child(self.play_btn(cx))
            .child(spacer())
            .child(
                row()
                    .flex_none()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(7.))
                    .bg(rgb(theme.panel))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .id("top-undo")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(6.))
                            .py(px(4.))
                            .hover(|s| s.bg(rgb(theme.bar)))
                            .child(icon_sm(UNDO_ICON, theme.muted))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.history(false);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("top-redo")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(6.))
                            .py(px(4.))
                            .hover(|s| s.bg(rgb(theme.bar)))
                            .child(icon_sm(REDO_ICON, theme.muted))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.history(true);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                self.toolbar_btn("open-doc", OPEN_ICON)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_modal = !this.open_modal;
                        this.settings_open = false;
                        this.export_mgr.close_dialog();
                        cx.notify();
                    })),
            )
            .child(
                self.toolbar_btn("save", SAVE_ICON)
                    .child("Save")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save();
                        cx.notify();
                    })),
            )
            .child(
                row()
                    .id("export-open")
                    .flex_none()
                    .cursor_pointer()
                    .h(px(28.))
                    .px(px(9.))
                    .gap(px(5.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(if self.export_mgr.open {
                        theme.accent
                    } else {
                        theme.border
                    }))
                    .bg(rgb(if self.export_mgr.open {
                        theme.accent
                    } else {
                        theme.panel
                    }))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if self.export_mgr.open {
                        0xff_ff_ff
                    } else {
                        theme.text
                    }))
                    .whitespace_nowrap()
                    .hover(|s| {
                        s.bg(rgb(if self.export_mgr.open {
                            0x3b_82_f6
                        } else {
                            theme.bar
                        }))
                    })
                    .child(icon_sm(
                        EXPORT_ICON,
                        if self.export_mgr.open {
                            0xff_ff_ff
                        } else {
                            0x60_a5_fa
                        },
                    ))
                    .child("Export…")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.export_mgr.open {
                            this.export_mgr.close_dialog();
                        } else {
                            this.open_export_modal();
                        }
                        cx.notify();
                    })),
            )
            .child(
                self.toolbar_btn("settings-btn", SETTINGS_ICON)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings_open = !this.settings_open;
                        this.open_modal = false;
                        this.export_mgr.close_dialog();
                        cx.notify();
                    })),
            )
            .child(self.toolbar_btn("panels", PANEL_ICON).on_click(cx.listener(
                |this, _, _, cx| {
                    this.panels = !this.panels;
                    cx.notify();
                },
            )))
    }

    #[allow(clippy::too_many_lines)]
    fn item(
        &self,
        row_idx: usize,
        label: gpui::SharedString,
        selection: Selection,
        svg_bytes: &'static [u8],
        icon_color: u32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.selection == Some(selection);
        let theme = self.workspace.palette;
        let is_entity = matches!(selection, Selection::Entity(_));
        row()
            .id(("entity-row", row_idx))
            .mx(px(6.))
            .px(px(8.))
            .h(px(27.))
            .gap(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .overflow_hidden()
            .when(active, |s| {
                s.bg(rgb(0x23_23_2a))
                    .border_1()
                    .border_color(rgb(0x32_32_3d))
                    .text_color(rgb(theme.text))
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!active, |s| {
                s.text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
            })
            .child(icon_sm(
                svg_bytes,
                if active { 0x38_bd_f8 } else { icon_color },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .child(label),
            )
            .when(active && is_entity, |r| {
                r.child(
                    row()
                        .flex_none()
                        .gap(px(2.))
                        .child(
                            div()
                                .id(("row-focus", row_idx))
                                .cursor_pointer()
                                .rounded(px(4.))
                                .px(px(4.))
                                .py(px(1.))
                                .text_size(px(10.))
                                .text_color(rgb(theme.muted))
                                .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                                .child("F")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.focus_selected();
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(("row-dup", row_idx))
                                .cursor_pointer()
                                .rounded(px(4.))
                                .px(px(4.))
                                .py(px(1.))
                                .text_size(px(10.))
                                .text_color(rgb(theme.muted))
                                .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                                .child("+")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.duplicate_selected();
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(("row-del", row_idx))
                                .cursor_pointer()
                                .rounded(px(4.))
                                .px(px(4.))
                                .py(px(1.))
                                .text_size(px(10.))
                                .text_color(rgb(0xf8_71_71))
                                .hover(|s| s.bg(rgb(0x3a_18_20)))
                                .child("×")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_selected_entity();
                                    cx.notify();
                                })),
                        ),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cancel();
                this.context_menu = None;
                this.renaming_entity = None;
                this.filtering_hierarchy = false;
                this.timeline_focused = false;
                this.selection = Some(selection);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    if let Selection::Entity(entity) = selection {
                        this.selection = Some(selection);
                        this.context_menu = Some(super::ContextMenu {
                            position: e.position,
                            target: super::ContextTarget::Entity(entity),
                        });
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn browser(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let tree = ferrix_core::hierarchy::hierarchy_tree(&self.scene.world);
        let filter_lower = self.hierarchy_filter.trim().to_ascii_lowercase();
        let total_count = tree.len();

        let mut list = div().flex().flex_col().flex_none().pb(px(8.)).child(
            row()
                .id("root")
                .cursor_pointer()
                .px(px(10.))
                .h(px(28.))
                .gap(px(5.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(theme.text))
                .child(icon_sm(
                    if self.expanded {
                        CHEVRON_DOWN
                    } else {
                        CHEVRON_RIGHT
                    },
                    theme.muted,
                ))
                .child(icon_sm(LAYERS, 0x38_bd_f8))
                .child(self.project_name.clone())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.expanded = !this.expanded;
                    cx.notify();
                })),
        );

        if self.expanded {
            for (row_idx, (entity, depth)) in tree.into_iter().enumerate() {
                let raw_name = self
                    .scene
                    .world
                    .get::<Name>(entity)
                    .map_or_else(|| "Entity".to_owned(), |n| n.0.clone());
                if !filter_lower.is_empty()
                    && !raw_name.to_ascii_lowercase().contains(&filter_lower)
                {
                    continue;
                }
                let label = if depth > 0 {
                    gpui::SharedString::from(format!("└ {raw_name}"))
                } else {
                    gpui::SharedString::from(raw_name)
                };
                #[allow(clippy::cast_precision_loss)]
                let indent = 8. + (depth.min(6) as f32) * 12.;
                let (entity_icon, icon_color) =
                    if self.scene.world.get::<super::PointLight>(entity).is_some() {
                        (LIGHT_ICON, 0xfb_bf_24)
                    } else if self
                        .scene
                        .world
                        .get::<ferrix_audio::Emitter>(entity)
                        .is_some()
                    {
                        (AUDIO_ICON, 0x34_d3_99)
                    } else if self
                        .scene
                        .world
                        .get::<ferrix_nav::NavAgent>(entity)
                        .is_some()
                    {
                        (NAV_ICON, 0xa7_8b_fa)
                    } else if self.scene.cube == Some(entity)
                        || self
                            .scene
                            .world
                            .get::<ferrix_render::scene::MeshAsset>(entity)
                            .is_some()
                    {
                        (CUBE, theme.muted)
                    } else {
                        (AXES, theme.muted)
                    };
                list = list.child(div().pl(px(indent)).child(self.item(
                    row_idx,
                    label,
                    Selection::Entity(entity),
                    entity_icon,
                    icon_color,
                    cx,
                )));
            }
        }

        let filter_bar = row()
            .id("hierarchy-filter")
            .cursor_text()
            .mx(px(8.))
            .mb(px(6.))
            .px(px(8.))
            .h(px(26.))
            .gap(px(5.))
            .rounded(px(7.))
            .bg(rgb(theme.chrome))
            .border_1()
            .border_color(rgb(if self.filtering_hierarchy {
                theme.accent
            } else {
                theme.border
            }))
            .text_size(px(11.))
            .child(icon_sm(SEARCH_ICON, theme.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(if self.hierarchy_filter.is_empty() {
                        theme.muted
                    } else {
                        theme.text
                    }))
                    .child(if self.filtering_hierarchy {
                        format!("{}|", self.hierarchy_filter)
                    } else if self.hierarchy_filter.is_empty() {
                        "Filter entities…".to_owned()
                    } else {
                        self.hierarchy_filter.clone()
                    }),
            )
            .when(!self.hierarchy_filter.is_empty(), |r| {
                r.child(
                    div()
                        .id("hierarchy-filter-clear")
                        .cursor_pointer()
                        .px(px(3.))
                        .rounded(px(4.))
                        .text_size(px(10.))
                        .text_color(rgb(theme.muted))
                        .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
                        .child("×")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_, _, _, cx| cx.stop_propagation()),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.hierarchy_filter.clear();
                            this.filtering_hierarchy = false;
                            cx.notify();
                        })),
                )
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.filtering_hierarchy = true;
                this.timeline_focused = false;
                cx.notify();
            }));

        div()
            .flex()
            .flex_col()
            .w(px(self.left))
            .flex_none()
            .rounded(px(12.))
            .overflow_hidden()
            .bg(rgb(theme.panel))
            .border_1()
            .border_color(rgb(theme.border))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.context_menu = Some(super::ContextMenu {
                        position: e.position,
                        target: super::ContextTarget::SceneEmpty,
                    });
                    cx.notify();
                }),
            )
            .child(
                row()
                    .h(px(34.))
                    .px(px(12.))
                    .flex_none()
                    .justify_between()
                    .child(
                        row()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Hierarchy"),
                            )
                            .child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(5.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(10.))
                                    .text_color(rgb(theme.muted))
                                    .child(total_count.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .id("scene-add-entity")
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(11.))
                            .text_color(rgb(theme.text))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child("+ Add")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.spawn_entity();
                                cx.notify();
                            })),
                    ),
            )
            .child(filter_bar)
            .child(
                div()
                    .id("hierarchy-tree")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn menu_item(
        &self,
        id: &'static str,
        label: &'static str,
        danger: bool,
    ) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        div()
            .id(id)
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(10.))
            .py(px(6.))
            .text_size(px(12.))
            .text_color(rgb(if danger { 0xf8_71_71 } else { theme.text }))
            .hover(move |s| s.bg(rgb(if danger { 0x3a_18_20 } else { theme.bar })))
            .child(label)
    }

    fn entity_menu_items(
        &self,
        mut box_el: Div,
        _entity: ferrix_core::Entity,
        cx: &mut Context<Self>,
    ) -> Div {
        box_el = box_el
            .child(
                self.menu_item("ctx-rename", "Rename  (F2)", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        this.start_rename_selected();
                        cx.notify();
                    })),
            )
            .child(
                self.menu_item("ctx-focus", "Focus Camera  (F)", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        this.focus_selected();
                        cx.notify();
                    })),
            )
            .child(
                self.menu_item("ctx-dup", "Duplicate  (⌘D)", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        this.duplicate_selected();
                        cx.notify();
                    })),
            )
            .child(
                self.menu_item("ctx-reset", "Reset Transform", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        this.reset_selected_transform();
                        cx.notify();
                    })),
            )
            .child(
                self.menu_item("ctx-add", "+ Add Entity", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        this.spawn_entity();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .h(px(1.))
                    .my(px(2.))
                    .bg(rgb(self.workspace.palette.border)),
            )
            .child(
                self.menu_item("ctx-del", "Delete  (Del)", true)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        this.delete_selected_entity();
                        cx.notify();
                    })),
            );
        box_el
    }

    #[allow(clippy::too_many_lines)]
    fn context_menu_overlay(&self, menu: &super::ContextMenu, cx: &mut Context<Self>) -> Div {
        let win_w = f32::from(self.window_size.width).max(300.);
        let win_h = f32::from(self.window_size.height).max(300.);
        let pos_x = f32::from(menu.position.x).clamp(8., (win_w - 196.).max(8.));
        let pos_y = f32::from(menu.position.y).clamp(8., (win_h - 240.).max(8.));
        let mut box_el = div()
            .absolute()
            .left(px(pos_x))
            .top(px(pos_y))
            .w(px(184.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(rgb(0x18_18_1e))
            .border_1()
            .border_color(rgb(0x2f_2f_3a))
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            );

        box_el =
            match menu.target {
                super::ContextTarget::Entity(entity) => self.entity_menu_items(box_el, entity, cx),
                super::ContextTarget::Asset(idx) => {
                    let is_folder = self
                        .assets
                        .get(idx)
                        .is_some_and(|a| a.kind == super::AssetKind::Folder);
                    let mut m = box_el;
                    if !is_folder {
                        m = m.child(
                            self.menu_item("ctx-place-a", "Place in Scene", false)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.context_menu = None;
                                    this.spawn_asset_at(idx, glam::Vec3::new(0.0, 1.0, 0.0));
                                    cx.notify();
                                })),
                        );
                    }
                    m.child(
                        self.menu_item("ctx-reveal-a", "Reveal in Finder", false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.context_menu = None;
                                this.reveal_asset(idx);
                                cx.notify();
                            })),
                    )
                    .child(
                        self.menu_item("ctx-del-a", "Delete from Disk", true)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.context_menu = None;
                                this.delete_asset(idx);
                                cx.notify();
                            })),
                    )
                }
                super::ContextTarget::SceneEmpty => {
                    box_el
                        .child(self.menu_item("ctx-add-box", "+ Cube", false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.spawn_primitive(super::MeshShape::Box);
                                cx.notify();
                            }),
                        ))
                        .child(self.menu_item("ctx-add-plane", "+ Plane", false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.spawn_primitive(super::MeshShape::Plane);
                                cx.notify();
                            }),
                        ))
                        .child(self.menu_item("ctx-add-cyl", "+ Cylinder", false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.spawn_primitive(super::MeshShape::Cylinder);
                                cx.notify();
                            }),
                        ))
                        .child(self.menu_item("ctx-add-sph", "+ Sphere", false).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.spawn_primitive(super::MeshShape::Sphere);
                                cx.notify();
                            }),
                        ))
                        .child(
                            self.menu_item("ctx-add-light", "+ Point Light", false)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.context_menu = None;
                                    this.spawn_point_light();
                                    cx.notify();
                                })),
                        )
                        .child(
                            self.menu_item("ctx-save-e", "Save Scene  (⌘S)", false)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.context_menu = None;
                                    this.save();
                                    cx.notify();
                                })),
                        )
                        .child(
                            self.menu_item("ctx-reset-cam", "Reset Camera", false)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.context_menu = None;
                                    this.reset();
                                    cx.notify();
                                })),
                        )
                }
            };
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .child(box_el)
    }
    fn section_header(
        &self,
        key: &'static str,
        label: &'static str,
        icon_bytes: Option<&'static [u8]>,
        active_dot: bool,
        trailing: Option<Div>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        let open = self.is_section_open(key);
        row()
            .id(key)
            .cursor_pointer()
            .h(px(34.))
            .px(px(12.))
            .gap(px(6.))
            .flex_none()
            .bg(rgb(theme.panel))
            .border_t_1()
            .border_b_1()
            .border_color(rgb(theme.border))
            .hover(|s| s.bg(rgb(theme.bar)))
            .justify_between()
            .child(
                row()
                    .gap(px(5.))
                    .min_w_0()
                    .overflow_hidden()
                    .child(icon_sm(
                        if open { CHEVRON_DOWN } else { CHEVRON_RIGHT },
                        theme.muted,
                    ))
                    .when_some(icon_bytes, |r, bytes| r.child(icon_sm(bytes, theme.muted)))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text))
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .when(active_dot, |r| {
                        r.child(div().size(px(5.)).rounded_full().bg(rgb(theme.accent)))
                    }),
            )
            .when_some(trailing, |r, el| {
                r.child(
                    div()
                        .flex_none()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_, _, _, cx| cx.stop_propagation()),
                        )
                        .child(el),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_inspector_section(key);
                cx.notify();
            }))
    }

    fn inspector(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div()
            .flex()
            .flex_col()
            .w(px(self.right))
            .flex_none()
            .rounded(px(12.))
            .overflow_hidden()
            .bg(rgb(self.workspace.palette.panel))
            .border_1()
            .border_color(rgb(self.workspace.palette.border))
            .child(title(self.workspace.palette, "Inspector"));
        if self.dcc.is_active() {
            let mut contents = div()
                .flex()
                .flex_col()
                .flex_none()
                .child(self.dcc_inspector_section(cx));
            if let Some(Selection::Entity(id)) = self.selection {
                contents = self.inspect_entity(contents, id, cx);
            }
            return panel.child(
                div()
                    .id("entity-inspector")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(contents),
            );
        }
        match self.selection {
            None => {
                panel = panel.child(
                    div()
                        .p(px(16.))
                        .text_size(px(12.))
                        .text_color(rgb(self.workspace.palette.muted))
                        .child("No entity selected. Click + Add in Scene to create one."),
                );
            }
            Some(Selection::Entity(id)) => {
                let contents = self.inspect_entity(div().flex().flex_col().flex_none(), id, cx);
                panel = panel.child(
                    div()
                        .id("entity-inspector")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(contents),
                );
            }
            Some(Selection::Asset(idx)) => {
                panel = self.inspect_asset(panel, idx, cx);
            }
        }
        panel
    }

    #[allow(clippy::too_many_lines)]
    fn inspect_asset(&self, mut panel: Div, idx: usize, cx: &mut Context<Self>) -> Div {
        let Some(asset) = self.assets.get(idx) else {
            return panel;
        };
        let theme = self.workspace.palette;
        let audio = asset.kind == super::AssetKind::Audio;
        let source = if audio {
            String::new()
        } else if asset.kind == super::AssetKind::Model {
            String::from("Place a self-contained GLB or drag it into the viewport.")
        } else {
            std::fs::read_to_string(&asset.path).unwrap_or_default()
        };
        let is_script = asset.kind == super::AssetKind::Script;
        panel = panel
            .child(
                row()
                    .p(px(16.))
                    .child(icon(
                        if asset.kind == super::AssetKind::Prefab {
                            CUBE
                        } else {
                            FILE
                        },
                        theme.accent,
                    ))
                    .child(asset.name.clone()),
            )
            .child(
                row()
                    .px(px(16.))
                    .pb(px(8.))
                    .gap(px(6.))
                    .child(
                        div()
                            .id("asset-place-btn")
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(8.))
                            .py(px(4.))
                            .bg(rgb(theme.accent))
                            .text_color(rgb(0xff_ff_ff))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .hover(|s| s.bg(rgb(0x60_a5_fa)))
                            .child(if is_script { "Attach" } else { "Place" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_script {
                                    this.attach_script_asset(idx);
                                } else {
                                    this.spawn_asset_at(idx, glam::Vec3::new(0.0, 1.0, 0.0));
                                }
                                cx.notify();
                            })),
                    )
                    .when(!audio, |r| {
                        r.child(
                            div()
                                .id("asset-edit-code")
                                .cursor_pointer()
                                .rounded(px(6.))
                                .px(px(8.))
                                .py(px(4.))
                                .bg(rgb(theme.bar))
                                .border_1()
                                .border_color(rgb(theme.border))
                                .text_size(px(11.))
                                .hover(|s| s.bg(rgb(theme.border)))
                                .child("Edit")
                                .on_click(cx.listener({
                                    let path = asset.path.clone();
                                    move |this, _, _, cx| {
                                        this.open_in_code_editor(&path);
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("asset-reveal-btn")
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(8.))
                            .py(px(4.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(11.))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child("Reveal")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reveal_asset(idx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("asset-del-btn")
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(8.))
                            .py(px(4.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(11.))
                            .text_color(rgb(0xf8_71_71))
                            .hover(|s| s.bg(rgb(0x3a_18_20)))
                            .child("Delete")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.delete_asset(idx);
                                cx.notify();
                            })),
                    ),
            )
            .child(div().px(px(16.)).child(field(
                theme,
                if audio { "Playback" } else { "Size" },
                if audio {
                    "3D emitter".into()
                } else {
                    format!("{} bytes", source.len())
                },
            )));
        if !source.is_empty() {
            panel = panel.child(title(theme, "Source")).child(
                div()
                    .id("source")
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .p(px(12.))
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child(source),
            );
        }
        panel
    }

    fn inspect_entity(
        &self,
        mut panel: Div,
        id: ferrix_core::Entity,
        cx: &mut Context<Self>,
    ) -> Div {
        let world = &self.scene.world;
        let name = world
            .get::<Name>(id)
            .map_or_else(|| "Entity".into(), |n| n.0.clone());
        let renaming = self
            .renaming_entity
            .as_ref()
            .filter(|(e, _)| *e == id)
            .map(|(_, d)| d.as_str());
        let cube = self.scene.cube == Some(id);
        let theme = self.workspace.palette;
        panel = panel.child(
            row()
                .id("insp-entity-name")
                .cursor_pointer()
                .p(px(14.))
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(icon(if cube { CUBE } else { AXES }, 0x38_bd_f8))
                .child(
                    div()
                        .flex_1()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .when(renaming.is_some(), |s| {
                            s.bg(rgb(theme.chrome))
                                .border_1()
                                .border_color(rgb(theme.accent))
                        })
                        .when(renaming.is_none(), |s| s.hover(|s| s.bg(rgb(theme.bar))))
                        .child(renaming.map_or(name, |d| format!("{d}|"))),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.start_rename_selected();
                    cx.notify();
                })),
        );
        if let Some(scene_id) = world.get::<SceneId>(id) {
            panel = panel.child(div().px(px(16.)).pb(px(6.)).child(field(
                theme,
                "Scene ID",
                scene_id.0.to_string(),
            )));
        }
        if let Some(t) = world.get::<Transform>(id) {
            panel = panel.child(self.section_header(
                "transform",
                "Transform",
                Some(AXES),
                false,
                None,
                cx,
            ));
            if self.is_section_open("transform") {
                let (x, y, z) = t.rotation.to_euler(glam::EulerRot::XYZ);
                for ((tool, ids), (label, values)) in Tool::ALL.into_iter().zip(FIELD_IDS).zip([
                    ("Position", t.translation.to_array()),
                    (
                        "Rotation (deg)",
                        [x.to_degrees(), y.to_degrees(), z.to_degrees()],
                    ),
                    ("Scale", t.scale.to_array()),
                ]) {
                    panel = panel.child(transform_row(self, cx, tool, label, ids, values));
                }
                panel = panel.child(div().h(px(6.)));
            }
        }
        panel
            .child(self.inspect_hierarchy(id, cx))
            .child(self.inspect_material(id, cx))
            .child(self.inspect_bmesh(id, cx))
            .child(self.inspect_physics(id, cx))
            .child(self.inspect_audio(id, cx))
            .child(self.inspect_nav_agent(id, cx))
            .child(self.inspect_animation(cx))
            .child(self.inspect_light(id, cx))
            .child(self.inspect_script(id, cx))
            .child(self.inspect_entity_actions(cx))
    }

    fn inspect_hierarchy(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let parent_label = self
            .scene
            .world
            .get::<ferrix_core::hierarchy::Parent>(id)
            .map_or_else(
                || "Root".to_owned(),
                |p| {
                    self.scene
                        .world
                        .query::<SceneId>()
                        .find(|(_, sid)| **sid == p.0)
                        .and_then(|(pe, _)| self.scene.world.get::<Name>(pe))
                        .map_or_else(|| format!("#{}", p.0.0), |n| n.0.clone())
                },
            );
        div().flex().flex_col().pt(px(8.)).child(
            line(theme).justify_between().child("Parent").child(
                div()
                    .id("insp-parent")
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(8.))
                    .py(px(4.))
                    .bg(rgb(theme.bar))
                    .text_size(px(11.))
                    .text_color(rgb(theme.text))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(parent_label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cycle_parent(id);
                        cx.notify();
                    })),
            ),
        )
    }

    fn inspect_bmesh(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        use crate::editing::BMeshAction;
        let theme = self.workspace.palette;
        let btn = |key: &'static str, label: &'static str, action: BMeshAction| {
            div()
                .id(key)
                .cursor_pointer()
                .rounded(px(5.))
                .px(px(6.))
                .py(px(4.))
                .bg(rgb(theme.bar))
                .text_size(px(10.))
                .hover(|s| s.bg(rgb(theme.border)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run_bmesh_action(id, action);
                    cx.notify();
                }))
        };
        let plugin_count = ferrix_hub::list_installed_plugins(&self.project_root).len();
        let open = self.is_section_open("bmesh");
        let mut sec = div().flex().flex_col().child(
            self.section_header(
                "bmesh",
                "B-Rep Modeling",
                Some(CUBE),
                plugin_count > 0,
                Some(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(theme.muted))
                        .child(format!("{plugin_count} WASM")),
                ),
                cx,
            ),
        );
        if open {
            sec = sec.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(btn("bm-subd", "Subdiv", BMeshAction::Subdivide))
                    .child(btn("bm-mir", "Mirror X", BMeshAction::MirrorX))
                    .child(btn("bm-uv", "UV", BMeshAction::UnwrapUv))
                    .child(btn("bm-usda", ".usda", BMeshAction::ExportUsda)),
            );
        }
        sec
    }

    fn inspect_nav_agent(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        use crate::editing::NavAction;
        let theme = self.workspace.palette;
        let agent = self.scene.world.get::<ferrix_nav::NavAgent>(id).copied();
        let button = |key: &'static str, text: String, action: NavAction| {
            div()
                .id(key)
                .cursor_pointer()
                .rounded(px(5.))
                .px(px(7.))
                .py(px(4.))
                .bg(rgb(theme.bar))
                .text_size(px(11.))
                .hover(|s| s.bg(rgb(theme.border)))
                .child(text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_nav_agent(id, action);
                    cx.notify();
                }))
        };
        let open = self.is_section_open("nav");
        let mut panel = div().flex().flex_col().child(self.section_header(
            "nav",
            "NavMesh AI",
            Some(NAV_ICON),
            agent.is_some(),
            Some(div().child(button(
                "nav-toggle",
                if agent.is_some() {
                    "Remove".into()
                } else {
                    "+ Add".into()
                },
                NavAction::Toggle,
            ))),
            cx,
        ));
        if open && let Some(a) = agent {
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(button(
                        "nav-chase",
                        if a.chase_player { "Chase" } else { "Target" }.into(),
                        NavAction::Chase,
                    ))
                    .child(button(
                        "nav-speed",
                        format!("{:.1} m/s", a.speed),
                        NavAction::Speed,
                    ))
                    .child(button(
                        "nav-stop",
                        format!("Stop {:.1}m", a.stopping_distance),
                        NavAction::StopDist,
                    )),
            );
        }
        panel
    }

    fn inspect_animation(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let open = self.is_section_open("anim");
        let timeline_active = self.bottom_open && self.bottom_tab == super::BottomTab::Timeline;
        let mut sec = div().flex().flex_col().child(self.section_header(
            "anim",
            "Animation",
            Some(TIMELINE_ICON),
            !self.anim_editor.clip.tracks.is_empty(),
            None,
            cx,
        ));
        if open {
            sec = sec.child(
                row()
                    .gap(px(4.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        div()
                            .id("insp-anim-key")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(4.))
                            .bg(rgb(theme.bar))
                            .text_size(px(11.))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child("+ Key")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_timeline_dock();
                                this.anim_capture_selected_key();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("insp-anim-open")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(4.))
                            .bg(rgb(theme.bar))
                            .text_size(px(11.))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child(if timeline_active { "Hide" } else { "Timeline" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_timeline_dock();
                                cx.notify();
                            })),
                    ),
            );
        }
        sec
    }

    #[allow(clippy::too_many_lines)]
    fn inspect_audio(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        use crate::editing::AudioAction;
        use ferrix_audio::{Emitter, ReverbZone};
        let theme = self.workspace.palette;
        let clip = self.scene.world.get::<Emitter>(id);
        let zone = self.scene.world.get::<ReverbZone>(id);
        let button = |key: &'static str, label: String, action: AudioAction| {
            div()
                .id(key)
                .cursor_pointer()
                .rounded(px(5.))
                .px(px(7.))
                .py(px(4.))
                .bg(rgb(theme.bar))
                .text_size(px(11.))
                .hover(|s| s.bg(rgb(theme.border)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_audio(id, action);
                    cx.notify();
                }))
        };
        let open = self.is_section_open("audio");
        let mut panel = div().flex().flex_col().child(self.section_header(
            "audio",
            "Spatial Audio",
            Some(AUDIO_ICON),
            clip.is_some() || zone.is_some(),
            Some(div().child(button(
                "audio-file",
                if clip.is_some() {
                    "Next".into()
                } else {
                    "+ Clip".into()
                },
                AudioAction::File,
            ))),
            cx,
        ));
        if !open {
            return panel;
        }
        if let Some(c) = clip {
            panel = panel
                .child(
                    div()
                        .px(px(12.))
                        .pt(px(6.))
                        .text_size(px(11.))
                        .text_color(rgb(theme.muted))
                        .child(c.file.display().to_string()),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .px(px(12.))
                        .pt(px(6.))
                        .child(button(
                            "audio-auto",
                            if c.autoplay { "Autoplay" } else { "Script" }.into(),
                            AudioAction::Autoplay,
                        ))
                        .child(button(
                            "audio-loop",
                            if c.looping { "Loop" } else { "Once" }.into(),
                            AudioAction::Loop,
                        ))
                        .child(button("audio-remove", "Remove".into(), AudioAction::Remove)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .px(px(12.))
                        .pt(px(6.))
                        .child(button(
                            "audio-volume",
                            format!("{:.0} dB", c.volume_db),
                            AudioAction::Volume,
                        ))
                        .child(button(
                            "audio-range",
                            format!("{:.0} m range", c.range),
                            AudioAction::Range,
                        )),
                );
        }
        panel.child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .px(px(12.))
                .py(px(8.))
                .child(button(
                    "reverb-toggle",
                    if zone.is_some() {
                        "Remove zone"
                    } else {
                        "+ Reverb zone"
                    }
                    .into(),
                    AudioAction::Zone,
                ))
                .when_some(zone, |s, z| {
                    s.child(button(
                        "reverb-mix",
                        format!("{:.0}% wet", z.mix * 100.),
                        AudioAction::Mix,
                    ))
                }),
        )
    }

    fn inspect_physics(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        use crate::physics::Action;
        use ferrix_physics::{Body, Joint, Motion};
        let theme = self.workspace.palette;
        let body = self.scene.world.get::<Body>(id);
        let joint = self.scene.world.get::<Joint>(id);
        let button = |key: &'static str, text: String, action: Action| {
            div()
                .id(key)
                .cursor_pointer()
                .rounded(px(5.))
                .px(px(7.))
                .py(px(4.))
                .bg(rgb(theme.bar))
                .text_size(px(11.))
                .hover(|s| s.bg(rgb(theme.border)))
                .child(text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    match this.scene.edit_physics(id, action) {
                        Ok(()) => {
                            this.controls.notice = "Physics updated".into();
                            this.auto_save_scene();
                        }
                        Err(msg) => this.controls.notice = msg.into(),
                    }
                    cx.notify();
                }))
        };
        let open = self.is_section_open("physics");
        let mut panel = div().flex().flex_col().child(self.section_header(
            "physics",
            "Physics",
            None,
            body.is_some(),
            Some(div().child(button(
                "motion",
                body.map_or_else(|| "Auto".into(), |b| format!("{:?}", b.motion)),
                Action::Motion,
            ))),
            cx,
        ));
        if open && let Some(b) = body.filter(|b| b.motion != Motion::Disabled) {
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .px(px(12.))
                    .pt(px(8.))
                    .gap(px(4.))
                    .child(button("collider", format!("{:?}", b.shape), Action::Shape))
                    .child(button(
                        "sensor",
                        if b.sensor { "Trigger" } else { "Solid" }.into(),
                        Action::Sensor,
                    )),
            );
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .px(px(12.))
                    .py(px(6.))
                    .gap(px(4.))
                    .child(button(
                        "joint-target",
                        joint.map_or_else(|| "+ Joint".into(), |j| format!("Target {}", j.target)),
                        Action::Target,
                    ))
                    .when_some(joint, |s, j| {
                        s.child(button("joint-kind", format!("{:?}", j.kind), Action::Kind))
                    }),
            );
        }
        panel
    }

    #[allow(clippy::too_many_lines)]
    fn inspect_material(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        const SWATCHES: [([f32; 3], u32); 8] = [
            ([0.16, 0.18, 0.21], 0x29_2e_36),
            ([0.42, 0.45, 0.50], 0x6b_72_80),
            ([0.22, 0.62, 0.88], 0x38_9e_e0),
            ([0.92, 0.64, 0.18], 0xeb_a3_2e),
            ([0.90, 0.20, 0.18], 0xe6_33_2e),
            ([0.20, 0.78, 0.48], 0x33_c7_7a),
            ([0.55, 0.40, 0.88], 0x8c_66_e0),
            ([0.94, 0.94, 0.96], 0xf0_f0_f5),
        ];
        let theme = self.workspace.palette;
        let vis = self
            .scene
            .world
            .get::<super::Visual>(id)
            .copied()
            .unwrap_or_default();
        let mesh = self.scene.world.get::<ferrix_render::scene::MeshAsset>(id);
        let mut shapes = row().gap(px(4.)).px(px(14.)).pt(px(6.));
        for (i, shape) in super::MeshShape::ALL.into_iter().enumerate() {
            let active = mesh.is_none() && vis.shape == shape;
            shapes = shapes.child(
                div()
                    .id(("insp-shape", i))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(10.))
                    .when(active, |s| {
                        s.bg(rgb(theme.accent))
                            .text_color(rgb(0xff_ff_ff))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |s| {
                        s.bg(rgb(theme.bar))
                            .text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    })
                    .child(shape.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_selected_shape(shape);
                        cx.notify();
                    })),
            );
        }
        let mut swatches = row().gap(px(5.)).px(px(14.)).pt(px(8.));
        for (i, (col, hex)) in SWATCHES.into_iter().enumerate() {
            swatches = swatches.child(
                div()
                    .id(("insp-color", i))
                    .cursor_pointer()
                    .size(px(18.))
                    .rounded(px(5.))
                    .bg(rgb(hex))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_selected_color(col);
                        cx.notify();
                    })),
            );
        }
        let open = self.is_section_open("material");
        let mut sec = div().flex().flex_col().child(self.section_header(
            "material",
            "Material",
            Some(CUBE),
            mesh.is_some() || self.material_preview.enabled,
            None,
            cx,
        ));
        if !open {
            return sec;
        }
        sec = sec
            .when_some(mesh, |s, m| {
                s.child(
                    div()
                        .px(px(12.))
                        .pt(px(6.))
                        .text_size(px(11.))
                        .text_color(rgb(theme.muted))
                        .child(m.file.display().to_string()),
                )
            })
            .child(shapes)
            .child(swatches)
            .child(
                row()
                    .px(px(12.))
                    .pt(px(8.))
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child(format!("Emissive {:.1}", vis.emissive)),
                    )
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                div()
                                    .id("insp-em-minus")
                                    .cursor_pointer()
                                    .rounded(px(5.))
                                    .px(px(7.))
                                    .py(px(1.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(11.))
                                    .child("-")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adjust_selected_emissive(-0.4);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("insp-em-plus")
                                    .cursor_pointer()
                                    .rounded(px(5.))
                                    .px(px(7.))
                                    .py(px(1.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(11.))
                                    .child("+")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adjust_selected_emissive(0.4);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .px(px(12.))
                    .py(px(8.))
                    .gap(px(4.))
                    .child(
                        div()
                            .id("insp-mat-live")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(3.))
                            .text_size(px(10.))
                            .whitespace_nowrap()
                            .when(self.material_preview.enabled, |s| {
                                s.bg(rgb(theme.accent))
                                    .text_color(rgb(0xff_ff_ff))
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!self.material_preview.enabled, |s| {
                                s.bg(rgb(theme.bar))
                                    .text_color(rgb(theme.muted))
                                    .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            })
                            .child(if self.material_preview.enabled {
                                "WGSL: On"
                            } else {
                                "WGSL: Off"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_material_preview();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("insp-mat-scope")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(3.))
                            .bg(rgb(theme.bar))
                            .text_size(px(10.))
                            .text_color(rgb(theme.text))
                            .whitespace_nowrap()
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child(self.material_preview.target.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_material_preview_target();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("insp-mat-edit")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(3.))
                            .bg(rgb(theme.bar))
                            .text_size(px(10.))
                            .text_color(rgb(theme.muted))
                            .whitespace_nowrap()
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            .child("Graph")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.material_mode = true;
                                this.canvas_mode = false;
                                this.code_mode = false;
                                cx.notify();
                            })),
                    ),
            )
            .child({
                let bound = self
                    .scene
                    .world
                    .get::<ferrix_scene::MaterialSlots>(id)
                    .and_then(|s| s.slot(0))
                    .map(str::to_owned);
                let slot_label = bound.as_deref().map_or_else(
                    || "Slot: Default PBR".to_owned(),
                    |p| {
                        std::path::Path::new(p)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(p)
                            .to_owned()
                    },
                );
                row()
                    .px(px(12.))
                    .pb(px(6.))
                    .gap(px(4.))
                    .child(
                        div()
                            .id("insp-mat-slot")
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(3.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(if bound.is_some() {
                                theme.accent
                            } else {
                                theme.border
                            }))
                            .text_size(px(10.))
                            .text_color(rgb(if bound.is_some() {
                                theme.text
                            } else {
                                theme.muted
                            }))
                            .truncate()
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            .child(slot_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cycle_entity_material_slot();
                                cx.notify();
                            })),
                    )
                    .when(bound.is_some(), |s| {
                        s.child(
                            div()
                                .id("insp-mat-slot-clear")
                                .cursor_pointer()
                                .rounded(px(5.))
                                .px(px(6.))
                                .py(px(3.))
                                .bg(rgb(theme.bar))
                                .text_size(px(10.))
                                .text_color(rgb(theme.muted))
                                .hover(|h| h.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                                .child("×")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_entity_material_slot();
                                    cx.notify();
                                })),
                        )
                    })
            })
            .when(
                self.material_preview.enabled || self.material_preview.last_error.is_some(),
                |s| {
                    let has_err = self.material_preview.last_error.is_some();
                    s.child(
                        div()
                            .px(px(12.))
                            .pb(px(6.))
                            .text_size(px(10.))
                            .text_color(rgb(if has_err { 0xf8_71_71 } else { theme.muted }))
                            .child(self.material_preview.status_text()),
                    )
                },
            );
        sec
    }

    fn inspect_light(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let light = self.scene.world.get::<super::PointLight>(id).copied();
        let open = self.is_section_open("light");
        let mut sec = div().flex().flex_col().child(
            self.section_header(
                "light",
                "Point Light",
                Some(LIGHT_ICON),
                light.is_some(),
                Some(
                    div().child(
                        div()
                            .id("insp-light-toggle")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .text_size(px(10.))
                            .text_color(rgb(if light.is_some() {
                                0xf8_71_71
                            } else {
                                theme.accent
                            }))
                            .child(if light.is_some() { "Remove" } else { "+ Add" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_selected_light();
                                cx.notify();
                            })),
                    ),
                ),
                cx,
            ),
        );
        if open && let Some(l) = light {
            sec = sec.child(
                row()
                    .px(px(12.))
                    .py(px(8.))
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child(format!("Int {:.1} · Rng {:.0}m", l.intensity, l.range)),
                    )
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                div()
                                    .id("insp-l-down")
                                    .cursor_pointer()
                                    .rounded(px(5.))
                                    .px(px(6.))
                                    .py(px(1.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(11.))
                                    .child("-")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adjust_selected_light(-0.5, -1.0);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("insp-l-up")
                                    .cursor_pointer()
                                    .rounded(px(5.))
                                    .px(px(6.))
                                    .py(px(1.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(11.))
                                    .child("+")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adjust_selected_light(0.5, 1.0);
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        sec
    }

    #[allow(clippy::too_many_lines)]
    fn inspect_script(&self, id: ferrix_core::Entity, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let script = self.scene.world.get::<super::Script>(id).cloned();
        let open = self.is_section_open("script");
        let mut sec = div().flex().flex_col().child(
            self.section_header(
                "script",
                "Script",
                Some(CODE_ICON),
                script.is_some(),
                Some(
                    div().child(
                        div()
                            .id("insp-script-toggle")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .text_size(px(10.))
                            .text_color(rgb(if script.is_some() {
                                0xf8_71_71
                            } else {
                                theme.accent
                            }))
                            .child(if script.is_some() { "Remove" } else { "+ Add" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_selected_script();
                                cx.notify();
                            })),
                    ),
                ),
                cx,
            ),
        );
        if !open {
            return sec;
        }
        if let Some(sc) = script {
            let mut pills = div().flex().flex_wrap().gap(px(4.)).px(px(14.)).pt(px(6.));
            for (i, kind) in super::ScriptKind::ALL.into_iter().enumerate() {
                let active = sc.kind == kind;
                pills = pills.child(
                    div()
                        .id(("insp-script-kind", i))
                        .cursor_pointer()
                        .rounded(px(5.))
                        .px(px(6.))
                        .py(px(2.))
                        .text_size(px(10.))
                        .when(active, |s| {
                            s.bg(rgb(theme.accent))
                                .text_color(rgb(0xff_ff_ff))
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!active, |s| {
                            s.bg(rgb(theme.bar))
                                .text_color(rgb(theme.muted))
                                .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                        })
                        .child(kind.label())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_selected_script_kind(kind);
                            cx.notify();
                        })),
                );
            }
            sec = sec.child(pills).child(
                row()
                    .px(px(14.))
                    .pt(px(6.))
                    .justify_between()
                    .child(div().text_size(px(11.)).text_color(rgb(theme.muted)).child(
                        if sc.file.is_empty() {
                            format!("Spd {:.1} · Amp {:.2}", sc.speed, sc.amplitude)
                        } else {
                            sc.file.clone()
                        },
                    ))
                    .child(
                        div()
                            .id("insp-script-edit")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.accent))
                            .text_color(rgb(0xff_ff_ff))
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .hover(|s| s.bg(rgb(0x60_a5_fa)))
                            .child(if sc.file.is_empty() {
                                "New .fx"
                            } else {
                                "Edit Code"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.create_or_edit_selected_script();
                                cx.notify();
                            })),
                    ),
            );
        } else {
            sec = sec.child(
                div().px(px(14.)).pt(px(6.)).child(
                    div()
                        .id("insp-script-newfx")
                        .cursor_pointer()
                        .rounded(px(6.))
                        .px(px(8.))
                        .py(px(4.))
                        .bg(rgb(theme.bar))
                        .border_1()
                        .border_color(rgb(theme.border))
                        .text_size(px(11.))
                        .text_color(rgb(theme.accent))
                        .hover(|s| s.bg(rgb(theme.border)))
                        .child("+ New .fx Script")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.create_or_edit_selected_script();
                            cx.notify();
                        })),
                ),
            );
        }
        sec
    }

    fn inspect_entity_actions(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        row()
            .p(px(14.))
            .gap(px(6.))
            .child(
                div()
                    .id("insp-dup")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(8.))
                    .py(px(4.))
                    .bg(rgb(theme.bar))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .text_size(px(11.))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child("Duplicate")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.duplicate_selected();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("insp-del")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(8.))
                    .py(px(4.))
                    .bg(rgb(theme.bar))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .text_size(px(11.))
                    .text_color(rgb(0xf8_71_71))
                    .hover(|s| s.bg(rgb(0x3a_18_20)))
                    .child("Delete")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.delete_selected_entity();
                        cx.notify();
                    })),
            )
    }

    fn viewport_surface(&self, view: Div) -> Div {
        let bounds_cell = std::rc::Rc::clone(&self.viewport_bounds);
        let tracker = gpui::canvas(
            move |bounds, _, _| {
                bounds_cell.set(Some(bounds));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        let view = view.child(tracker);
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

    #[allow(clippy::too_many_lines)]
    fn viewport_header(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let accent = theme.accent;
        let border = theme.border;
        let muted = theme.muted;
        let frame_btn = div()
            .id("frame-selected")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(border))
            .bg(rgb(0x0c_0e_12))
            .px(px(7.))
            .py(px(3.))
            .text_size(px(11.))
            .text_color(rgb(muted))
            .whitespace_nowrap()
            .hover(|s| s.bg(rgb(border)).text_color(rgb(theme.text)))
            .child(icon_sm(FRAME_ICON, muted))
            .child("Frame")
            .on_click(cx.listener(|this, _, _, cx| {
                this.focus_selected();
                cx.notify();
            }));
        let fly_btn = div()
            .id("fly-cam-toggle")
            .flex_none()
            .cursor_pointer()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(if self.fly_mode { 0x1f_46_40 } else { border }))
            .px(px(7.))
            .py(px(3.))
            .text_size(px(11.))
            .whitespace_nowrap()
            .when(self.fly_mode, |s| {
                s.bg(rgb(0x13_26_24)).text_color(rgb(accent))
            })
            .when(!self.fly_mode, |s| {
                s.bg(rgb(0x0c_0e_12))
                    .text_color(rgb(muted))
                    .hover(|s| s.bg(rgb(border)).text_color(rgb(theme.text)))
            })
            .child("Fly")
            .on_click(cx.listener(|this, _, _, cx| {
                this.fly_mode = !this.fly_mode;
                if !this.fly_mode {
                    this.fly_keys.clear();
                    this.fly_drag = None;
                }
                cx.notify();
            }));
        let mut header = row()
            .h(px(36.))
            .px(px(10.))
            .gap(px(6.))
            .flex_none()
            .overflow_hidden()
            .bg(rgb(theme.panel))
            .border_b_1()
            .border_color(rgb(border))
            .child(div().flex_none().child(icon_sm(CUBE, accent)));
        header = if self.code_mode {
            header.child(self.code_toolbar(cx))
        } else if self.canvas_mode {
            header.child(self.canvas_toolbar(cx))
        } else if self.material_mode {
            header.child(self.material_toolbar(cx))
        } else if self.dcc.is_active() {
            header
                .child(self.dcc_mode_strip(cx))
                .child(frame_btn)
                .child(fly_btn)
        } else {
            header
                .child(self.dcc_mode_strip(cx))
                .child(self.tools(cx))
                .child(frame_btn)
                .child(fly_btn)
        };
        header.child(spacer()).when(self.extent.x > 680., |s| {
            s.child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(rgb(muted))
                    .whitespace_nowrap()
                    .child(if self.code_mode {
                        "Ferrix Script (.fx)"
                    } else if self.canvas_mode {
                        "UI Artboard 640×360"
                    } else if self.material_mode {
                        "PBR Material Graph"
                    } else if self.dcc.is_active() {
                        self.dcc.mode.label()
                    } else if self.fly_mode {
                        "Fly Camera"
                    } else {
                        "Perspective"
                    }),
            )
        })
    }

    fn handle_view_scroll(&mut self, e: &ScrollEvent) {
        if self.controls.edit.is_some() {
            return;
        }
        let delta = e.delta.pixel_delta(px(24.));
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        if e.modifiers.control || e.modifiers.platform {
            self.camera.distance = (self.camera.distance * (-dy * 0.004).exp()).clamp(1.2, 24.);
        } else if e.modifiers.shift {
            self.camera.pan(dx, dy, self.extent.x, self.extent.y);
        } else if self.fly_mode {
            self.camera.fly_look(-dx * 0.006, -dy * 0.006);
        } else {
            self.camera.yaw += dx * 0.007;
            self.camera.pitch = (self.camera.pitch - dy * 0.007).clamp(-1.45, 1.45);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn center(&self, cx: &mut Context<Self>) -> Div {
        let grabbing = self.drag.is_some()
            || self.fly_drag.is_some()
            || self.orbit_drag.is_some()
            || self.dcc.has_active_drag()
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
                    this.timeline_focused = false;
                    this.filtering_hierarchy = false;
                    if e.modifiers.alt {
                        this.controls.hover = None;
                        this.orbit_drag = Some(e.position);
                    } else if this.fly_mode {
                        this.fly_drag = Some(e.position);
                    } else if this.dcc.is_active() {
                        let screen = this.screen();
                        let pos = this.local(e.position);
                        this.dcc.pointer_down(screen, pos);
                    } else {
                        this.press_view(e.position);
                    }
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
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if this.dcc.has_active_drag() {
                        this.dcc.cancel_interaction();
                    } else if this.controls.edit.is_some() {
                        this.cancel();
                    } else {
                        this.controls.hover = None;
                        this.fly_drag = Some(e.position);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.dcc.is_active()
                    && this.drag.is_none()
                    && this.fly_drag.is_none()
                    && this.orbit_drag.is_none()
                {
                    let screen = this.screen();
                    let pos = this.local(e.position);
                    if this.dcc.pointer_move(
                        screen,
                        pos,
                        e.pressed_button == Some(MouseButton::Left),
                    ) {
                        cx.notify();
                    }
                } else if e.pressed_button.is_none()
                    && this.drag.is_none()
                    && this.fly_drag.is_none()
                    && this.orbit_drag.is_none()
                    && this.hover_view(e.position)
                {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                this.handle_view_scroll(e);
                cx.notify();
            }));
        let content = if self.code_mode {
            self.code_view(cx)
        } else if self.canvas_mode {
            self.canvas_view(cx)
        } else if self.material_mode {
            self.material_view(cx)
        } else if self.dcc.is_active() {
            self.dcc_overlay(self.viewport_surface(view), cx)
        } else {
            self.overlay(self.viewport_surface(view))
        };
        let drop_target = self
            .dragging_asset
            .is_some_and(|(_, pos)| self.is_over_viewport(pos));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(12.))
            .overflow_hidden()
            .bg(rgb(self.workspace.palette.panel))
            .border_1()
            .border_color(rgb(if drop_target {
                self.workspace.palette.accent
            } else {
                self.workspace.palette.border
            }))
            .child(self.viewport_header(cx))
            .when(
                !self.code_mode && !self.canvas_mode && !self.material_mode,
                |s| s.child(self.scene_tab_bar(cx)),
            )
            .child(content)
    }

    #[allow(clippy::too_many_lines)]
    fn scene_tab_bar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut tabs = row().flex_1().min_w_0().overflow_hidden().gap(px(4.));

        for (i, tab) in self.scene_tabs.iter().enumerate() {
            let active = i == self.active_tab;
            let is_prefab = tab.kind == ferrix_core::prelude::DocumentKind::Prefab;
            let tab_icon = if is_prefab { PREFAB_ICON } else { SCENE_ICON };
            let icon_col = if is_prefab {
                0xc0_84_fc
            } else if active {
                0x38_bd_f8
            } else {
                theme.muted
            };
            let title_text = if tab.dirty {
                format!("{} •", tab.title)
            } else {
                tab.title.clone()
            };
            let can_close = self.scene_tabs.len() > 1;
            tabs = tabs.child(
                row()
                    .id(("scene-tab", i))
                    .flex_none()
                    .cursor_pointer()
                    .h(px(22.))
                    .px(px(8.))
                    .gap(px(5.))
                    .rounded(px(6.))
                    .whitespace_nowrap()
                    .when(active, |s| {
                        s.bg(rgb(theme.panel))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_color(rgb(theme.text))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
                    })
                    .text_size(px(11.))
                    .child(icon_sm(tab_icon, icon_col))
                    .child(title_text)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.switch_scene_tab(i);
                        cx.notify();
                    }))
                    .when(can_close, |s| {
                        s.child(
                            div()
                                .id(("scene-tab-close", i))
                                .cursor_pointer()
                                .p(px(2.))
                                .rounded(px(4.))
                                .hover(|h| h.bg(rgb(theme.bar)))
                                .child(icon_sm(CLOSE_ICON, theme.muted))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_scene_tab(i);
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }

        tabs = tabs.child(
            div()
                .id("scene-tab-new")
                .flex_none()
                .cursor_pointer()
                .p(px(3.))
                .rounded(px(5.))
                .hover(|s| s.bg(rgb(theme.bar)))
                .child(icon_sm(PLUS_ICON, theme.muted))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.new_scene_tab();
                    cx.notify();
                })),
        );

        row()
            .flex_none()
            .h(px(30.))
            .px(px(8.))
            .gap(px(6.))
            .overflow_hidden()
            .bg(rgb(theme.chrome))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(tabs)
            .child(
                row()
                    .id("scene-tab-prefab")
                    .flex_none()
                    .cursor_pointer()
                    .h(px(22.))
                    .px(px(7.))
                    .gap(px(4.))
                    .rounded(px(5.))
                    .bg(rgb(theme.bar))
                    .text_size(px(10.))
                    .text_color(rgb(0xc0_84_fc))
                    .whitespace_nowrap()
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(icon_sm(PREFAB_ICON, 0xc0_84_fc))
                    .child("Save Prefab")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_selected_as_prefab();
                        cx.notify();
                    })),
            )
    }

    #[cfg(not(target_os = "macos"))]
    fn desktop_menu_bar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let item = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(4.))
                .text_size(px(11.))
                .text_color(rgb(theme.muted))
                .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
                .child(label)
        };
        row()
            .flex_none()
            .h(px(26.))
            .px(px(10.))
            .gap(px(4.))
            .bg(rgb(theme.chrome))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                item("mb-new", "New Scene").on_click(cx.listener(|this, _, _, cx| {
                    this.new_scene_tab();
                    cx.notify();
                })),
            )
            .child(
                item("mb-open", "Open…").on_click(cx.listener(|this, _, _, cx| {
                    this.open_modal = !this.open_modal;
                    this.settings_open = false;
                    cx.notify();
                })),
            )
            .child(
                item("mb-save", "Save").on_click(cx.listener(|this, _, _, cx| {
                    this.save();
                    cx.notify();
                })),
            )
            .child(
                item("mb-prefab", "Save Prefab").on_click(cx.listener(|this, _, _, cx| {
                    this.save_selected_as_prefab();
                    cx.notify();
                })),
            )
            .child(
                item("mb-export", "Export…").on_click(cx.listener(|this, _, _, cx| {
                    this.open_export_modal();
                    cx.notify();
                })),
            )
            .child(spacer())
            .child(
                item("mb-settings", "Settings").on_click(cx.listener(|this, _, _, cx| {
                    this.settings_open = !this.settings_open;
                    this.open_modal = false;
                    this.export_mgr.close_dialog();
                    cx.notify();
                })),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn open_document_modal(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let docs = self.discover_project_documents();
        let mut list = div().flex().flex_col().gap(px(4.));
        if docs.is_empty() {
            list = list.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme.muted))
                    .child("No .ron scene or prefab files found in this project."),
            );
        } else {
            for (i, (name, path, kind)) in docs.into_iter().enumerate() {
                let is_prefab = kind == ferrix_core::prelude::DocumentKind::Prefab;
                let rel = path
                    .strip_prefix(&self.project_root)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let open_path = path.clone();
                list = list.child(
                    row()
                        .id(("open-doc-item", i))
                        .cursor_pointer()
                        .justify_between()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(rgb(theme.bar))
                        .hover(|s| s.bg(rgb(theme.border)))
                        .child(
                            row()
                                .gap(px(8.))
                                .child(icon_sm(
                                    if is_prefab { PREFAB_ICON } else { SCENE_ICON },
                                    if is_prefab { 0xc0_84_fc } else { 0x38_bd_f8 },
                                ))
                                .child(div().text_size(px(12.)).child(name)),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(rgb(theme.muted))
                                .child(rel),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_modal = false;
                            this.open_scene_or_prefab_path(&open_path);
                            cx.notify();
                        })),
                );
            }
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00_00_00_99))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.open_modal = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(460.))
                    .p(px(18.))
                    .rounded(px(14.))
                    .bg(rgb(theme.panel))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .child(
                        row()
                            .justify_between()
                            .child(
                                row().gap(px(8.)).child(icon(OPEN_ICON, 0x38_bd_f8)).child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(px(14.))
                                        .child("Open Scene or Prefab"),
                                ),
                            )
                            .child(
                                div()
                                    .id("open-modal-close")
                                    .cursor_pointer()
                                    .p(px(4.))
                                    .rounded(px(6.))
                                    .hover(|s| s.bg(rgb(theme.bar)))
                                    .child(icon_sm(CLOSE_ICON, theme.muted))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_modal = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("open-doc-list")
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .child(list),
                    )
                    .child(
                        row()
                            .gap(px(8.))
                            .child(
                                row()
                                    .id("modal-new-scene")
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .gap(px(6.))
                                    .rounded(px(7.))
                                    .bg(rgb(theme.accent))
                                    .text_size(px(12.))
                                    .text_color(rgb(0xff_ff_ff))
                                    .child(icon_sm(PLUS_ICON, 0xff_ff_ff))
                                    .child("New Scene")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_modal = false;
                                        this.new_scene_tab();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row()
                                    .id("modal-save-prefab")
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .gap(px(6.))
                                    .rounded(px(7.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(12.))
                                    .text_color(rgb(0xc0_84_fc))
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child(icon_sm(PREFAB_ICON, 0xc0_84_fc))
                                    .child("Save as Prefab")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_modal = false;
                                        this.save_selected_as_prefab();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn settings_modal(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut theme_row = row().gap(px(6.));
        for (i, preset) in super::EditorThemePreset::ALL.into_iter().enumerate() {
            let active = self.settings.theme == preset;
            theme_row = theme_row.child(
                div()
                    .id(("set-theme", i))
                    .cursor_pointer()
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .bg(rgb(if active { theme.accent } else { theme.bar }))
                    .text_color(rgb(if active { 0xff_ff_ff } else { theme.text }))
                    .child(preset.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.theme = preset;
                        this.apply_and_save_settings();
                        cx.notify();
                    })),
            );
        }
        let toggle = |id: &'static str, on: bool| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(rgb(if on { theme.accent } else { theme.bar }))
                .text_size(px(11.))
                .text_color(rgb(if on { 0xff_ff_ff } else { theme.muted }))
                .child(if on { "On" } else { "Off" })
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00_00_00_99))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.settings_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(440.))
                    .p(px(18.))
                    .rounded(px(14.))
                    .bg(rgb(theme.panel))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .child(
                        row()
                            .justify_between()
                            .child(
                                row()
                                    .gap(px(8.))
                                    .child(icon(SETTINGS_ICON, 0x38_bd_f8))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(14.))
                                            .child("Editor Settings"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-close")
                                    .cursor_pointer()
                                    .p(px(4.))
                                    .rounded(px(6.))
                                    .hover(|s| s.bg(rgb(theme.bar)))
                                    .child(icon_sm(CLOSE_ICON, theme.muted))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(field(theme, "Theme", theme_row))
                    .child(field(
                        theme,
                        "Auto-Save Scene",
                        toggle("set-autosave", self.settings.auto_save).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.settings.auto_save = !this.settings.auto_save;
                                this.apply_and_save_settings();
                                cx.notify();
                            },
                        )),
                    ))
                    .child(field(
                        theme,
                        "Grid Snap",
                        toggle("set-snap", self.settings.grid_snap).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.settings.grid_snap = !this.settings.grid_snap;
                                this.apply_and_save_settings();
                                cx.notify();
                            },
                        )),
                    ))
                    .child(field(
                        theme,
                        "Game Icon",
                        row()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("set-game-icon")
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(11.))
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child(
                                        self.settings
                                            .game_icon
                                            .clone()
                                            .unwrap_or_else(|| "Default Ferrix".into()),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cycle_game_icon();
                                        cx.notify();
                                    })),
                            )
                            .when(self.settings.game_icon.is_some(), |s| {
                                s.child(
                                    div()
                                        .id("set-game-icon-reset")
                                        .cursor_pointer()
                                        .px(px(8.))
                                        .py(px(4.))
                                        .rounded(px(6.))
                                        .bg(rgb(theme.bar))
                                        .text_size(px(11.))
                                        .text_color(rgb(theme.muted))
                                        .hover(|h| {
                                            h.bg(rgb(theme.border)).text_color(rgb(theme.text))
                                        })
                                        .child("Reset")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.reset_game_icon();
                                            cx.notify();
                                        })),
                                )
                            }),
                    ))
                    .child(field(
                        theme,
                        "Default Export",
                        row()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("set-export")
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(11.))
                                    .hover(|s| s.bg(rgb(theme.border)))
                                    .child(self.settings.export_target.label())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings.export_target =
                                            this.settings.export_target.next();
                                        this.apply_and_save_settings();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("set-export-manage")
                                    .cursor_pointer()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme.accent))
                                    .text_size(px(11.))
                                    .text_color(rgb(0xff_ff_ff))
                                    .child("Presets…")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_export_modal();
                                        cx.notify();
                                    })),
                            ),
                    ))
                    .child(field(
                        theme,
                        "Viewport GPU",
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme.muted))
                            .child(self.viewport.adapter.clone()),
                    )),
            )
    }

    fn divider(&self, side: Side, cx: &mut Context<Self>) -> Div {
        div()
            .w(px(DIVIDER))
            .flex_none()
            .bg(rgb(self.workspace.palette.chrome))
            .cursor_col_resize()
            .hover(|s| s.bg(rgb(self.workspace.palette.accent)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    this.drag = None;
                    this.resizing = Some(side);
                }),
            )
    }

    fn bottom_divider(&self, cx: &mut Context<Self>) -> Div {
        div()
            .h(px(DIVIDER))
            .mx(px(8.))
            .flex_none()
            .bg(rgb(self.workspace.palette.chrome))
            .cursor_row_resize()
            .hover(|s| s.bg(rgb(self.workspace.palette.accent)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.drag = None;
                    this.resizing = Some(Side::Bottom);
                }),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn bottom_asset_row(
        &self,
        idx: usize,
        asset: &super::AssetEntry,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        let active = self.selection == Some(Selection::Asset(idx));
        let is_folder = asset.kind == super::AssetKind::Folder;
        let svg_bytes = match asset.kind {
            super::AssetKind::Folder => FOLDER,
            super::AssetKind::Prefab => PREFAB_ICON,
            super::AssetKind::Scene => SCENE_ICON,
            super::AssetKind::Model => CUBE,
            super::AssetKind::Audio => AUDIO_ICON,
            super::AssetKind::Script => CODE_ICON,
            _ => FILE,
        };
        let is_script = asset.kind == super::AssetKind::Script;
        let is_doc = matches!(
            asset.kind,
            super::AssetKind::Scene | super::AssetKind::Prefab
        );
        let icon_color = if is_folder {
            theme.accent
        } else if is_script {
            0x4a_de_80
        } else if asset.kind == super::AssetKind::Prefab {
            0xc0_84_fc
        } else if asset.kind == super::AssetKind::Scene {
            0x38_bd_f8
        } else if asset.kind == super::AssetKind::Audio {
            0xfb_bf_24
        } else if active {
            0x38_bd_f8
        } else {
            theme.muted
        };
        let is_expanded = is_folder && self.expanded_dirs.contains(&asset.path);
        let entry_path = asset.path.clone();
        row()
            .id(("asset-card", idx))
            .when(is_folder || is_script, gpui::Styled::cursor_pointer)
            .when(!is_folder && !is_script, gpui::Styled::cursor_grab)
            .h(px(30.))
            .px(px(9.))
            .gap(px(6.))
            .rounded(px(7.))
            .border_1()
            .when(active, |s| {
                s.bg(rgb(0x23_23_2a))
                    .border_color(rgb(theme.accent))
                    .text_color(rgb(theme.text))
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!active, |s| {
                s.bg(rgb(theme.chrome))
                    .border_color(rgb(theme.border))
                    .text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
            })
            .when(is_folder, |s| {
                s.child(icon_sm(
                    if is_expanded {
                        CHEVRON_DOWN
                    } else {
                        CHEVRON_RIGHT
                    },
                    theme.muted,
                ))
            })
            .child(icon_sm(svg_bytes, icon_color))
            .child(
                div()
                    .text_size(px(11.5))
                    .whitespace_nowrap()
                    .child(gpui::SharedString::from(asset.name.clone())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.cancel();
                    this.context_menu = None;
                    this.renaming_entity = None;
                    this.timeline_focused = false;
                    if is_folder {
                        this.toggle_asset_folder(entry_path.clone());
                    } else if is_script {
                        this.selection = Some(Selection::Asset(idx));
                        this.open_in_code_editor(&entry_path);
                    } else if is_doc {
                        this.selection = Some(Selection::Asset(idx));
                        this.open_scene_or_prefab_path(&entry_path);
                    } else {
                        this.selection = Some(Selection::Asset(idx));
                        this.dragging_asset = Some((idx, e.position));
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.selection = Some(Selection::Asset(idx));
                    this.context_menu = Some(super::ContextMenu {
                        position: e.position,
                        target: super::ContextTarget::Asset(idx),
                    });
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    fn bottom_assets_content(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mut grid = div().flex().flex_wrap().gap(px(6.)).p(px(10.));
        if self.assets.is_empty() {
            grid = grid.child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(theme.muted))
                    .child("Empty project. Click + Prefab, + Script, or + Dir to create assets."),
            );
        } else {
            for (idx, asset) in self.assets.iter().enumerate() {
                grid = grid.child(self.bottom_asset_row(idx, asset, cx));
            }
        }
        div().flex().flex_col().flex_1().min_h_0().child(
            div()
                .id("bottom-assets-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(grid),
        )
    }

    fn bottom_console_content(&self) -> Div {
        let theme = self.workspace.palette;
        let mut rows = div().flex().flex_col().gap(px(3.)).p(px(8.));
        if self.console_log.is_empty() {
            rows = rows.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("No console output."),
            );
        } else {
            for entry in self.console_log.iter().rev() {
                let (tag, bg_col, text_col) = match entry.level {
                    super::LogLevel::Info => ("INFO", 0x16_26_38, 0x38_bd_f8),
                    super::LogLevel::Warn => ("WARN", 0x33_27_14, 0xfb_bf_24),
                    super::LogLevel::Error => ("ERR", 0x3a_18_20, 0xf8_71_71),
                };
                rows = rows.child(
                    row()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(5.))
                        .bg(rgb(theme.chrome))
                        .child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(rgb(bg_col))
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(text_col))
                                .child(tag),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.))
                                .text_color(rgb(theme.text))
                                .child(entry.message.clone()),
                        ),
                );
            }
        }
        div().flex().flex_col().flex_1().min_h_0().child(
            div()
                .id("bottom-console-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(rows),
        )
    }

    #[allow(clippy::too_many_lines)]
    fn bottom_dock(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let err_count = self
            .console_log
            .iter()
            .filter(|e| e.level == super::LogLevel::Error)
            .count();
        let tab_btn = |id: &'static str,
                       tab: super::BottomTab,
                       svg_bytes: &'static [u8],
                       label: String,
                       badge_col: Option<u32>| {
            let active = self.bottom_open && self.bottom_tab == tab;
            row()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .h(px(22.))
                .px(px(8.))
                .gap(px(5.))
                .rounded(px(6.))
                .text_size(px(11.))
                .whitespace_nowrap()
                .when(active, |s| {
                    s.bg(rgb(theme.panel))
                        .border_1()
                        .border_color(rgb(theme.border))
                        .text_color(rgb(theme.text))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!active, |s| {
                    s.text_color(rgb(theme.muted))
                        .hover(|s| s.bg(rgb(theme.bar)).text_color(rgb(theme.text)))
                })
                .child(icon_sm(
                    svg_bytes,
                    if active { 0x38_bd_f8 } else { theme.muted },
                ))
                .child(label)
                .when_some(badge_col, |r, col| {
                    r.child(div().size(px(6.)).rounded_full().bg(rgb(col)))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_bottom_tab(tab);
                    cx.notify();
                }))
        };

        let header = row()
            .h(px(if self.bottom_open { 30. } else { 28. }))
            .px(px(10.))
            .gap(px(4.))
            .flex_none()
            .bg(rgb(if self.bottom_open {
                theme.chrome
            } else {
                theme.panel
            }))
            .when(self.bottom_open, |s| {
                s.border_b_1().border_color(rgb(theme.border))
            })
            .child(tab_btn(
                "bottom-tab-assets",
                super::BottomTab::Assets,
                FOLDER,
                format!("Assets ({})", self.assets.len()),
                None,
            ))
            .child(tab_btn(
                "bottom-tab-timeline",
                super::BottomTab::Timeline,
                TIMELINE_ICON,
                "Timeline".into(),
                None,
            ))
            .child(tab_btn(
                "bottom-tab-console",
                super::BottomTab::Console,
                CONSOLE_ICON,
                format!("Console ({})", self.console_log.len()),
                (err_count > 0).then_some(0xf8_71_71),
            ))
            .child(spacer())
            .when(
                self.bottom_open && self.bottom_tab == super::BottomTab::Assets,
                |r| {
                    r.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(theme.muted))
                            .mr(px(6.))
                            .child("res://"),
                    )
                    .child(
                        div()
                            .id("asset-new-folder")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgb(theme.text))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child("+ Dir")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.create_new_folder();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("asset-new")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgb(theme.text))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child("+ Prefab")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.create_new_asset();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("asset-new-script")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgb(theme.accent))
                            .hover(|s| s.bg(rgb(theme.border)))
                            .child("+ Script")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.create_new_script();
                                cx.notify();
                            })),
                    )
                },
            )
            .when(
                self.bottom_open && self.bottom_tab == super::BottomTab::Console,
                |r| {
                    r.child(
                        div()
                            .id("console-clear")
                            .cursor_pointer()
                            .rounded(px(5.))
                            .px(px(7.))
                            .py(px(2.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            .child("Clear")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_console();
                                cx.notify();
                            })),
                    )
                },
            )
            .child(
                div()
                    .id("bottom-dock-toggle")
                    .cursor_pointer()
                    .p(px(3.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(rgb(theme.bar)))
                    .child(icon_sm(
                        if self.bottom_open {
                            CHEVRON_DOWN
                        } else {
                            CHEVRON_UP
                        },
                        theme.muted,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bottom_open = !this.bottom_open;
                        this.timeline_open =
                            this.bottom_open && this.bottom_tab == super::BottomTab::Timeline;
                        this.timeline_focused = this.timeline_open;
                        if this.timeline_open {
                            this.anim_sync_from_scene();
                        }
                        cx.notify();
                    })),
            );

        if !self.bottom_open {
            return div()
                .flex_none()
                .mx(px(8.))
                .mb(px(4.))
                .rounded(px(8.))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(theme.border))
                .child(header);
        }

        let body = match self.bottom_tab {
            super::BottomTab::Assets => self.bottom_assets_content(cx),
            super::BottomTab::Timeline => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| {
                        this.timeline_focused = true;
                        this.filtering_hierarchy = false;
                    }),
                )
                .child(self.anim_timeline_dock(cx)),
            super::BottomTab::Console => self.bottom_console_content(),
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(self.bottom_divider(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h(px(self.bottom_height))
                    .mx(px(8.))
                    .mb(px(6.))
                    .rounded(px(12.))
                    .overflow_hidden()
                    .bg(rgb(theme.panel))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .child(header)
                    .child(body),
            )
    }

    fn handle_mouse_move(&mut self, e: &MouseMoveEvent, window: &Window) -> bool {
        if let Some((idx, _)) = self.dragging_asset {
            if e.pressed_button == Some(MouseButton::Left) {
                self.dragging_asset = Some((idx, e.position));
                return true;
            }
            self.dragging_asset = None;
            return true;
        }
        if self.dcc.is_active() && self.dcc.has_active_drag() {
            let screen = self.screen();
            let pos = self.local(e.position);
            return self
                .dcc
                .pointer_move(screen, pos, e.pressed_button == Some(MouseButton::Left));
        }
        if self.controls.edit.is_some() {
            let snap_mod = e.modifiers.control || e.modifiers.platform;
            return self.motion(e.position, snap_mod);
        }
        if let Some(last) = self.fly_drag {
            if matches!(
                e.pressed_button,
                Some(MouseButton::Right | MouseButton::Left)
            ) {
                let dx = f32::from(e.position.x - last.x);
                let dy = f32::from(e.position.y - last.y);
                self.camera.fly_look(dx * 0.006, dy * 0.006);
                self.fly_drag = Some(e.position);
                return true;
            }
            self.fly_drag = None;
        }
        if let Some(last) = self.orbit_drag {
            if e.pressed_button == Some(MouseButton::Left) {
                let dx = f32::from(e.position.x - last.x);
                let dy = f32::from(e.position.y - last.y);
                if e.modifiers.shift {
                    self.camera.pan(dx, dy, self.extent.x, self.extent.y);
                } else {
                    self.camera.yaw -= dx * 0.008;
                    self.camera.pitch = (self.camera.pitch + dy * 0.008).clamp(-1.45, 1.45);
                }
                self.orbit_drag = Some(e.position);
                return true;
            }
            self.orbit_drag = None;
        }
        if e.pressed_button == Some(MouseButton::Middle) {
            if let Some(last) = self.drag {
                let dx = f32::from(e.position.x - last.x);
                let dy = f32::from(e.position.y - last.y);
                if e.modifiers.shift {
                    self.camera.pan(dx, dy, self.extent.x, self.extent.y);
                } else {
                    self.camera.yaw -= dx * 0.008;
                    self.camera.pitch = (self.camera.pitch + dy * 0.008).clamp(-1.45, 1.45);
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
            let y = f32::from(e.position.y);
            let vp = window.viewport_size();
            match side {
                Side::Left => self.left = (x - 8.).clamp(190., 320.),
                Side::Right => {
                    self.right = (f32::from(vp.width) - x - 8.).clamp(250., 360.);
                }
                Side::Bottom => {
                    let status_h = if self.workspace.layout.status {
                        26.
                    } else {
                        0.
                    };
                    self.bottom_height =
                        (f32::from(vp.height) - y - status_h - 6.).clamp(160., 360.);
                }
            }
            changed = true;
        }
        changed
    }

    fn status_bar(&self) -> Div {
        row()
            .flex_none()
            .h(px(26.))
            .px(px(14.))
            .text_size(px(11.))
            .text_color(rgb(self.workspace.palette.muted))
            .bg(rgb(self.workspace.palette.chrome))
            .border_t_1()
            .border_color(rgb(self.workspace.palette.border))
            .child(self.status())
            .child(spacer())
            .child(
                div()
                    .rounded_full()
                    .size(px(6.))
                    .bg(rgb(if self.error.is_some() {
                        0xf3_8e_92
                    } else {
                        self.workspace.palette.accent
                    })),
            )
            .child(self.viewport.adapter.clone())
    }

    #[allow(clippy::too_many_lines)]
    pub fn layout(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .px(px(8.))
            .py(px(8.))
            .bg(rgb(self.workspace.palette.chrome));
        if self.panels && self.workspace.layout.browser {
            body = body
                .child(self.browser(cx))
                .child(self.divider(Side::Left, cx));
        }
        body = body.child(self.center(cx));
        if self.panels && self.workspace.layout.inspector {
            body = body
                .child(self.divider(Side::Right, cx))
                .child(if self.material_mode {
                    self.material_inspector(cx)
                } else if self.canvas_mode {
                    self.canvas_inspector(cx)
                } else {
                    self.inspector(cx)
                });
        }
        let status = self.status_bar();
        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &super::NewScene, _, cx| {
                this.new_scene_tab();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::OpenDocumentModal, _, cx| {
                this.open_modal = !this.open_modal;
                this.settings_open = false;
                this.export_mgr.close_dialog();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::SaveDocument, _, cx| {
                this.save();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::SaveAsPrefab, _, cx| {
                this.save_selected_as_prefab();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::ExportBundle, _, cx| {
                if this.export_mgr.open {
                    this.export_mgr.close_dialog();
                } else {
                    this.open_export_modal();
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::UndoEdit, _, cx| {
                this.history(false);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::RedoEdit, _, cx| {
                this.history(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::ToggleTimelineDock, _, cx| {
                this.toggle_timeline_dock();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::ToggleSidePanels, _, cx| {
                this.panels = !this.panels;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::ToggleSettingsModal, _, cx| {
                this.settings_open = !this.settings_open;
                this.open_modal = false;
                this.export_mgr.close_dialog();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::SwitchSceneMode, _, cx| {
                this.canvas_mode = false;
                this.code_mode = false;
                this.material_mode = false;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::SwitchUiMode, _, cx| {
                this.canvas_mode = true;
                this.code_mode = false;
                this.material_mode = false;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::SwitchCodeMode, _, cx| {
                this.code_mode = true;
                this.canvas_mode = false;
                this.material_mode = false;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::SwitchMaterialsMode, _, cx| {
                this.material_mode = true;
                this.canvas_mode = false;
                this.code_mode = false;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &super::TogglePlayMode, _, cx| {
                this.toggle_play_game();
                cx.notify();
            }))
            .bg(rgb(self.workspace.palette.panel))
            .text_color(rgb(self.workspace.palette.text))
            .text_size(px(13.))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, _, cx| {
                    if let Some((idx, _)) = this.dragging_asset.take() {
                        this.drop_asset_at_point(idx, e.position);
                        cx.notify();
                        return;
                    }
                    if this.dcc.is_active() && this.dcc.has_active_drag() {
                        let screen = this.screen();
                        let pos = this.local(e.position);
                        this.dcc.pointer_up(screen, pos);
                        cx.notify();
                        return;
                    }
                    if this
                        .controls
                        .edit
                        .as_ref()
                        .is_some_and(|e| e.input == Input::Handle)
                    {
                        this.commit();
                        cx.notify();
                    }
                    if this.orbit_drag.take().is_some() || this.fly_drag.take().is_some() {
                        cx.notify();
                    }
                    this.resizing = None;
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.fly_drag.take().is_some() {
                        if !this.fly_mode {
                            this.fly_keys.clear();
                        }
                        cx.notify();
                    }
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
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                if this.fly_keys.remove(event.keystroke.key.as_str()) {
                    cx.notify();
                }
            }))
            .when(!self.scene_preview && self.workspace.layout.toolbar, |s| {
                s.child(self.toolbar(cx))
            })
            .child(body)
            .when(self.bottom_dock_visible(), |s| {
                s.child(self.bottom_dock(cx))
            })
            .when(self.workspace.layout.status, |s| s.child(status))
            .when(self.open_modal, |s| s.child(self.open_document_modal(cx)))
            .when(self.settings_open, |s| s.child(self.settings_modal(cx)))
            .when(self.export_mgr.open, |s| {
                s.child(self.export_modal_overlay(cx))
            })
            .when_some(self.context_menu.as_ref(), |s, menu| {
                s.child(self.context_menu_overlay(menu, cx))
            })
            .when_some(self.dragging_asset, |s, (idx, pos)| {
                s.child(self.drag_ghost_overlay(idx, pos))
            });
        #[cfg(not(target_os = "macos"))]
        {
            div()
                .flex()
                .flex_col()
                .size_full()
                .child(self.desktop_menu_bar(cx))
                .child(root.flex_1().min_h_0())
        }
        #[cfg(target_os = "macos")]
        {
            root
        }
    }

    fn drag_ghost_overlay(&self, idx: usize, pos: gpui::Point<gpui::Pixels>) -> Div {
        let label = self.assets.get(idx).map_or("Asset", |a| a.name.as_str());
        let over = self.is_over_viewport(pos);
        let theme = self.workspace.palette;
        div()
            .absolute()
            .left(pos.x + px(14.))
            .top(pos.y + px(14.))
            .px(px(10.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(rgb(if over { theme.accent } else { theme.bar }))
            .border_1()
            .border_color(rgb(theme.border))
            .text_size(px(12.))
            .text_color(rgb(0xff_ff_ff))
            .font_weight(FontWeight::MEDIUM)
            .child(if over {
                format!("+ Drop {label} into Scene")
            } else {
                format!("Drag {label} to Viewport")
            })
    }
}
