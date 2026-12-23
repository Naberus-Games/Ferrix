//! Scene authoring codec registration and validation for `"ferrix.net"` ([`Replicated`]).

use ferrix_core::prelude::{SceneId, SceneRegistry, World};
pub use ferrix_net::{
    ClientId, DEFAULT_PRIORITY, NetAuthority, REPLICATED_KEY, Replicated, ReplicationChannel,
};

/// Register the `"ferrix.net"` ([`Replicated`]) component codec on `registry`.
///
/// # Errors
/// Returns an error if `"ferrix.net"` is already registered or conflicts with an existing codec.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    ferrix_net::register(registry)
}

/// Validate every [`Replicated`] component present in `world`.
///
/// # Errors
/// Returns a descriptive error string if any replicated entity has invalid settings (such as a
/// non-finite or non-positive `relevance_radius`) or lacks a persistent [`SceneId`].
pub fn validate_world(world: &World) -> Result<(), String> {
    for (entity, rep) in world.query::<Replicated>() {
        let Some(&id) = world.get::<SceneId>(entity) else {
            return Err("replicated entity is missing a persistent SceneId".to_owned());
        };
        rep.validate()
            .map_err(|err| format!("invalid ferrix.net component on {id:?}: {err}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry;
    use ferrix_core::prelude::{DocumentKind, Name, SceneId, Transform, World};

    #[test]
    fn ferrix_net_component_roundtrips_deterministically_in_scene_ron() {
        let reg = registry().unwrap();
        let mut world = World::new();

        let server_prop = Replicated::server()
            .with_channel(ReplicationChannel::ReliableOrdered)
            .with_priority(180)
            .with_always_relevant(true);
        let client_drone = Replicated::client(ClientId(11))
            .with_channel(ReplicationChannel::ReliableUnordered)
            .with_priority(96)
            .with_relevance_radius(48.0);
        let predicted_player = Replicated::predicted(ClientId(7))
            .with_channel(ReplicationChannel::UnreliableState)
            .with_priority(240);

        world.spawn((
            SceneId(100),
            Name("MatchState".into()),
            Transform::IDENTITY,
            server_prop,
        ));
        world.spawn((
            SceneId(101),
            Name("ReconDrone".into()),
            Transform::from_xyz(12.0, 3.5, -6.0),
            client_drone,
        ));
        world.spawn((
            SceneId(102),
            Name("PlayerOne".into()),
            Transform::from_xyz(0.0, 1.0, 0.0),
            predicted_player,
        ));

        validate_world(&world).unwrap();

        let ron_first = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        assert!(ron_first.contains(REPLICATED_KEY));
        assert!(ron_first.contains("Predicted"));
        assert!(ron_first.contains("ReliableOrdered"));

        let loaded = reg.from_ron(&ron_first).unwrap();
        validate_world(&loaded).unwrap();

        let ron_second = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(
            ron_first, ron_second,
            "RON round-trip must be byte-identical"
        );

        let by_id: std::collections::BTreeMap<SceneId, Replicated> = loaded
            .query::<Replicated>()
            .map(|(entity, &rep)| (*loaded.get::<SceneId>(entity).unwrap(), rep))
            .collect();
        assert_eq!(by_id[&SceneId(100)], server_prop);
        assert_eq!(by_id[&SceneId(101)], client_drone);
        assert_eq!(by_id[&SceneId(102)], predicted_player);
    }

    #[test]
    fn ferrix_net_validation_rejects_bad_radius_and_missing_scene_id() {
        let mut world = World::new();
        world.spawn((
            SceneId(1),
            Transform::IDENTITY,
            Replicated::server().with_relevance_radius(-5.0),
        ));
        assert!(validate_world(&world).is_err());

        let mut transient_world = World::new();
        transient_world.spawn((Transform::IDENTITY, Replicated::server()));
        assert!(validate_world(&transient_world).is_err());
    }
}
