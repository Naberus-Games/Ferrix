use DocumentKind::{Prefab, Scene};
use ferrix_core::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Health(u32);

#[test]
fn canonical_bytes_ignore_storage_and_registration_order() -> Result<(), SceneError> {
    let mut first = SceneRegistry::default();
    first.register::<Health>("health")?;
    first.register::<bool>("active")?;
    let mut second = SceneRegistry::default();
    second.register::<bool>("active")?;
    second.register::<Health>("health")?;
    let mut a = World::new();
    let junk = a.spawn((SceneId(0),));
    a.spawn((SceneId(42), Health(20), true, Name("灯\nLamp".into())));
    a.spawn((SceneId(2), Transform::from_xyz(0.125, -0.0, 1e-10)));
    a.despawn(junk);
    let mut b = World::new();
    b.spawn((Transform::from_xyz(0.125, -0.0, 1e-10), SceneId(2)));
    let lamp = b.spawn((true, SceneId(42), Name("灯\nLamp".into())));
    b.insert(lamp, Health(20));
    b.insert(lamp, 123_i32);
    b.spawn((Name("transient".into()),));
    let bytes = first.to_ron(&a, Scene)?;
    assert_eq!(bytes, second.to_ron(&b, Scene)?);
    assert!(bytes.find("id: 2,").unwrap() < bytes.find("id: 42,").unwrap());
    assert!(bytes.find("active").unwrap() < bytes.find("health").unwrap());
    assert!(!bytes.contains('\r'));
    let restored = first.from_ron(&bytes)?;
    assert_eq!(restored.len(), 2);
    assert_eq!(restored.query::<Health>().next().unwrap().1, &Health(20));
    assert_eq!(first.to_ron(&restored, Scene)?, bytes);
    Ok(())
}

#[test]
fn disk_roundtrip_and_failed_save_preserve_golden_file() -> Result<(), SceneError> {
    let registry = SceneRegistry::default();
    let golden = include_str!("../../../examples/sandbox/assets/start.ron");
    let mut world = registry.from_ron(golden)?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.ron");
    registry.save(&world, Scene, &path)?;
    assert_eq!(std::fs::read_to_string(&path)?, golden);
    let loaded = registry.load(&path)?;
    registry.save(&loaded, Scene, &path)?;
    world.spawn((SceneId(1),));
    assert!(matches!(
        registry.save(&world, Scene, &path),
        Err(SceneError::Duplicate(_))
    ));
    assert_eq!(std::fs::read_to_string(path)?, golden);
    Ok(())
}

#[test]
fn instances_get_distinct_ids_and_independent_components() -> Result<(), SceneError> {
    let registry = SceneRegistry::default();
    let mut template = World::new();
    template.spawn((SceneId(9), Name("child".into())));
    template.spawn((SceneId(1), Transform::IDENTITY));
    let prefab = registry.to_ron(&template, Prefab)?;
    let mut world = World::new();
    world.spawn((SceneId(10),));
    let a = registry.instantiate(&mut world, &prefab)?;
    let b = registry.instantiate(&mut world, &prefab)?;
    assert_eq!(world.get(a[&SceneId(1)]), Some(&SceneId(11)));
    assert_eq!(world.get(b[&SceneId(9)]), Some(&SceneId(14)));
    world.get_mut::<Name>(a[&SceneId(9)]).unwrap().0.clear();
    assert_eq!(world.get::<Name>(b[&SceneId(9)]).unwrap().0, "child");
    let snapshot = registry.to_ron(&world, Scene)?;
    assert_eq!(registry.from_ron(&snapshot)?.len(), 5);
    Ok(())
}

#[test]
fn malformed_prefabs_cannot_partially_spawn() -> Result<(), SceneError> {
    let mut registry = SceneRegistry::default();
    registry.register::<Health>("hp")?;
    let mut world = World::new();
    let original = world.spawn((SceneId(5),));
    for bad in [
        "(id:1)",
        "(id:2,components:[(key:\"hp\",value:false)])",
        "(id:2,components:[(key:\"unknown\",value:())])",
        "(id:2,components:[(key:\"hp\",value:(4)),(key:\"hp\",value:(5))])",
        "(id:2,typo:true)",
    ] {
        let text = format!("(version:1,kind:Prefab,entities:[(id:1),{bad}])");
        assert!(registry.instantiate(&mut world, &text).is_err());
        assert_eq!(world.len(), 1);
        assert!(world.contains(original));
    }
    world.spawn((SceneId(u64::MAX),));
    assert!(matches!(
        registry.instantiate(&mut world, "(version:1,kind:Prefab,entities:[(id:1)])"),
        Err(SceneError::Exhausted)
    ));
    assert_eq!(world.len(), 2);
    Ok(())
}

#[test]
fn rejects_invalid_schema_and_transforms() {
    let registry = SceneRegistry::default();
    assert!(matches!(
        registry.from_ron("(version:2,kind:Scene,entities:[])"),
        Err(SceneError::Version(2))
    ));
    assert!(matches!(
        registry.from_ron("(version:1,kind:Prefab,entities:[])"),
        Err(SceneError::Kind(Scene))
    ));
    let mut world = World::new();
    world.spawn((SceneId(1), Transform::from_xyz(f32::NAN, 0.0, 0.0)));
    assert!(matches!(
        registry.to_ron(&world, Scene),
        Err(SceneError::Transform(_))
    ));
    let bad = include_str!("../../../examples/sandbox/assets/start.ron")
        .replace("0.0, 1.0),", "0.0, 0.0),");
    assert!(matches!(
        registry.from_ron(&bad),
        Err(SceneError::Transform(_))
    ));
}

#[test]
fn registration_is_unambiguous() {
    let mut registry = SceneRegistry::default();
    assert!(registry.register::<SceneId>("alias").is_err());
    assert!(registry.register::<u8>("name").is_err());
    registry.register::<Health>("hp").unwrap();
    assert!(registry.register::<Health>("other").is_err());
    assert!(registry.register::<u8>("hp").is_err());
}
