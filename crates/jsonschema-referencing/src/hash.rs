//! Hash maps and sets whose hasher keys are drawn once per process.
//!
//! `ahash::RandomState::new` derives fresh keys on every call, which costs more than the whole
//! life of most maps a registry build creates. Reading keys drawn once keeps them random per
//! process, so untrusted keys still cannot be chosen to collide. The hasher holds no keys of its
//! own, so the maps stay small and cheap to move.
use std::{
    collections::{HashMap, HashSet},
    hash::BuildHasher,
    sync::LazyLock,
};

static KEYS: LazyLock<ahash::RandomState> = LazyLock::new(ahash::RandomState::new);

// A field keeps `ProcessState::default()` valid for clippy, which rejects it for a unit struct.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ProcessState(());

impl BuildHasher for ProcessState {
    type Hasher = ahash::AHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        KEYS.build_hasher()
    }
}

pub(crate) type AHashMap<K, V> = HashMap<K, V, ProcessState>;
pub(crate) type AHashSet<T> = HashSet<T, ProcessState>;
