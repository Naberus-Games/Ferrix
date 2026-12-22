//! Headless Interactive Animation Curve & Dope-Sheet Editor state.
//!
//! Zero `gpui` dependencies so all timeline editing, keyframe snapping,
//! cubic Bézier handle dragging, dope-sheet retiming, coordinate math,
//! hit-testing, and undo/redo history stay testable without a window.

use ferrix_anim::{
    AnimationClip, Easing, Keyframe, TrackProperty,
    sequencer::{DopeSheetRow, dope_sheet, retime_clip},
};
use ferrix_core::prelude::SceneId;
use glam::Vec2;
use std::{cell::Cell, rc::Rc};

/// Width of the left track-list column inside the timeline canvas.
pub const TRACK_LIST_W: f32 = 176.0;
/// Height of the time ruler bar at the top of the timeline canvas.
pub const RULER_H: f32 = 24.0;
/// Row height for each track in Dope Sheet mode.
pub const DOPE_ROW_H: f32 = 24.0;
/// Default height of the interactive timeline plot canvas.
pub const TIMELINE_CANVAS_H: f32 = 180.0;
/// Vertical padding inside the Curve Editor value plot.
pub const CURVE_PAD_Y: f32 = 16.0;

const MAX_UNDO_HISTORY: usize = 100;
const DEFAULT_BEZIER_OUT: [f32; 2] = [0.42, 0.0];
const DEFAULT_BEZIER_IN: [f32; 2] = [0.58, 1.0];
const KEY_HIT_RADIUS: f32 = 9.0;
const HANDLE_HIT_RADIUS: f32 = 10.0;
const PLAYHEAD_HIT_RADIUS: f32 = 7.0;

/// Active view mode for the Timeline editor dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AnimEditorTab {
    #[default]
    DopeSheet,
    CurveEditor,
}

impl AnimEditorTab {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DopeSheet => "Dope Sheet",
            Self::CurveEditor => "Curve Editor",
        }
    }
}

/// Which cubic Bézier tangent handle is being hovered or dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BezierHandleKind {
    OutTangent,
    InTangent,
}

/// Hit-test result inside the timeline canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTarget {
    Playhead,
    Keyframe {
        track: usize,
        key: usize,
    },
    BezierHandle {
        track: usize,
        key: usize,
        kind: BezierHandleKind,
    },
}

/// Active pointer drag operation in the timeline canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DragAction {
    ScrubPlayhead,
    MoveKeyframe {
        track: usize,
        key: usize,
    },
    DragBezierHandle {
        track: usize,
        key: usize,
        kind: BezierHandleKind,
    },
    PanView {
        start_pos: Vec2,
        orig_scroll_x: f32,
        orig_val_min: f32,
        orig_val_max: f32,
    },
}

/// Headless state for the Dope-Sheet & Bézier Curve Editor.
#[derive(Clone, Debug)]
pub struct AnimEditorState {
    pub tab: AnimEditorTab,
    pub clip: AnimationClip,
    pub current_time: f32,
    pub playing: bool,
    pub snap_fps: Option<f32>,
    pub zoom_x: f32,
    pub scroll_x: f32,
    pub value_min: f32,
    pub value_max: f32,
    pub selected_track: Option<usize>,
    pub selected_key: Option<usize>,
    pub active_channel: usize,
    pub notice: String,
    pub hover: Option<HitTarget>,
    undo_stack: Vec<AnimationClip>,
    redo_stack: Vec<AnimationClip>,
    drag: Option<DragAction>,
    drag_snapshot: Option<AnimationClip>,
    canvas_bounds: Rc<Cell<(Vec2, Vec2)>>,
}

impl Default for AnimEditorState {
    fn default() -> Self {
        Self {
            tab: AnimEditorTab::DopeSheet,
            clip: AnimationClip::default(),
            current_time: 0.0,
            playing: false,
            snap_fps: Some(30.0),
            zoom_x: 120.0,
            scroll_x: 0.0,
            value_min: -2.0,
            value_max: 6.0,
            selected_track: None,
            selected_key: None,
            active_channel: 0,
            notice: String::new(),
            hover: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            drag: None,
            drag_snapshot: None,
            canvas_bounds: Rc::new(Cell::new((Vec2::ZERO, Vec2::new(720.0, TIMELINE_CANVAS_H)))),
        }
    }
}

impl AnimEditorState {
    /// Replace the active clip, resetting undo/redo history and fitting the view.
    pub fn load_clip(&mut self, clip: AnimationClip) {
        self.clip = clip;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.drag = None;
        self.drag_snapshot = None;
        self.hover = None;
        let dur = self.clip.duration.max(0.01);
        self.current_time = self.current_time.clamp(0.0, dur);
        if self.clip.tracks.is_empty() {
            self.selected_track = None;
            self.selected_key = None;
        } else {
            self.selected_track = Some(0);
            self.selected_key = (!self.clip.tracks[0].keyframes.is_empty()).then_some(0);
            self.auto_fit_values();
        }
        self.notice = format!("Loaded clip '{}'", self.clip.name);
    }

    /// Sync from an external clip only if its contents differ and no drag is active.
    pub fn sync_clip_if_changed(&mut self, clip: &AnimationClip) {
        if self.drag.is_some() || &self.clip == clip {
            return;
        }
        self.clip = clip.clone();
        self.clamp_selection();
        let dur = self.clip.duration.max(0.01);
        self.current_time = self.current_time.clamp(0.0, dur);
    }

    /// Share the cached plot-canvas `(origin, size)` cell with the GPUI renderer.
    #[must_use]
    pub fn canvas_bounds_cell(&self) -> Rc<Cell<(Vec2, Vec2)>> {
        Rc::clone(&self.canvas_bounds)
    }

    /// Return the latest `(origin, size)` of the interactive timeline plot canvas.
    #[must_use]
    pub fn canvas_bounds(&self) -> (Vec2, Vec2) {
        self.canvas_bounds.get()
    }

    /// Clip duration in seconds (always `>= 0.01`).
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.clip.duration.max(0.01)
    }

    /// Whether the clip loops at the end of its duration.
    #[must_use]
    pub const fn looping(&self) -> bool {
        self.clip.looping
    }

    /// Snap `time` to `snap_fps` when frame snapping is active.
    #[must_use]
    pub fn snap_time(&self, time: f32) -> f32 {
        let clamped = time.max(0.0);
        match self.snap_fps {
            Some(fps) if fps > 0.0 => (clamped * fps).round() / fps,
            _ => clamped,
        }
    }

    /// Scrub the playhead to `time` seconds, clamped to `[0, duration]`.
    pub fn set_time(&mut self, time: f32) {
        self.current_time = time.clamp(0.0, self.duration());
    }

    /// Advance playback by `dt` seconds. Returns `true` if `current_time` updated.
    pub fn step_playback(&mut self, dt: f32) -> bool {
        if !self.playing {
            return false;
        }
        let dur = self.duration();
        let next = self.current_time + dt.max(0.0);
        if self.clip.looping {
            self.current_time = next.rem_euclid(dur);
        } else if next >= dur {
            self.current_time = dur;
            self.playing = false;
        } else {
            self.current_time = next;
        }
        true
    }

    /// Toggle play/pause state.
    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
        if self.playing && !self.clip.looping && self.current_time >= self.duration() - 1e-4 {
            self.current_time = 0.0;
        }
    }

    /// Stop playback and rewind playhead to `0.0`.
    pub fn stop(&mut self) {
        self.playing = false;
        self.current_time = 0.0;
    }

    /// Toggle clip looping (undoable).
    pub fn toggle_loop(&mut self) {
        self.push_undo();
        self.clip.looping = !self.clip.looping;
        self.notice = if self.clip.looping {
            "Loop enabled".into()
        } else {
            "Loop disabled".into()
        };
    }

    /// Cycle frame snapping through `Off -> 24 -> 30 -> 60 -> Off`.
    pub fn cycle_snap_fps(&mut self) {
        self.snap_fps = match self.snap_fps {
            None => Some(24.0),
            Some(fps) if (fps - 24.0).abs() < 0.5 => Some(30.0),
            Some(fps) if (fps - 30.0).abs() < 0.5 => Some(60.0),
            Some(_) => None,
        };
        self.notice = match self.snap_fps {
            Some(fps) => format!("Snap {fps:.0} fps"),
            None => "Snap Off".into(),
        };
    }

    /// Label for the current snap setting.
    #[must_use]
    pub fn snap_label(&self) -> String {
        match self.snap_fps {
            Some(fps) => format!("{fps:.0}fps"),
            None => "Free".into(),
        }
    }

    /// Evaluate every track in the clip at `time` seconds.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn sample_pose(&self, time: f32) -> Vec<(SceneId, TrackProperty, [f32; 3])> {
        let t = self.clip.normalize_time(time);
        self.clip
            .tracks
            .iter()
            .filter_map(|track| Some((track.target, track.property, track.evaluate(t)?)))
            .collect()
    }

    /// Return the currently selected keyframe, if any.
    #[must_use]
    pub fn selected_keyframe(&self) -> Option<&Keyframe> {
        let ti = self.selected_track?;
        let ki = self.selected_key?;
        self.clip.tracks.get(ti)?.keyframes.get(ki)
    }

    /// Insert or update a keyframe on `(target, property)` at `time` (snapped if enabled).
    pub fn add_keyframe(
        &mut self,
        target: SceneId,
        property: TrackProperty,
        time: f32,
        value: [f32; 3],
    ) {
        let snapped_time = self.snap_time(time);
        let easing = self
            .selected_keyframe()
            .map_or(Easing::EaseInOut, |k| k.easing);
        self.push_undo();
        self.clip.upsert_key(
            target,
            property,
            Keyframe {
                time: snapped_time,
                value,
                easing,
            },
        );
        if snapped_time > self.clip.duration {
            self.clip.duration = snapped_time;
        }
        if let Some(ti) = self
            .clip
            .tracks
            .iter()
            .position(|t| t.target == target && t.property == property)
        {
            self.selected_track = Some(ti);
            self.selected_key = self.clip.tracks[ti]
                .keyframes
                .iter()
                .position(|k| (k.time - snapped_time).abs() < 1e-3);
        }
        self.notice = format!(
            "Keyed #{} {} @ {:.2}s",
            target.0,
            property.label(),
            snapped_time
        );
    }

    /// Insert a keyframe at `current_time` on the currently selected track, sampling its current value.
    pub fn add_keyframe_on_selected_track(&mut self) -> bool {
        let Some(ti) = self.selected_track else {
            return false;
        };
        let Some(track) = self.clip.tracks.get(ti) else {
            return false;
        };
        let target = track.target;
        let property = track.property;
        let value = track.evaluate(self.current_time).unwrap_or([0.0; 3]);
        self.add_keyframe(target, property, self.current_time, value);
        true
    }

    /// Delete the currently selected keyframe. Returns `true` if a keyframe was removed.
    pub fn delete_selected_keyframe(&mut self) -> bool {
        let (Some(ti), Some(ki)) = (self.selected_track, self.selected_key) else {
            return false;
        };
        let Some(track) = self.clip.tracks.get(ti) else {
            return false;
        };
        if ki >= track.keyframes.len() {
            return false;
        }
        self.push_undo();
        let track = &mut self.clip.tracks[ti];
        track.keyframes.remove(ki);
        if track.keyframes.is_empty() {
            self.clip.tracks.remove(ti);
        }
        self.clamp_selection();
        self.notice = "Deleted keyframe".into();
        true
    }

    /// Move a keyframe to `new_time` (snapped if enabled) and optionally update `active_channel`'s value.
    /// Keeps the track sorted by time and returns the keyframe's new index.
    pub fn move_keyframe(
        &mut self,
        track_idx: usize,
        key_idx: usize,
        new_time: f32,
        new_channel_value: Option<f32>,
    ) -> Option<usize> {
        let snapped_time = self.snap_time(new_time);
        let ch = self.active_channel.min(2);
        let track = self.clip.tracks.get_mut(track_idx)?;
        if key_idx >= track.keyframes.len() {
            return None;
        }
        let mut key = track.keyframes.remove(key_idx);
        key.time = snapped_time;
        if let Some(val) = new_channel_value {
            key.value[ch] = val;
        }
        let insert_at = track.keyframes.partition_point(|k| k.time <= key.time);
        track.keyframes.insert(insert_at, key);
        if snapped_time > self.clip.duration {
            self.clip.duration = snapped_time;
        }
        self.selected_track = Some(track_idx);
        self.selected_key = Some(insert_at);
        Some(insert_at)
    }

    /// Set the easing mode on the currently selected keyframe.
    pub fn set_selected_easing(&mut self, easing: Easing) -> bool {
        let (Some(ti), Some(ki)) = (self.selected_track, self.selected_key) else {
            return false;
        };
        let Some(key) = self
            .clip
            .tracks
            .get(ti)
            .and_then(|track| track.keyframes.get(ki))
        else {
            return false;
        };
        if key.easing == easing {
            return false;
        }
        self.push_undo();
        self.clip.tracks[ti].keyframes[ki].easing = easing;
        self.notice = format!("Easing -> {}", easing_label(easing));
        true
    }

    /// Directly update the cubic Bézier tangents of a keyframe (clamping X to `[0, 1]`).
    pub fn set_bezier_tangents(
        &mut self,
        track_idx: usize,
        key_idx: usize,
        out_tangent: [f32; 2],
        in_tangent: [f32; 2],
    ) -> bool {
        let Some(key) = self
            .clip
            .tracks
            .get_mut(track_idx)
            .and_then(|t| t.keyframes.get_mut(key_idx))
        else {
            return false;
        };
        key.easing = Easing::Bezier {
            out_tangent: [
                out_tangent[0].clamp(0.0, 1.0),
                out_tangent[1].clamp(-2.0, 3.0),
            ],
            in_tangent: [
                in_tangent[0].clamp(0.0, 1.0),
                in_tangent[1].clamp(-2.0, 3.0),
            ],
        };
        true
    }

    /// Shift all keyframes in the clip by `delta_sec` seconds via `ferrix_anim::sequencer::retime_clip`.
    pub fn retime_shift(&mut self, delta_sec: f32) -> bool {
        if self.clip.tracks.is_empty() || delta_sec.abs() < 1e-6 {
            return false;
        }
        self.push_undo();
        retime_clip(&mut self.clip, 1.0, delta_sec);
        self.current_time = self.current_time.clamp(0.0, self.duration());
        self.notice = format!("Shifted clip by {delta_sec:+.2}s");
        true
    }

    /// Scale clip timing & duration by `factor` via `ferrix_anim::sequencer::retime_clip`.
    pub fn retime_scale(&mut self, factor: f32) -> bool {
        if self.clip.tracks.is_empty() || factor <= 0.0 || (factor - 1.0).abs() < 1e-6 {
            return false;
        }
        self.push_undo();
        retime_clip(&mut self.clip, factor, 0.0);
        self.current_time = self.current_time.clamp(0.0, self.duration());
        self.notice = format!("Scaled clip x{factor:.2}");
        true
    }

    /// Bake/resample every track uniformly at `fps` (1..=120) using linear segments.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    pub fn bake_resample(&mut self, fps: f32) -> bool {
        if self.clip.tracks.is_empty() {
            return false;
        }
        let fps = fps.clamp(1.0, 120.0);
        let dur = self.duration();
        let steps = ((dur * fps).ceil() as usize).max(1);
        self.push_undo();
        for track in &mut self.clip.tracks {
            if track.keyframes.is_empty() {
                continue;
            }
            let mut baked = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let t = (i as f32 / steps as f32) * dur;
                if let Some(value) = track.evaluate(t) {
                    baked.push(Keyframe {
                        time: t,
                        value,
                        easing: Easing::Linear,
                    });
                }
            }
            track.keyframes = baked;
        }
        self.clamp_selection();
        self.notice = format!("Baked {} tracks @ {fps:.0}fps", self.clip.tracks.len());
        true
    }

    /// Return the dope-sheet summary rows from `ferrix_anim::sequencer::dope_sheet`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn dope_sheet_rows(&self) -> Vec<DopeSheetRow> {
        dope_sheet(&self.clip)
    }

    /// Undo the last edit. Returns `true` if state changed.
    pub fn undo(&mut self) -> bool {
        self.cancel_drag();
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.clip, prev);
        self.redo_stack.push(current);
        self.clamp_selection();
        self.current_time = self.current_time.clamp(0.0, self.duration());
        self.notice = "Undo".into();
        true
    }

    /// Redo the last undone edit. Returns `true` if state changed.
    pub fn redo(&mut self) -> bool {
        self.cancel_drag();
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.clip, next);
        self.undo_stack.push(current);
        self.clamp_selection();
        self.current_time = self.current_time.clamp(0.0, self.duration());
        self.notice = "Redo".into();
        true
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Abort any in-progress pointer drag, restoring the pre-drag clip snapshot.
    pub fn cancel_drag(&mut self) {
        if let Some(snapshot) = self.drag_snapshot.take() {
            self.clip = snapshot;
            self.clamp_selection();
        }
        self.drag = None;
    }

    /// Auto-fit horizontal zoom/scroll and vertical value range to the current clip.
    pub fn frame_all(&mut self, plot_width: f32) {
        let usable_w = plot_width.max(120.0);
        let dur = self.duration();
        self.scroll_x = 0.0;
        self.zoom_x = ((usable_w - 32.0) / dur).clamp(24.0, 480.0);
        self.auto_fit_values();
    }

    fn auto_fit_values(&mut self) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for track in &self.clip.tracks {
            for key in &track.keyframes {
                for v in key.value {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
        }
        if lo.is_finite() && hi.is_finite() {
            let pad = ((hi - lo) * 0.2).max(1.0);
            self.value_min = lo - pad;
            self.value_max = hi + pad;
        }
    }

    /// Zoom horizontally around `pivot_x` (in plot-local pixel coordinates).
    pub fn zoom_at(&mut self, factor: f32, pivot_x: f32) {
        let t_before = self.x_to_time(pivot_x);
        self.zoom_x = (self.zoom_x * factor).clamp(20.0, 600.0);
        let new_scroll = t_before - pivot_x / self.zoom_x;
        self.scroll_x = new_scroll.max(0.0);
    }

    // ---- Coordinate Transforms (plot-local space: x=0 at left edge of plot) ----

    /// Convert time (seconds) to plot-local X pixel coordinate.
    #[must_use]
    pub fn time_to_x(&self, time: f32) -> f32 {
        (time - self.scroll_x) * self.zoom_x
    }

    /// Convert plot-local X pixel coordinate to time (seconds, clamped >= 0).
    #[must_use]
    pub fn x_to_time(&self, x: f32) -> f32 {
        (x / self.zoom_x.max(1.0) + self.scroll_x).max(0.0)
    }

    /// Convert scalar curve value to plot-local Y pixel coordinate.
    #[must_use]
    pub fn value_to_y(&self, value: f32, canvas_h: f32) -> f32 {
        let top = RULER_H + CURVE_PAD_Y;
        let bottom = (canvas_h - CURVE_PAD_Y).max(top + 20.0);
        let span = (self.value_max - self.value_min).max(1e-4);
        let frac = (value - self.value_min) / span;
        bottom - frac * (bottom - top)
    }

    /// Convert plot-local Y pixel coordinate to scalar curve value.
    #[must_use]
    pub fn y_to_value(&self, y: f32, canvas_h: f32) -> f32 {
        let top = RULER_H + CURVE_PAD_Y;
        let bottom = (canvas_h - CURVE_PAD_Y).max(top + 20.0);
        let frac = (bottom - y) / (bottom - top);
        let span = (self.value_max - self.value_min).max(1e-4);
        self.value_min + frac * span
    }

    /// Center Y coordinate for track row `track_idx` in Dope Sheet mode.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn dope_row_center_y(track_idx: usize) -> f32 {
        RULER_H + (track_idx as f32 + 0.5) * DOPE_ROW_H
    }

    /// Compute plot-local screen positions `(p0, p1, p2, p3)` for a cubic Bézier segment
    /// starting at `(track_idx, key_idx)` on `active_channel`.
    #[must_use]
    pub fn bezier_handle_positions(
        &self,
        track_idx: usize,
        key_idx: usize,
        canvas_h: f32,
    ) -> Option<(Vec2, Vec2, Vec2, Vec2)> {
        let track = self.clip.tracks.get(track_idx)?;
        let k0 = track.keyframes.get(key_idx)?;
        let k1 = track.keyframes.get(key_idx + 1)?;
        let Easing::Bezier {
            out_tangent,
            in_tangent,
        } = k0.easing
        else {
            return None;
        };
        let ch = self.active_channel.min(2);
        let dt = (k1.time - k0.time).max(1e-4);
        let dv = k1.value[ch] - k0.value[ch];
        let eff_dv = if dv.abs() < 1e-3 { 1.0 } else { dv };

        let p0 = Vec2::new(
            self.time_to_x(k0.time),
            self.value_to_y(k0.value[ch], canvas_h),
        );
        let p3 = Vec2::new(
            self.time_to_x(k1.time),
            self.value_to_y(k1.value[ch], canvas_h),
        );
        let p1 = Vec2::new(
            self.time_to_x(k0.time + out_tangent[0] * dt),
            self.value_to_y(k0.value[ch] + out_tangent[1] * eff_dv, canvas_h),
        );
        let p2 = Vec2::new(
            self.time_to_x(k0.time + in_tangent[0] * dt),
            self.value_to_y(k0.value[ch] + in_tangent[1] * eff_dv, canvas_h),
        );
        Some((p0, p1, p2, p3))
    }

    /// Sample plot-local polyline points for `track_idx` and `channel` across all segments.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn sample_curve_points(
        &self,
        track_idx: usize,
        channel: usize,
        canvas_h: f32,
        samples_per_segment: usize,
    ) -> Vec<Vec2> {
        let Some(track) = self.clip.tracks.get(track_idx) else {
            return Vec::new();
        };
        if track.keyframes.is_empty() {
            return Vec::new();
        }
        let ch = channel.min(2);
        let steps = samples_per_segment.max(2);
        let mut pts = Vec::new();
        if track.keyframes.len() == 1 {
            let k = track.keyframes[0];
            pts.push(Vec2::new(
                self.time_to_x(k.time),
                self.value_to_y(k.value[ch], canvas_h),
            ));
            return pts;
        }
        for pair in track.keyframes.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let dt = b.time - a.time;
            let dv = b.value[ch] - a.value[ch];
            if matches!(a.easing, Easing::Step) {
                if pts.is_empty() {
                    pts.push(Vec2::new(
                        self.time_to_x(a.time),
                        self.value_to_y(a.value[ch], canvas_h),
                    ));
                }
                pts.push(Vec2::new(
                    self.time_to_x(b.time),
                    self.value_to_y(a.value[ch], canvas_h),
                ));
                pts.push(Vec2::new(
                    self.time_to_x(b.time),
                    self.value_to_y(b.value[ch], canvas_h),
                ));
                continue;
            }
            let start = usize::from(!pts.is_empty());
            for i in start..=steps {
                let frac = i as f32 / steps as f32;
                let alpha = a.easing.sample(frac);
                let t = a.time + dt * frac;
                let v = a.value[ch] + dv * alpha;
                pts.push(Vec2::new(self.time_to_x(t), self.value_to_y(v, canvas_h)));
            }
        }
        pts
    }

    // ---- Hit-Testing & Pointer Interaction (plot-local coordinates) ----

    /// Hit-test plot-local `pos` against ruler/playhead, Bézier handles, and keyframes.
    #[must_use]
    pub fn hit_test(&self, pos: Vec2, canvas_h: f32) -> Option<HitTarget> {
        if pos.y <= RULER_H && pos.x >= 0.0 {
            return Some(HitTarget::Playhead);
        }

        match self.tab {
            AnimEditorTab::CurveEditor => {
                // Priority 1: Bézier tangent handles on the selected keyframe.
                if let (Some(ti), Some(ki)) = (self.selected_track, self.selected_key)
                    && let Some((_, p1, p2, _)) = self.bezier_handle_positions(ti, ki, canvas_h)
                {
                    if pos.distance(p1) <= HANDLE_HIT_RADIUS {
                        return Some(HitTarget::BezierHandle {
                            track: ti,
                            key: ki,
                            kind: BezierHandleKind::OutTangent,
                        });
                    }
                    if pos.distance(p2) <= HANDLE_HIT_RADIUS {
                        return Some(HitTarget::BezierHandle {
                            track: ti,
                            key: ki,
                            kind: BezierHandleKind::InTangent,
                        });
                    }
                }
                // Priority 2: Keyframe control points on the active track (or all tracks if none selected).
                let ch = self.active_channel.min(2);
                let track_range = match self.selected_track {
                    Some(ti) if ti < self.clip.tracks.len() => ti..=ti,
                    _ => 0..=self.clip.tracks.len().saturating_sub(1),
                };
                if !self.clip.tracks.is_empty() {
                    for ti in track_range {
                        for (ki, k) in self.clip.tracks[ti].keyframes.iter().enumerate() {
                            let pt = Vec2::new(
                                self.time_to_x(k.time),
                                self.value_to_y(k.value[ch], canvas_h),
                            );
                            if pos.distance(pt) <= KEY_HIT_RADIUS {
                                return Some(HitTarget::Keyframe { track: ti, key: ki });
                            }
                        }
                    }
                }
            }
            AnimEditorTab::DopeSheet => {
                for (ti, track) in self.clip.tracks.iter().enumerate() {
                    let cy = Self::dope_row_center_y(ti);
                    for (ki, k) in track.keyframes.iter().enumerate() {
                        let pt = Vec2::new(self.time_to_x(k.time), cy);
                        if pos.distance(pt) <= KEY_HIT_RADIUS {
                            return Some(HitTarget::Keyframe { track: ti, key: ki });
                        }
                    }
                }
            }
        }

        let playhead_x = self.time_to_x(self.current_time);
        if (pos.x - playhead_x).abs() <= PLAYHEAD_HIT_RADIUS && pos.x >= 0.0 {
            return Some(HitTarget::Playhead);
        }
        None
    }

    /// Handle pointer press in plot-local coordinates. Returns `true` if state changed.
    pub fn pointer_down(&mut self, pos: Vec2, canvas_h: f32, pan_button: bool) -> bool {
        if pan_button {
            self.drag = Some(DragAction::PanView {
                start_pos: pos,
                orig_scroll_x: self.scroll_x,
                orig_val_min: self.value_min,
                orig_val_max: self.value_max,
            });
            return true;
        }
        match self.hit_test(pos, canvas_h) {
            Some(HitTarget::BezierHandle { track, key, kind }) => {
                self.selected_track = Some(track);
                self.selected_key = Some(key);
                self.drag_snapshot = Some(self.clip.clone());
                self.drag = Some(DragAction::DragBezierHandle { track, key, kind });
                true
            }
            Some(HitTarget::Keyframe { track, key }) => {
                self.selected_track = Some(track);
                self.selected_key = Some(key);
                self.drag_snapshot = Some(self.clip.clone());
                self.drag = Some(DragAction::MoveKeyframe { track, key });
                true
            }
            Some(HitTarget::Playhead) | None => {
                self.playing = false;
                let t = self.snap_time(self.x_to_time(pos.x));
                self.set_time(t);
                self.drag = Some(DragAction::ScrubPlayhead);
                true
            }
        }
    }

    /// Handle pointer move in plot-local coordinates. Returns `true` if state changed.
    pub fn pointer_move(&mut self, pos: Vec2, canvas_h: f32) -> bool {
        let Some(action) = self.drag else {
            let next_hover = self.hit_test(pos, canvas_h);
            let changed = next_hover != self.hover;
            self.hover = next_hover;
            return changed;
        };

        match action {
            DragAction::ScrubPlayhead => {
                let t = self.snap_time(self.x_to_time(pos.x));
                self.set_time(t);
                true
            }
            DragAction::MoveKeyframe { track, key } => {
                let new_time = self.x_to_time(pos.x);
                let new_val = (self.tab == AnimEditorTab::CurveEditor)
                    .then(|| self.y_to_value(pos.y, canvas_h));
                if let Some(new_idx) = self.move_keyframe(track, key, new_time, new_val) {
                    self.drag = Some(DragAction::MoveKeyframe {
                        track,
                        key: new_idx,
                    });
                    return true;
                }
                false
            }
            DragAction::DragBezierHandle { track, key, kind } => {
                self.update_bezier_handle_from_pos(track, key, kind, pos, canvas_h)
            }
            DragAction::PanView {
                start_pos,
                orig_scroll_x,
                orig_val_min,
                orig_val_max,
            } => {
                let delta = pos - start_pos;
                self.scroll_x = (orig_scroll_x - delta.x / self.zoom_x.max(1.0)).max(0.0);
                if self.tab == AnimEditorTab::CurveEditor {
                    let top = RULER_H + CURVE_PAD_Y;
                    let bottom = (canvas_h - CURVE_PAD_Y).max(top + 20.0);
                    let val_per_px = (orig_val_max - orig_val_min) / (bottom - top);
                    let shift = delta.y * val_per_px;
                    self.value_min = orig_val_min + shift;
                    self.value_max = orig_val_max + shift;
                }
                true
            }
        }
    }

    /// Finish the active pointer drag. Returns `true` if the clip was modified.
    pub fn pointer_up(&mut self) -> bool {
        let was_drag = self.drag.take();
        if let Some(snapshot) = self.drag_snapshot.take()
            && snapshot != self.clip
        {
            self.push_undo_snapshot(snapshot);
            if matches!(was_drag, Some(DragAction::MoveKeyframe { .. })) {
                self.notice = "Moved keyframe".into();
            } else if matches!(was_drag, Some(DragAction::DragBezierHandle { .. })) {
                self.notice = "Updated Bézier tangent".into();
            }
            return true;
        }
        false
    }

    fn update_bezier_handle_from_pos(
        &mut self,
        track_idx: usize,
        key_idx: usize,
        kind: BezierHandleKind,
        pos: Vec2,
        canvas_h: f32,
    ) -> bool {
        let Some(track) = self.clip.tracks.get(track_idx) else {
            return false;
        };
        let Some(k0) = track.keyframes.get(key_idx).copied() else {
            return false;
        };
        let Some(k1) = track.keyframes.get(key_idx + 1).copied() else {
            return false;
        };
        let Easing::Bezier {
            mut out_tangent,
            mut in_tangent,
        } = k0.easing
        else {
            return false;
        };

        let ch = self.active_channel.min(2);
        let dt = (k1.time - k0.time).max(1e-4);
        let dv = k1.value[ch] - k0.value[ch];
        let eff_dv = if dv.abs() < 1e-3 { 1.0 } else { dv };

        let t = self.x_to_time(pos.x);
        let v = self.y_to_value(pos.y, canvas_h);
        let nx = ((t - k0.time) / dt).clamp(0.0, 1.0);
        let ny = ((v - k0.value[ch]) / eff_dv).clamp(-2.0, 3.0);

        match kind {
            BezierHandleKind::OutTangent => out_tangent = [nx, ny],
            BezierHandleKind::InTangent => in_tangent = [nx, ny],
        }
        self.set_bezier_tangents(track_idx, key_idx, out_tangent, in_tangent)
    }

    /// Concise status line describing current mode, selection, and notice.
    #[must_use]
    pub fn status_text(&self) -> String {
        if !self.notice.is_empty() {
            return self.notice.clone();
        }
        if let Some(key) = self.selected_keyframe() {
            format!(
                "{} · t={:.2}s · {}",
                self.tab.label(),
                key.time,
                easing_label(key.easing)
            )
        } else {
            format!(
                "{} · {} tracks · {:.2}s / {:.2}s",
                self.tab.label(),
                self.clip.tracks.len(),
                self.current_time,
                self.duration()
            )
        }
    }

    fn push_undo(&mut self) {
        self.push_undo_snapshot(self.clip.clone());
    }

    fn push_undo_snapshot(&mut self, snapshot: AnimationClip) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snapshot);
        self.redo_stack.clear();
    }

    fn clamp_selection(&mut self) {
        if self.clip.tracks.is_empty() {
            self.selected_track = None;
            self.selected_key = None;
            return;
        }
        if let Some(ti) = self.selected_track {
            let clamped_ti = ti.min(self.clip.tracks.len() - 1);
            self.selected_track = Some(clamped_ti);
            let klen = self.clip.tracks[clamped_ti].keyframes.len();
            if klen == 0 {
                self.selected_key = None;
            } else if let Some(ki) = self.selected_key {
                self.selected_key = Some(ki.min(klen - 1));
            }
        }
    }
}

/// Default smooth cubic Bézier easing preset.
#[must_use]
pub const fn default_bezier_easing() -> Easing {
    Easing::Bezier {
        out_tangent: DEFAULT_BEZIER_OUT,
        in_tangent: DEFAULT_BEZIER_IN,
    }
}

/// Human-readable short label for an [`Easing`] mode.
#[must_use]
pub const fn easing_label(easing: Easing) -> &'static str {
    match easing {
        Easing::Step => "Step",
        Easing::Linear => "Linear",
        Easing::EaseInOut => "Ease",
        Easing::Bezier { .. } => "Bezier",
    }
}

/// Short axis label (`X`, `Y`, `Z`) for a channel index `0..=2`.
#[must_use]
pub const fn channel_label(channel: usize) -> &'static str {
    match channel {
        0 => "X",
        1 => "Y",
        _ => "Z",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state() -> AnimEditorState {
        let mut st = AnimEditorState {
            snap_fps: None,
            ..Default::default()
        };
        st.add_keyframe(SceneId(1), TrackProperty::Translation, 0.0, [0.0, 0.0, 0.0]);
        st.add_keyframe(SceneId(1), TrackProperty::Translation, 2.0, [4.0, 2.0, 0.0]);
        st
    }

    #[test]
    fn keyframe_crud_sorting_and_undo_redo() {
        let mut st = AnimEditorState {
            snap_fps: None,
            ..Default::default()
        };
        st.add_keyframe(SceneId(1), TrackProperty::Translation, 2.0, [2.0, 0.0, 0.0]);
        st.add_keyframe(SceneId(1), TrackProperty::Translation, 0.5, [0.5, 0.0, 0.0]);
        assert_eq!(st.clip.tracks.len(), 1);
        assert_eq!(st.clip.tracks[0].keyframes.len(), 2);
        assert!((st.clip.tracks[0].keyframes[0].time - 0.5).abs() < 1e-5);
        assert!((st.clip.tracks[0].keyframes[1].time - 2.0).abs() < 1e-5);

        // Delete currently selected key (t=0.5)
        assert!(st.delete_selected_keyframe());
        assert_eq!(st.clip.tracks[0].keyframes.len(), 1);
        assert!((st.clip.tracks[0].keyframes[0].time - 2.0).abs() < 1e-5);

        // Undo restores the deleted key
        assert!(st.undo());
        assert_eq!(st.clip.tracks[0].keyframes.len(), 2);

        // Redo deletes it again
        assert!(st.redo());
        assert_eq!(st.clip.tracks[0].keyframes.len(), 1);
    }

    #[test]
    fn keyframe_drag_with_snap_and_reordering() {
        let mut st = sample_state();
        st.snap_fps = Some(10.0); // 0.1s grid
        st.tab = AnimEditorTab::CurveEditor;
        st.active_channel = 0;

        // Drag key 0 (at t=0.0, v=0.0) past key 1 (at t=2.0) to t=2.44 -> snaps to 2.4
        let h = 200.0;
        let k0_pos = Vec2::new(st.time_to_x(0.0), st.value_to_y(0.0, h));
        assert!(st.pointer_down(k0_pos, h, false));
        assert!(st.is_dragging());

        let dst = Vec2::new(st.time_to_x(2.44), st.value_to_y(3.5, h));
        assert!(st.pointer_move(dst, h));
        assert!(st.pointer_up());

        let keys = &st.clip.tracks[0].keyframes;
        assert_eq!(keys.len(), 2);
        assert!((keys[0].time - 2.0).abs() < 1e-4);
        assert!((keys[1].time - 2.4).abs() < 1e-4);
        assert!((keys[1].value[0] - 3.5).abs() < 1e-3);
        assert_eq!(st.selected_key, Some(1));

        // Undo restores original order & value
        assert!(st.undo());
        assert!((st.clip.tracks[0].keyframes[0].time - 0.0).abs() < 1e-4);
        assert!((st.clip.tracks[0].keyframes[0].value[0] - 0.0).abs() < 1e-4);
    }

    #[test]
    fn bezier_handle_dragging_and_curve_sampling() {
        let mut st = sample_state();
        st.tab = AnimEditorTab::CurveEditor;
        st.selected_track = Some(0);
        st.selected_key = Some(0);
        st.active_channel = 0;
        assert!(st.set_selected_easing(default_bezier_easing()));

        let h = 200.0;
        let (_, p1, p2, _) = st
            .bezier_handle_positions(0, 0, h)
            .expect("bezier handles should exist");
        assert_eq!(
            st.hit_test(p1, h),
            Some(HitTarget::BezierHandle {
                track: 0,
                key: 0,
                kind: BezierHandleKind::OutTangent,
            })
        );
        assert_eq!(
            st.hit_test(p2, h),
            Some(HitTarget::BezierHandle {
                track: 0,
                key: 0,
                kind: BezierHandleKind::InTangent,
            })
        );

        // Drag out_tangent handle to (t=0.5 -> nx=0.25, v=3.6 -> ny=0.9)
        assert!(st.pointer_down(p1, h, false));
        let target_pos = Vec2::new(st.time_to_x(0.5), st.value_to_y(3.6, h));
        assert!(st.pointer_move(target_pos, h));
        assert!(st.pointer_up());

        let Easing::Bezier { out_tangent, .. } = st.clip.tracks[0].keyframes[0].easing else {
            panic!("expected Bezier easing");
        };
        assert!((out_tangent[0] - 0.25).abs() < 0.02);
        assert!((out_tangent[1] - 0.90).abs() < 0.02);

        // Sample curve points and verify midpoint is pulled higher than linear (2.0)
        let pts = st.sample_curve_points(0, 0, h, 16);
        assert_eq!(pts.len(), 17);
        let pose = st.sample_pose(1.0);
        assert!(pose[0].2[0] > 2.2);
    }

    #[test]
    fn dope_sheet_retiming_shift_scale_and_bake() {
        let mut st = sample_state();
        assert_eq!(st.dope_sheet_rows().len(), 1);
        assert_eq!(st.dope_sheet_rows()[0].key_times, vec![0.0, 2.0]);

        assert!(st.retime_shift(0.5));
        assert!((st.clip.tracks[0].keyframes[0].time - 0.5).abs() < 1e-4);
        assert!((st.clip.tracks[0].keyframes[1].time - 2.5).abs() < 1e-4);

        assert!(st.retime_scale(2.0));
        assert!((st.clip.tracks[0].keyframes[0].time - 1.0).abs() < 1e-4);
        assert!((st.clip.tracks[0].keyframes[1].time - 5.0).abs() < 1e-4);

        assert!(st.bake_resample(10.0));
        assert!(st.clip.tracks[0].keyframes.len() > 10);
        assert!(
            st.clip.tracks[0]
                .keyframes
                .iter()
                .all(|k| k.easing == Easing::Linear)
        );

        // Undo bake restores 2 keys
        assert!(st.undo());
        assert_eq!(st.clip.tracks[0].keyframes.len(), 2);
    }

    #[test]
    fn playback_scrub_loop_and_non_loop() {
        let mut st = sample_state();
        st.clip.duration = 2.0;
        st.clip.looping = true;
        st.toggle_play();
        assert!(st.playing);
        assert!(st.step_playback(1.5));
        assert!((st.current_time - 1.5).abs() < 1e-5);
        assert!(st.step_playback(1.0));
        assert!((st.current_time - 0.5).abs() < 1e-5);

        st.toggle_loop();
        assert!(!st.looping());
        assert!(st.step_playback(5.0));
        assert!((st.current_time - 2.0).abs() < 1e-5);
        assert!(!st.playing);

        st.stop();
        assert!((st.current_time - 0.0).abs() < 1e-5);
    }

    #[test]
    fn coordinate_round_trip_and_hit_testing() {
        let mut st = sample_state();
        let h = 180.0;

        for t in [0.0_f32, 0.75, 2.5, 4.0] {
            let x = st.time_to_x(t);
            assert!((st.x_to_time(x) - t).abs() < 1e-4);
        }
        for v in [-1.5_f32, 0.0, 2.25, 5.5] {
            let y = st.value_to_y(v, h);
            assert!((st.y_to_value(y, h) - v).abs() < 1e-4);
        }

        // Ruler hit -> playhead
        assert_eq!(
            st.hit_test(Vec2::new(60.0, 10.0), h),
            Some(HitTarget::Playhead)
        );

        // DopeSheet diamond hit
        st.tab = AnimEditorTab::DopeSheet;
        let diamond = Vec2::new(st.time_to_x(2.0), AnimEditorState::dope_row_center_y(0));
        assert_eq!(
            st.hit_test(diamond, h),
            Some(HitTarget::Keyframe { track: 0, key: 1 })
        );

        // Cancel drag restores snapshot
        assert!(st.pointer_down(diamond, h, false));
        assert!(st.pointer_move(Vec2::new(st.time_to_x(3.0), diamond.y), h));
        st.cancel_drag();
        assert!(!st.is_dragging());
        assert!((st.clip.tracks[0].keyframes[1].time - 2.0).abs() < 1e-4);
    }
}
