use ferrix_core::World;
use std::{hint::black_box, time::Instant};

fn main() {
    const COUNT: u32 = 100_000;
    let mut world = World::new();
    let mut ids = Vec::with_capacity(COUNT as usize);
    for pass in ["cold", "recycled"] {
        let start = Instant::now();
        for i in 0..COUNT {
            ids.push(world.spawn((i, [0_i32; 3])));
        }
        let spawned = start.elapsed();
        let start = Instant::now();
        for (_, i, p) in world.query_pair_mut::<u32, [i32; 3]>() {
            p[0] += i32::try_from(*i).unwrap();
        }
        black_box(&world);
        let updated = start.elapsed();
        assert_eq!(
            world.get::<[i32; 3]>(*ids.last().unwrap()).unwrap()[0],
            99_999
        );
        let start = Instant::now();
        for id in ids.drain(..) {
            assert!(world.despawn(id));
        }
        let despawned = start.elapsed();
        assert!(world.is_empty());
        println!(
            "{pass} {COUNT} entities | spawn {spawned:?} | update {updated:?} | despawn {despawned:?}"
        );
    }
}
