//! Headless, deterministic multiplayer replication for Ferrix.
//!
//! Provides:
//! - Stable [`ferrix_core::prelude::SceneId`]-keyed entity replication ([`Replicated`],
//!   [`NetAuthority`], [`ReplicationChannel`], `"ferrix.net"` scene codec).
//! - Compact deterministic binary snapshot & delta encoding/decoding with quantized transforms,
//!   Smallest-Three 32-bit quaternions, bitmask dirty fields, and baseline ack tracking.
//! - Spatial interest management ([`InterestGrid`], [`ClientInterest`]) with priority budgeting.
//! - Client-side snapshot interpolation ([`InterpolationBuffer`]) and deterministic input
//!   prediction / rollback reconciliation ([`PredictionHistory`]).
//! - Deterministic in-memory loopback transport ([`LoopbackChannel`], [`LoopbackPair`]) with
//!   simulated latency, jitter, packet loss, reordering, and duplication.

pub mod codec;
pub mod component;
pub mod error;
pub mod interest;
pub mod prediction;
pub mod replication;
pub mod transport;

pub use codec::{
    CustomDelta, EntityDelta, EntityState, FieldMask, QuantizationConfig, QuantizedPosition,
    SnapshotDelta, WIRE_MAGIC, WIRE_VERSION, WorldSnapshot, decode_delta, decode_smallest_three,
    dequantize_vec3, encode_delta, encode_smallest_three, quantize_vec3,
};
pub use component::{
    ClientId, DEFAULT_PRIORITY, NetAuthority, REPLICATED_KEY, Replicated, ReplicationChannel,
    register,
};
pub use error::{NetError, Tick};
pub use interest::{ClientInterest, InterestGrid};
pub use prediction::{
    InterpolatedEntity, InterpolatedSnapshot, InterpolationBuffer, KinematicState, MovementInput,
    PredictedFrame, PredictionHistory, ReconciliationResult, step_kinematic,
};
pub use replication::{
    ApplyOutcome, ClientReplicationStats, DEFAULT_HISTORY_WINDOW, ReplicationClient,
    ReplicationServer,
};
pub use transport::{
    ChannelStats, LoopbackChannel, LoopbackPair, NetPacket, NetworkConditions, decode_packet,
    encode_packet,
};

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_core::prelude::{
        DocumentKind, Name, Quat, SceneId, SceneRegistry, Transform, Vec3, World,
    };

    #[test]
    fn smallest_three_quaternion_roundtrip_and_sign_canonical() {
        let samples = [
            Quat::IDENTITY,
            Quat::from_rotation_x(0.75),
            Quat::from_rotation_y(-1.23),
            Quat::from_rotation_z(2.85),
            Quat::from_euler(glam::EulerRot::YXZ, 0.9, -0.45, 1.7),
            Quat::from_axis_angle(Vec3::new(1.0, 2.0, -3.0).normalize(), 2.1),
        ];

        for q in samples {
            let p_pos = encode_smallest_three(q).unwrap();
            let p_neg = encode_smallest_three(-q).unwrap();
            assert_eq!(p_pos, p_neg, "q and -q must encode identically");

            let decoded = decode_smallest_three(p_pos);
            let angle = q.normalize().angle_between(decoded);
            assert!(
                angle < 0.003,
                "angular error too large: {angle} rad for {q:?}"
            );
        }

        assert!(matches!(
            encode_smallest_three(Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0)),
            Err(NetError::NonFiniteValue(_))
        ));
    }

    #[test]
    fn snapshot_and_delta_roundtrip_is_compact_and_deterministic() {
        let cfg = QuantizationConfig::default();

        let mut s1 = WorldSnapshot::new(Tick(1));
        s1.insert(
            EntityState::new(
                SceneId(10),
                Transform {
                    translation: Vec3::new(12.345, -4.5, 99.125),
                    rotation: Quat::from_rotation_y(0.85),
                    scale: Vec3::new(1.5, 2.0, 0.5),
                },
                Replicated::predicted(ClientId(7))
                    .with_channel(ReplicationChannel::ReliableOrdered)
                    .with_priority(220),
            )
            .with_velocity(Vec3::new(1.2, 0.0, -3.4))
            .with_custom(1, vec![100, 0, 50])
            .with_custom(2, b"armed".to_vec()),
        );
        s1.insert(EntityState::new(
            SceneId(20),
            Transform::from_xyz(-5.0, 1.0, 2.0),
            Replicated::server(),
        ));

        // Keyframe round-trip.
        let keyframe = s1.diff(None, 42, cfg).unwrap();
        assert!(keyframe.is_keyframe());
        let mut kf_bytes_a = Vec::new();
        let mut kf_bytes_b = Vec::new();
        encode_delta(&keyframe, &mut kf_bytes_a).unwrap();
        encode_delta(&keyframe, &mut kf_bytes_b).unwrap();
        assert_eq!(kf_bytes_a, kf_bytes_b, "encoding must be deterministic");

        let decoded_kf = decode_delta(&kf_bytes_a).unwrap();
        assert_eq!(decoded_kf, keyframe);
        let reconstructed_s1 = WorldSnapshot::new(Tick(0))
            .apply_delta(&decoded_kf, cfg)
            .unwrap();
        assert_eq!(reconstructed_s1.tick, Tick(1));
        assert_eq!(reconstructed_s1.entities.len(), 2);
        assert_eq!(
            reconstructed_s1.digest(cfg).unwrap(),
            s1.digest(cfg).unwrap()
        );

        // Incremental delta: entity 10 moves slightly, removes custom tag 2, adds tag 3;
        // entity 20 is untouched and must be omitted from the delta.
        let mut s2 = reconstructed_s1.clone();
        s2.tick = Tick(2);
        let e10 = s2.entities.get_mut(&SceneId(10)).unwrap();
        e10.transform.translation += Vec3::new(0.05, 0.0, -0.02);
        e10.custom.remove(&2);
        e10.custom.insert(3, vec![9, 8]);

        let delta = s2.diff(Some(&reconstructed_s1), 43, cfg).unwrap();
        assert!(!delta.is_keyframe());
        assert_eq!(delta.spawns_and_updates.len(), 1);
        assert_eq!(delta.spawns_and_updates[0].id, SceneId(10));
        assert!(
            delta.spawns_and_updates[0]
                .mask
                .contains(FieldMask::TRANSLATION)
        );
        assert!(
            delta.spawns_and_updates[0]
                .mask
                .contains(FieldMask::RELATIVE_TRANSLATION)
        );
        assert!(delta.spawns_and_updates[0].mask.contains(FieldMask::CUSTOM));
        assert!(
            !delta.spawns_and_updates[0]
                .mask
                .contains(FieldMask::ROTATION)
        );
        assert!(!delta.spawns_and_updates[0].mask.contains(FieldMask::SCALE));

        let mut delta_bytes = Vec::new();
        encode_delta(&delta, &mut delta_bytes).unwrap();
        assert!(
            delta_bytes.len() < kf_bytes_a.len(),
            "delta ({} B) should be smaller than keyframe ({} B)",
            delta_bytes.len(),
            kf_bytes_a.len()
        );

        let decoded_delta = decode_delta(&delta_bytes).unwrap();
        let reconstructed_s2 = reconstructed_s1.apply_delta(&decoded_delta, cfg).unwrap();
        assert_eq!(
            reconstructed_s2.digest(cfg).unwrap(),
            s2.digest(cfg).unwrap()
        );
        let r10 = &reconstructed_s2.entities[&SceneId(10)];
        assert!(!r10.custom.contains_key(&2));
        assert_eq!(r10.custom.get(&3), Some(&vec![9, 8]));

        // Baseline mismatch is rejected.
        assert!(matches!(
            reconstructed_s2.apply_delta(&decoded_delta, cfg),
            Err(NetError::BaselineMismatch { .. })
        ));

        // Malformed wire payloads return typed errors without panicking.
        assert_eq!(decode_delta(b"BAD!"), Err(NetError::InvalidHeader));
        assert_eq!(
            decode_delta(&[b'F', b'N', b'E', b'T', 99]),
            Err(NetError::UnsupportedVersion(99))
        );
        assert_eq!(
            decode_delta(&delta_bytes[..delta_bytes.len() - 2]),
            Err(NetError::UnexpectedEof)
        );
    }

    #[test]
    fn world_snapshot_ecs_roundtrip_preserves_local_entities() {
        let mut server_world = World::new();
        server_world.spawn((
            SceneId(1),
            Transform::from_xyz(1.0, 2.0, 3.0),
            Replicated::server(),
        ));
        server_world.spawn((
            SceneId(2),
            Transform::from_xyz(-4.0, 0.5, 8.0),
            Replicated::predicted(ClientId(3)),
        ));
        // Local non-replicated decoration entity.
        server_world.spawn((SceneId(99), Transform::from_xyz(50.0, 0.0, 0.0)));

        let snap = WorldSnapshot::from_world(Tick(5), &server_world).unwrap();
        assert_eq!(snap.entities.len(), 2);
        assert!(!snap.entities.contains_key(&SceneId(99)));

        let mut client_world = World::new();
        // Pre-existing client-only entity (no Replicated component) must survive sync.
        let local_cam = client_world.spawn((SceneId(500), Transform::from_xyz(0.0, 5.0, 10.0)));
        // Stale replicated entity that no longer exists on server must be despawned.
        let stale = client_world.spawn((SceneId(777), Transform::IDENTITY, Replicated::server()));

        snap.apply_to_world(&mut client_world);
        assert!(client_world.contains(local_cam));
        assert!(!client_world.contains(stale));

        let synced = WorldSnapshot::from_world(Tick(5), &client_world).unwrap();
        assert_eq!(synced, snap);
    }

    #[test]
    fn spatial_interest_grid_culls_distant_entities_and_respects_priority() {
        let mut snap = WorldSnapshot::new(Tick(1));
        // Near low-priority entity (distance 5).
        snap.insert(EntityState::new(
            SceneId(1),
            Transform::from_xyz(5.0, 0.0, 0.0),
            Replicated::server().with_priority(50),
        ));
        // Near high-priority entity (distance 10).
        snap.insert(EntityState::new(
            SceneId(2),
            Transform::from_xyz(10.0, 0.0, 0.0),
            Replicated::server().with_priority(240),
        ));
        // Far entity outside default radius 20.
        snap.insert(EntityState::new(
            SceneId(3),
            Transform::from_xyz(120.0, 0.0, 0.0),
            Replicated::server().with_priority(255),
        ));
        // Far always-relevant global match controller.
        snap.insert(EntityState::new(
            SceneId(4),
            Transform::from_xyz(500.0, 0.0, 0.0),
            Replicated::server()
                .with_priority(10)
                .with_always_relevant(true),
        ));
        // Distant landmark with custom relevance_radius = 150.
        snap.insert(EntityState::new(
            SceneId(5),
            Transform::from_xyz(100.0, 0.0, 0.0),
            Replicated::server()
                .with_priority(180)
                .with_relevance_radius(150.0),
        ));

        let mut grid = InterestGrid::new(8.0);
        grid.rebuild_from_snapshot(&snap);

        let interest = ClientInterest::new(ClientId(1), Vec3::ZERO, 20.0);
        let mut relevant = Vec::new();
        grid.query_relevant(&interest, &mut relevant);
        assert_eq!(
            relevant,
            vec![SceneId(1), SceneId(2), SceneId(4), SceneId(5)]
        );

        // With max_entities = 2: always_relevant (4) wins first, then highest priority (2).
        let capped = interest.with_max_entities(2);
        grid.query_relevant(&capped, &mut relevant);
        assert_eq!(relevant, vec![SceneId(2), SceneId(4)]);

        // Moving client away from SceneId(1) & SceneId(2) emits despawns in delta.
        let mut server = ReplicationServer::default();
        server.register_client(interest).unwrap();
        let d1 = server
            .build_delta_for_client(ClientId(1), &snap, &grid)
            .unwrap();
        assert!(d1.is_keyframe());
        assert!(server.ack_snapshot(ClientId(1), Tick(1)).unwrap());

        server
            .update_client_interest(ClientInterest::new(
                ClientId(1),
                Vec3::new(120.0, 0.0, 0.0),
                20.0,
            ))
            .unwrap();
        let mut snap2 = snap.clone();
        snap2.tick = Tick(2);
        let d2 = server
            .build_delta_for_client(ClientId(1), &snap2, &grid)
            .unwrap();
        assert_eq!(d2.baseline_tick, Some(Tick(1)));
        assert_eq!(d2.despawns, vec![SceneId(1), SceneId(2)]);
        assert!(d2.spawns_and_updates.iter().any(|e| e.id == SceneId(3)));
    }

    fn build_lossy_tick_snapshot(t: u64) -> WorldSnapshot {
        let mut snap = WorldSnapshot::new(Tick(t));
        #[allow(clippy::cast_precision_loss)]
        let tf = t as f32;
        snap.insert(
            EntityState::new(
                SceneId(1),
                Transform {
                    translation: Vec3::new(tf * 0.25, (tf * 0.1).sin(), -tf * 0.15),
                    rotation: Quat::from_rotation_y(tf * 0.05),
                    scale: Vec3::ONE,
                },
                Replicated::server(),
            )
            .with_velocity(Vec3::new(0.25, 0.0, -0.15)),
        );
        if t < 60 {
            snap.insert(EntityState::new(
                SceneId(2),
                Transform::from_xyz(10.0, 0.0, tf * 0.1),
                Replicated::server(),
            ));
        }
        if t >= 30 {
            snap.insert(
                EntityState::new(
                    SceneId(3),
                    Transform::from_xyz(-8.0, 2.0, 4.0),
                    Replicated::server(),
                )
                .with_custom(1, t.to_le_bytes().to_vec()),
            );
        }
        snap
    }

    fn drain_client_acks(pair: &mut LoopbackPair, server: &mut ReplicationServer) {
        while let Some(raw) = pair.client_to_server.recv() {
            if let NetPacket::ClientReport {
                client_id,
                ack_tick,
                input_seq,
                ..
            } = decode_packet(&raw).unwrap()
            {
                server.record_client_input(client_id, input_seq).unwrap();
                if let Some(ack) = ack_tick {
                    server.ack_snapshot(client_id, ack).unwrap();
                }
            }
        }
    }

    #[test]
    fn packet_loss_reordering_and_baseline_recovery_over_loopback() {
        let cfg = QuantizationConfig::default();
        let client_id = ClientId(1);
        let mut server = ReplicationServer::new(cfg, 32);
        let mut client = ReplicationClient::new(cfg, 32);
        let mut grid = InterestGrid::new(16.0);
        server
            .register_client(ClientInterest::new(client_id, Vec3::ZERO, 100.0))
            .unwrap();

        let mut pair = LoopbackPair::symmetric(NetworkConditions::lossy(0xC0FF_EE42));
        let mut wire_delta = Vec::new();
        let mut wire_pkt = Vec::new();
        let mut latest_server_snap = WorldSnapshot::new(Tick(0));

        // Simulate 100 ticks under 25% packet loss, 20% reordering, 5% duplication, and jitter.
        for t in 1u64..=100 {
            latest_server_snap = build_lossy_tick_snapshot(t);
            grid.rebuild_from_snapshot(&latest_server_snap);
            drain_client_acks(&mut pair, &mut server);

            let delta = server
                .build_delta_for_client(client_id, &latest_server_snap, &grid)
                .unwrap();
            encode_delta(&delta, &mut wire_delta).unwrap();
            encode_packet(
                &NetPacket::ServerSnapshot {
                    delta_bytes: wire_delta.clone(),
                },
                &mut wire_pkt,
            )
            .unwrap();
            pair.server_to_client.send(wire_pkt.clone());
            pair.advance(16);

            while let Some(raw) = pair.server_to_client.recv() {
                if let NetPacket::ServerSnapshot { delta_bytes } = decode_packet(&raw).unwrap() {
                    let received = decode_delta(&delta_bytes).unwrap();
                    client.apply_delta(&received).unwrap();
                }
            }
            encode_packet(
                &NetPacket::ClientReport {
                    client_id,
                    ack_tick: client.latest_tick(),
                    input_seq: t,
                    focus: Vec3::ZERO,
                    input_payload: Vec::new(),
                },
                &mut wire_pkt,
            )
            .unwrap();
            pair.client_to_server.send(wire_pkt.clone());
        }

        let s2c_stats = pair.server_to_client.stats();
        assert!(s2c_stats.dropped > 0, "expected simulated packet loss");
        assert!(s2c_stats.reordered > 0, "expected simulated reordering");
        assert!(
            client.stats().deltas_applied > 0,
            "expected incremental deltas to apply after baseline ack"
        );

        // Restore clean link and run quiescence ticks so final state converges bit-for-bit.
        pair.client_to_server
            .set_conditions(NetworkConditions::ideal());
        pair.server_to_client
            .set_conditions(NetworkConditions::ideal());
        pair.advance(500);
        for t in 101u64..=104 {
            drain_client_acks(&mut pair, &mut server);
            latest_server_snap.tick = Tick(t);
            grid.rebuild_from_snapshot(&latest_server_snap);
            let delta = server
                .build_delta_for_client(client_id, &latest_server_snap, &grid)
                .unwrap();
            encode_delta(&delta, &mut wire_delta).unwrap();
            client
                .apply_delta(&decode_delta(&wire_delta).unwrap())
                .unwrap();
            if let Some(ack) = client.latest_tick() {
                server.ack_snapshot(client_id, ack).unwrap();
            }
        }

        let client_snap = client.latest_snapshot().expect("client synced");
        assert_eq!(client_snap.tick, latest_server_snap.tick);
        assert_eq!(
            client_snap.digest(cfg).unwrap(),
            latest_server_snap.digest(cfg).unwrap(),
            "client must converge to bit-identical quantized state after packet loss"
        );
        assert!(!client_snap.entities.contains_key(&SceneId(2)));
        assert!(client_snap.entities.contains_key(&SceneId(3)));
    }

    #[test]
    fn catastrophic_blackout_falls_back_to_keyframe() {
        let cfg = QuantizationConfig::default();
        let cid = ClientId(9);
        let mut server = ReplicationServer::new(cfg, 4);
        let mut client = ReplicationClient::new(cfg, 4);
        let mut grid = InterestGrid::default();
        server
            .register_client(ClientInterest::new(cid, Vec3::ZERO, 50.0))
            .unwrap();

        // Tick 1 synced and acked.
        let mut s = WorldSnapshot::new(Tick(1));
        s.insert(EntityState::new(
            SceneId(1),
            Transform::from_xyz(0.0, 0.0, 0.0),
            Replicated::server(),
        ));
        grid.rebuild_from_snapshot(&s);
        let d1 = server.build_delta_for_client(cid, &s, &grid).unwrap();
        assert!(d1.is_keyframe());
        client.apply_delta(&d1).unwrap();
        server.ack_snapshot(cid, Tick(1)).unwrap();

        // Total blackout for 6 ticks (> history_window=4): packets dropped before reaching client.
        for t in 2u64..=7 {
            s.tick = Tick(t);
            #[allow(clippy::cast_precision_loss)]
            let x = t as f32;
            s.entities
                .get_mut(&SceneId(1))
                .unwrap()
                .transform
                .translation
                .x = x;
            grid.rebuild_from_snapshot(&s);
            let _dropped = server.build_delta_for_client(cid, &s, &grid).unwrap();
        }

        // Tick 8 arrives after blackout: baseline Tick(1) aged out, so server emits keyframe.
        s.tick = Tick(8);
        s.entities
            .get_mut(&SceneId(1))
            .unwrap()
            .transform
            .translation
            .x = 8.0;
        grid.rebuild_from_snapshot(&s);
        let d8 = server.build_delta_for_client(cid, &s, &grid).unwrap();
        assert!(
            d8.is_keyframe(),
            "aged-out baseline must fall back to keyframe"
        );
        let outcome = client.apply_delta(&d8).unwrap();
        assert_eq!(
            outcome,
            ApplyOutcome::Applied {
                tick: Tick(8),
                keyframe: true,
                ack_input_seq: 0,
            }
        );
        assert_eq!(
            client.latest_snapshot().unwrap().digest(cfg).unwrap(),
            s.digest(cfg).unwrap()
        );
    }

    #[test]
    fn interpolation_buffer_smooth_lerp_and_slerp() {
        let mut buf = InterpolationBuffer::new(16, 2.0);

        let mut s10 = WorldSnapshot::new(Tick(10));
        s10.insert(
            EntityState::new(
                SceneId(1),
                Transform {
                    translation: Vec3::new(0.0, 0.0, 0.0),
                    rotation: Quat::IDENTITY,
                    scale: Vec3::ONE,
                },
                Replicated::server(),
            )
            .with_velocity(Vec3::new(10.0, 0.0, 0.0)),
        );

        let mut s12 = WorldSnapshot::new(Tick(12));
        s12.insert(
            EntityState::new(
                SceneId(1),
                Transform {
                    translation: Vec3::new(10.0, 4.0, -2.0),
                    rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
                    scale: Vec3::splat(2.0),
                },
                Replicated::server(),
            )
            .with_velocity(Vec3::new(20.0, 0.0, 0.0)),
        );

        buf.push(s10);
        buf.push(s12);

        // render_tick = 13.0 with delay 2.0 -> sampled_tick = 11.0 (midpoint alpha = 0.5).
        let sampled = buf.sample(13.0).unwrap();
        assert_eq!(sampled.from_tick, Tick(10));
        assert_eq!(sampled.to_tick, Tick(12));
        assert!((sampled.alpha - 0.5).abs() < 1e-5);
        let e1 = sampled.entities[&SceneId(1)];
        assert!((e1.transform.translation - Vec3::new(5.0, 2.0, -1.0)).length() < 1e-4);
        assert!((e1.transform.scale - Vec3::splat(1.5)).length() < 1e-4);
        let expected_rot = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
        assert!(e1.transform.rotation.angle_between(expected_rot) < 1e-4);
        assert!((e1.velocity.unwrap() - Vec3::new(15.0, 0.0, 0.0)).length() < 1e-4);
    }

    #[test]
    fn client_prediction_and_deterministic_rollback_reconciliation() {
        let mut history: PredictionHistory<MovementInput, KinematicState> =
            PredictionHistory::new(64);
        let mut local_state = KinematicState::default();
        let dt = 1.0 / 60.0;

        // Predict 10 ticks of forward +X movement.
        for seq in 1u64..=10 {
            let input = MovementInput {
                move_dir: Vec3::X,
                yaw_delta: 0.01,
                speed: 6.0,
                dt,
            };
            local_state = step_kinematic(&local_state, &input);
            history.record(seq, input, local_state);
        }
        assert_eq!(history.len(), 10);

        // Case A: Server confirms seq 4 with matching state -> no rollback.
        let expected_at_4 = KinematicState {
            position: Vec3::new(4.0 * 6.0 * dt, 0.0, 0.0),
            velocity: Vec3::new(6.0, 0.0, 0.0),
            yaw: 0.04,
        };
        let res_ok = history.reconcile(
            4,
            expected_at_4,
            |pred, auth| pred.approx_eq(auth, 1e-3, 1e-3),
            step_kinematic,
        );
        assert!(!res_ok.rolled_back);
        assert_eq!(res_ok.replayed_inputs, 0);
        assert_eq!(history.len(), 6);
        assert!(res_ok.state.approx_eq(&local_state, 1e-4, 1e-4));

        // Case B: Server reports a collision/knockback at seq 6 (position pushed to x=0.2, z=1.5).
        let server_corrected_6 = KinematicState {
            position: Vec3::new(0.2, 0.0, 1.5),
            velocity: Vec3::new(6.0, 0.0, 0.0),
            yaw: 0.06,
        };
        let res_rb = history.reconcile(
            6,
            server_corrected_6,
            |pred, auth| pred.approx_eq(auth, 1e-3, 1e-3),
            step_kinematic,
        );
        assert!(res_rb.rolled_back);
        assert_eq!(res_rb.replayed_inputs, 4); // seq 7, 8, 9, 10 replayed
        assert_eq!(history.len(), 4);

        // Manually replay 4 identical steps from server_corrected_6 to confirm exact determinism.
        let mut manual = server_corrected_6;
        for _ in 7..=10 {
            manual = step_kinematic(
                &manual,
                &MovementInput {
                    move_dir: Vec3::X,
                    yaw_delta: 0.01,
                    speed: 6.0,
                    dt,
                },
            );
        }
        assert!(res_rb.state.approx_eq(&manual, 1e-5, 1e-5));
    }

    #[test]
    fn replicated_component_ron_roundtrip() {
        let mut reg = SceneRegistry::default();
        register(&mut reg).unwrap();

        let mut world = World::new();
        let rep = Replicated::predicted(ClientId(42))
            .with_channel(ReplicationChannel::ReliableOrdered)
            .with_priority(210)
            .with_relevance_radius(64.0);
        world.spawn((SceneId(1), Name("Player".into()), Transform::IDENTITY, rep));

        let ron_a = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        assert!(ron_a.contains("ferrix.net"));
        let loaded = reg.from_ron(&ron_a).unwrap();
        let ron_b = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(ron_a, ron_b);
        let (_, loaded_rep) = loaded.query::<Replicated>().next().unwrap();
        assert_eq!(*loaded_rep, rep);
    }

    fn drain_client_reconciliation(
        pair: &mut LoopbackPair,
        client: &mut ReplicationClient,
        player_id: SceneId,
        history: &mut PredictionHistory<MovementInput, KinematicState>,
        client_player: &mut KinematicState,
        rollbacks: &mut u32,
    ) {
        while let Some(raw) = pair.server_to_client.recv() {
            if let NetPacket::ServerSnapshot { delta_bytes } = decode_packet(&raw).unwrap() {
                let rx_delta = decode_delta(&delta_bytes).unwrap();
                if let ApplyOutcome::Applied { ack_input_seq, .. } =
                    client.apply_delta(&rx_delta).unwrap()
                {
                    if ack_input_seq > 0 {
                        let auth_ent = &client.latest_snapshot().unwrap().entities[&player_id];
                        let auth_state = KinematicState {
                            position: auth_ent.transform.translation,
                            velocity: auth_ent.velocity.unwrap_or(Vec3::ZERO),
                            yaw: 0.0,
                        };
                        let rec = history.reconcile(
                            ack_input_seq,
                            auth_state,
                            |pred, auth| pred.approx_eq(auth, 0.01, 0.01),
                            step_kinematic,
                        );
                        if rec.rolled_back {
                            *rollbacks += 1;
                        }
                        *client_player = rec.state;
                    }
                }
            }
        }
    }

    fn process_server_inputs_with_wall(
        pair: &mut LoopbackPair,
        server: &mut ReplicationServer,
        server_player: &mut KinematicState,
        dt: f32,
        wall_x: f32,
    ) {
        while let Some(raw) = pair.client_to_server.recv() {
            if let NetPacket::ClientReport {
                client_id,
                ack_tick,
                input_seq,
                input_payload,
                ..
            } = decode_packet(&raw).unwrap()
            {
                if let Some(ack) = ack_tick {
                    server.ack_snapshot(client_id, ack).unwrap();
                }
                if input_payload.len() == 8 {
                    let mx = f32::from_le_bytes(input_payload[0..4].try_into().unwrap());
                    let speed = f32::from_le_bytes(input_payload[4..8].try_into().unwrap());
                    let srv_in = MovementInput {
                        move_dir: Vec3::new(mx, 0.0, 0.0),
                        yaw_delta: 0.0,
                        speed,
                        dt,
                    };
                    *server_player = step_kinematic(server_player, &srv_in);
                    if server_player.position.x > wall_x {
                        server_player.position.x = wall_x;
                        server_player.velocity.x = 0.0;
                    }
                    server.record_client_input(client_id, input_seq).unwrap();
                }
            }
        }
    }

    #[test]
    fn end_to_end_loopback_prediction_and_server_reconciliation() {
        let cfg = QuantizationConfig::default();
        let client_id = ClientId(1);
        let player_id = SceneId(10);
        let dt = 1.0 / 60.0;
        let wall_x = 1.2f32;

        let mut server = ReplicationServer::new(cfg, 32);
        server
            .register_client(ClientInterest::new(client_id, Vec3::ZERO, 50.0))
            .unwrap();
        let mut client = ReplicationClient::new(cfg, 32);
        let mut grid = InterestGrid::default();
        let mut pair = LoopbackPair::symmetric(NetworkConditions {
            latency_ms: 32,
            jitter_ms: 4,
            seed: 77,
            ..NetworkConditions::ideal()
        });

        let mut server_player = KinematicState::default();
        let mut client_player = KinematicState::default();
        let mut history: PredictionHistory<MovementInput, KinematicState> =
            PredictionHistory::new(64);
        let mut rollbacks = 0u32;
        let mut wire_delta = Vec::new();
        let mut wire_pkt = Vec::new();

        for tick in 1u64..=40 {
            let input = MovementInput {
                move_dir: if tick <= 25 { Vec3::X } else { Vec3::ZERO },
                yaw_delta: 0.0,
                speed: 6.0,
                dt,
            };
            client_player = step_kinematic(&client_player, &input);
            history.record(tick, input, client_player);

            let mut payload = Vec::with_capacity(8);
            payload.extend_from_slice(&input.move_dir.x.to_le_bytes());
            payload.extend_from_slice(&input.speed.to_le_bytes());
            encode_packet(
                &NetPacket::ClientReport {
                    client_id,
                    ack_tick: client.latest_tick(),
                    input_seq: tick,
                    focus: client_player.position,
                    input_payload: payload,
                },
                &mut wire_pkt,
            )
            .unwrap();
            pair.client_to_server.send(wire_pkt.clone());
            pair.advance(16);

            process_server_inputs_with_wall(&mut pair, &mut server, &mut server_player, dt, wall_x);

            let mut snap = WorldSnapshot::new(Tick(tick));
            snap.insert(
                EntityState::new(
                    player_id,
                    server_player.to_transform(),
                    Replicated::predicted(client_id),
                )
                .with_velocity(server_player.velocity),
            );
            grid.rebuild_from_snapshot(&snap);
            let delta = server
                .build_delta_for_client(client_id, &snap, &grid)
                .unwrap();
            encode_delta(&delta, &mut wire_delta).unwrap();
            encode_packet(
                &NetPacket::ServerSnapshot {
                    delta_bytes: wire_delta.clone(),
                },
                &mut wire_pkt,
            )
            .unwrap();
            pair.server_to_client.send(wire_pkt.clone());
            drain_client_reconciliation(
                &mut pair,
                &mut client,
                player_id,
                &mut history,
                &mut client_player,
                &mut rollbacks,
            );
        }

        pair.advance(200);
        drain_client_reconciliation(
            &mut pair,
            &mut client,
            player_id,
            &mut history,
            &mut client_player,
            &mut rollbacks,
        );

        assert!(
            rollbacks > 0,
            "client predicting past authoritative wall must trigger rollback"
        );
        assert!(
            (client_player.position.x - wall_x).abs() < 0.01,
            "reconciled client position {} should converge to wall {}",
            client_player.position.x,
            wall_x
        );
    }
}
