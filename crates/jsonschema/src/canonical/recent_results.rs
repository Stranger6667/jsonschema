//! A memory of the results a run computed lately, for when it asks for the same ones again.
use std::{hash::Hash, mem};

use ahash::AHashMap;

/// Results computed lately. Once `recent` holds more than `CAPACITY` it becomes `older`, and the
/// results of `older` nobody asked about since are forgotten. Whoever keeps the results says what
/// each one counts for.
pub(super) struct RecentResults<K, V, const CAPACITY: usize> {
    recent: AHashMap<K, V>,
    older: AHashMap<K, V>,
    /// What `recent` holds.
    held: usize,
}

impl<K, V, const CAPACITY: usize> Default for RecentResults<K, V, CAPACITY> {
    fn default() -> Self {
        Self {
            recent: AHashMap::new(),
            older: AHashMap::new(),
            held: 0,
        }
    }
}

impl<K: Eq + Hash, V: Clone, const CAPACITY: usize> RecentResults<K, V, CAPACITY> {
    /// `size` counts a result the way `CAPACITY` does.
    pub(super) fn recall(&mut self, key: K, size: impl FnOnce(&K, &V) -> usize) -> Option<V> {
        if let Some(known) = self.recent.get(&key) {
            return Some(known.clone());
        }
        let known = self.older.remove(&key)?;
        let size = size(&key, &known);
        self.insert(key, known.clone(), size);
        Some(known)
    }

    pub(super) fn insert(&mut self, key: K, result: V, size: usize) {
        self.held += size;
        self.recent.insert(key, result);
        if self.held > CAPACITY {
            self.older = mem::take(&mut self.recent);
            self.held = 0;
        }
    }
}
