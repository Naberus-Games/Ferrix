use super::{Component, Entity};
use std::{
    any::{Any, TypeId},
    collections::HashMap,
};

pub(super) type Columns = HashMap<TypeId, Box<dyn Column>>;

// Type erasure happens once per column, never once per component in a query.
pub(super) trait Column: Any + Send + Sync {
    fn empty(&self) -> Box<dyn Column>;
    fn discard(&mut self, row: usize);
    fn move_to(&mut self, row: usize, dest: &mut dyn Column);
}

pub(super) fn column<T: Component>() -> Box<dyn Column> {
    Box::new(Vec::<T>::new())
}
pub(super) fn values<T: Component>(col: &dyn Column) -> &[T] {
    (col as &dyn Any).downcast_ref::<Vec<T>>().unwrap()
}
pub(super) fn values_mut<T: Component>(col: &mut dyn Column) -> &mut Vec<T> {
    (col as &mut dyn Any).downcast_mut::<Vec<T>>().unwrap()
}

impl<T: Component> Column for Vec<T> {
    fn empty(&self) -> Box<dyn Column> {
        column::<T>()
    }
    fn discard(&mut self, row: usize) {
        self.swap_remove(row);
    }
    fn move_to(&mut self, row: usize, dest: &mut dyn Column) {
        values_mut::<T>(dest).push(self.swap_remove(row));
    }
}

#[derive(Default)]
pub(super) struct Table {
    pub entities: Vec<Entity>,
    pub columns: Columns,
    // Toggling a component always leads to the same neighboring archetype.
    edges: HashMap<TypeId, usize>,
}

impl Table {
    pub fn read<T: Component>(&self) -> Option<&[T]> {
        Some(values(self.columns.get(&TypeId::of::<T>())?.as_ref()))
    }
    pub fn write<T: Component>(&mut self) -> Option<&mut Vec<T>> {
        Some(values_mut(
            self.columns.get_mut(&TypeId::of::<T>())?.as_mut(),
        ))
    }
    pub fn find_or_create(tables: &mut Vec<Self>, columns: Columns) -> usize {
        if let Some(index) = tables.iter().position(|t| {
            t.columns.len() == columns.len() && columns.keys().all(|id| t.columns.contains_key(id))
        }) {
            return index;
        }
        tables.push(Self {
            columns,
            ..Self::default()
        });
        tables.len() - 1
    }
    pub fn transition<T: Component>(tables: &mut Vec<Self>, from: usize, adding: bool) -> usize {
        let id = TypeId::of::<T>();
        if let Some(&index) = tables[from].edges.get(&id) {
            return index;
        }
        let mut columns: Columns = tables[from]
            .columns
            .iter()
            .filter(|(key, _)| **key != id)
            .map(|(&key, col)| (key, col.empty()))
            .collect();
        if adding {
            columns.insert(id, column::<T>());
        }
        let to = Self::find_or_create(tables, columns);
        tables[from].edges.insert(id, to);
        tables[to].edges.insert(id, from);
        to
    }
}
