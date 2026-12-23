//! Godot / Unity-style Export Project & Build Profiles modal UI.

use crate::{
    Editor,
    export_modal::{ExportField, ExportTab, format_bytes},
};
use ferrix_hub::ExportTarget;
use gpui::{Div, FontWeight, MouseButton, div, prelude::*, px, rgb, svg};

macro_rules! export_svg {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d=""#,
            $path,
            r#"" fill="none" stroke="white" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
        )
        .as_bytes()
    };
}

const EXPORT_ICON: &[u8] =
    export_svg!("M12 3v12 M8 7l4-4 4 4 M4 15v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4");
const CLOSE_ICON: &[u8] = export_svg!("M18 6L6 18 M6 6l12 12");
const PLUS_ICON: &[u8] = export_svg!("M12 5v14 M5 12h14");
const COPY_ICON: &[u8] =
    export_svg!("M9 9h10v10H9z M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1");
const TRASH_ICON: &[u8] = export_svg!("M3 6h18 M8 6V4h8v2 M19 6l-1 14H6L5 6 M10 11v6 M14 11v6");
const DESKTOP_ICON: &[u8] = export_svg!("M3 4h18v12H3z M8 20h8 M12 16v4");
const MOBILE_ICON: &[u8] = export_svg!("M7 2h10v20H7z M12 18h.01");
const PACKAGE_ICON: &[u8] = export_svg!("M12 2 3 7v10l9 5 9-5V7z M3 7l9 5 9-5 M12 12v10");
const FOLDER_OPEN_ICON: &[u8] =
    export_svg!("M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v1H3z M3 10h18l-2 9H5z");
const REFRESH_ICON: &[u8] = export_svg!("M21 12a9 9 0 1 1-2.64-6.36 M21 3v6h-6");
const CHECK_ICON: &[u8] = export_svg!("M20 6L9 17l-5-5");
const WARN_ICON: &[u8] = export_svg!(
    "M12 9v4 M12 17h.01 M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"
);

fn icon_xs(data: &'static [u8], color: u32) -> impl IntoElement {
    svg().data(data).size(px(12.)).text_color(rgb(color))
}

fn icon_sm(data: &'static [u8], color: u32) -> impl IntoElement {
    svg().data(data).size(px(14.)).text_color(rgb(color))
}

fn icon_md(data: &'static [u8], color: u32) -> impl IntoElement {
    svg().data(data).size(px(16.)).text_color(rgb(color))
}

fn target_icon(target: ExportTarget) -> &'static [u8] {
    match target {
        ExportTarget::MacosApp | ExportTarget::WindowsBundle | ExportTarget::LinuxBundle => {
            DESKTOP_ICON
        }
        ExportTarget::IosBundle | ExportTarget::AndroidBundle => MOBILE_ICON,
        ExportTarget::Custom => PACKAGE_ICON,
    }
}

fn target_color(target: ExportTarget) -> u32 {
    match target {
        ExportTarget::MacosApp => 0x60_a5_fa,
        ExportTarget::WindowsBundle => 0x38_bd_f8,
        ExportTarget::LinuxBundle => 0xfb_bf_24,
        ExportTarget::IosBundle => 0xc0_84_fc,
        ExportTarget::AndroidBundle => 0x4a_de_80,
        ExportTarget::Custom => 0xf4_72_b6,
    }
}

impl Editor {
    #[allow(clippy::too_many_lines)]
    pub fn export_modal_overlay(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mgr = &self.export_mgr;

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(46.))
            .px(px(16.))
            .bg(rgb(theme.chrome))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(icon_md(EXPORT_ICON, 0x60_a5_fa))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(14.))
                            .text_color(rgb(theme.text))
                            .child("Export Project"),
                    )
                    .child(
                        div()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgb(theme.muted))
                            .child(self.project_name.clone()),
                    )
                    .when(mgr.dirty, |s| {
                        s.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(0xfb_bf_24))
                                .child("• Unsaved presets"),
                        )
                    }),
            )
            .child(
                div()
                    .id("export-modal-close")
                    .cursor_pointer()
                    .p(px(5.))
                    .rounded(px(6.))
                    .hover(|s| s.bg(rgb(theme.bar)))
                    .child(icon_sm(CLOSE_ICON, theme.muted))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.export_mgr.close_dialog();
                        cx.notify();
                    })),
            );

        let left_rail = self.export_presets_sidebar(cx);
        let right_pane = self.export_details_pane(cx);
        let footer = self.export_modal_footer(cx);

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00_00_00_a6))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.export_mgr.close_dialog();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(840.))
                    .h(px(560.))
                    .max_h_full()
                    .rounded(px(12.))
                    .overflow_hidden()
                    .bg(rgb(theme.panel))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .child(header)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .child(left_rail)
                            .child(right_pane),
                    )
                    .child(footer),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn export_presets_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mgr = &self.export_mgr;
        let can_delete = mgr.presets.len() > 1;

        let mut list = div().flex().flex_col().gap(px(4.)).p(px(8.));

        if mgr.add_menu_open {
            let mut picker = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(8.))
                .mb(px(6.))
                .rounded(px(8.))
                .bg(rgb(theme.bar))
                .border_1()
                .border_color(rgb(theme.accent))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .mb(px(2.))
                        .child(
                            div()
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme.muted))
                                .child("ADD PLATFORM PRESET"),
                        )
                        .child(
                            div()
                                .id("export-add-cancel")
                                .cursor_pointer()
                                .px(px(4.))
                                .rounded(px(4.))
                                .hover(|s| s.bg(rgb(theme.border)))
                                .child(icon_xs(CLOSE_ICON, theme.muted))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_mgr.add_menu_open = false;
                                    cx.notify();
                                })),
                        ),
                );
            for (i, target) in ExportTarget::ALL.into_iter().enumerate() {
                picker = picker.child(
                    div()
                        .id(("export-add-target", i))
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .bg(rgb(theme.chrome))
                        .hover(|s| s.bg(rgb(theme.border)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .child(icon_xs(target_icon(target), target_color(target)))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(theme.text))
                                        .child(target.label()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(rgb(theme.muted))
                                .child(target.category()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.export_add_preset(target);
                            cx.notify();
                        })),
                );
            }
            list = list.child(picker);
        }

        for (idx, preset) in mgr.presets.iter().enumerate() {
            let active = idx == mgr.selected;
            let profile = if preset.debug { "Debug" } else { "Release" };
            let dot_color = if preset.target.is_host_native() && preset.include_runtime {
                0x22_c5_5e
            } else if preset.target.is_host_native() {
                0x38_bd_f8
            } else {
                0xf5_9e_0b
            };
            list = list.child(
                div()
                    .id(("export-preset-row", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .cursor_pointer()
                    .px(px(9.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .when(active, |s| {
                        s.bg(rgb(theme.bar)).border_color(rgb(theme.accent))
                    })
                    .when(!active, |s| {
                        s.bg(rgb(theme.chrome))
                            .border_color(rgb(theme.chrome))
                            .hover(|h| h.bg(rgb(theme.bar)).border_color(rgb(theme.border)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_select_preset(idx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(icon_sm(
                                target_icon(preset.target),
                                target_color(preset.target),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .child(
                                                div()
                                                    .w(px(6.))
                                                    .h(px(6.))
                                                    .flex_none()
                                                    .rounded(px(99.))
                                                    .bg(rgb(dot_color)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .font_weight(if active {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(rgb(theme.text))
                                                    .truncate()
                                                    .child(preset.name.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(rgb(theme.muted))
                                            .truncate()
                                            .child(format!(
                                                "{} · {profile}",
                                                preset.target.label()
                                            )),
                                    ),
                            ),
                    )
                    .when(active, |s| {
                        s.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .id(("export-dup", idx))
                                        .cursor_pointer()
                                        .p(px(4.))
                                        .rounded(px(5.))
                                        .hover(|h| h.bg(rgb(theme.border)))
                                        .child(icon_xs(COPY_ICON, theme.muted))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.export_duplicate_preset();
                                            cx.notify();
                                        })),
                                )
                                .when(can_delete, |del| {
                                    del.child(
                                        div()
                                            .id(("export-del", idx))
                                            .cursor_pointer()
                                            .p(px(4.))
                                            .rounded(px(5.))
                                            .hover(|h| h.bg(rgb(0x45_1a_1a)))
                                            .child(icon_xs(TRASH_ICON, 0xf8_71_71))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.export_delete_preset();
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                    }),
            );
        }

        div()
            .w(px(236.))
            .flex_none()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(rgb(theme.chrome))
            .border_r_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(38.))
                    .px(px(12.))
                    .border_b_1()
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.muted))
                            .child(format!("PRESETS ({})", mgr.presets.len())),
                    )
                    .child(
                        div()
                            .id("export-add-btn")
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .cursor_pointer()
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .bg(rgb(if mgr.add_menu_open {
                                theme.accent
                            } else {
                                theme.bar
                            }))
                            .border_1()
                            .border_color(rgb(if mgr.add_menu_open {
                                theme.accent
                            } else {
                                theme.border
                            }))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if mgr.add_menu_open {
                                0xff_ff_ff
                            } else {
                                theme.text
                            }))
                            .hover(|s| s.bg(rgb(theme.accent)).text_color(rgb(0xff_ff_ff)))
                            .child(icon_xs(PLUS_ICON, 0xff_ff_ff))
                            .child("Add…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_mgr.add_menu_open = !this.export_mgr.add_menu_open;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("export-presets-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(7.))
                    .border_t_1()
                    .border_color(rgb(theme.border))
                    .text_size(px(10.))
                    .text_color(rgb(theme.muted))
                    .child("Stored in .ferrix/export.ron"),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn export_details_pane(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mgr = &self.export_mgr;
        let Some(preset) = mgr.active_preset() else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(theme.muted))
                .child("Add a preset to configure project export.");
        };

        let host_ready = preset.target.is_host_native();
        let has_binary = Self::find_runtime_binary().is_some();
        let (badge_fill, badge_ink, badge_text) =
            if host_ready && preset.include_runtime && has_binary {
                (0x0f_2e_22, 0x4a_de_80, "Native Runtime Ready")
            } else if host_ready {
                (0x13_26_3a, 0x38_bd_f8, "Host Data Bundle")
            } else {
                (0x2d_20_0c, 0xfb_bf_24, "Cross-Target Layout")
            };

        let preset_header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .h(px(42.))
            .px(px(16.))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(icon_sm(
                        target_icon(preset.target),
                        target_color(preset.target),
                    ))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .text_color(rgb(theme.text))
                            .truncate()
                            .child(preset.name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(99.))
                            .bg(rgb(badge_fill))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(badge_ink))
                            .child(badge_text),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .p(px(2.))
                    .rounded(px(7.))
                    .bg(rgb(theme.chrome))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .id("export-profile-release")
                            .cursor_pointer()
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .when(!preset.debug, |s| {
                                s.bg(rgb(theme.accent)).text_color(rgb(0xff_ff_ff))
                            })
                            .when(preset.debug, |s| s.text_color(rgb(theme.muted)))
                            .child("Release")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_mgr.set_active_debug(false);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("export-profile-debug")
                            .cursor_pointer()
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .when(preset.debug, |s| {
                                s.bg(rgb(theme.accent)).text_color(rgb(0xff_ff_ff))
                            })
                            .when(!preset.debug, |s| s.text_color(rgb(theme.muted)))
                            .child("Debug")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_mgr.set_active_debug(true);
                                cx.notify();
                            })),
                    ),
            );

        let mut tabs_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(34.))
            .px(px(14.))
            .bg(rgb(theme.chrome))
            .border_b_1()
            .border_color(rgb(theme.border));
        for (i, tab) in ExportTab::ALL.into_iter().enumerate() {
            let active = mgr.tab == tab;
            tabs_bar = tabs_bar.child(
                div()
                    .id(("export-subtab", i))
                    .cursor_pointer()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .text_size(px(11.5))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .when(active, |s| {
                        s.bg(rgb(theme.bar))
                            .text_color(rgb(theme.text))
                            .border_1()
                            .border_color(rgb(theme.border))
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(theme.muted))
                            .hover(|h| h.text_color(rgb(theme.text)))
                    })
                    .child(tab.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_mgr.set_tab(tab);
                        this.export_refresh_preview();
                        cx.notify();
                    })),
            );
        }

        let body = match mgr.tab {
            ExportTab::Options => self.export_options_tab(cx),
            ExportTab::Resources => self.export_resources_tab(cx),
            ExportTab::Advanced => self.export_advanced_tab(cx),
        };

        let mut banners = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(4.))
            .px(px(16.))
            .pb(px(8.));
        let mut has_banner = false;

        if let Some(err) = &mgr.field_error {
            has_banner = true;
            banners = banners.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .bg(rgb(0x003b_1216))
                    .border_1()
                    .border_color(rgb(0x99_1b_1b))
                    .text_size(px(11.))
                    .text_color(rgb(0xfc_a5_a5))
                    .child(icon_xs(WARN_ICON, 0xf8_71_71))
                    .child(err.clone()),
            );
        } else if let Some(Ok(preview)) = &mgr.preview
            && let Some(first_warn) = preview.warnings.first()
        {
            has_banner = true;
            banners = banners.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .bg(rgb(0x2a_1f_0c))
                    .border_1()
                    .border_color(rgb(0x78_47_10))
                    .text_size(px(10.5))
                    .text_color(rgb(0xfd_e6_8a))
                    .child(icon_xs(WARN_ICON, 0xfb_bf_24))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(first_warn.clone()),
                    ),
            );
        }

        if let Some(res) = &mgr.last_result {
            has_banner = true;
            let reveal_path = res.bundle_root.clone();
            banners = banners.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(rgb(if res.ok { 0x0d_29_1f } else { 0x003b_1216 }))
                    .border_1()
                    .border_color(rgb(if res.ok { 0x16_65_34 } else { 0x99_1b_1b }))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(icon_sm(
                                if res.ok { CHECK_ICON } else { WARN_ICON },
                                if res.ok { 0x4a_de_80 } else { 0xf8_71_71 },
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if res.ok {
                                                0xbb_f7_d0
                                            } else {
                                                0xfe_ca_ca
                                            }))
                                            .truncate()
                                            .child(res.summary.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(rgb(theme.muted))
                                            .truncate()
                                            .child(res.detail.clone()),
                                    ),
                            ),
                    )
                    .when_some(reveal_path, |s, path| {
                        s.child(
                            div()
                                .id("export-reveal-btn")
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(4.))
                                .cursor_pointer()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .bg(rgb(theme.bar))
                                .border_1()
                                .border_color(rgb(theme.border))
                                .text_size(px(10.5))
                                .text_color(rgb(theme.text))
                                .hover(|h| h.bg(rgb(theme.border)))
                                .child(icon_xs(FOLDER_OPEN_ICON, 0x38_bd_f8))
                                .child("Reveal")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.reveal_export_path(&path);
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(preset_header)
            .child(tabs_bar)
            .child(
                div()
                    .id("export-tab-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .py(px(12.))
                    .child(body),
            )
            .when(has_banner, |s| s.child(banners))
    }

    #[allow(clippy::too_many_lines)]
    fn export_options_tab(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let Some(preset) = self.export_mgr.active_preset() else {
            return div();
        };

        let mut target_pills = div().flex().flex_wrap().gap(px(5.));
        for (i, target) in ExportTarget::ALL.into_iter().enumerate() {
            let active = preset.target == target;
            target_pills = target_pills.child(
                div()
                    .id(("export-opt-target", i))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .px(px(9.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .text_size(px(11.))
                    .when(active, |s| {
                        s.bg(rgb(theme.accent))
                            .border_color(rgb(theme.accent))
                            .text_color(rgb(0xff_ff_ff))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |s| {
                        s.bg(rgb(theme.bar))
                            .border_color(rgb(theme.border))
                            .text_color(rgb(theme.muted))
                            .hover(|h| h.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                    })
                    .child(icon_xs(
                        target_icon(target),
                        if active {
                            0xff_ff_ff
                        } else {
                            target_color(target)
                        },
                    ))
                    .child(target.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_set_target(target);
                        cx.notify();
                    })),
            );
        }

        let resolved_out = match &self.export_mgr.preview {
            Some(Ok(preview)) => preview
                .bundle_root
                .strip_prefix(&self.project_root)
                .unwrap_or(&preview.bundle_root)
                .display()
                .to_string(),
            Some(Err(err)) => format!("Error: {err}"),
            None => "exports/".into(),
        };

        let icon_label = preset
            .icon_path
            .clone()
            .or_else(|| self.settings.game_icon.clone())
            .unwrap_or_else(|| "Default Ferrix".into());
        let has_custom_icon = preset.icon_path.is_some();
        let include_rt = preset.include_runtime;
        let host_native = preset.target.is_host_native();

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme.muted))
                            .child("Target Platform"),
                    )
                    .child(target_pills),
            )
            .child(self.export_text_field(
                "export-f-name",
                "Preset Name",
                ExportField::PresetName,
                "macos-release",
                cx,
            ));

        if preset.target == ExportTarget::Custom {
            col = col.child(self.export_text_field(
                "export-f-custom-slug",
                "Custom Target Slug",
                ExportField::CustomTarget,
                "steam-deck",
                cx,
            ));
        }

        col.child(self.export_text_field(
            "export-f-app",
            "Application Name",
            ExportField::AppName,
            "MyGame",
            cx,
        ))
        .child(self.export_text_field(
            "export-f-bundle-id",
            "Bundle Identifier",
            ExportField::BundleId,
            "com.studio.mygame",
            cx,
        ))
        .child(self.export_text_field(
            "export-f-version",
            "Version",
            ExportField::Version,
            "0.1.0",
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(self.export_text_field(
                    "export-f-outdir",
                    "Export Path",
                    ExportField::OutputDir,
                    "exports",
                    cx,
                ))
                .child(
                    div()
                        .pl(px(148.))
                        .text_size(px(10.))
                        .text_color(rgb(theme.muted))
                        .truncate()
                        .child(format!("Output bundle → {resolved_out}")),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(30.))
                .child(
                    div()
                        .w(px(140.))
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(rgb(theme.muted))
                        .child("Runtime Binary"),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .id("export-opt-runtime")
                                .cursor_pointer()
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .bg(rgb(if include_rt && host_native {
                                    theme.accent
                                } else {
                                    theme.bar
                                }))
                                .border_1()
                                .border_color(rgb(if include_rt && host_native {
                                    theme.accent
                                } else {
                                    theme.border
                                }))
                                .text_color(rgb(if include_rt && host_native {
                                    0xff_ff_ff
                                } else {
                                    theme.muted
                                }))
                                .child(if !host_native {
                                    "Unavailable (Cross-Target)"
                                } else if include_rt {
                                    "Include Executable"
                                } else {
                                    "Data Bundle Only"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_mgr.toggle_include_runtime();
                                    this.export_refresh_preview();
                                    cx.notify();
                                })),
                        )
                        .child(div().text_size(px(10.)).text_color(rgb(theme.muted)).child(
                            if Self::find_runtime_binary().is_some() {
                                "horror_kit found"
                            } else {
                                "build horror_kit to embed"
                            },
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(30.))
                .child(
                    div()
                        .w(px(140.))
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(rgb(theme.muted))
                        .child("App Icon"),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("export-opt-icon")
                                .cursor_pointer()
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .bg(rgb(theme.bar))
                                .border_1()
                                .border_color(rgb(theme.border))
                                .text_size(px(11.))
                                .text_color(rgb(theme.text))
                                .hover(|s| s.bg(rgb(theme.border)))
                                .child(icon_label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_cycle_preset_icon();
                                    cx.notify();
                                })),
                        )
                        .when(has_custom_icon, |s| {
                            s.child(
                                div()
                                    .id("export-opt-icon-reset")
                                    .cursor_pointer()
                                    .px(px(8.))
                                    .py(px(4.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme.bar))
                                    .text_size(px(10.5))
                                    .text_color(rgb(theme.muted))
                                    .hover(|h| h.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                                    .child("Use Default")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.export_mgr.set_active_icon(None);
                                        this.export_refresh_preview();
                                        cx.notify();
                                    })),
                            )
                        }),
                ),
        )
    }

    #[allow(clippy::too_many_lines)]
    fn export_resources_tab(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;

        let mut preview_box = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgb(theme.chrome))
            .border_1()
            .border_color(rgb(theme.border));

        match &self.export_mgr.preview {
            Some(Ok(preview)) => {
                preview_box =
                    preview_box.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme.text))
                                    .child(format!(
                                        "Packaged Files ({} · {})",
                                        preview.files.len(),
                                        format_bytes(preview.total_bytes)
                                    )),
                            )
                            .child(div().text_size(px(10.)).text_color(rgb(theme.muted)).child(
                                format!("{} excluded automatically", preview.excluded_count),
                            )),
                    );
                let mut file_rows = div().flex().flex_col().gap(px(2.));
                if preview.files.is_empty() {
                    file_rows = file_rows.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(theme.muted))
                            .child("No packageable files found yet."),
                    );
                } else {
                    for path in preview.files.iter().take(40) {
                        file_rows = file_rows.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(theme.muted))
                                .truncate()
                                .child(path.clone()),
                        );
                    }
                    if preview.files.len() > 40 {
                        file_rows = file_rows.child(
                            div()
                                .text_size(px(10.))
                                .text_color(rgb(0x60_a5_fa))
                                .child(format!("… and {} more files", preview.files.len() - 40)),
                        );
                    }
                }
                preview_box = preview_box.child(
                    div()
                        .id("export-preview-files")
                        .max_h(px(135.))
                        .overflow_y_scroll()
                        .child(file_rows),
                );
            }
            Some(Err(err)) => {
                preview_box = preview_box.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0xf8_71_71))
                        .child(format!("Preview error: {err}")),
                );
            }
            None => {
                preview_box = preview_box.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme.muted))
                        .child("Click Refresh to scan project files."),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(rgb(theme.chrome))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text))
                            .child("Automatic Bundle Rules"),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(theme.muted))
                            .child("Included: scenes/, assets/, scripts/, prefabs/, HUD, assets.lock (plus legacy .ferrix/sandbox.ron)"),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(theme.muted))
                            .child("Stripped: *.blend, .git, target/, exports/, .ferrix_cache/, editor & MCP configs"),
                    ),
            )
            .child(self.export_text_field(
                "export-f-include",
                "Extra Include Paths",
                ExportField::IncludePaths,
                "README.txt, data/extra.ron",
                cx,
            ))
            .child(self.export_text_field(
                "export-f-exclude",
                "Exclude Patterns",
                ExportField::ExcludePatterns,
                "*.psd, assets/wip/",
                cx,
            ))
            .child(self.export_text_field(
                "export-f-datadir",
                "Custom Data Subdir",
                ExportField::DataSubdir,
                "content (Custom target only)",
                cx,
            ))
            .child(preview_box)
    }

    fn export_advanced_tab(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let cli_cmd = self.export_mgr.cli_command_for_active();

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.export_text_field(
                "export-f-meta",
                "Manifest Metadata",
                ExportField::Metadata,
                "channel=itch, build=1",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(self.export_text_field(
                        "export-f-hook",
                        "Post-Export Hook",
                        ExportField::PostHook,
                        "codesign --deep --force -s - \"$FERRIX_EXPORT_BUNDLE\"",
                        cx,
                    ))
                    .child(
                        div()
                            .pl(px(148.))
                            .text_size(px(10.))
                            .text_color(rgb(theme.muted))
                            .child("Env vars: FERRIX_EXPORT_BUNDLE, FERRIX_EXPORT_DATA, FERRIX_EXPORT_MANIFEST, FERRIX_EXPORT_TARGET, FERRIX_EXPORT_APP_NAME"),
                    ),
            )
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(rgb(theme.chrome))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.muted))
                            .child("CLI / CI EQUIVALENT"),
                    )
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .bg(rgb(theme.panel))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(11.))
                            .text_color(rgb(0x93_c5_fd))
                            .child(cli_cmd),
                    ),
            )
    }

    fn export_text_field(
        &self,
        id: &'static str,
        label: &'static str,
        field: ExportField,
        placeholder: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.workspace.palette;
        let is_editing = self
            .export_mgr
            .editing_field
            .as_ref()
            .is_some_and(|(f, _)| *f == field);
        let value = self.export_mgr.field_display_value(field);
        let empty = value.is_empty();
        let display = if is_editing {
            format!("{value}│")
        } else if empty {
            placeholder.to_owned()
        } else {
            value
        };

        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .w(px(140.))
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(rgb(theme.muted))
                    .child(label),
            )
            .child(
                div()
                    .id(id)
                    .flex_1()
                    .min_w_0()
                    .cursor_text()
                    .h(px(26.))
                    .px(px(9.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(rgb(if is_editing { theme.chrome } else { theme.bar }))
                    .border_1()
                    .border_color(rgb(if is_editing {
                        theme.accent
                    } else {
                        theme.border
                    }))
                    .text_size(px(11.5))
                    .text_color(rgb(if !is_editing && empty {
                        theme.muted
                    } else {
                        theme.text
                    }))
                    .hover(|s| {
                        s.border_color(rgb(if is_editing { theme.accent } else { 0x4b_55_63 }))
                    })
                    .child(div().flex_1().min_w_0().truncate().child(display))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.export_mgr.begin_field(field);
                            cx.notify();
                        }),
                    ),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn export_modal_footer(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let mgr = &self.export_mgr;
        let multi = mgr.presets.len() > 1;
        let active_label = mgr
            .active_preset()
            .map_or("Export Project".to_owned(), |p| {
                format!("Export {}", p.target.short_label())
            });

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(50.))
            .px(px(16.))
            .bg(rgb(theme.chrome))
            .border_t_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("export-save-presets")
                            .cursor_pointer()
                            .h(px(30.))
                            .px(px(11.))
                            .flex()
                            .items_center()
                            .rounded(px(7.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(if mgr.dirty {
                                theme.accent
                            } else {
                                theme.border
                            }))
                            .text_size(px(11.5))
                            .text_color(rgb(if mgr.dirty { theme.text } else { theme.muted }))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            .child(if mgr.dirty {
                                "Save Presets"
                            } else {
                                "Presets Saved"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_save_presets();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("export-refresh-preview")
                            .cursor_pointer()
                            .h(px(30.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .rounded(px(7.))
                            .bg(rgb(theme.bar))
                            .border_1()
                            .border_color(rgb(theme.border))
                            .text_size(px(11.5))
                            .text_color(rgb(theme.muted))
                            .hover(|s| s.bg(rgb(theme.border)).text_color(rgb(theme.text)))
                            .child(icon_xs(REFRESH_ICON, theme.muted))
                            .child("Scan Files")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = this.export_mgr.commit_field();
                                this.export_refresh_preview();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(multi, |s| {
                        s.child(
                            div()
                                .id("export-run-all")
                                .cursor_pointer()
                                .h(px(30.))
                                .px(px(12.))
                                .flex()
                                .items_center()
                                .rounded(px(7.))
                                .bg(rgb(theme.bar))
                                .border_1()
                                .border_color(rgb(theme.border))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme.text))
                                .hover(|h| h.bg(rgb(theme.border)))
                                .child(format!("Export All ({})", mgr.presets.len()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_all_presets();
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("export-run-selected")
                            .cursor_pointer()
                            .h(px(30.))
                            .px(px(14.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(7.))
                            .bg(rgb(0x25_63_eb))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xff_ff_ff))
                            .hover(|s| s.bg(rgb(0x3b_82_f6)))
                            .child(icon_sm(EXPORT_ICON, 0xff_ff_ff))
                            .child(active_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_active_project();
                                cx.notify();
                            })),
                    ),
            )
    }
}
