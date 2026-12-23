//! GPUI 0.3 Timeline dock UI for the Interactive Animation Curve & Dope-Sheet Editor.
#![cfg(feature = "editor")]

use crate::{
    Editor,
    anim_editor::{
        AnimEditorState, AnimEditorTab, BezierHandleKind, DOPE_ROW_H, HitTarget, RULER_H,
        TRACK_LIST_W, channel_label,
    },
};
use ferrix_anim::{EasingPreset, track_channel_count};
use glam::Vec2;
use gpui::{
    Context, Div, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Path,
    PathBuilder, Pixels, Point, Rgba, ScrollEvent, canvas, div, point, prelude::*, px, rgb, rgba,
};
use std::f32::consts::TAU;

const HALO: u32 = 0x0b_0e_14_c0;
const PLAYHEAD_RED: u32 = 0xef_44_44_ff;
const GOLD: u32 = 0xff_d6_33_ff;
const CYAN: u32 = 0x38_bd_f8_ff;
const OUT_HANDLE_COL: u32 = 0xf9_73_16_ff;
const IN_HANDLE_COL: u32 = 0xd9_46_ef_ff;
const TANGENT_LINE_COL: u32 = 0xfb_bf_24_b8;

const CHANNEL_RGB: [u32; 3] = [0xef_44_44, 0x22_c5_5e, 0x3b_82_f6];

fn to_pt(origin: Point<Pixels>, p: Vec2) -> Point<Pixels> {
    origin + point(px(p.x), px(p.y))
}

fn stroke_line(
    out: &mut Vec<(Path, Rgba)>,
    origin: Point<Pixels>,
    a: Vec2,
    b: Vec2,
    width: f32,
    col: u32,
) {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(to_pt(origin, a));
    path.line_to(to_pt(origin, b));
    if let Ok(built) = path.build() {
        out.push((built, rgba(col)));
    }
}

fn stroke_poly(
    out: &mut Vec<(Path, Rgba)>,
    origin: Point<Pixels>,
    pts: &[Vec2],
    width: f32,
    col: u32,
) {
    if pts.len() < 2 {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(to_pt(origin, pts[0]));
    for p in &pts[1..] {
        path.line_to(to_pt(origin, *p));
    }
    if let Ok(built) = path.build() {
        out.push((built, rgba(col)));
    }
}

fn fill_poly(out: &mut Vec<(Path, Rgba)>, origin: Point<Pixels>, pts: &[Vec2], col: u32) {
    if pts.len() < 3 {
        return;
    }
    let mut path = PathBuilder::fill();
    path.move_to(to_pt(origin, pts[0]));
    for p in &pts[1..] {
        path.line_to(to_pt(origin, *p));
    }
    path.close();
    if let Ok(built) = path.build() {
        out.push((built, rgba(col)));
    }
}

fn diamond_pts(c: Vec2, r: f32) -> [Vec2; 4] {
    [
        c + Vec2::new(0.0, -r),
        c + Vec2::new(r, 0.0),
        c + Vec2::new(0.0, r),
        c + Vec2::new(-r, 0.0),
    ]
}

fn circle_pts(c: Vec2, r: f32, segs: usize) -> Vec<Vec2> {
    (0..=segs)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let a = TAU * (i as f32 / segs as f32);
            let (s, co) = a.sin_cos();
            c + Vec2::new(co, s) * r
        })
        .collect()
}

fn paint_grid_and_ruler(
    st: &AnimEditorState,
    origin: Point<Pixels>,
    size: Vec2,
    out: &mut Vec<(Path, Rgba)>,
) {
    // Ruler background band
    fill_poly(
        out,
        origin,
        &[
            Vec2::new(0.0, 0.0),
            Vec2::new(size.x, 0.0),
            Vec2::new(size.x, RULER_H),
            Vec2::new(0.0, RULER_H),
        ],
        0x16_19_22_ff,
    );
    stroke_line(
        out,
        origin,
        Vec2::new(0.0, RULER_H),
        Vec2::new(size.x, RULER_H),
        1.0,
        0x2a_2e_3a_ff,
    );

    // Adaptive vertical time grid ticks
    let step = if st.zoom_x >= 180.0 {
        0.25
    } else if st.zoom_x >= 75.0 {
        0.5
    } else {
        1.0
    };
    let start_t = (st.scroll_x / step).floor() * step;
    let end_t = st.x_to_time(size.x) + step;
    let mut t = start_t.max(0.0);
    let mut guard = 0usize;
    while t <= end_t && guard < 256 {
        let x = st.time_to_x(t);
        if x >= 0.0 && x <= size.x {
            let is_major = (t - t.round()).abs() < 1e-3;
            let tick_top = if is_major { 4.0 } else { 12.0 };
            stroke_line(
                out,
                origin,
                Vec2::new(x, tick_top),
                Vec2::new(x, RULER_H),
                1.0,
                if is_major {
                    0x7c_86_9a_cc
                } else {
                    0x4b_55_63_88
                },
            );
            stroke_line(
                out,
                origin,
                Vec2::new(x, RULER_H),
                Vec2::new(x, size.y),
                1.0,
                if is_major {
                    0xff_ff_ff_14
                } else {
                    0xff_ff_ff_08
                },
            );
        }
        t += step;
        guard += 1;
    }

    // Clip duration boundary line
    let dur_x = st.time_to_x(st.duration());
    if dur_x >= 0.0 && dur_x <= size.x {
        stroke_line(
            out,
            origin,
            Vec2::new(dur_x, RULER_H),
            Vec2::new(dur_x, size.y),
            1.5,
            0x60_a5_fa_66,
        );
    }
}

fn paint_dope_sheet(
    st: &AnimEditorState,
    origin: Point<Pixels>,
    size: Vec2,
    out: &mut Vec<(Path, Rgba)>,
) {
    for (ti, track) in st.clip.tracks.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let top = RULER_H + ti as f32 * DOPE_ROW_H;
        let bottom = top + DOPE_ROW_H;
        if top > size.y {
            break;
        }
        let is_sel_track = st.selected_track == Some(ti);
        let is_shown = st.is_track_visible_in_overlay(ti);
        if is_sel_track || ti % 2 == 1 {
            fill_poly(
                out,
                origin,
                &[
                    Vec2::new(0.0, top),
                    Vec2::new(size.x, top),
                    Vec2::new(size.x, bottom),
                    Vec2::new(0.0, bottom),
                ],
                if is_sel_track {
                    0x3b_82_f6_1c
                } else {
                    0xff_ff_ff_05
                },
            );
        }
        // Subtle left color stripe matching the track's curve overlay color
        fill_poly(
            out,
            origin,
            &[
                Vec2::new(0.0, top + 2.0),
                Vec2::new(3.0, top + 2.0),
                Vec2::new(3.0, bottom - 2.0),
                Vec2::new(0.0, bottom - 2.0),
            ],
            AnimEditorState::track_color_rgba(ti, if is_shown { 0xe0 } else { 0x40 }),
        );
        stroke_line(
            out,
            origin,
            Vec2::new(0.0, bottom),
            Vec2::new(size.x, bottom),
            1.0,
            0x22_26_30_aa,
        );

        let cy = AnimEditorState::dope_row_center_y(ti);
        for (ki, key) in track.keyframes.iter().enumerate() {
            let x = st.time_to_x(key.time);
            if x < -12.0 || x > size.x + 12.0 {
                continue;
            }
            let selected = st.is_key_selected(ti, ki);
            let hovered = st.hover == Some(HitTarget::Keyframe { track: ti, key: ki });
            let r = if selected {
                6.5
            } else if hovered {
                6.0
            } else {
                5.0
            };
            let col = if selected {
                GOLD
            } else if hovered {
                CYAN
            } else {
                AnimEditorState::track_color_rgba(ti, if is_shown { 0xee } else { 0x55 })
            };
            let c = Vec2::new(x, cy);
            fill_poly(out, origin, &diamond_pts(c, r + 1.4), HALO);
            fill_poly(out, origin, &diamond_pts(c, r), col);
        }
    }
}

fn paint_curve_editor(
    st: &AnimEditorState,
    origin: Point<Pixels>,
    size: Vec2,
    out: &mut Vec<(Path, Rgba)>,
) {
    // Horizontal value grid lines
    for step in 0..=4 {
        #[allow(clippy::cast_precision_loss)]
        let frac = step as f32 / 4.0;
        let v = st.value_min + (st.value_max - st.value_min) * frac;
        let y = st.value_to_y(v, size.y);
        stroke_line(
            out,
            origin,
            Vec2::new(0.0, y),
            Vec2::new(size.x, y),
            1.0,
            0xff_ff_ff_0c,
        );
    }
    // Zero baseline if visible
    if st.value_min <= 0.0 && st.value_max >= 0.0 {
        let y0 = st.value_to_y(0.0, size.y);
        stroke_line(
            out,
            origin,
            Vec2::new(0.0, y0),
            Vec2::new(size.x, y0),
            1.2,
            0x94_a3_b8_44,
        );
    }

    // Paint all visible overlaid curves in painter's order (active track highlighted last on top).
    let plots = st.sample_overlay_curves(size.y, 24);
    if plots.is_empty() {
        return;
    }
    for plot in &plots {
        if plot.draw_halo {
            stroke_poly(out, origin, &plot.points, plot.stroke_width + 1.6, HALO);
        }
        stroke_poly(
            out,
            origin,
            &plot.points,
            plot.stroke_width,
            plot.color_rgba,
        );
    }

    // Draw Bézier tangent handles for the primary selected keyframe (if its track is visible)
    if let (Some(ti), Some(ki)) = (st.selected_track, st.selected_key)
        && st.is_track_visible_in_overlay(ti)
        && let Some((p0, p1, p2, p3)) = st.bezier_handle_positions(ti, ki, size.y)
    {
        stroke_line(out, origin, p0, p1, 1.6, TANGENT_LINE_COL);
        stroke_line(out, origin, p3, p2, 1.6, TANGENT_LINE_COL);

        let hover_out = st.hover
            == Some(HitTarget::BezierHandle {
                track: ti,
                key: ki,
                kind: BezierHandleKind::OutTangent,
            });
        let hover_in = st.hover
            == Some(HitTarget::BezierHandle {
                track: ti,
                key: ki,
                kind: BezierHandleKind::InTangent,
            });
        let r_out = if hover_out { 6.5 } else { 5.0 };
        let r_in = if hover_in { 6.5 } else { 5.0 };

        fill_poly(out, origin, &circle_pts(p1, r_out + 1.4, 12), HALO);
        fill_poly(out, origin, &circle_pts(p1, r_out, 12), OUT_HANDLE_COL);
        fill_poly(out, origin, &circle_pts(p2, r_in + 1.4, 12), HALO);
        fill_poly(out, origin, &circle_pts(p2, r_in, 12), IN_HANDLE_COL);
    }

    paint_curve_keyframes(st, origin, size, out);
}

fn paint_curve_keyframes(
    st: &AnimEditorState,
    origin: Point<Pixels>,
    size: Vec2,
    out: &mut Vec<(Path, Rgba)>,
) {
    // Keyframe dots across all visible overlaid tracks (inactive tracks first, active track on top)
    let active_ti = st.active_track_index();
    let visible = st.visible_overlay_tracks();
    let multi_track = visible.len() > 1;
    let mut ordered = visible;
    ordered.sort_by_key(|&ti| usize::from(active_ti == Some(ti)));

    for ti in ordered {
        let Some(track) = st.clip.tracks.get(ti) else {
            continue;
        };
        let is_active_track = active_ti == Some(ti);
        let eff_ch = st.effective_channel_for_track(ti);
        let chan_count = track_channel_count(track.property);

        // Secondary enabled channels get subtle small keyframe ticks
        if chan_count > 1 {
            for (ch, &enabled) in st.channel_mask.iter().enumerate() {
                if !enabled || ch == eff_ch {
                    continue;
                }
                let col = if multi_track {
                    AnimEditorState::track_color_rgba(ti, if is_active_track { 0x99 } else { 0x55 })
                } else {
                    (CHANNEL_RGB[ch] << 8) | 0x88
                };
                for (ki, _) in track.keyframes.iter().enumerate() {
                    let Some(pt) = st.overlay_keyframe_pos(ti, ki, ch, size.y) else {
                        continue;
                    };
                    if pt.x < -12.0 || pt.x > size.x + 12.0 {
                        continue;
                    }
                    fill_poly(out, origin, &circle_pts(pt, 3.0, 8), col);
                }
            }
        }

        // Primary channel keyframe markers
        for (ki, _) in track.keyframes.iter().enumerate() {
            let Some(pt) = st.overlay_keyframe_pos(ti, ki, eff_ch, size.y) else {
                continue;
            };
            if pt.x < -12.0 || pt.x > size.x + 12.0 {
                continue;
            }
            let selected = st.is_key_selected(ti, ki);
            let hovered = st.hover == Some(HitTarget::Keyframe { track: ti, key: ki });
            let r = if selected {
                6.0
            } else if hovered {
                5.5
            } else if is_active_track {
                4.8
            } else {
                3.8
            };
            let col = if selected {
                GOLD
            } else if hovered {
                CYAN
            } else if is_active_track {
                0xf8_fa_fc_ff
            } else {
                AnimEditorState::track_color_rgba(ti, 0xe8)
            };
            fill_poly(out, origin, &circle_pts(pt, r + 1.5, 12), HALO);
            fill_poly(out, origin, &circle_pts(pt, r, 12), col);
        }
    }
}

fn paint_playhead(
    st: &AnimEditorState,
    origin: Point<Pixels>,
    size: Vec2,
    out: &mut Vec<(Path, Rgba)>,
) {
    let x = st.time_to_x(st.current_time);
    if x < -8.0 || x > size.x + 8.0 {
        return;
    }
    stroke_line(
        out,
        origin,
        Vec2::new(x, RULER_H),
        Vec2::new(x, size.y),
        1.8,
        PLAYHEAD_RED,
    );
    fill_poly(
        out,
        origin,
        &[
            Vec2::new(x - 6.0, 2.0),
            Vec2::new(x + 6.0, 2.0),
            Vec2::new(x + 6.0, 12.0),
            Vec2::new(x, RULER_H),
            Vec2::new(x - 6.0, 12.0),
        ],
        PLAYHEAD_RED,
    );
}

impl Editor {
    fn anim_plot_local(&self, pos: Point<Pixels>) -> (Vec2, f32) {
        let (origin, size) = self.anim_editor.canvas_bounds();
        let local = Vec2::new(f32::from(pos.x), f32::from(pos.y)) - origin;
        (local, size.y.max(60.0))
    }

    fn anim_btn(&self, id: &'static str, label: &str, active: bool) -> gpui::Stateful<Div> {
        let theme = self.workspace.palette;
        div()
            .id(id)
            .flex_none()
            .whitespace_nowrap()
            .cursor_pointer()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(if active { theme.accent } else { theme.border }))
            .px(px(5.))
            .py(px(2.))
            .text_size(px(10.5))
            .bg(rgb(if active { 0x16_2a_3a } else { theme.bar }))
            .text_color(rgb(if active { theme.accent } else { theme.text }))
            .hover(|s| s.bg(rgb(theme.border)))
            .child(label.to_owned())
    }

    /// Keyboard shortcuts when the Timeline dock is open.
    pub fn anim_key_down(&mut self, key: &str, command: bool, shift: bool) -> bool {
        if command && key == "z" {
            let changed = if shift {
                self.anim_editor.redo()
            } else {
                self.anim_editor.undo()
            };
            if changed {
                self.anim_commit_to_scene();
            }
            return changed;
        }
        if command && key == "y" {
            let changed = self.anim_editor.redo();
            if changed {
                self.anim_commit_to_scene();
            }
            return changed;
        }
        if command && key == "a" {
            return self.anim_editor.select_all_visible_keys() > 0;
        }
        match key {
            " " | "space" => {
                self.anim_editor.toggle_play();
                self.timeline_playing = self.anim_editor.playing;
                self.anim_commit_to_scene();
                true
            }
            "tab" => {
                self.anim_editor.tab = match self.anim_editor.tab {
                    AnimEditorTab::DopeSheet => AnimEditorTab::CurveEditor,
                    AnimEditorTab::CurveEditor => AnimEditorTab::DopeSheet,
                };
                true
            }
            "o" => {
                self.anim_editor.toggle_curve_overlay_mode();
                true
            }
            "k" => {
                if self.anim_selected_target_sid().is_some() {
                    self.anim_capture_selected_key();
                } else if self.anim_editor.add_keyframe_on_selected_track() {
                    self.anim_commit_to_scene();
                }
                true
            }
            "backspace" | "delete" => {
                if self.anim_editor.delete_selected_keyframe() {
                    self.anim_commit_to_scene();
                    return true;
                }
                false
            }
            "escape" => {
                if self.anim_editor.is_dragging() {
                    self.anim_editor.cancel_drag();
                    self.anim_commit_to_scene();
                    return true;
                }
                false
            }
            "f" => {
                let (_, size) = self.anim_editor.canvas_bounds();
                self.anim_editor.frame_all(size.x);
                true
            }
            "1" => self.apply_preset_shortcut(EasingPreset::Linear),
            "2" => self.apply_preset_shortcut(EasingPreset::EaseIn),
            "3" => self.apply_preset_shortcut(EasingPreset::EaseOut),
            "4" => self.apply_preset_shortcut(EasingPreset::EaseInOut),
            "5" => self.apply_preset_shortcut(EasingPreset::Overshoot),
            "6" => self.apply_preset_shortcut(EasingPreset::BounceBack),
            "7" => self.apply_preset_shortcut(EasingPreset::Snappy),
            "8" => self.apply_preset_shortcut(EasingPreset::Step),
            _ => false,
        }
    }

    fn apply_preset_shortcut(&mut self, preset: EasingPreset) -> bool {
        if self.anim_editor.apply_easing_preset(preset) {
            self.anim_commit_to_scene();
            return true;
        }
        false
    }

    /// Render the interactive Timeline dock (Dope Sheet + Bézier Curve Editor).
    #[allow(clippy::too_many_lines)]
    pub fn anim_timeline_dock(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.workspace.palette;
        let st = &self.anim_editor;
        let tab = st.tab;
        let dur = st.duration();
        let active_preset = st.active_easing_preset();

        // ---- Transport & Editing Bar ----
        let mut bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .min_h(px(32.))
            .px(px(8.))
            .py(px(3.))
            .gap(px(4.))
            .bg(rgb(theme.chrome))
            .border_b_1()
            .border_color(rgb(theme.border));

        let mut left_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(3.))
            .child(
                div()
                    .max_w(px(96.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text))
                    .pr(px(4.))
                    .child(st.clip.name.clone()),
            )
            .child(
                self.anim_btn(
                    "anim-play",
                    if st.playing { "Pause" } else { "Play" },
                    st.playing,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.anim_editor.toggle_play();
                    this.timeline_playing = this.anim_editor.playing;
                    this.anim_commit_to_scene();
                    cx.notify();
                })),
            )
            .child(
                self.anim_btn("anim-stop", "Stop", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.stop();
                        this.timeline_playing = false;
                        this.anim_commit_to_scene();
                        cx.notify();
                    })),
            )
            .child(
                self.anim_btn("anim-loop", "Loop", st.looping())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.toggle_loop();
                        this.anim_commit_to_scene();
                        cx.notify();
                    })),
            )
            .child(
                self.anim_btn("anim-tab-dope", "Dope", tab == AnimEditorTab::DopeSheet)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.tab = AnimEditorTab::DopeSheet;
                        cx.notify();
                    })),
            )
            .child(
                self.anim_btn("anim-tab-curve", "Curve", tab == AnimEditorTab::CurveEditor)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.tab = AnimEditorTab::CurveEditor;
                        cx.notify();
                    })),
            )
            .child(
                self.anim_btn(
                    "anim-snap",
                    &format!("Snap {}", st.snap_label()),
                    st.snap_fps.is_some(),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.anim_editor.cycle_snap_fps();
                    cx.notify();
                })),
            )
            .child(
                self.anim_btn("anim-add-key", "+Key", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_selected_target_sid().is_some() {
                            this.anim_capture_selected_key();
                        } else if this.anim_editor.add_keyframe_on_selected_track() {
                            this.anim_commit_to_scene();
                        }
                        cx.notify();
                    })),
            )
            .child(
                self.anim_btn("anim-del-key", "-Key", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.delete_selected_keyframe() {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            );

        // Overlay + Channel selector in Curve Editor mode
        if tab == AnimEditorTab::CurveEditor {
            left_controls = left_controls.child(
                self.anim_btn("anim-overlay", "Overlay", st.curve_overlay_mode)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.toggle_curve_overlay_mode();
                        cx.notify();
                    })),
            );
            for (ch, &col) in CHANNEL_RGB.iter().enumerate() {
                let active = st.active_channel == ch;
                let shown = st.channel_mask[ch];
                left_controls = left_controls.child(
                    div()
                        .id(("anim-ch", ch))
                        .flex_none()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(if active {
                            col
                        } else if shown {
                            0x33_41_55
                        } else {
                            theme.border
                        }))
                        .px(px(5.))
                        .py(px(2.))
                        .text_size(px(10.5))
                        .bg(rgb(if active { 0x1b_1f_2a } else { theme.bar }))
                        .text_color(rgb(if active || shown { col } else { theme.muted }))
                        .child(channel_label(ch))
                        .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                            if e.modifiers().shift {
                                this.anim_editor.toggle_channel_mask(ch);
                            } else {
                                this.anim_editor.set_active_channel(ch);
                            }
                            cx.notify();
                        })),
                );
            }
            left_controls = left_controls.child(
                self.anim_btn("anim-ch-all", "XYZ", st.channel_mask == [true, true, true])
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.toggle_all_channels_visible();
                        cx.notify();
                    })),
            );
        }

        // Easing Presets + Retime + Undo/Redo controls
        let mut right_controls = div().flex().flex_wrap().items_center().gap(px(3.));
        for (idx, preset) in EasingPreset::ALL.iter().copied().enumerate() {
            let is_active = active_preset == Some(preset);
            right_controls = right_controls.child(
                div()
                    .id(("anim-preset", idx))
                    .flex_none()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(if is_active {
                        theme.accent
                    } else {
                        theme.border
                    }))
                    .px(px(5.))
                    .py(px(2.))
                    .text_size(px(10.5))
                    .bg(rgb(if is_active { 0x16_2a_3a } else { theme.bar }))
                    .text_color(rgb(if is_active { theme.accent } else { theme.text }))
                    .hover(|s| s.bg(rgb(theme.border)))
                    .child(preset.short_label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.anim_editor.apply_easing_preset(preset) {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            );
        }

        let right_controls = right_controls
            .child(
                self.anim_btn("anim-shift-back", "-0.25", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.retime_shift(-0.25) {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-shift-fwd", "+0.25", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.retime_shift(0.25) {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-scale-half", "0.5x", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.retime_scale(0.5) {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-scale-dbl", "2x", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.retime_scale(2.0) {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-bake", "Bake", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let fps = this.anim_editor.snap_fps.unwrap_or(30.0);
                        if this.anim_editor.bake_resample(fps) {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-undo", "Undo", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.undo() {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-redo", "Redo", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.anim_editor.redo() {
                            this.anim_commit_to_scene();
                            cx.notify();
                        }
                    })),
            )
            .child(
                self.anim_btn("anim-fit", "Fit", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let (_, size) = this.anim_editor.canvas_bounds();
                        this.anim_editor.frame_all(size.x);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .pl(px(3.))
                    .text_size(px(10.5))
                    .text_color(rgb(theme.muted))
                    .child(format!("{:.2}/{:.2}s", st.current_time, dur)),
            );

        bar = bar.child(left_controls).child(right_controls);

        // ---- Left Track List Column ----
        let mut track_rows = div()
            .id("anim-track-list-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();

        if st.clip.tracks.is_empty() {
            track_rows = track_rows.child(
                div()
                    .p(px(8.))
                    .text_size(px(11.))
                    .text_color(rgb(theme.muted))
                    .child("Select an entity & click +Key to author tracks."),
            );
        } else {
            for (ti, track) in st.clip.tracks.iter().enumerate() {
                let selected = st.selected_track == Some(ti);
                let flags = st.track_flags(ti);
                let shown = st.is_track_visible_in_overlay(ti);
                let swatch_rgb = AnimEditorState::track_color_rgb(ti);

                let v_btn = div()
                    .id(("anim-tr-v", ti))
                    .flex_none()
                    .cursor_pointer()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(if flags.visible {
                        swatch_rgb
                    } else {
                        theme.border
                    }))
                    .px(px(3.))
                    .text_size(px(9.))
                    .bg(rgb(if flags.visible { 0x16_22_30 } else { theme.bar }))
                    .text_color(rgb(if flags.visible {
                        swatch_rgb
                    } else {
                        theme.muted
                    }))
                    .child("V")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.anim_editor.toggle_track_visible(ti) {
                            cx.notify();
                        }
                    }));

                let s_btn = div()
                    .id(("anim-tr-s", ti))
                    .flex_none()
                    .cursor_pointer()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(if flags.solo { 0xea_b3_08 } else { theme.border }))
                    .px(px(3.))
                    .text_size(px(9.))
                    .bg(rgb(if flags.solo { 0x33_28_0a } else { theme.bar }))
                    .text_color(rgb(if flags.solo { 0xfb_bf_24 } else { theme.muted }))
                    .child("S")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.anim_editor.toggle_track_solo(ti) {
                            cx.notify();
                        }
                    }));

                let m_btn = div()
                    .id(("anim-tr-m", ti))
                    .flex_none()
                    .cursor_pointer()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(if flags.muted {
                        0xef_44_44
                    } else {
                        theme.border
                    }))
                    .px(px(3.))
                    .text_size(px(9.))
                    .bg(rgb(if flags.muted { 0x3b_14_19 } else { theme.bar }))
                    .text_color(rgb(if flags.muted { 0xf8_71_71 } else { theme.muted }))
                    .child("M")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.anim_editor.toggle_track_mute(ti) {
                            cx.notify();
                        }
                    }));

                track_rows = track_rows.child(
                    div()
                        .id(("anim-track-row", ti))
                        .flex_none()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .h(px(DOPE_ROW_H))
                        .px(px(6.))
                        .overflow_hidden()
                        .bg(rgb(if selected { 0x1b_2b_42 } else { theme.panel }))
                        .border_b_1()
                        .border_color(rgb(0x20_24_2e))
                        .text_size(px(10.5))
                        .text_color(rgb(if selected {
                            theme.text
                        } else if shown {
                            0xc8_d1_e0
                        } else {
                            theme.muted
                        }))
                        .hover(|s| s.bg(rgb(theme.bar)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .min_w_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(3.))
                                        .h(px(13.))
                                        .rounded(px(2.))
                                        .bg(rgb(if shown { swatch_rgb } else { 0x33_41_55 })),
                                )
                                .child(
                                    div().min_w_0().overflow_hidden().whitespace_nowrap().child(
                                        format!("#{} · {}", track.target.0, track.property.label()),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(2.))
                                .child(v_btn)
                                .child(s_btn)
                                .child(m_btn)
                                .child(
                                    div()
                                        .flex_none()
                                        .pl(px(2.))
                                        .text_size(px(9.5))
                                        .text_color(rgb(theme.muted))
                                        .child(format!("{}", track.keyframes.len())),
                                ),
                        )
                        .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                            if e.modifiers().shift {
                                this.anim_editor.select_track_keys(ti);
                            } else {
                                this.anim_editor.selected_track = Some(ti);
                                let first_key = this
                                    .anim_editor
                                    .clip
                                    .tracks
                                    .get(ti)
                                    .and_then(|t| (!t.keyframes.is_empty()).then_some(0));
                                if let Some(ki) = first_key {
                                    this.anim_editor.select_key(ti, ki, false);
                                } else {
                                    this.anim_editor.selected_key = None;
                                }
                            }
                            cx.notify();
                        })),
                );
            }
        }

        let mut track_header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(RULER_H))
            .px(px(6.))
            .bg(rgb(0x16_19_22))
            .border_b_1()
            .border_color(rgb(theme.border))
            .text_size(px(10.))
            .text_color(rgb(theme.muted))
            .child(format!("Tracks ({})", st.clip.tracks.len()));

        if !st.clip.tracks.is_empty() {
            let mut hdr_btns = div().flex().items_center().gap(px(3.));
            if st.any_track_soloed() {
                hdr_btns = hdr_btns.child(
                    div()
                        .id("anim-clear-solo")
                        .cursor_pointer()
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(0xea_b3_08))
                        .px(px(4.))
                        .text_size(px(9.))
                        .text_color(rgb(0xfb_bf_24))
                        .child("ClrS")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.anim_editor.clear_all_solo() {
                                cx.notify();
                            }
                        })),
                );
            }
            hdr_btns = hdr_btns.child(
                div()
                    .id("anim-show-all-tracks")
                    .cursor_pointer()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .px(px(4.))
                    .text_size(px(9.))
                    .text_color(rgb(theme.muted))
                    .hover(|s| s.bg(rgb(theme.bar)))
                    .child("All")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.anim_editor.clear_all_solo();
                        this.anim_editor.set_all_tracks_visible(true);
                        cx.notify();
                    })),
            );
            track_header = track_header.child(hdr_btns);
        }

        let track_list = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(TRACK_LIST_W))
            .min_h_0()
            .h_full()
            .bg(rgb(theme.panel))
            .border_r_1()
            .border_color(rgb(theme.border))
            .overflow_hidden()
            .child(track_header)
            .child(track_rows);

        // ---- Interactive Plot Canvas ----
        let snapshot = st.clone();
        let bounds_cell = st.canvas_bounds_cell();
        let plot_canvas = canvas(
            move |bounds, _, _| {
                bounds_cell.set((
                    Vec2::new(f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    Vec2::new(f32::from(bounds.size.width), f32::from(bounds.size.height)),
                ));
            },
            move |bounds, (), window, _| {
                let origin = bounds.origin;
                let size = Vec2::new(
                    f32::from(bounds.size.width).max(1.0),
                    f32::from(bounds.size.height).max(1.0),
                );
                let mut paths = Vec::new();
                paint_grid_and_ruler(&snapshot, origin, size, &mut paths);
                match snapshot.tab {
                    AnimEditorTab::DopeSheet => {
                        paint_dope_sheet(&snapshot, origin, size, &mut paths);
                    }
                    AnimEditorTab::CurveEditor => {
                        paint_curve_editor(&snapshot, origin, size, &mut paths);
                    }
                }
                paint_playhead(&snapshot, origin, size, &mut paths);
                for (path, color) in paths {
                    window.paint_path(path, color);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let plot_area = div()
            .id("anim-plot-area")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x10_13_1b))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let (local, h) = this.anim_plot_local(e.position);
                    if this.anim_editor.pointer_down_with_modifiers(
                        local,
                        h,
                        false,
                        e.modifiers.shift,
                    ) {
                        this.timeline_time = this.anim_editor.current_time;
                        this.timeline_playing = this.anim_editor.playing;
                        this.anim_commit_to_scene();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let (local, h) = this.anim_plot_local(e.position);
                    if this.anim_editor.pointer_down(local, h, true) {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let (local, h) = this.anim_plot_local(e.position);
                    if this.anim_editor.pointer_down(local, h, true) {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let (local, h) = this.anim_plot_local(e.position);
                if this.anim_editor.pointer_move(local, h) {
                    if this.anim_editor.is_dragging() {
                        this.timeline_time = this.anim_editor.current_time;
                        this.anim_commit_to_scene();
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.anim_editor.pointer_up() {
                        this.anim_commit_to_scene();
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let _ = this.anim_editor.pointer_up();
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let _ = this.anim_editor.pointer_up();
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                let (local, _) = this.anim_plot_local(e.position);
                let delta = e.delta.pixel_delta(px(24.));
                let dy = f32::from(delta.y);
                let dx = f32::from(delta.x);
                if dx.abs() > dy.abs() {
                    this.anim_editor.scroll_x = (this.anim_editor.scroll_x
                        - dx / this.anim_editor.zoom_x.max(1.0))
                    .max(0.0);
                } else if dy.abs() > 0.1 {
                    let factor = if dy > 0.0 { 1.12 } else { 1.0 / 1.12 };
                    this.anim_editor.zoom_at(factor, local.x.max(0.0));
                }
                cx.notify();
            }))
            .child(plot_canvas);

        // ---- Bottom Status / Shortcut Hint Strip ----
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .h(px(22.))
            .px(px(10.))
            .overflow_hidden()
            .bg(rgb(theme.chrome))
            .border_t_1()
            .border_color(rgb(theme.border))
            .text_size(px(10.))
            .text_color(rgb(theme.muted))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(st.status_text()),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child("Space Play · Tab Mode · O Overlay · K Key · Shift+Click Multi · 1-8 Presets · F Fit"),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(theme.panel))
            .border_t_1()
            .border_color(rgb(theme.border))
            .child(bar)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(track_list)
                    .child(plot_area),
            )
            .child(footer)
    }
}
