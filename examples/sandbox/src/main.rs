use ferrix_core::prelude::*;
use std::time::Duration;

#[derive(serde::Serialize, serde::Deserialize)]
struct Velocity(Vec3);

fn main() -> Result<(), SceneError> {
    let mut registry = SceneRegistry::default();
    registry.register::<Velocity>("sandbox.velocity")?;
    let mut world = registry.from_ron(include_str!("../assets/start.ron"))?;
    let anchor = world
        .query::<SceneId>()
        .find(|(_, id)| **id == SceneId(1))
        .unwrap()
        .0;
    let cube =
        registry.instantiate(&mut world, include_str!("../assets/cube.prefab.ron"))?[&SceneId(1)];
    let snapshot = registry.to_ron(&world, DocumentKind::Scene)?;
    let restored = registry.from_ron(&snapshot)?;
    assert_eq!(snapshot, registry.to_ron(&restored, DocumentKind::Scene)?);
    let mut clock = FixedClock::default();
    let mut ticks = 0;

    // 50 ms per group, with zero, one and multiple updates per frame.
    for millis in [8, 12, 30].into_iter().cycle().take(60) {
        let frame = clock.advance(Duration::from_millis(millis));
        with_frame(|arena| {
            for _ in 0..frame.steps {
                for (_, velocity, transform) in world.query_pair_mut::<Velocity, Transform>() {
                    transform.translation += velocity.0 * frame.step_seconds;
                }
                ticks += 1;
            }
            // Extract a transient matrix list for a future renderer.
            let matrices = arena
                .try_slice(world.len(), Mat4::IDENTITY)
                .expect("sandbox scratch exhausted");
            for (matrix, (_, transform)) in matrices.iter_mut().zip(world.query::<Transform>()) {
                *matrix = transform.matrix();
            }
            assert!(matrices.iter().all(Mat4::is_finite));
        });
    }

    assert_eq!(ticks, 60);
    println!("{ticks} fixed updates in one simulated second");
    for (id, transform) in world.query::<Transform>() {
        println!(
            "{} at {:.3}",
            world.get::<Name>(id).unwrap().0,
            transform.translation
        );
    }
    assert!(
        world
            .get::<Transform>(cube)
            .unwrap()
            .translation
            .abs_diff_eq(Vec3::new(6.0, 1.0, 0.0), 1e-5)
    );
    assert_eq!(world.get(anchor), Some(&Transform::IDENTITY));
    assert!(world.despawn(cube));
    assert!(!world.contains(cube));
    Ok(())
}

#[test]
fn cube_prefab_matches_canonical_bytes() -> Result<(), SceneError> {
    let mut registry = SceneRegistry::default();
    registry.register::<Velocity>("sandbox.velocity")?;
    let mut template = World::new();
    let source = include_str!("../assets/cube.prefab.ron");
    let cube = registry.instantiate(&mut template, source)?[&SceneId(1)];
    assert_eq!(template.get::<Velocity>(cube).unwrap().0, Vec3::X * 6.0);
    assert_eq!(registry.to_ron(&template, DocumentKind::Prefab)?, source);
    Ok(())
}
