//! Ferrix's headless, genre-independent runtime.
pub mod frame;
pub mod hierarchy;
pub mod math;
pub mod scene;
mod storage;
pub mod time;
use std::any::TypeId;
use std::collections::HashMap;
use storage::{Columns, Table, column, values, values_mut};

pub mod prelude {
    pub use crate::frame::{FrameArena, with_frame};
    pub use crate::hierarchy::{Parent, hierarchy_tree, propagate_transforms};
    pub use crate::math::{Mat4, Quat, Transform, Vec2, Vec3, Vec4};
    pub use crate::scene::{DocumentKind, Name, SceneError, SceneId, SceneRegistry};
    pub use crate::time::{FixedClock, FrameTime};
    pub use crate::{Bundle, Component, Entity, World};
}

/// A world-local handle. A recycled slot receives a new generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Entity {
    index: u32,
    generation: u32,
}

/// Any owned, thread-safe type can be a component.
pub trait Component: Send + Sync + 'static {}
impl<T: Send + Sync + 'static> Component for T {}

#[derive(Clone, Copy)]
struct Location {
    table: usize,
    row: usize,
}

#[derive(Default)]
struct Slot {
    generation: u32,
    location: Option<Location>,
}

/// Entities grouped by their exact component sets.
#[derive(Default)]
pub struct World {
    slots: Vec<Slot>,
    free: Vec<u32>,
    tables: Vec<Table>,
    bundles: HashMap<TypeId, usize>,
    len: usize,
}

impl World {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn location(&self, entity: Entity) -> Option<Location> {
        let slot = self.slots.get(entity.index as usize)?;
        if slot.generation != entity.generation {
            return None;
        }
        slot.location
    }

    #[must_use]
    pub fn contains(&self, entity: Entity) -> bool {
        self.location(entity).is_some()
    }

    /// Spawn a tuple of zero to eight distinct component types.
    ///
    /// # Panics
    /// Panics on duplicate types or exhaustion of the 32-bit slot space.
    pub fn spawn<B: Bundle>(&mut self, bundle: B) -> Entity {
        bundle.spawn_in(self)
    }

    fn table_for<B: 'static>(&mut self, make: impl FnOnce() -> Columns) -> usize {
        *self.bundles.entry(TypeId::of::<B>()).or_insert_with(|| {
            let columns = make();
            Table::find_or_create(&mut self.tables, columns)
        })
    }

    fn allocate(&mut self, table: usize) -> Entity {
        let index = self.free.pop().unwrap_or_else(|| {
            let index = u32::try_from(self.slots.len()).expect("entity slots exhausted");
            self.slots.push(Slot::default());
            index
        });
        let slot = &mut self.slots[index as usize];
        let entity = Entity {
            index,
            generation: slot.generation,
        };
        let entities = &mut self.tables[table].entities;
        slot.location = Some(Location {
            table,
            row: entities.len(),
        });
        entities.push(entity);
        self.len += 1;
        entity
    }

    // Every column uses the same swap removal as the entity list.
    fn unlink(&mut self, loc: Location) {
        let entities = &mut self.tables[loc.table].entities;
        entities.swap_remove(loc.row);
        if let Some(moved) = entities.get(loc.row) {
            self.slots[moved.index as usize].location = Some(loc);
        }
    }

    /// Returns false if the handle is stale.
    pub fn despawn(&mut self, entity: Entity) -> bool {
        let Some(loc) = self.location(entity) else {
            return false;
        };
        self.unlink(loc);
        let slot = &mut self.slots[entity.index as usize];
        slot.location = None;
        // Retire exhausted slots permanently so old handles never become valid again.
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free.push(entity.index);
        }
        self.len -= 1;
        for column in self.tables[loc.table].columns.values_mut() {
            column.discard(loc.row);
        }
        true
    }

    #[must_use]
    pub fn get<T: Component>(&self, entity: Entity) -> Option<&T> {
        let loc = self.location(entity)?;
        self.tables[loc.table].read::<T>()?.get(loc.row)
    }

    pub fn get_mut<T: Component>(&mut self, entity: Entity) -> Option<&mut T> {
        let loc = self.location(entity)?;
        self.tables[loc.table].write::<T>()?.get_mut(loc.row)
    }

    /// Add or replace a component. Returns false for stale handles.
    ///
    /// # Panics
    /// Panics if an internal archetype transition omits the new column.
    pub fn insert<T: Component>(&mut self, entity: Entity, value: T) -> bool {
        let Some(loc) = self.location(entity) else {
            return false;
        };
        if let Some(column) = self.tables[loc.table].write::<T>() {
            column[loc.row] = value;
        } else {
            let dest = self.migrate::<T>(entity, loc, true);
            self.tables[dest]
                .write::<T>()
                .expect("destination archetype must contain inserted component")
                .push(value);
        }
        true
    }

    /// Extract a component, preserving the entity and its other components.
    pub fn remove<T: Component>(&mut self, entity: Entity) -> Option<T> {
        let loc = self.location(entity)?;
        let value = self.tables[loc.table].write::<T>()?.swap_remove(loc.row);
        self.migrate::<T>(entity, loc, false);
        Some(value)
    }

    fn migrate<T: Component>(&mut self, entity: Entity, loc: Location, adding: bool) -> usize {
        let dest = Table::transition::<T>(&mut self.tables, loc.table, adding);
        self.unlink(loc);
        let [from, to] = self.tables.get_disjoint_mut([loc.table, dest]).unwrap();
        for (id, src) in &mut from.columns {
            if let Some(dst) = to.columns.get_mut(id) {
                src.move_to(loc.row, dst.as_mut());
            }
        }
        self.slots[entity.index as usize].location = Some(Location {
            table: dest,
            row: to.entities.len(),
        });
        to.entities.push(entity);
        dest
    }

    pub fn query<T: Component>(&self) -> impl Iterator<Item = (Entity, &T)> {
        self.tables
            .iter()
            .filter_map(|t| Some(t.entities.iter().copied().zip(t.read::<T>()?)))
            .flatten()
    }

    pub fn query_mut<T: Component>(&mut self) -> impl Iterator<Item = (Entity, &mut T)> {
        self.tables
            .iter_mut()
            .filter_map(|t| {
                let col = t.columns.get_mut(&TypeId::of::<T>())?;
                Some(
                    t.entities
                        .iter()
                        .copied()
                        .zip(values_mut::<T>(col.as_mut())),
                )
            })
            .flatten()
    }

    /// Read A and update B in matching archetypes.
    ///
    /// # Panics
    /// Panics if A and B are the same type.
    pub fn query_pair_mut<A: Component, B: Component>(
        &mut self,
    ) -> impl Iterator<Item = (Entity, &A, &mut B)> {
        let ids = [TypeId::of::<A>(), TypeId::of::<B>()];
        assert_ne!(ids[0], ids[1], "query requires distinct component types");
        self.tables
            .iter_mut()
            .filter_map(move |t| {
                let [a, b] = t.columns.get_disjoint_mut(ids.each_ref());
                let pairs = values::<A>(&**a?).iter().zip(values_mut::<B>(b?.as_mut()));
                Some(
                    t.entities
                        .iter()
                        .copied()
                        .zip(pairs)
                        .map(|(e, (a, b))| (e, a, b)),
                )
            })
            .flatten()
    }
}

/// Component tuple accepted by [`World::spawn`].
pub trait Bundle: private::Sealed + 'static {
    #[doc(hidden)]
    fn spawn_in(self, world: &mut World) -> Entity;
}
mod private {
    pub trait Sealed {}
}

impl private::Sealed for () {}
impl Bundle for () {
    fn spawn_in(self, world: &mut World) -> Entity {
        let table = world.table_for::<Self>(Columns::new);
        world.allocate(table)
    }
}

macro_rules! bundle {
    ($($ty:ident $index:tt),+) => {
        impl<$($ty:Component),+> private::Sealed for ($($ty,)+) {}
        impl<$($ty:Component),+> Bundle for ($($ty,)+) {
            fn spawn_in(self, world: &mut World) -> Entity {
                let table = world.table_for::<Self>(|| {
                    let mut cols = Columns::new();
                    $(assert!(cols.insert(TypeId::of::<$ty>(), column::<$ty>()).is_none(), "duplicate component type");)+
                    cols
                });
                let entity = world.allocate(table);
                let target = &mut world.tables[table];
                $(target.write::<$ty>().unwrap().push(self.$index);)+
                entity
            }
        }
    };
}
bundle!(A 0);
bundle!(A 0,B 1);
bundle!(A 0,B 1,C 2);
bundle!(A 0,B 1,C 2,D 3);
bundle!(A 0,B 1,C 2,D 3,E 4);
bundle!(A 0,B 1,C 2,D 3,E 4,F 5);
bundle!(A 0,B 1,C 2,D 3,E 4,F 5,G 6);
bundle!(A 0,B 1,C 2,D 3,E 4,F 5,G 6,H 7);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_slots_are_retired() {
        let mut world = World::new();
        let first = world.spawn(());
        world.slots[0].generation = u32::MAX;
        let last = Entity {
            generation: u32::MAX,
            ..first
        };
        world.tables[0].entities[0] = last;
        assert!(world.despawn(last));
        assert_ne!(first.index, world.spawn(()).index);
        assert!(!world.contains(first));
    }

    #[test]
    fn tuple_order_and_transitions_share_storage() {
        let mut world = World::new();
        world.spawn((1, true));
        world.spawn((false, 2));
        let other = world.spawn((3,));
        world.insert(other, true);
        assert_eq!(world.tables.len(), 2);
        assert_eq!(world.tables[0].entities.len(), 3);
    }
}
