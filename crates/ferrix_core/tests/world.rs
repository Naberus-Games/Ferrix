use ferrix_core::prelude::*;
use std::{mem::size_of, sync::Arc};

#[test]
fn recycled_slots_reject_stale_handles() {
    assert_eq!(size_of::<Entity>(), 8);
    let mut world = World::new();
    let old = world.spawn((1,));
    assert!(world.despawn(old));
    let new = world.spawn((2,));
    assert_ne!(old, new);
    assert!(!world.contains(old));
    assert!(world.get_mut::<i32>(old).is_none());
    assert!(!world.insert(old, 3));
    assert_eq!(world.remove::<i32>(old), None);
    assert!(!world.despawn(old));
    assert_eq!(world.get(new), Some(&2));
    assert_eq!(world.len(), 1);
}

#[test]
fn migration_preserves_rows_and_drops_owned_values_once() {
    let mut world = World::new();
    let token = Arc::new(());
    let a = world.spawn((token.clone(), 1));
    let b = world.spawn((2, token.clone()));
    assert!(world.insert(a, String::from("hello")));
    assert_eq!(world.get(b), Some(&2));
    assert!(world.insert(a, String::from("world")));
    assert_eq!(world.remove::<String>(a).as_deref(), Some("world"));
    assert_eq!(world.get(a), Some(&1));
    assert!(world.despawn(b));
    assert_eq!(Arc::strong_count(&token), 2);
    assert_eq!(world.remove::<i32>(a), Some(1));
    drop(world.remove::<Arc<()>>(a));
    assert_eq!(Arc::strong_count(&token), 1);
    assert!(world.contains(a));
    assert!(world.despawn(a));
    assert!(world.is_empty());
}

#[test]
fn queries_filter_and_update_across_archetypes() {
    let mut world = World::new();
    let a = world.spawn((1, 2_u8));
    let b = world.spawn((4_u8, 3, true));
    let c = world.spawn((5,));
    world.spawn(());
    for (_, step, n) in world.query_pair_mut::<u8, i32>() {
        *n += i32::from(*step);
    }
    for (_, n) in world.query_mut::<i32>() {
        *n *= 2;
    }
    assert_eq!(world.query::<i32>().count(), 3);
    assert_eq!(world.get(a), Some(&6));
    assert_eq!(world.get(b), Some(&14));
    assert_eq!(world.get(c), Some(&10));
}

#[test]
#[should_panic(expected = "duplicate component type")]
fn rejects_duplicate_components() {
    World::new().spawn((1, 2));
}

#[test]
#[should_panic(expected = "distinct component types")]
fn rejects_aliasing_queries() {
    let _ = World::new().query_pair_mut::<i32, i32>();
}

#[test]
fn repeated_structural_changes_keep_handles_aligned() {
    let mut world = World::new();
    let ids: Vec<_> = (0..1024).map(|n| world.spawn((n,))).collect();
    for step in 1..16 {
        for (i, &id) in ids.iter().enumerate() {
            if i % step == 0 {
                world.insert(id, true);
            } else {
                world.remove::<bool>(id);
            }
        }
        for (i, &id) in ids.iter().enumerate() {
            assert_eq!(world.get::<i32>(id).copied(), i32::try_from(i).ok());
            assert_eq!(world.get::<bool>(id).is_some(), i % step == 0);
        }
    }
}
