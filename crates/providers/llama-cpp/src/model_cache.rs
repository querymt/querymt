//! The loaded model a factory keeps, and the replaced ones that are still in memory.

/// A loaded model that a [`ModelCache`] can keep and replace.
pub(crate) trait Loaded: Sized {
    /// What tells one loaded model from another.
    type Key: PartialEq;
    /// A replaced model, held weakly: it is in memory only while a request uses it.
    type Replaced;

    /// Whether a provider uses the model.
    fn in_use(&self) -> bool;
    /// Give the model up. Its memory is freed here, or with its last user.
    fn replace(self) -> Self::Replaced;
    /// Whether a replaced model still holds memory.
    fn in_memory(replaced: &Self::Replaced) -> bool;
    /// The replaced model again, while its users still hold all of it.
    fn revive(replaced: &Self::Replaced) -> Option<Self>;
}

struct Entry<K, T> {
    key: K,
    /// Whether the model was fitted while replaced models held memory.
    squeezed: bool,
    model: T,
}

/// Keeps the model asked for last. A model it replaces is remembered for as long as a request
/// holds it in memory: a model fitted meanwhile got less memory than it can have, and the
/// replaced one is shared instead of loaded a second time when it is asked for again.
pub(crate) struct ModelCache<M: Loaded> {
    kept: Option<Entry<M::Key, M>>,
    replaced: Vec<Entry<M::Key, M::Replaced>>,
}

impl<M: Loaded> Default for ModelCache<M> {
    fn default() -> Self {
        Self {
            kept: None,
            replaced: Vec::new(),
        }
    }
}

impl<M: Loaded> ModelCache<M> {
    /// The loaded model of `key`, which is the kept one afterwards. `None` when it has to be
    /// loaded: it is not in memory, or it was fitted beside replaced models, their memory is
    /// free now and nothing uses it, so that a new fit gets all of it.
    pub(crate) fn get(&mut self, key: &M::Key) -> Option<&M> {
        self.forget_freed();
        if let Some(kept) = self.kept.as_ref().filter(|kept| kept.key == *key) {
            let refit = kept.squeezed && self.replaced.is_empty() && !kept.model.in_use();
            if refit {
                return None;
            }
        } else {
            let (at, model) = self.replaced.iter().enumerate().find_map(|(at, entry)| {
                let model = (entry.key == *key).then(|| M::revive(&entry.model))??;
                Some((at, model))
            })?;
            let Entry { key, squeezed, .. } = self.replaced.swap_remove(at);
            self.give_up_kept();
            self.kept = Some(Entry {
                key,
                squeezed,
                model,
            });
        }
        self.kept.as_ref().map(|kept| &kept.model)
    }

    /// Give the kept model up for one that is about to be loaded. Returns whether replaced
    /// models, this one or earlier ones, still hold memory.
    pub(crate) fn make_room(&mut self) -> bool {
        self.give_up_kept();
        self.forget_freed();
        !self.replaced.is_empty()
    }

    /// Keep `model`, just loaded. `squeezed` says that it was fitted while replaced models
    /// held memory, as [`Self::make_room`] told before the load.
    pub(crate) fn keep(&mut self, key: M::Key, model: M, squeezed: bool) {
        self.give_up_kept();
        self.kept = Some(Entry {
            key,
            squeezed,
            model,
        });
    }

    fn give_up_kept(&mut self) {
        if let Some(Entry {
            key,
            squeezed,
            model,
        }) = self.kept.take()
        {
            self.replaced.push(Entry {
                key,
                squeezed,
                model: model.replace(),
            });
        }
    }

    fn forget_freed(&mut self) {
        self.replaced.retain(|entry| M::in_memory(&entry.model));
    }

    #[cfg(test)]
    pub(crate) fn keeps_a_model(&self) -> bool {
        self.kept.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Weak};

    struct Weights;

    /// A model whose users hold a clone of the `Arc`.
    impl Loaded for Arc<Weights> {
        type Key = &'static str;
        type Replaced = Weak<Weights>;

        fn in_use(&self) -> bool {
            Arc::strong_count(self) > 1
        }
        fn replace(self) -> Self::Replaced {
            Arc::downgrade(&self)
        }
        fn in_memory(replaced: &Self::Replaced) -> bool {
            replaced.strong_count() > 0
        }
        fn revive(replaced: &Self::Replaced) -> Option<Self> {
            replaced.upgrade()
        }
    }

    type Cache = ModelCache<Arc<Weights>>;

    /// A request for `key`: the model it uses, and whether that was loaded for it.
    fn request(cache: &mut Cache, key: &'static str) -> (Arc<Weights>, bool) {
        if let Some(model) = cache.get(&key) {
            return (Arc::clone(model), false);
        }
        let squeezed = cache.make_room();
        let model = Arc::new(Weights);
        cache.keep(key, Arc::clone(&model), squeezed);
        (model, true)
    }

    #[test]
    fn model_fitted_beside_a_held_one_is_loaded_again_once_both_are_free() {
        let mut cache = Cache::default();
        let (a, _) = request(&mut cache, "a");
        let (b, _) = request(&mut cache, "b");
        drop(a);
        assert!(!request(&mut cache, "b").1, "in use: not loaded twice");
        drop(b);
        assert!(request(&mut cache, "b").1, "fitted again");
        assert!(!request(&mut cache, "b").1, "it has all the memory now");
    }

    /// The model held in memory is not the one replaced last.
    #[test]
    fn second_swap_beside_a_held_model_is_fitted_again_too() {
        let mut cache = Cache::default();
        let (a, _) = request(&mut cache, "a");
        request(&mut cache, "b");
        request(&mut cache, "c");
        assert!(!request(&mut cache, "c").1, "`a` still holds its memory");
        drop(a);
        assert!(request(&mut cache, "c").1);
    }

    #[test]
    fn replaced_model_in_use_is_shared_when_asked_for_again() {
        let mut cache = Cache::default();
        let (a, _) = request(&mut cache, "a");
        request(&mut cache, "b");
        let (again, loaded) = request(&mut cache, "a");
        assert!(!loaded && Arc::ptr_eq(&a, &again));
        drop((a, again));
        assert!(!request(&mut cache, "a").1, "it is the kept one again");
        assert!(request(&mut cache, "b").1, "`b` was given up for it");
    }

    /// A load that fails after the kept model was given up leaves its user's copy to share.
    #[test]
    fn replaced_model_in_use_outlives_a_failed_load() {
        let mut cache = Cache::default();
        let (_a, _) = request(&mut cache, "a");
        assert!(cache.get(&"broken").is_none());
        assert!(cache.make_room());
        assert!(!cache.keeps_a_model());
        assert!(!request(&mut cache, "a").1);
    }
}
