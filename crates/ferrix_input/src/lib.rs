//! Controller mapping and `gilrs`-backed gamepad polling for Ferrix.
//!
//! Hardware polling is gated behind the `gamepad` feature so headless builds
//! and CI tests run without OS controller daemons.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Logical gameplay actions bindable to controller buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum GamepadAction {
    Jump,
    Sprint,
    Flashlight,
    Interact,
    Pause,
    Crouch,
}

/// Platform-neutral standard controller button names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum GamepadButton {
    South,
    East,
    West,
    North,
    LeftBumper,
    RightBumper,
    LeftTrigger,
    RightTrigger,
    LeftThumb,
    RightThumb,
    Start,
    Select,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

/// Serializable controller mapping with radial deadzone and look tuning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GamepadMapping {
    pub deadzone: f32,
    pub look_sensitivity: f32,
    pub invert_y: bool,
    pub buttons: BTreeMap<GamepadButton, GamepadAction>,
}

impl Default for GamepadMapping {
    fn default() -> Self {
        let mut buttons = BTreeMap::new();
        buttons.insert(GamepadButton::South, GamepadAction::Jump);
        buttons.insert(GamepadButton::LeftThumb, GamepadAction::Sprint);
        buttons.insert(GamepadButton::LeftTrigger, GamepadAction::Sprint);
        buttons.insert(GamepadButton::North, GamepadAction::Flashlight);
        buttons.insert(GamepadButton::RightBumper, GamepadAction::Flashlight);
        buttons.insert(GamepadButton::West, GamepadAction::Interact);
        buttons.insert(GamepadButton::East, GamepadAction::Crouch);
        buttons.insert(GamepadButton::Start, GamepadAction::Pause);
        Self {
            deadzone: 0.15,
            look_sensitivity: 2.4,
            invert_y: false,
            buttons,
        }
    }
}

/// Apply a smooth radial deadzone to a 2D analog stick vector.
#[must_use]
pub fn apply_radial_deadzone(x: f32, y: f32, deadzone: f32) -> [f32; 2] {
    let dz = deadzone.clamp(0.0, 0.95);
    let mag = x.hypot(y);
    if !mag.is_finite() || mag <= dz {
        return [0.0, 0.0];
    }
    let scaled = ((mag - dz) / (1.0 - dz)).min(1.0);
    let factor = scaled / mag;
    [x * factor, y * factor]
}

/// Per-frame filtered gamepad state consumed by Play Mode and simulations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GamepadState {
    pub move_vec: [f32; 2],
    pub look_vec: [f32; 2],
    pub held: BTreeSet<GamepadAction>,
    pub just_pressed: BTreeSet<GamepadAction>,
    pub connected_count: usize,
    pub active_name: Option<String>,
}

impl GamepadState {
    #[must_use]
    pub fn is_held(&self, action: GamepadAction) -> bool {
        self.held.contains(&action)
    }

    #[must_use]
    pub fn was_just_pressed(&self, action: GamepadAction) -> bool {
        self.just_pressed.contains(&action)
    }

    /// Build filtered state from raw stick axes and pressed buttons.
    #[must_use]
    pub fn from_raw(
        left_stick: [f32; 2],
        right_stick: [f32; 2],
        pressed_buttons: &BTreeSet<GamepadButton>,
        previous_held: &BTreeSet<GamepadAction>,
        mapping: &GamepadMapping,
        connected_count: usize,
        active_name: Option<String>,
    ) -> Self {
        let move_vec = apply_radial_deadzone(left_stick[0], left_stick[1], mapping.deadzone);
        let mut look_vec = apply_radial_deadzone(right_stick[0], right_stick[1], mapping.deadzone);
        if mapping.invert_y {
            look_vec[1] = -look_vec[1];
        }
        let mut held = BTreeSet::new();
        for btn in pressed_buttons {
            if let Some(&action) = mapping.buttons.get(btn) {
                held.insert(action);
            }
        }
        let just_pressed = held.difference(previous_held).copied().collect();
        Self {
            move_vec,
            look_vec,
            held,
            just_pressed,
            connected_count,
            active_name,
        }
    }
}

/// Hardware gamepad host backed by `gilrs` when the `gamepad` feature is enabled.
pub struct GamepadHost {
    #[cfg(feature = "gamepad")]
    gilrs: Option<gilrs::Gilrs>,
    previous_held: BTreeSet<GamepadAction>,
}

impl Default for GamepadHost {
    fn default() -> Self {
        Self::new()
    }
}

impl GamepadHost {
    /// Initialize the gamepad backend. Falls back silently when unavailable.
    #[must_use]
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "gamepad")]
            gilrs: gilrs::Gilrs::new().ok(),
            previous_held: BTreeSet::new(),
        }
    }

    /// Poll connected controllers and return filtered [`GamepadState`].
    pub fn poll(&mut self, mapping: &GamepadMapping) -> GamepadState {
        #[cfg(feature = "gamepad")]
        {
            let Some(gilrs) = self.gilrs.as_mut() else {
                self.previous_held.clear();
                return GamepadState::default();
            };
            while gilrs.next_event().is_some() {}
            let mut connected_count = 0usize;
            let mut active_name = None;
            let mut left = [0.0f32; 2];
            let mut right = [0.0f32; 2];
            let mut pressed = BTreeSet::new();

            for (_, pad) in gilrs.gamepads() {
                if !pad.is_connected() {
                    continue;
                }
                connected_count += 1;
                if active_name.is_none() {
                    active_name = Some(pad.name().to_owned());
                }
                let lx = pad.value(gilrs::Axis::LeftStickX);
                let ly = pad.value(gilrs::Axis::LeftStickY);
                let rx = pad.value(gilrs::Axis::RightStickX);
                let ry = pad.value(gilrs::Axis::RightStickY);
                if lx.hypot(ly) > left[0].hypot(left[1]) {
                    left = [lx, ly];
                }
                if rx.hypot(ry) > right[0].hypot(right[1]) {
                    right = [rx, ry];
                }
                for (gb, btn) in GILRS_BUTTONS {
                    if pad.is_pressed(gb) {
                        pressed.insert(btn);
                    }
                }
            }
            let state = GamepadState::from_raw(
                left,
                right,
                &pressed,
                &self.previous_held,
                mapping,
                connected_count,
                active_name,
            );
            self.previous_held.clone_from(&state.held);
            state
        }
        #[cfg(not(feature = "gamepad"))]
        {
            let _ = mapping;
            self.previous_held.clear();
            GamepadState::default()
        }
    }
}

#[cfg(feature = "gamepad")]
const GILRS_BUTTONS: [(gilrs::Button, GamepadButton); 16] = [
    (gilrs::Button::South, GamepadButton::South),
    (gilrs::Button::East, GamepadButton::East),
    (gilrs::Button::West, GamepadButton::West),
    (gilrs::Button::North, GamepadButton::North),
    (gilrs::Button::LeftTrigger, GamepadButton::LeftBumper),
    (gilrs::Button::RightTrigger, GamepadButton::RightBumper),
    (gilrs::Button::LeftTrigger2, GamepadButton::LeftTrigger),
    (gilrs::Button::RightTrigger2, GamepadButton::RightTrigger),
    (gilrs::Button::LeftThumb, GamepadButton::LeftThumb),
    (gilrs::Button::RightThumb, GamepadButton::RightThumb),
    (gilrs::Button::Start, GamepadButton::Start),
    (gilrs::Button::Select, GamepadButton::Select),
    (gilrs::Button::DPadUp, GamepadButton::DPadUp),
    (gilrs::Button::DPadDown, GamepadButton::DPadDown),
    (gilrs::Button::DPadLeft, GamepadButton::DPadLeft),
    (gilrs::Button::DPadRight, GamepadButton::DPadRight),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radial_deadzone_filters_drift_and_rescales_smoothly() {
        assert_eq!(apply_radial_deadzone(0.05, -0.05, 0.15), [0.0, 0.0]);
        let full = apply_radial_deadzone(1.0, 0.0, 0.15);
        assert!((full[0] - 1.0).abs() < 1e-5);
        let mid = apply_radial_deadzone(0.575, 0.0, 0.15);
        assert!((mid[0] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn button_edge_detection_and_invert_y() {
        let mapping = GamepadMapping {
            invert_y: true,
            ..Default::default()
        };
        let mut pressed = BTreeSet::new();
        pressed.insert(GamepadButton::South);
        pressed.insert(GamepadButton::North);

        let s1 = GamepadState::from_raw(
            [0.0, 1.0],
            [0.0, 1.0],
            &pressed,
            &BTreeSet::new(),
            &mapping,
            1,
            Some("TestPad".into()),
        );
        assert!(s1.was_just_pressed(GamepadAction::Jump));
        assert!(s1.was_just_pressed(GamepadAction::Flashlight));
        assert!((s1.look_vec[1] + 1.0).abs() < 1e-5);

        let s2 = GamepadState::from_raw(
            [0.0, 1.0],
            [0.0, 0.0],
            &pressed,
            &s1.held,
            &mapping,
            1,
            Some("TestPad".into()),
        );
        assert!(s2.is_held(GamepadAction::Jump));
        assert!(!s2.was_just_pressed(GamepadAction::Jump));
    }
}
