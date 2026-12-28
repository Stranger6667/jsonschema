//! Hash maps and sets whose hasher keys are drawn once per process.
//!
//! `ahash::RandomState::new` derives fresh keys on every call, which costs more than the whole
//! life of most maps a validator build creates. Sharing keys drawn once keeps them random per
//! process, so untrusted keys still cannot be chosen to collide.
use std::{
    collections::{HashMap, HashSet},
    hash::BuildHasher,
    sync::LazyLock,
};

static KEYS: LazyLock<ahash::RandomState> = LazyLock::new(ahash::RandomState::new);

#[derive(Clone, Debug)]
pub(crate) struct ProcessState(&'static ahash::RandomState);

impl Default for ProcessState {
    #[inline]
    fn default() -> Self {
        Self(&KEYS)
    }
}

impl BuildHasher for ProcessState {
    type Hasher = ahash::AHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        self.0.build_hasher()
    }
}

pub(crate) type AHashMap<K, V> = HashMap<K, V, ProcessState>;
pub(crate) type AHashSet<T> = HashSet<T, ProcessState>;
