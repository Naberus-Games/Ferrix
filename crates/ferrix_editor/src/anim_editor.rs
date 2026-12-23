//! Headless Interactive Animation Curve & Dope-Sheet Editor state.
//!
//! Zero `gpui` dependencies so all timeline editing, keyframe snapping,
//! cubic Bézier handle dragging, dope-sheet retiming, coordinate math,
//! hit-testing, and undo/redo history stay testable without a window.

use ferrix_anim::{
    AnimationClip, Easing, EasingPreset, Keyframe, TrackKeyRef, TrackOverlayFlags, TrackProperty,
    apply_easing_preset as anim_apply_easing_preset,
    apply_easing_to_track as anim_apply_easing_to_track, compute_overlay_value_bounds,
    evaluate_overlay_curves, is_track_shown, resolve_visible_tracks,
    sequencer::{DopeSheetRow, dope_sheet, retime_clip},
    track_channel_count,
};
use ferrix_core::prelude::SceneId;
use glam::Vec2;
use std::{cell::Cell, collections::BTreeSet, rc::Rc};

/// Width of the left track-list column inside the timeline canvas.
pub const TRACK_LIST_W: f32 = 224.0;
/// Height of the time ruler bar at the top of the timeline canvas.
pub const RULER_H: f32 = 24.0;
/// Row height for each track in Dope Sheet mode.
pub const DOPE_ROW_H: f32 = 24.0;
/// Default height of the interactive timeline plot canvas.
pub const TIMELINE_CANVAS_H: f32 = 180.0;
/// Vertical padding inside the Curve Editor value plot.
pub const CURVE_PAD_Y: f32 = 16.0;

/// High-contrast RGB color palette assigned to tracks in multi-track curve overlay mode.
pub const TRACK_OVERLAY_PALETTE: [u32; 8] = [
    0x0038_bdf8, // Sky cyan
    0x00f9_7316, // Tangerine
    0x00a8_55f7, // Violet
    0x0022_c55e, // Emerald
    0x00f4_3f5e, // Rose
    0x00ea_b308, // Amber
    0x0014_b8a6, // Teal
    0x00ec_4899, // Magenta
];

const SINGLE_TRACK_CHANNEL_RGB: [u32; 3] = [0xef_44_44, 0x22_c5_5e, 0x3b_82_f6];

const MAX_UNDO_HISTORY: usize = 100;
const DEFAULT_BEZIER_OUT: [f32; 2] = [0.42, 0.0];
const DEFAULT_BEZIER_IN: [f32; 2] = [0.58, 1.0];
const KEY_HIT_RADIUS: f32 = 9.0;
const HANDLE_HIT_RADIUS: f32 = 10.0;
const PLAYHEAD_HIT_RADIUS: f32 = 7.0;

/// Plot-ready sampled curve for one `(track, channel)` in Curve Editor overlay mode.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayCurvePlot {
    pub track_index: usize,
    pub channel: usize,
    pub is_active_track: bool,
    pub is_active_channel: bool,
    pub color_rgba: u32,
    pub stroke_width: f32,
    pub draw_halo: bool,
    pub points: Vec<Vec2>,
}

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
    pub selected_keys: BTreeSet<TrackKeyRef>,
    pub active_channel: usize,
    pub channel_mask: [bool; 3],
    pub curve_overlay_mode: bool,
    pub track_flags: Vec<TrackOverlayFlags>,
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
            selected_keys: BTreeSet::new(),
            active_channel: 0,
            channel_mask: [true, true, true],
            curve_overlay_mode: true,
            track_flags: Vec::new(),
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
        self.track_flags = vec![TrackOverlayFlags::default(); self.clip.tracks.len()];
        self.selected_keys.clear();
        let dur = self.clip.duration.max(0.01);
        self.current_time = self.current_time.clamp(0.0, dur);
        if self.clip.tracks.is_empty() {
            self.selected_track = None;
            self.selected_key = None;
        } else {
            self.selected_track = Some(0);
            self.selected_key = (!self.clip.tracks[0].keyframes.is_empty()).then_some(0);
            if let Some(ki) = self.selected_key {
                self.selected_keys.insert(TrackKeyRef { track: 0, key: ki });
            }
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
        self.sync_track_flags();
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
        self.sync_track_flags();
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
            self.selected_keys.clear();
            if let Some(ki) = self.selected_key {
                self.selected_keys
                    .insert(TrackKeyRef { track: ti, key: ki });
            }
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
            if ti < self.track_flags.len() {
                self.track_flags.remove(ti);
            }
        }
        self.sync_track_flags();
        self.selected_keys.clear();
        self.clamp_selection();
        if let (Some(sti), Some(ski)) = (self.selected_track, self.selected_key) {
            self.selected_keys.insert(TrackKeyRef {
                track: sti,
                key: ski,
            });
        }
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
        let ch = self.effective_channel_for_track(track_idx);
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
        self.selected_keys.clear();
        self.selected_keys.insert(TrackKeyRef {
            track: track_idx,
            key: insert_at,
        });
        Some(insert_at)
    }

    // ---- Multi-Track Overlay Visibility, Solo/Mute & Selection ----

    /// Return the distinct RGB color (0xRRGGBB) assigned to `track_idx` in overlay mode.
    #[must_use]
    pub const fn track_color_rgb(track_idx: usize) -> u32 {
        TRACK_OVERLAY_PALETTE[track_idx % TRACK_OVERLAY_PALETTE.len()]
    }

    /// Return the RGBA color (0xRRGGBBAA) for `track_idx` with the given opacity byte.
    #[must_use]
    pub const fn track_color_rgba(track_idx: usize, alpha: u8) -> u32 {
        (Self::track_color_rgb(track_idx) << 8) | alpha as u32
    }

    /// Return the active channel clamped to the valid channels of `track_idx`
    /// (`0` for scalar tracks like `Emissive` / `LightIntensity`, `active_channel` for vectors).
    #[must_use]
    pub fn effective_channel_for_track(&self, track_idx: usize) -> usize {
        let Some(track) = self.clip.tracks.get(track_idx) else {
            return 0;
        };
        let count = track_channel_count(track.property);
        if count <= 1 {
            0
        } else {
            self.active_channel.min(count - 1)
        }
    }

    /// Return the currently active (highlighted) track index, falling back to `0` if tracks exist.
    #[must_use]
    pub fn active_track_index(&self) -> Option<usize> {
        self.selected_track
            .filter(|&i| i < self.clip.tracks.len())
            .or_else(|| (!self.clip.tracks.is_empty()).then_some(0))
    }

    /// Return the overlay flags for `track_idx` (defaults to visible, unsoloed, unmuted).
    #[must_use]
    pub fn track_flags(&self, track_idx: usize) -> TrackOverlayFlags {
        self.track_flags.get(track_idx).copied().unwrap_or_default()
    }

    /// Return `true` if any track currently has solo enabled.
    #[must_use]
    pub fn any_track_soloed(&self) -> bool {
        self.track_flags.iter().any(|f| f.solo)
    }

    /// Return `true` if `track_idx` is currently shown in Curve Editor mode.
    #[must_use]
    pub fn is_track_visible_in_overlay(&self, track_idx: usize) -> bool {
        if track_idx >= self.clip.tracks.len() {
            return false;
        }
        if self.curve_overlay_mode {
            is_track_shown(track_idx, &self.track_flags)
        } else {
            self.active_track_index() == Some(track_idx)
        }
    }

    /// Ordered list of track indices currently displayed in Curve Editor mode.
    #[must_use]
    pub fn visible_overlay_tracks(&self) -> Vec<usize> {
        if self.curve_overlay_mode {
            resolve_visible_tracks(self.clip.tracks.len(), &self.track_flags)
        } else {
            self.active_track_index().into_iter().collect()
        }
    }

    /// Toggle multi-track curve overlay mode vs single-track focus mode.
    pub fn toggle_curve_overlay_mode(&mut self) {
        self.curve_overlay_mode = !self.curve_overlay_mode;
        self.notice = if self.curve_overlay_mode {
            "Curve Overlay: Multi-Track".into()
        } else {
            "Curve Overlay: Active Track Only".into()
        };
    }

    /// Toggle visibility (`V`) for `track_idx`.
    pub fn toggle_track_visible(&mut self, track_idx: usize) -> bool {
        if track_idx >= self.clip.tracks.len() {
            return false;
        }
        self.sync_track_flags();
        let next = !self.track_flags[track_idx].visible;
        self.track_flags[track_idx].visible = next;
        let track = &self.clip.tracks[track_idx];
        self.notice = format!(
            "#{} {} {}",
            track.target.0,
            track.property.label(),
            if next { "shown" } else { "hidden" }
        );
        true
    }

    /// Toggle solo (`S`) for `track_idx`. Enabling solo also ensures the track is visible and unmuted.
    pub fn toggle_track_solo(&mut self, track_idx: usize) -> bool {
        if track_idx >= self.clip.tracks.len() {
            return false;
        }
        self.sync_track_flags();
        let next = !self.track_flags[track_idx].solo;
        self.track_flags[track_idx].solo = next;
        if next {
            self.track_flags[track_idx].visible = true;
            self.track_flags[track_idx].muted = false;
        }
        let track = &self.clip.tracks[track_idx];
        self.notice = format!(
            "#{} {} {}",
            track.target.0,
            track.property.label(),
            if next { "soloed" } else { "unsoloed" }
        );
        true
    }

    /// Toggle mute (`M`) for `track_idx`.
    pub fn toggle_track_mute(&mut self, track_idx: usize) -> bool {
        if track_idx >= self.clip.tracks.len() {
            return false;
        }
        self.sync_track_flags();
        let next = !self.track_flags[track_idx].muted;
        self.track_flags[track_idx].muted = next;
        let track = &self.clip.tracks[track_idx];
        self.notice = format!(
            "#{} {} {}",
            track.target.0,
            track.property.label(),
            if next { "muted" } else { "unmuted" }
        );
        true
    }

    /// Clear solo state on all tracks. Returns `true` if any track was unsoloed.
    pub fn clear_all_solo(&mut self) -> bool {
        let mut changed = false;
        for flag in &mut self.track_flags {
            if flag.solo {
                flag.solo = false;
                changed = true;
            }
        }
        if changed {
            self.notice = "Cleared solo tracks".into();
        }
        changed
    }

    /// Show or hide all tracks at once.
    pub fn set_all_tracks_visible(&mut self, visible: bool) {
        self.sync_track_flags();
        for flag in &mut self.track_flags {
            flag.visible = visible;
            if visible {
                flag.muted = false;
            }
        }
        self.notice = if visible {
            "All tracks visible".into()
        } else {
            "All tracks hidden".into()
        };
    }

    /// Toggle whether all 3 channels (`X`, `Y`, `Z`) are shown simultaneously or only `active_channel`.
    pub fn toggle_all_channels_visible(&mut self) {
        if self.channel_mask == [true, true, true] {
            let ch = self.active_channel.min(2);
            self.channel_mask = [ch == 0, ch == 1, ch == 2];
            self.notice = format!("Channel {} only", channel_label(ch));
        } else {
            self.channel_mask = [true, true, true];
            self.notice = "Channels XYZ overlaid".into();
        }
    }

    /// Toggle a single channel (`0..=2`) in `channel_mask`, keeping at least one channel enabled.
    pub fn toggle_channel_mask(&mut self, channel: usize) {
        let ch = channel.min(2);
        let enabled_count = self.channel_mask.iter().filter(|&&b| b).count();
        if self.channel_mask[ch] && enabled_count <= 1 {
            return;
        }
        self.channel_mask[ch] = !self.channel_mask[ch];
        if self.channel_mask[ch] {
            self.active_channel = ch;
        } else if self.active_channel == ch
            && let Some(first_on) = self.channel_mask.iter().position(|&b| b)
        {
            self.active_channel = first_on;
        }
    }

    /// Set the active channel and ensure it is enabled in `channel_mask`.
    pub fn set_active_channel(&mut self, channel: usize) {
        let ch = channel.min(2);
        self.active_channel = ch;
        self.channel_mask[ch] = true;
    }

    /// Select a keyframe. When `additive` is `true` (Shift+Click), toggles it in `selected_keys`.
    pub fn select_key(&mut self, track: usize, key: usize, additive: bool) -> bool {
        let Some(t) = self.clip.tracks.get(track) else {
            return false;
        };
        if key >= t.keyframes.len() {
            return false;
        }
        let kref = TrackKeyRef { track, key };
        if additive {
            // Seed with current primary key if multi-selection wasn't initialized yet.
            if self.selected_keys.is_empty()
                && let (Some(ti), Some(ki)) = (self.selected_track, self.selected_key)
                && self
                    .clip
                    .tracks
                    .get(ti)
                    .is_some_and(|tr| ki < tr.keyframes.len())
            {
                self.selected_keys
                    .insert(TrackKeyRef { track: ti, key: ki });
            }
            if !self.selected_keys.remove(&kref) {
                self.selected_keys.insert(kref);
                self.selected_track = Some(track);
                self.selected_key = Some(key);
            } else if let Some(&fallback) = self.selected_keys.iter().next_back() {
                self.selected_track = Some(fallback.track);
                self.selected_key = Some(fallback.key);
            } else {
                self.selected_key = None;
            }
        } else {
            self.selected_keys.clear();
            self.selected_keys.insert(kref);
            self.selected_track = Some(track);
            self.selected_key = Some(key);
        }
        true
    }

    /// Select all keyframes on `track_idx`. Returns the number of keyframes selected.
    pub fn select_track_keys(&mut self, track_idx: usize) -> usize {
        let Some(track) = self.clip.tracks.get(track_idx) else {
            return 0;
        };
        self.selected_keys.clear();
        for ki in 0..track.keyframes.len() {
            self.selected_keys.insert(TrackKeyRef {
                track: track_idx,
                key: ki,
            });
        }
        self.selected_track = Some(track_idx);
        self.selected_key = (!track.keyframes.is_empty()).then_some(0);
        self.selected_keys.len()
    }

    /// Select every keyframe across all currently visible tracks.
    pub fn select_all_visible_keys(&mut self) -> usize {
        let visible = self.visible_overlay_tracks();
        self.selected_keys.clear();
        for ti in visible {
            if let Some(track) = self.clip.tracks.get(ti) {
                for ki in 0..track.keyframes.len() {
                    self.selected_keys
                        .insert(TrackKeyRef { track: ti, key: ki });
                }
            }
        }
        if let Some(&first) = self.selected_keys.iter().next() {
            self.selected_track = Some(first.track);
            self.selected_key = Some(first.key);
        }
        let count = self.selected_keys.len();
        self.notice = format!("Selected {count} key(s)");
        count
    }

    /// Return all valid selected keyframes (falling back to primary `(selected_track, selected_key)`).
    #[must_use]
    pub fn effective_selected_keys(&self) -> Vec<TrackKeyRef> {
        let mut valid: Vec<TrackKeyRef> = self
            .selected_keys
            .iter()
            .copied()
            .filter(|k| {
                self.clip
                    .tracks
                    .get(k.track)
                    .is_some_and(|t| k.key < t.keyframes.len())
            })
            .collect();
        if valid.is_empty()
            && let (Some(ti), Some(ki)) = (self.selected_track, self.selected_key)
            && self
                .clip
                .tracks
                .get(ti)
                .is_some_and(|t| ki < t.keyframes.len())
        {
            valid.push(TrackKeyRef { track: ti, key: ki });
        }
        valid
    }

    /// Return `true` if `(track, key)` is part of the current selection.
    #[must_use]
    pub fn is_key_selected(&self, track: usize, key: usize) -> bool {
        if self.selected_keys.is_empty() {
            self.selected_track == Some(track) && self.selected_key == Some(key)
        } else {
            self.selected_keys.contains(&TrackKeyRef { track, key })
        }
    }

    /// Return the common [`EasingPreset`] shared by all selected keyframes, if any.
    #[must_use]
    pub fn active_easing_preset(&self) -> Option<EasingPreset> {
        let targets = self.effective_selected_keys();
        let first = targets.first()?;
        let preset = self.clip.tracks[first.track].keyframes[first.key]
            .easing
            .matching_preset()?;
        for kref in &targets[1..] {
            if self.clip.tracks[kref.track].keyframes[kref.key]
                .easing
                .matching_preset()
                != Some(preset)
            {
                return None;
            }
        }
        Some(preset)
    }

    /// Apply a built-in [`EasingPreset`] to all selected keyframes with full undo/redo support.
    /// Returns `true` if at least one keyframe changed.
    pub fn apply_easing_preset(&mut self, preset: EasingPreset) -> bool {
        let targets = self.effective_selected_keys();
        if targets.is_empty() {
            return false;
        }
        let target_easing = preset.to_easing();
        let would_change = targets
            .iter()
            .any(|k| self.clip.tracks[k.track].keyframes[k.key].easing != target_easing);
        if !would_change {
            return false;
        }
        self.push_undo();
        let changed = anim_apply_easing_preset(&mut self.clip, &targets, preset);
        self.notice = format!("Preset {} -> {changed} key(s)", preset.label());
        changed > 0
    }

    /// Apply a built-in [`EasingPreset`] to every keyframe on `track_idx` (undoable).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn apply_easing_preset_to_track(&mut self, track_idx: usize, preset: EasingPreset) -> bool {
        let Some(track) = self.clip.tracks.get(track_idx) else {
            return false;
        };
        let target_easing = preset.to_easing();
        if !track.keyframes.iter().any(|k| k.easing != target_easing) {
            return false;
        }
        self.push_undo();
        let changed = anim_apply_easing_to_track(&mut self.clip, track_idx, preset);
        self.notice = format!("Track preset {} -> {changed} key(s)", preset.label());
        changed > 0
    }

    /// Set the easing mode on the currently selected keyframe.
    #[cfg_attr(not(test), allow(dead_code))]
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
        self.sync_track_flags();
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
        self.sync_track_flags();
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
        let visible = self.visible_overlay_tracks();
        let bounds = if visible.is_empty() {
            let all: Vec<usize> = (0..self.clip.tracks.len()).collect();
            compute_overlay_value_bounds(&self.clip, &all, [true, true, true], 16)
        } else {
            compute_overlay_value_bounds(&self.clip, &visible, self.channel_mask, 16)
        };
        if let Some((lo, hi)) = bounds {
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
        let ch = self.effective_channel_for_track(track_idx);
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

    /// Map a keyframe `(track_idx, key_idx, channel)` into plot-local Curve Editor coordinates.
    #[must_use]
    pub fn overlay_keyframe_pos(
        &self,
        track_idx: usize,
        key_idx: usize,
        channel: usize,
        canvas_h: f32,
    ) -> Option<Vec2> {
        let track = self.clip.tracks.get(track_idx)?;
        let key = track.keyframes.get(key_idx)?;
        let max_ch = track_channel_count(track.property).saturating_sub(1);
        let ch = channel.min(max_ch);
        Some(Vec2::new(
            self.time_to_x(key.time),
            self.value_to_y(key.value[ch], canvas_h),
        ))
    }

    /// Sample all visible overlaid `(track, channel)` curves in painter's order (non-active tracks
    /// first, active track's active channel last so it highlights crisply on top).
    #[must_use]
    pub fn sample_overlay_curves(
        &self,
        canvas_h: f32,
        samples_per_segment: usize,
    ) -> Vec<OverlayCurvePlot> {
        let visible = self.visible_overlay_tracks();
        if visible.is_empty() {
            return Vec::new();
        }
        let active_ti = self.active_track_index();
        let multi_track = visible.len() > 1;
        let raw_series =
            evaluate_overlay_curves(&self.clip, &visible, self.channel_mask, samples_per_segment);

        let mut plots: Vec<OverlayCurvePlot> = raw_series
            .into_iter()
            .map(|series| {
                let is_active_track = active_ti == Some(series.track_index);
                let eff_ch = self.effective_channel_for_track(series.track_index);
                let is_active_channel = series.channel == eff_ch;

                let base_rgb = if multi_track {
                    Self::track_color_rgb(series.track_index)
                } else {
                    SINGLE_TRACK_CHANNEL_RGB[series.channel.min(2)]
                };
                let (alpha, stroke_width, draw_halo) = match (is_active_track, is_active_channel) {
                    (true, true) => (0xff_u8, 2.4_f32, true),
                    (true, false) => (if multi_track { 0x6e } else { 0x55 }, 1.4, false),
                    (false, true) => (0xc8, 1.7, false),
                    (false, false) => (0x44, 1.1, false),
                };
                let points = series
                    .samples
                    .into_iter()
                    .map(|p| Vec2::new(self.time_to_x(p.time), self.value_to_y(p.value, canvas_h)))
                    .collect();

                OverlayCurvePlot {
                    track_index: series.track_index,
                    channel: series.channel,
                    is_active_track,
                    is_active_channel,
                    color_rgba: (base_rgb << 8) | u32::from(alpha),
                    stroke_width,
                    draw_halo,
                    points,
                }
            })
            .collect();

        // Painter's order: inactive tracks -> inactive channels -> active track active channel on top.
        plots.sort_by_key(|p| {
            let tier = match (p.is_active_track, p.is_active_channel) {
                (false, false) => 0u8,
                (false, true) => 1u8,
                (true, false) => 2u8,
                (true, true) => 3u8,
            };
            (tier, p.track_index, p.channel)
        });
        plots
    }

    /// Sample plot-local polyline points for `track_idx` and `channel` across all segments.
    #[cfg_attr(not(test), allow(dead_code))]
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

    /// Hit-test plot-local `pos` against ruler/playhead, Bézier handles, and keyframes across
    /// all visible overlaid tracks. Also returns the hit channel index in Curve Editor mode.
    #[must_use]
    pub fn hit_test_with_channel(
        &self,
        pos: Vec2,
        canvas_h: f32,
    ) -> Option<(HitTarget, Option<usize>)> {
        if pos.y <= RULER_H && pos.x >= 0.0 {
            return Some((HitTarget::Playhead, None));
        }

        match self.tab {
            AnimEditorTab::CurveEditor => {
                // Priority 1: Bézier tangent handles on the selected keyframe (if its track is visible).
                if let (Some(ti), Some(ki)) = (self.selected_track, self.selected_key)
                    && self.is_track_visible_in_overlay(ti)
                    && let Some((_, p1, p2, _)) = self.bezier_handle_positions(ti, ki, canvas_h)
                {
                    if pos.distance(p1) <= HANDLE_HIT_RADIUS {
                        return Some((
                            HitTarget::BezierHandle {
                                track: ti,
                                key: ki,
                                kind: BezierHandleKind::OutTangent,
                            },
                            Some(self.effective_channel_for_track(ti)),
                        ));
                    }
                    if pos.distance(p2) <= HANDLE_HIT_RADIUS {
                        return Some((
                            HitTarget::BezierHandle {
                                track: ti,
                                key: ki,
                                kind: BezierHandleKind::InTangent,
                            },
                            Some(self.effective_channel_for_track(ti)),
                        ));
                    }
                }

                // Priority 2: Keyframes across all visible overlaid tracks (closest wins, with a
                // small tie-breaker favoring the active track and active channel when overlapping).
                let visible = self.visible_overlay_tracks();
                let active_ti = self.active_track_index();
                let mut best: Option<(f32, HitTarget, usize)> = None;
                for &ti in &visible {
                    let is_active_track = active_ti == Some(ti);
                    if let Some((score, target, ch)) =
                        self.closest_track_keyframe_hit(ti, pos, canvas_h, is_active_track)
                        && best.is_none_or(|(best_score, _, _)| score < best_score)
                    {
                        best = Some((score, target, ch));
                    }
                }
                if let Some((_, target, ch)) = best {
                    return Some((target, Some(ch)));
                }
            }
            AnimEditorTab::DopeSheet => {
                for (ti, track) in self.clip.tracks.iter().enumerate() {
                    let cy = Self::dope_row_center_y(ti);
                    for (ki, k) in track.keyframes.iter().enumerate() {
                        let pt = Vec2::new(self.time_to_x(k.time), cy);
                        if pos.distance(pt) <= KEY_HIT_RADIUS {
                            return Some((HitTarget::Keyframe { track: ti, key: ki }, None));
                        }
                    }
                }
            }
        }

        let playhead_x = self.time_to_x(self.current_time);
        if (pos.x - playhead_x).abs() <= PLAYHEAD_HIT_RADIUS && pos.x >= 0.0 {
            return Some((HitTarget::Playhead, None));
        }
        None
    }

    fn closest_track_keyframe_hit(
        &self,
        track_idx: usize,
        pos: Vec2,
        canvas_h: f32,
        is_active_track: bool,
    ) -> Option<(f32, HitTarget, usize)> {
        let track = self.clip.tracks.get(track_idx)?;
        let chan_count = track_channel_count(track.property);
        let eff_ch = self.effective_channel_for_track(track_idx);

        let mut best: Option<(f32, HitTarget, usize)> = None;
        let check_channels: Vec<usize> = if chan_count <= 1 {
            vec![0]
        } else {
            let mut order = Vec::with_capacity(3);
            if self.channel_mask[eff_ch] {
                order.push(eff_ch);
            }
            for (ch, &enabled) in self.channel_mask.iter().enumerate() {
                if enabled && ch != eff_ch {
                    order.push(ch);
                }
            }
            if order.is_empty() {
                order.push(eff_ch);
            }
            order
        };

        let track_bias = if is_active_track { 1.5 } else { 0.0 };
        for ch in check_channels {
            let ch_bias = if ch == eff_ch { 0.5 } else { 0.0 };
            for (ki, k) in track.keyframes.iter().enumerate() {
                let pt = Vec2::new(
                    self.time_to_x(k.time),
                    self.value_to_y(k.value[ch], canvas_h),
                );
                let dist = pos.distance(pt);
                let score = dist - track_bias - ch_bias;
                if dist <= KEY_HIT_RADIUS && best.is_none_or(|(best_s, _, _)| score < best_s) {
                    best = Some((
                        score,
                        HitTarget::Keyframe {
                            track: track_idx,
                            key: ki,
                        },
                        ch,
                    ));
                }
            }
        }
        best
    }

    /// Hit-test plot-local `pos` against ruler/playhead, Bézier handles, and keyframes.
    #[must_use]
    pub fn hit_test(&self, pos: Vec2, canvas_h: f32) -> Option<HitTarget> {
        self.hit_test_with_channel(pos, canvas_h).map(|(t, _)| t)
    }

    /// Handle pointer press in plot-local coordinates. Returns `true` if state changed.
    pub fn pointer_down(&mut self, pos: Vec2, canvas_h: f32, pan_button: bool) -> bool {
        self.pointer_down_with_modifiers(pos, canvas_h, pan_button, false)
    }

    /// Handle pointer press with optional Shift (`additive_select`) multi-keyframe selection.
    pub fn pointer_down_with_modifiers(
        &mut self,
        pos: Vec2,
        canvas_h: f32,
        pan_button: bool,
        additive_select: bool,
    ) -> bool {
        if pan_button {
            self.drag = Some(DragAction::PanView {
                start_pos: pos,
                orig_scroll_x: self.scroll_x,
                orig_val_min: self.value_min,
                orig_val_max: self.value_max,
            });
            return true;
        }
        match self.hit_test_with_channel(pos, canvas_h) {
            Some((HitTarget::BezierHandle { track, key, kind }, _)) => {
                self.select_key(track, key, false);
                self.drag_snapshot = Some(self.clip.clone());
                self.drag = Some(DragAction::DragBezierHandle { track, key, kind });
                true
            }
            Some((HitTarget::Keyframe { track, key }, hit_ch)) => {
                if let Some(ch) = hit_ch
                    && self
                        .clip
                        .tracks
                        .get(track)
                        .is_some_and(|t| track_channel_count(t.property) > 1)
                {
                    self.active_channel = ch.min(2);
                }
                if additive_select {
                    self.select_key(track, key, true);
                    self.notice =
                        format!("{} key(s) selected", self.effective_selected_keys().len());
                    return true;
                }
                self.select_key(track, key, false);
                self.drag_snapshot = Some(self.clip.clone());
                self.drag = Some(DragAction::MoveKeyframe { track, key });
                true
            }
            Some((HitTarget::Playhead, _)) | None => {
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

        let ch = self.effective_channel_for_track(track_idx);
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

    fn sync_track_flags(&mut self) {
        self.track_flags
            .resize(self.clip.tracks.len(), TrackOverlayFlags::default());
    }

    fn clamp_selection(&mut self) {
        if self.clip.tracks.is_empty() {
            self.selected_track = None;
            self.selected_key = None;
            self.selected_keys.clear();
            return;
        }
        self.selected_keys.retain(|k| {
            self.clip
                .tracks
                .get(k.track)
                .is_some_and(|t| k.key < t.keyframes.len())
        });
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
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub const fn default_bezier_easing() -> Easing {
    Easing::Bezier {
        out_tangent: DEFAULT_BEZIER_OUT,
        in_tangent: DEFAULT_BEZIER_IN,
    }
}

/// Human-readable short label for an [`Easing`] mode.
#[must_use]
pub fn easing_label(easing: Easing) -> &'static str {
    EasingPreset::from_easing(easing).map_or("Bezier", EasingPreset::label)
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

    fn multi_track_state() -> AnimEditorState {
        let mut st = AnimEditorState {
            snap_fps: None,
            tab: AnimEditorTab::CurveEditor,
            curve_overlay_mode: true,
            ..Default::default()
        };
        // Track 0: SceneId(1) Translation
        st.add_keyframe(SceneId(1), TrackProperty::Translation, 0.0, [0.0, 1.0, 0.0]);
        st.add_keyframe(SceneId(1), TrackProperty::Translation, 2.0, [4.0, 3.0, 2.0]);
        // Track 1: SceneId(2) Translation
        st.add_keyframe(
            SceneId(2),
            TrackProperty::Translation,
            0.0,
            [2.0, -1.0, 0.0],
        );
        st.add_keyframe(SceneId(2), TrackProperty::Translation, 2.0, [6.0, 5.0, 1.0]);
        // Track 2: SceneId(3) Emissive (scalar)
        st.add_keyframe(SceneId(3), TrackProperty::Emissive, 0.0, [0.5, 0.0, 0.0]);
        st.add_keyframe(SceneId(3), TrackProperty::Emissive, 2.0, [3.5, 0.0, 0.0]);
        st.selected_track = Some(0);
        st.selected_key = Some(0);
        st.select_key(0, 0, false);
        st
    }

    #[test]
    fn multi_track_visibility_solo_mute_and_overlay_toggle() {
        let mut st = multi_track_state();
        assert_eq!(st.visible_overlay_tracks(), vec![0, 1, 2]);
        assert!(!st.any_track_soloed());

        // Hide track 1
        assert!(st.toggle_track_visible(1));
        assert_eq!(st.visible_overlay_tracks(), vec![0, 2]);
        assert!(!st.is_track_visible_in_overlay(1));

        // Mute track 2
        assert!(st.toggle_track_mute(2));
        assert_eq!(st.visible_overlay_tracks(), vec![0]);

        // Solo track 1 automatically makes it visible & unmuted and isolates it
        assert!(st.toggle_track_solo(1));
        assert!(st.any_track_soloed());
        assert_eq!(st.visible_overlay_tracks(), vec![1]);

        // Solo track 0 as well -> both 0 and 1 shown
        assert!(st.toggle_track_solo(0));
        assert_eq!(st.visible_overlay_tracks(), vec![0, 1]);

        // Clear all solo restores prior visibility/mute state (track 2 still muted)
        assert!(st.clear_all_solo());
        assert!(!st.any_track_soloed());
        assert_eq!(st.visible_overlay_tracks(), vec![0, 1]);

        // Show all tracks unmutes and shows everything
        st.set_all_tracks_visible(true);
        assert_eq!(st.visible_overlay_tracks(), vec![0, 1, 2]);

        // Toggle off curve_overlay_mode -> only active track (0) shown
        st.toggle_curve_overlay_mode();
        assert!(!st.curve_overlay_mode);
        assert_eq!(st.visible_overlay_tracks(), vec![0]);
    }

    #[test]
    fn overlay_curve_sampling_distinct_colors_ordering_and_coordinate_mapping() {
        let mut st = multi_track_state();
        st.selected_track = Some(1);
        st.active_channel = 0;
        st.channel_mask = [true, true, false];
        let h = 200.0;

        let plots = st.sample_overlay_curves(h, 12);
        // Track 0 (X, Y) + Track 1 (X, Y) + Track 2 (scalar ch 0 only) = 5 curves
        assert_eq!(plots.len(), 5);
        assert_eq!(plots.iter().filter(|p| p.track_index == 2).count(), 1);

        // Active track (1) active channel (0) must be drawn LAST with halo
        let top = plots.last().unwrap();
        assert_eq!(top.track_index, 1);
        assert_eq!(top.channel, 0);
        assert!(top.is_active_track);
        assert!(top.is_active_channel);
        assert!(top.draw_halo);

        // Distinct RGB colors per track in multi-track overlay mode
        let c0 = plots
            .iter()
            .find(|p| p.track_index == 0 && p.channel == 0)
            .unwrap()
            .color_rgba
            >> 8;
        let c1 = plots
            .iter()
            .find(|p| p.track_index == 1 && p.channel == 0)
            .unwrap()
            .color_rgba
            >> 8;
        let c2 = plots
            .iter()
            .find(|p| p.track_index == 2 && p.channel == 0)
            .unwrap()
            .color_rgba
            >> 8;
        assert_ne!(c0, c1);
        assert_ne!(c1, c2);
        assert_ne!(c0, c2);

        // Verify exact coordinate mapping of overlay_keyframe_pos vs sampled endpoints
        let expected_start = st.overlay_keyframe_pos(1, 0, 0, h).unwrap();
        let expected_end = st.overlay_keyframe_pos(1, 1, 0, h).unwrap();
        assert!(top.points.first().unwrap().distance(expected_start) < 1e-3);
        assert!(top.points.last().unwrap().distance(expected_end) < 1e-3);

        // Frame-all with Overshoot on Track 1 includes overshoot peak above 6.0
        st.select_key(1, 0, false);
        assert!(st.apply_easing_preset(EasingPreset::Overshoot));
        st.frame_all(400.0);
        assert!(st.value_max > 6.5);
    }

    #[test]
    fn hit_testing_across_overlaid_tracks_respects_visibility_and_active_priority() {
        let mut st = multi_track_state();
        st.active_channel = 0;
        st.channel_mask = [true, false, false];
        let h = 200.0;

        // Track 0 is active; click on Track 1's keyframe (t=2.0, v=6.0) hits Track 1
        let t1_k1 = st.overlay_keyframe_pos(1, 1, 0, h).unwrap();
        assert_eq!(
            st.hit_test(t1_k1, h),
            Some(HitTarget::Keyframe { track: 1, key: 1 })
        );

        // Click on scalar Track 2's keyframe (t=2.0, v=3.5) hits Track 2
        let t2_k1 = st.overlay_keyframe_pos(2, 1, 0, h).unwrap();
        assert_eq!(
            st.hit_test(t2_k1, h),
            Some(HitTarget::Keyframe { track: 2, key: 1 })
        );

        // Hide Track 1 -> Track 1's keyframe is no longer hit-testable
        st.toggle_track_visible(1);
        assert_ne!(
            st.hit_test(t1_k1, h),
            Some(HitTarget::Keyframe { track: 1, key: 1 })
        );

        // Mute Track 2 -> Track 2's keyframe is no longer hit-testable
        st.toggle_track_mute(2);
        assert_ne!(
            st.hit_test(t2_k1, h),
            Some(HitTarget::Keyframe { track: 2, key: 1 })
        );

        // Re-enable all, place Track 1 key 0 at the exact same (t=0, v=0) as active Track 0 key 0
        st.set_all_tracks_visible(true);
        st.clip.tracks[1].keyframes[0].value[0] = 0.0;
        st.selected_track = Some(0);
        let overlap = st.overlay_keyframe_pos(0, 0, 0, h).unwrap();
        // Active track (0) wins overlap priority
        assert_eq!(
            st.hit_test(overlap, h),
            Some(HitTarget::Keyframe { track: 0, key: 0 })
        );
        // Switching active track to 1 makes Track 1 win overlap priority
        st.selected_track = Some(1);
        assert_eq!(
            st.hit_test(overlap, h),
            Some(HitTarget::Keyframe { track: 1, key: 0 })
        );
    }

    #[test]
    fn multi_select_preset_application_and_full_undo_redo() {
        let mut st = multi_track_state();
        st.active_channel = 0;
        st.channel_mask = [true, false, false];
        let h = 200.0;

        // Click Track 0 key 0, then Shift+Click Track 1 key 0 and Track 2 key 0
        let p0 = st.overlay_keyframe_pos(0, 0, 0, h).unwrap();
        let p1 = st.overlay_keyframe_pos(1, 0, 0, h).unwrap();
        let p2 = st.overlay_keyframe_pos(2, 0, 0, h).unwrap();

        assert!(st.pointer_down_with_modifiers(p0, h, false, false));
        let _ = st.pointer_up();
        assert!(st.pointer_down_with_modifiers(p1, h, false, true));
        assert!(st.pointer_down_with_modifiers(p2, h, false, true));
        assert_eq!(st.effective_selected_keys().len(), 3);
        assert!(st.is_key_selected(0, 0));
        assert!(st.is_key_selected(1, 0));
        assert!(st.is_key_selected(2, 0));

        // Apply every preset in turn and verify all 3 selected keyframes update atomically
        for preset in EasingPreset::ALL {
            let changed = st.apply_easing_preset(preset);
            if changed {
                assert_eq!(st.active_easing_preset(), Some(preset));
                for track in &st.clip.tracks {
                    assert_eq!(track.keyframes[0].easing, preset.to_easing());
                }
            }
        }

        // Apply BounceBack then Snappy, undo -> BounceBack, redo -> Snappy
        assert!(st.apply_easing_preset(EasingPreset::BounceBack));
        assert_eq!(st.active_easing_preset(), Some(EasingPreset::BounceBack));
        assert!(st.apply_easing_preset(EasingPreset::Snappy));
        assert_eq!(st.active_easing_preset(), Some(EasingPreset::Snappy));

        assert!(st.undo());
        assert_eq!(st.active_easing_preset(), Some(EasingPreset::BounceBack));
        for track in &st.clip.tracks {
            assert_eq!(
                track.keyframes[0].easing,
                EasingPreset::BounceBack.to_easing()
            );
        }

        assert!(st.redo());
        assert_eq!(st.active_easing_preset(), Some(EasingPreset::Snappy));
        for track in &st.clip.tracks {
            assert_eq!(track.keyframes[0].easing, EasingPreset::Snappy.to_easing());
        }

        // Track-level preset application + undo
        assert!(st.apply_easing_preset_to_track(0, EasingPreset::Overshoot));
        assert!(
            st.clip.tracks[0]
                .keyframes
                .iter()
                .all(|k| k.easing == EasingPreset::Overshoot.to_easing())
        );
        assert!(st.undo());
        assert_eq!(
            st.clip.tracks[0].keyframes[0].easing,
            EasingPreset::Snappy.to_easing()
        );
    }
}
