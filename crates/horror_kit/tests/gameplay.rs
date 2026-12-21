use ferrix_core::prelude::Transform;
use ferrix_ui::LayoutEngine;
use horror_kit::{
    hud::build_hud_tree,
    sim::{CORRIDOR_HALF_WIDTH, HorrorWorld, InputState, PlayerRig},
};
use std::time::Duration;

#[test]
fn fixed_120hz_simulation_clamps_corridor_and_drains_stamina_and_battery() {
    let mut sim = HorrorWorld::new();
    let input = InputState {
        forward: 1.0,
        right: 1.0,
        sprint: true,
        ..InputState::default()
    };
    let mut total_steps = 0u32;
    for _ in 0..50 {
        total_steps += u32::from(sim.advance(Duration::from_millis(20), input));
    }
    assert_eq!(total_steps, 120);

    let rig = *sim.world.get::<PlayerRig>(sim.player).unwrap();
    let tf = *sim.world.get::<Transform>(sim.player).unwrap();
    assert!(rig.stamina < 0.85, "expected sprint stamina drain");
    assert!(rig.battery < 0.85, "expected flashlight battery drain");
    assert!(tf.translation.x.abs() <= CORRIDOR_HALF_WIDTH + 1e-4);
    assert!(tf.translation.z < 1.0, "expected forward corridor movement");
}

#[test]
fn flashlight_toggle_and_battery_pickup_restore_charge() {
    let mut sim = HorrorWorld::new();
    // Toggle flashlight off.
    sim.step_fixed(
        1.0 / 120.0,
        InputState {
            toggle_flashlight: true,
            ..InputState::default()
        },
    );
    assert_eq!(sim.snapshot().flashlight_intensity, 0.0);

    // Move player directly in front of the battery cell at (-1.3, 0.9, -6.5) looking slightly down.
    sim.world
        .get_mut::<Transform>(sim.player)
        .unwrap()
        .translation = ferrix_core::prelude::Vec3::new(-1.3, 1.65, -5.0);
    {
        let rig = sim.world.get_mut::<PlayerRig>(sim.player).unwrap();
        rig.battery = 0.25;
        rig.yaw = 0.0;
        rig.pitch = -0.45;
    }
    assert!(sim.snapshot().can_interact);

    // Press E to collect battery cell.
    sim.step_fixed(
        1.0 / 120.0,
        InputState {
            interact: true,
            ..InputState::default()
        },
    );
    let snap = sim.snapshot();
    assert!(
        snap.battery >= 0.74,
        "battery should recharge: {}",
        snap.battery
    );
    assert!(snap.flashlight_intensity > 0.5);
    assert!(!snap.can_interact, "consumed pickup should no longer focus");
}

#[test]
fn horror_hud_solves_cleanly_at_native_resolution() {
    let sim = HorrorWorld::new();
    let tree = build_hud_tree(sim.snapshot());
    let mut engine = LayoutEngine::new();
    engine.solve(&tree, 1920, 1280, 2.0).unwrap();
    assert!(engine.find("vitals").is_some());
    assert!(engine.find("battery_fill").is_some());
    assert!(engine.find("stamina_fill").is_some());
    assert!(engine.find("reticle").is_some());
    assert_ne!(engine.instances().len(), 0);
}

#[test]
fn mouse_look_updates_yaw_and_clamps_pitch() {
    let mut sim = HorrorWorld::new();
    let before = sim.snapshot().forward;
    sim.apply_look_delta(0.5, 5.0);
    let rig = *sim.world.get::<PlayerRig>(sim.player).unwrap();
    assert!((rig.yaw - (-0.5)).abs() < 1e-5);
    assert!((rig.pitch - (-1.15)).abs() < 1e-5);
    assert_ne!(sim.snapshot().forward, before);
}
