//! Application lifecycle, suspension/resume handling, and active input-mode
//! tracking for desktop, handheld, mobile, and console runtimes.

use serde::{Deserialize, Serialize};

/// Coarse runtime execution state used to gate audio playback and GPU rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LifecycleState {
    #[default]
    Active,
    Backgrounded,
    Suspended,
}

/// Primary active input modality for controller-first UI focus and glyph prompts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputMode {
    #[default]
    KeyboardMouse,
    Gamepad,
}

/// Window, OS, and controller events routed into [`AppLifecycle::handle_event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LifecycleEvent {
    Suspended,
    Resumed,
    FocusGained,
    FocusLost,
    GamepadConnected,
    GamepadDisconnected,
}

/// Runtime lifecycle abstraction bridging window/OS suspend events and gamepad hot-plug.
pub trait AppLifecycle {
    /// Current lifecycle state.
    fn state(&self) -> LifecycleState;

    /// Current active input modality.
    fn input_mode(&self) -> InputMode;

    /// Number of currently connected gamepads tracked by the lifecycle handler.
    fn connected_gamepads(&self) -> usize;

    /// Process a [`LifecycleEvent`] and return the resulting [`LifecycleState`].
    fn handle_event(&mut self, event: LifecycleEvent) -> LifecycleState;

    /// Returns `true` when spatial/music audio output should be paused.
    fn should_pause_audio(&self) -> bool;

    /// Returns `true` when GPU frame rendering/presentation should be paused.
    fn should_pause_render(&self) -> bool;
}

/// Default cross-platform [`AppLifecycle`] implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultLifecycle {
    state: LifecycleState,
    input_mode: InputMode,
    connected_gamepads: usize,
    pause_audio_in_background: bool,
}

impl Default for DefaultLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl DefaultLifecycle {
    /// Create a lifecycle controller starting in [`LifecycleState::Active`]
    /// with [`InputMode::KeyboardMouse`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: LifecycleState::Active,
            input_mode: InputMode::KeyboardMouse,
            connected_gamepads: 0,
            pause_audio_in_background: false,
        }
    }

    /// Configure whether audio should also pause when the window is [`LifecycleState::Backgrounded`].
    #[must_use]
    pub const fn with_pause_audio_in_background(mut self, pause: bool) -> Self {
        self.pause_audio_in_background = pause;
        self
    }

    /// Explicitly switch the active [`InputMode`] (for example when keyboard/mouse
    /// input arrives while a gamepad remains connected).
    pub fn set_input_mode(&mut self, mode: InputMode) {
        self.input_mode = mode;
    }

    /// Returns `true` when UI navigation should prioritize controller focus visuals.
    #[must_use]
    pub const fn should_use_controller_focus(&self) -> bool {
        matches!(self.input_mode, InputMode::Gamepad)
    }
}

impl AppLifecycle for DefaultLifecycle {
    fn state(&self) -> LifecycleState {
        self.state
    }

    fn input_mode(&self) -> InputMode {
        self.input_mode
    }

    fn connected_gamepads(&self) -> usize {
        self.connected_gamepads
    }

    fn handle_event(&mut self, event: LifecycleEvent) -> LifecycleState {
        match event {
            LifecycleEvent::Suspended => {
                self.state = LifecycleState::Suspended;
            }
            LifecycleEvent::Resumed | LifecycleEvent::FocusGained => {
                self.state = LifecycleState::Active;
            }
            LifecycleEvent::FocusLost => {
                if self.state == LifecycleState::Active {
                    self.state = LifecycleState::Backgrounded;
                }
            }
            LifecycleEvent::GamepadConnected => {
                self.connected_gamepads = self.connected_gamepads.saturating_add(1);
                self.input_mode = InputMode::Gamepad;
            }
            LifecycleEvent::GamepadDisconnected => {
                self.connected_gamepads = self.connected_gamepads.saturating_sub(1);
                if self.connected_gamepads == 0 {
                    self.input_mode = InputMode::KeyboardMouse;
                }
            }
        }
        self.state
    }

    fn should_pause_audio(&self) -> bool {
        matches!(self.state, LifecycleState::Suspended)
            || (self.pause_audio_in_background
                && matches!(self.state, LifecycleState::Backgrounded))
    }

    fn should_pause_render(&self) -> bool {
        matches!(self.state, LifecycleState::Suspended)
    }
}
