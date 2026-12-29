//! Feature-gated (`#[cfg(feature = "dev-overlay")]`) runtime developer overlay host for `horror_kit`.
//!
//! Renders `ferrix_ui::dev_overlay` post-upscale on top of the game HUD, routes pointer actions
//! directly to [`LiveScene`] (freecam, Drop Player Here, spawn teleporter, instant timeline
//! switcher, spatial wireframe toggles, live environment/audio sliders, and atomic
//! `.overrides.ron` persistence), and tracks live FPS / 1% low / frame-time telemetry.

use crate::scene_play::LiveScene;
use ferrix_scene::markers::TimelineState;
use ferrix_ui::{
    LayoutEngine, Pointer, UiRenderer, UiState,
    dev_overlay::{
        DevOverlayAction, DevOverlayState, DevOverlayTelemetry, WireframeToggles,
        build_dev_overlay_tree, decode_action,
    },
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const TELEMETRY_WINDOW: usize = 120;

/// Post-upscale runtime developer overlay compositor and action router.
pub struct DevOverlayHost {
    state: DevOverlayState,
    ui_state: UiState,
    engine: LayoutEngine,
    renderer: UiRenderer,
    frame_times_ms: VecDeque<f32>,
    last_telemetry_update: Instant,
    dirty_tree: bool,
    wireframes_generation: u64,
    last_size: [u32; 2],
    last_scale_bits: u32,
}

impl DevOverlayHost {
    /// Create a live developer overlay bound to the swapchain `format` and initialized from `live`.
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, live: &LiveScene) -> Self {
        let mut host = Self {
            state: DevOverlayState {
                wireframes: WireframeToggles::all_enabled(),
                visible: true,
                ..DevOverlayState::default()
            },
            ui_state: UiState::default(),
            engine: LayoutEngine::new(),
            renderer: UiRenderer::new(device, format),
            frame_times_ms: VecDeque::with_capacity(TELEMETRY_WINDOW),
            last_telemetry_update: Instant::now(),
            dirty_tree: true,
            wireframes_generation: 1,
            last_size: [0, 0],
            last_scale_bits: 0,
        };
        host.sync_from_scene(live);
        host
    }

    /// Toggle overlay visibility (`F1` / `` ` ``).
    pub fn toggle_visible(&mut self) {
        self.state.visible = !self.state.visible;
        self.dirty_tree = true;
        self.wireframes_generation = self.wireframes_generation.wrapping_add(1);
    }

    /// Returns `true` while the overlay UI is visible.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.state.visible
    }

    /// Active 3D spatial wireframe toggle flags.
    #[must_use]
    pub const fn wireframes(&self) -> WireframeToggles {
        self.state.wireframes
    }

    /// Monotonic counter bumped whenever overlay actions or scene sync alter wireframe state.
    #[must_use]
    pub const fn wireframes_generation(&self) -> u64 {
        self.wireframes_generation
    }

    /// Borrow the current [`DevOverlayState`] model.
    #[must_use]
    pub const fn state(&self) -> &DevOverlayState {
        &self.state
    }

    /// Record the latest frame duration in milliseconds and refresh rolling FPS / 1% low stats.
    #[allow(clippy::cast_precision_loss)]
    pub fn record_frame_ms(&mut self, frame_ms: f32) {
        if !frame_ms.is_finite() || frame_ms <= 0.0 {
            return;
        }
        if self.frame_times_ms.len() >= TELEMETRY_WINDOW {
            self.frame_times_ms.pop_front();
        }
        self.frame_times_ms.push_back(frame_ms);

        let should_refresh = self.frame_times_ms.len() <= 16
            || self.last_telemetry_update.elapsed() >= Duration::from_millis(250);
        if !should_refresh {
            return;
        }
        self.last_telemetry_update = Instant::now();
        let count = self.frame_times_ms.len();
        if count == 0 {
            return;
        }
        let sum_ms: f32 = self.frame_times_ms.iter().copied().sum();
        let avg_ms = sum_ms / count as f32;
        let fps = if avg_ms > 0.0 { 1000.0 / avg_ms } else { 0.0 };
        let mut sorted: Vec<f32> = self.frame_times_ms.iter().copied().collect();
        sorted.sort_unstable_by(f32::total_cmp);
        let tail = count.div_ceil(100);
        let tail_start = count.saturating_sub(tail);
        let tail_sum: f32 = sorted[tail_start..].iter().copied().sum();
        let low_1pct_fps = if tail_sum > 0.0 {
            (tail as f32) * 1000.0 / tail_sum
        } else {
            0.0
        };
        self.state.telemetry = DevOverlayTelemetry {
            fps,
            low_1pct_fps,
            frame_ms: avg_ms,
        };
        self.dirty_tree = true;
        self.wireframes_generation = self.wireframes_generation.wrapping_add(1);
    }

    /// Refresh overlay readouts from `live` (called on startup and after hot reloads).
    pub fn sync_from_scene(&mut self, live: &LiveScene) {
        let mut changed = false;
        let freecam = live.is_freecam();
        if self.state.freecam != freecam {
            self.state.freecam = freecam;
            changed = true;
        }
        let timeline_idx = TimelineState::ALL
            .iter()
            .position(|&t| t == live.active_timeline())
            .unwrap_or(0);
        if self.state.active_timeline_idx != timeline_idx {
            self.state.active_timeline_idx = timeline_idx;
            changed = true;
        }
        let spawns = live.spawn_points();
        if self.state.spawn_names != spawns {
            self.state.spawn_names = spawns;
            if self.state.active_spawn_idx >= self.state.spawn_names.len() {
                self.state.active_spawn_idx = 0;
            }
            changed = true;
        }
        let fog = live.environment().fog_density;
        if self.state.fog_density.to_bits() != fog.to_bits() {
            self.state.fog_density = fog;
            changed = true;
        }
        let exposure = live.exposure();
        if self.state.exposure.to_bits() != exposure.to_bits() {
            self.state.exposure = exposure;
            changed = true;
        }
        let spot_deg = live.spotlight_outer_deg();
        if self.state.spotlight_outer_deg.to_bits() != spot_deg.to_bits() {
            self.state.spotlight_outer_deg = spot_deg;
            changed = true;
        }
        let audio_radius = live.selected_audio_outer_radius();
        if self.state.audio_outer_radius.to_bits() != audio_radius.to_bits() {
            self.state.audio_outer_radius = audio_radius;
            changed = true;
        }
        let selected_label = live.selected_entity_label();
        if self.state.selected_entity_label != selected_label {
            self.state.selected_entity_label = selected_label;
            changed = true;
        }
        if changed {
            self.dirty_tree = true;
            self.wireframes_generation = self.wireframes_generation.wrapping_add(1);
        }
    }

    /// Route a physical pointer event to the overlay before the HUD or 3D camera.
    /// Returns `true` if the overlay consumed the pointer event.
    pub fn pointer(&mut self, event: Pointer, live: &mut LiveScene) -> bool {
        if !self.state.visible {
            return false;
        }
        let (consumed, action) = self.ui_state.pointer(&self.engine, event);
        let decoded = action.and_then(decode_action);
        if let Some(dev_action) = decoded {
            self.apply_action(dev_action, live);
        }
        consumed
    }

    /// Apply a decoded [`DevOverlayAction`] directly to `live` and update overlay state.
    pub fn apply_action(&mut self, action: DevOverlayAction, live: &mut LiveScene) {
        match action {
            DevOverlayAction::ToggleFreecam => {
                let next = !live.is_freecam();
                live.set_freecam(next);
                self.state.freecam = next;
                self.state.status_message = if next {
                    "Freecam ON (WASD + Space/Q)".to_owned()
                } else {
                    "Freecam OFF".to_owned()
                };
            }
            DevOverlayAction::DropPlayerHere => {
                live.drop_player_here();
                self.state.freecam = live.is_freecam();
                "Dropped player at camera".clone_into(&mut self.state.status_message);
            }
            DevOverlayAction::SelectSpawn(idx) => {
                if let Some(name) = self.state.spawn_names.get(idx).cloned() {
                    if live.spawn_by_id(&name) {
                        self.state.active_spawn_idx = idx;
                        self.state.freecam = live.is_freecam();
                        self.state.status_message = format!("Spawned at {name}");
                    } else {
                        self.state.status_message = format!("Spawn {name} not found");
                    }
                }
            }
            DevOverlayAction::SelectTimeline(idx) => {
                if let Some(&timeline) = TimelineState::ALL.get(idx) {
                    live.set_timeline(timeline);
                    self.state.active_timeline_idx = idx;
                    self.state.status_message = format!("Timeline: {}", timeline.label());
                }
            }
            DevOverlayAction::ToggleTriggers => {
                self.state.wireframes.triggers = !self.state.wireframes.triggers;
            }
            DevOverlayAction::ToggleColliders => {
                self.state.wireframes.colliders = !self.state.wireframes.colliders;
            }
            DevOverlayAction::ToggleNavMesh => {
                self.state.wireframes.navmesh = !self.state.wireframes.navmesh;
            }
            DevOverlayAction::ToggleAudio => {
                self.state.wireframes.audio = !self.state.wireframes.audio;
            }
            DevOverlayAction::ToggleLights => {
                self.state.wireframes.lights = !self.state.wireframes.lights;
            }
            DevOverlayAction::SetFogDensity(density) => {
                live.set_fog_density(density);
                self.state.fog_density = live.environment().fog_density;
            }
            DevOverlayAction::SetExposure(exposure) => {
                live.set_exposure(exposure);
                self.state.exposure = live.exposure();
            }
            DevOverlayAction::SetSpotlightOuter(outer_deg) => {
                live.set_spotlight_outer_deg(outer_deg);
                self.state.spotlight_outer_deg = live.spotlight_outer_deg();
            }
            DevOverlayAction::SetAudioRadius(outer_radius) => {
                live.set_selected_audio_outer_radius(outer_radius);
                self.state.audio_outer_radius = live.selected_audio_outer_radius();
            }
            DevOverlayAction::SaveOverrides => match live.save_overrides() {
                Ok(path) => {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(".overrides.ron");
                    self.state.status_message = format!("Saved {name}");
                }
                Err(err) => {
                    self.state.status_message = format!("Save err: {err}");
                }
            },
        }
        self.dirty_tree = true;
        self.wireframes_generation = self.wireframes_generation.wrapping_add(1);
    }

    /// Re-solve layout only on state/viewport changes, then composite post-upscale on top of HUD.
    #[allow(clippy::cast_possible_truncation)]
    pub fn encode(
        &mut self,
        gpu: (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scale_factor: f64,
    ) {
        if !self.state.visible {
            return;
        }
        let [width, height] = size;
        let scale = scale_factor as f32;
        let scale_bits = scale.to_bits();
        let dirty_ui = self.ui_state.take_dirty();

        if self.dirty_tree || self.last_size != size || self.last_scale_bits != scale_bits {
            let tree = build_dev_overlay_tree(&self.state);
            if self
                .engine
                .solve_with_state(&tree, width, height, scale, &self.ui_state)
                .is_ok()
            {
                self.renderer
                    .prepare(gpu.0, gpu.1, width, height, self.engine.instances());
                self.dirty_tree = false;
                self.last_size = size;
                self.last_scale_bits = scale_bits;
            }
        } else if dirty_ui {
            self.engine.repaint(&self.ui_state);
            self.renderer
                .prepare(gpu.0, gpu.1, width, height, self.engine.instances());
        }
        self.renderer.encode(encoder, target);
    }
}
