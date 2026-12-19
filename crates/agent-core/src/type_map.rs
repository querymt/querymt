//! A small typed map: one value per type, no `Clone` bound.
//!
//! The extension contract of the agent runtime (design D2) uses it where the
//! kernel cannot name the type: the handlers of a stage, the per-session state
//! of an extension, the per-call state a transport hands to a method handler
//! and the state a feature's tools read.
//!
//! `http::Extensions` is not used because its `insert` requires `Clone`.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::fmt;

/// A map from a type to one value of that type.
///
/// Values must be `Send + Sync + 'static` so the map can be shared between
/// tasks. They need not be `Clone`.
#[derive(Default)]
pub struct TypeMap {
    values: HashMap<TypeId, Entry>,
}

struct Entry {
    name: &'static str,
    value: Box<dyn Any + Send + Sync>,
}

impl TypeMap {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `value`, returning the value of the same type that it replaced.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) -> Option<T> {
        let entry = Entry {
            name: type_name::<T>(),
            value: Box::new(value),
        };
        self.values
            .insert(TypeId::of::<T>(), entry)
            .and_then(|old| old.value.downcast::<T>().ok())
            .map(|old| *old)
    }

    /// The value of type `T`, if there is one.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.values
            .get(&TypeId::of::<T>())
            .and_then(|entry| entry.value.downcast_ref::<T>())
    }

    /// The value of type `T` for mutation, if there is one.
    pub fn get_mut<T: Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.values
            .get_mut(&TypeId::of::<T>())
            .and_then(|entry| entry.value.downcast_mut::<T>())
    }

    /// The value of type `T`, created with `init` when there is none.
    pub fn get_or_insert_with<T: Send + Sync + 'static>(
        &mut self,
        init: impl FnOnce() -> T,
    ) -> &mut T {
        let entry = self
            .values
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Entry {
                name: type_name::<T>(),
                value: Box::new(init()),
            });
        entry
            .value
            .downcast_mut::<T>()
            .expect("an entry is stored under the TypeId of its value")
    }

    /// Takes the value of type `T` out of the map.
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<T> {
        self.values
            .remove(&TypeId::of::<T>())
            .and_then(|entry| entry.value.downcast::<T>().ok())
            .map(|value| *value)
    }

    /// Whether the map holds a value of type `T`.
    #[must_use]
    pub fn contains<T: Send + Sync + 'static>(&self) -> bool {
        self.values.contains_key(&TypeId::of::<T>())
    }

    /// The number of values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the map holds no value.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

impl fmt::Debug for TypeMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set()
            .entries(self.values.values().map(|entry| entry.name))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Neither `Clone` nor `Copy`, and it counts its drops.
    struct NotClone {
        label: &'static str,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for NotClone {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn type_map_holds_values_that_are_not_clone() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut map = TypeMap::new();
        assert!(map.is_empty());

        let first = NotClone {
            label: "first",
            drops: drops.clone(),
        };
        assert!(map.insert(first).is_none());
        assert_eq!(map.get::<NotClone>().map(|v| v.label), Some("first"));
        assert!(map.contains::<NotClone>());
        assert!(!map.contains::<u32>());

        // Inserting again hands the old value back; nothing was dropped yet.
        let second = NotClone {
            label: "second",
            drops: drops.clone(),
        };
        let old = map.insert(second).expect("the first value comes back");
        assert_eq!(old.label, "first");
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(old);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        // One value per type: another type has its own slot.
        map.insert(7_u32);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get::<u32>(), Some(&7));
        *map.get_mut::<u32>().expect("present") += 1;
        assert_eq!(map.get::<u32>(), Some(&8));

        // `get_or_insert_with` does not run `init` for a type that is there.
        let kept = map.get_or_insert_with(|| NotClone {
            label: "never built",
            drops: drops.clone(),
        });
        assert_eq!(kept.label, "second");

        let taken = map.remove::<NotClone>().expect("present");
        assert_eq!(taken.label, "second");
        assert!(map.get::<NotClone>().is_none());
        drop(taken);
        assert_eq!(drops.load(Ordering::SeqCst), 2);

        // Dropping the map drops what is left in it.
        let mut map = TypeMap::new();
        map.get_or_insert_with(|| NotClone {
            label: "created",
            drops: drops.clone(),
        });
        drop(map);
        assert_eq!(drops.load(Ordering::SeqCst), 3);
    }
}
