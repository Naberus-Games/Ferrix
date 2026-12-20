use ferrix_core::prelude::*;
use std::time::Duration;

#[test]
fn transform_order_and_vectors() {
    let transform = Transform {
        translation: Vec3::new(3.0, 4.0, 5.0),
        rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
        scale: Vec3::new(2.0, 3.0, 4.0),
    };
    assert_eq!(Transform::default().matrix(), Mat4::IDENTITY);
    assert!(
        transform
            .transform_vector(Vec3::X)
            .abs_diff_eq(2.0 * Vec3::Y, 1e-5)
    );
    assert!(
        transform
            .transform_point(Vec3::X)
            .abs_diff_eq(Vec3::new(3.0, 6.0, 5.0), 1e-5)
    );
}

#[test]
fn simd_lanes_agree_with_scalar_and_matrix_paths() {
    let transform = Transform {
        translation: Vec3::new(-1.0, 2.0, 3.0),
        rotation: Quat::from_axis_angle(Vec3::ONE.normalize(), 0.7),
        scale: Vec3::new(-2.0, 0.5, 3.0),
    };
    let points = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::new(-4.0, 2.0, 1.0)];
    for (point, actual) in points.into_iter().zip(transform.transform_points4(points)) {
        assert!(actual.abs_diff_eq(transform.transform_point(point), 1e-5));
        assert!(actual.abs_diff_eq(transform.matrix().transform_point3(point), 1e-5));
    }
}

#[test]
fn sixty_hz_has_no_rounded_tick_drift() {
    let mut clock = FixedClock::default();
    let mut ticks = 0_u64;
    for _ in 0..100_000 {
        let frame = clock.advance(Duration::from_millis(1));
        ticks += u64::from(frame.steps);
        assert!((0.0..1.0).contains(&frame.alpha));
    }
    assert_eq!(ticks, 6000);
    assert!(clock.advance(Duration::ZERO).alpha.abs() < f64::EPSILON);
}

#[test]
fn catch_up_drops_whole_steps_and_preserves_fraction() {
    let mut clock = FixedClock::new(100, 3);
    let frame = clock.advance(Duration::from_millis(105));
    assert_eq!(frame.steps, 3);
    assert_eq!(frame.dropped_steps, 7);
    assert!((frame.alpha - 0.5).abs() < f64::EPSILON);
    assert_eq!(clock.advance(Duration::ZERO).steps, 0);
    assert_eq!(clock.advance(Duration::from_millis(5)).steps, 1);
    assert_eq!(clock.advance(Duration::MAX).steps, 3);
}

#[test]
#[should_panic(expected = "positive")]
fn zero_rate_is_invalid() {
    let _ = FixedClock::new(0, 8);
}

#[test]
fn buffers_alternate_and_reclaim_space() {
    let sample = || {
        with_frame(|arena| {
            let capacity = arena.remaining();
            let slice = arena.try_slice(64, Mat4::IDENTITY).unwrap();
            assert!(arena.remaining() < capacity);
            (capacity, slice.as_ptr() as usize)
        })
    };
    let first = sample();
    let second = sample();
    assert_ne!(first.1, second.1);
    assert_eq!(sample(), first);
    assert_eq!(sample(), second);
}

#[test]
fn exhaustion_is_recoverable_without_growth() {
    with_frame(|arena| {
        let capacity = arena.remaining();
        assert!(arena.try_slice(capacity + 1, 0_u8).is_none());
        assert!(arena.try_slice(usize::MAX, 0_u64).is_none());
        assert_eq!(arena.remaining(), capacity);
        assert_eq!(arena.try_slice(3, 7_u8).unwrap(), &[7; 3]);
    });
}

#[test]
fn worker_buffers_are_independent() {
    with_frame(|arena| {
        let live = arena.try_slice(8, 1_u32).unwrap();
        std::thread::spawn(|| {
            with_frame(|worker| {
                worker.try_slice(8, 2_u32).unwrap().fill(3);
            });
        })
        .join()
        .unwrap();
        assert_eq!(live, &[1; 8]);
    });
}
