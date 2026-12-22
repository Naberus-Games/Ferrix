//! Versioned RON scenes and reusable prefab templates.
use crate::{Component, Entity, World, math::Transform};
use ron::value::RawValue;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
};

const VERSION: u32 = 1;

/// Stable within a scene. Entities without an ID are transient.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SceneId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Name(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocumentKind {
    Scene,
    Prefab,
}

#[derive(Debug, thiserror::Error)]
pub enum SceneError {
    #[error("entity has no persistent scene ID")]
    MissingId,
    #[error("scene I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid RON: {0}")]
    Parse(#[from] ron::error::SpannedError),
    #[error("cannot encode RON: {0}")]
    Encode(#[from] ron::Error),
    #[error("unsupported scene format version {0}")]
    Version(u32),
    #[error("expected a {0:?} document")]
    Kind(DocumentKind),
    #[error("duplicate scene ID {0:?}")]
    Duplicate(SceneId),
    #[error("invalid transform on {0:?}: expected finite values and a unit quaternion")]
    Transform(SceneId),
    #[error("empty, reserved or duplicate component registration: {0}")]
    Registration(String),
    #[error("unknown or repeated component {1} on {0:?}")]
    Component(SceneId, String),
    #[error("scene ID space exhausted")]
    Exhausted,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    kind: DocumentKind,
    entities: Vec<Record>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: SceneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transform: Option<Transform>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    components: Vec<Extra>,
}

impl Record {
    fn validate(&self) -> Result<(), SceneError> {
        if let Some(t) = self.transform {
            if !t.translation.is_finite()
                || !t.scale.is_finite()
                || !t.rotation.is_finite()
                || !t.rotation.is_normalized()
            {
                return Err(SceneError::Transform(self.id));
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extra {
    key: String,
    value: Box<RawValue>,
}

type Insert = Box<dyn FnOnce(&mut World, Entity)>;
type Encoder = fn(&World, Entity) -> Result<Option<Box<RawValue>>, ron::Error>;
struct Codec {
    ty: TypeId,
    remove: fn(&mut World, Entity) -> bool,
    encode: Encoder,
    decode: fn(&RawValue) -> Result<Insert, ron::error::SpannedError>,
}

/// Names and transforms are built in. Other components require explicit opt-in.
#[derive(Default)]
pub struct SceneRegistry {
    codecs: BTreeMap<String, Codec>,
}

fn persistent(world: &World) -> Result<BTreeMap<SceneId, Entity>, SceneError> {
    let mut ids = BTreeMap::new();
    for (entity, &id) in world.query::<SceneId>() {
        if ids.insert(id, entity).is_some() {
            return Err(SceneError::Duplicate(id));
        }
    }
    Ok(ids)
}

impl SceneRegistry {
    /// Use a stable key and deterministic serializers (ordered maps and sets).
    ///
    /// # Errors
    /// Rejects empty keys, built-ins, and duplicate keys or types.
    pub fn register<T: Component + Serialize + DeserializeOwned>(
        &mut self,
        key: &str,
    ) -> Result<(), SceneError> {
        let ty = TypeId::of::<T>();
        if key.trim().is_empty()
            || matches!(key, "id" | "name" | "transform")
            || [
                TypeId::of::<SceneId>(),
                TypeId::of::<Name>(),
                TypeId::of::<Transform>(),
            ]
            .contains(&ty)
            || self.codecs.contains_key(key)
            || self.codecs.values().any(|c| c.ty == ty)
        {
            return Err(SceneError::Registration(key.into()));
        }
        self.codecs.insert(
            key.into(),
            Codec {
                ty,
                remove: |world, entity| world.remove::<T>(entity).is_some(),
                encode: |world, entity| world.get::<T>(entity).map(RawValue::from_rust).transpose(),
                decode: |raw| {
                    let value = raw.into_rust::<T>()?;
                    Ok(Box::new(move |world, entity| {
                        world.insert(entity, value);
                    }))
                },
            },
        );
        Ok(())
    }

    /// Inspect registered extras using their persistent key and RON representation.
    /// # Errors
    /// Returns any component encoding error.
    pub fn extras(
        &self,
        world: &World,
        entity: Entity,
    ) -> Result<BTreeMap<String, String>, SceneError> {
        let mut values = BTreeMap::new();
        for (key, codec) in &self.codecs {
            if let Some(raw) = (codec.encode)(world, entity)? {
                values.insert(key.clone(), raw.get_ron().to_owned());
            }
        }
        Ok(values)
    }

    /// Set a registered component from RON, or remove it with None.
    /// # Errors
    /// Rejects unknown keys, malformed values and missing components on removal.
    pub fn edit_extra(
        &self,
        world: &mut World,
        entity: Entity,
        key: &str,
        value: Option<&str>,
    ) -> Result<(), SceneError> {
        let id = world
            .get::<SceneId>(entity)
            .copied()
            .ok_or(SceneError::MissingId)?;
        let invalid = || SceneError::Component(id, key.to_owned());
        let codec = self.codecs.get(key).ok_or_else(invalid)?;
        if let Some(text) = value {
            (codec.decode)(RawValue::from_ron(text)?)?(world, entity);
        } else if !(codec.remove)(world, entity) {
            return Err(invalid());
        }
        Ok(())
    }

    /// Encode all persistent entities in ascending ID order.
    ///
    /// # Errors
    /// Rejects duplicate IDs, invalid transforms and serialization failures.
    pub fn to_ron(&self, world: &World, kind: DocumentKind) -> Result<String, SceneError> {
        let mut entities = Vec::new();
        for (id, entity) in persistent(world)? {
            let mut record = Record {
                id,
                name: world.get::<Name>(entity).cloned(),
                transform: world.get::<Transform>(entity).copied(),
                components: Vec::new(),
            };
            record.validate()?;
            for (key, codec) in &self.codecs {
                if let Some(value) = (codec.encode)(world, entity)? {
                    record.components.push(Extra {
                        key: key.clone(),
                        value,
                    });
                }
            }
            entities.push(record);
        }
        let config = ron::ser::PrettyConfig::new()
            .new_line("\n")
            .compact_arrays(false);
        let mut output = ron::ser::to_string_pretty(
            &Document {
                version: VERSION,
                kind,
                entities,
            },
            config,
        )?;
        output.push('\n');
        Ok(output)
    }

    /// Replace a file only after successful serialization and writing.
    ///
    /// # Errors
    /// Returns encoding or filesystem errors.
    pub fn save(
        &self,
        world: &World,
        kind: DocumentKind,
        path: impl AsRef<Path>,
    ) -> Result<(), SceneError> {
        let output = self.to_ron(world, kind)?;
        let path = path.as_ref();
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(output.as_bytes())?;
        temp.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Load a scene into a fresh world, preserving stable IDs.
    ///
    /// # Errors
    /// Returns filesystem, schema or component errors.
    pub fn load(&self, path: impl AsRef<Path>) -> Result<World, SceneError> {
        self.from_ron(&fs::read_to_string(path)?)
    }

    /// Decode a scene without touching any existing world.
    ///
    /// # Errors
    /// Rejects malformed, unsupported or invalid scene data.
    pub fn from_ron(&self, text: &str) -> Result<World, SceneError> {
        let mut world = World::new();
        self.apply(&mut world, text, DocumentKind::Scene)?;
        Ok(world)
    }

    /// Instantiate a prefab and return its local IDs mapped to new runtime handles.
    ///
    /// # Errors
    /// Rejects invalid templates, duplicate destination IDs or ID exhaustion
    /// before spawning any entities.
    pub fn instantiate(
        &self,
        world: &mut World,
        text: &str,
    ) -> Result<BTreeMap<SceneId, Entity>, SceneError> {
        self.apply(world, text, DocumentKind::Prefab)
    }

    fn apply(
        &self,
        world: &mut World,
        text: &str,
        kind: DocumentKind,
    ) -> Result<BTreeMap<SceneId, Entity>, SceneError> {
        let mut doc: Document = ron::from_str(text)?;
        if doc.version != VERSION {
            return Err(SceneError::Version(doc.version));
        }
        if doc.kind != kind {
            return Err(SceneError::Kind(kind));
        }
        doc.entities.sort_unstable_by_key(|record| record.id);
        let mut last = persistent(world)?
            .last_key_value()
            .map_or(0, |(id, _)| id.0);
        let mut previous = None;
        let mut staged = Vec::new();
        for record in doc.entities {
            if previous == Some(record.id) {
                return Err(SceneError::Duplicate(record.id));
            }
            previous = Some(record.id);
            record.validate()?;
            let id = match kind {
                DocumentKind::Scene => record.id,
                DocumentKind::Prefab => {
                    last = last.checked_add(1).ok_or(SceneError::Exhausted)?;
                    SceneId(last)
                }
            };
            let mut inserts = Vec::new();
            let mut keys = BTreeSet::new();
            for extra in &record.components {
                let Some(codec) = self
                    .codecs
                    .get(&extra.key)
                    .filter(|_| keys.insert(&extra.key))
                else {
                    return Err(SceneError::Component(record.id, extra.key.clone()));
                };
                inserts.push((codec.decode)(&extra.value)?);
            }
            staged.push((record.id, id, record.name, record.transform, inserts));
        }
        let mut handles = BTreeMap::new();
        for (local, id, name, transform, inserts) in staged {
            let entity = world.spawn((id,));
            if let Some(value) = name {
                world.insert(entity, value);
            }
            if let Some(value) = transform {
                world.insert(entity, value);
            }
            for insert in inserts {
                insert(world, entity);
            }
            handles.insert(local, entity);
        }
        Ok(handles)
    }
}
