use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use crate::hash::AHashMap;
use fluent_uri::Uri;
use hashbrown::{Equivalent, HashMap};
use parking_lot::{RwLock, RwLockUpgradableReadGuard};

use crate::{uri, Error};

type CacheMap = HashMap<(String, String), Arc<Uri<String>>>;

/// The `$id` URI of each document that shares it with a different document, by the URI the
/// document is stored under. That URI is the base URI in the document, as the `$id` URI does not
/// tell the documents apart. Relative references in it still resolve against the `$id` URI, and
/// those to that URI itself lead to the document they are in.
#[derive(Debug, Clone, Default)]
pub(crate) struct SharedIds(Option<Arc<AHashMap<String, Arc<Uri<String>>>>>);

impl SharedIds {
    #[inline]
    pub(crate) fn get(&self, uri: &str) -> Option<&Arc<Uri<String>>> {
        self.0.as_ref()?.get(uri)
    }

    #[inline]
    pub(crate) fn contains(&self, uri: &Uri<String>) -> bool {
        self.get(uri.as_str()).is_some()
    }

    pub(crate) fn insert(&mut self, uri: &Uri<String>, id: Arc<Uri<String>>) {
        Arc::make_mut(self.0.get_or_insert_default()).insert(uri.as_str().to_owned(), id);
    }

    pub(crate) fn remove(&mut self, uri: &Uri<String>) {
        if let Some(ids) = self.0.as_mut().filter(|ids| ids.contains_key(uri.as_str())) {
            Arc::make_mut(ids).remove(uri.as_str());
        }
    }

    fn resolve_against(&self, base: &Uri<&str>, reference: &str) -> Result<Uri<String>, Error> {
        match self.get(base.as_str()) {
            Some(id) if !is_same_document(reference) => {
                let resolved = uri::resolve_against(&id.borrow(), reference)?;
                if resolved.strip_fragment() == id.strip_fragment() {
                    let mut own = base.to_owned();
                    own.set_fragment(resolved.fragment());
                    return Ok(own);
                }
                Ok(resolved)
            }
            _ => uri::resolve_against(base, reference),
        }
    }
}

/// Whether `reference` leads to the document it is in, whatever the URI of that document.
pub(crate) fn is_same_document(reference: &str) -> bool {
    reference.is_empty() || reference.starts_with('#')
}

struct StrPair<'a>(&'a str, &'a str);

impl Hash for StrPair<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        self.1.hash(state);
    }
}

impl Equivalent<(String, String)> for StrPair<'_> {
    fn equivalent(&self, (a, b): &(String, String)) -> bool {
        self.0 == a && self.1 == b
    }
}

#[derive(Debug, Clone)]
pub(crate) struct UriCache {
    cache: CacheMap,
    shared_ids: SharedIds,
}

impl UriCache {
    pub(crate) fn new(shared_ids: SharedIds) -> Self {
        Self {
            cache: HashMap::new(),
            shared_ids,
        }
    }

    pub(crate) fn shared_ids(&self) -> &SharedIds {
        &self.shared_ids
    }

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            cache: HashMap::with_capacity(capacity),
            shared_ids: SharedIds::default(),
        }
    }

    pub(crate) fn resolve_against(
        &mut self,
        base: &Uri<&str>,
        uri: impl AsRef<str>,
    ) -> Result<Arc<Uri<String>>, Error> {
        let base_str = base.as_str();
        let reference = uri.as_ref();
        if let Some(cached) = self.cache.get(&StrPair(base_str, reference)) {
            return Ok(Arc::clone(cached));
        }
        let resolved = Arc::new(self.shared_ids.resolve_against(base, reference)?);
        self.cache.insert(
            (base_str.to_owned(), reference.to_owned()),
            Arc::clone(&resolved),
        );
        Ok(resolved)
    }

    pub(crate) fn into_shared(self) -> SharedUriCache {
        SharedUriCache {
            cache: RwLock::new(self.cache),
            shared_ids: self.shared_ids,
        }
    }
}

/// `UriCache` behind a read-write lock, for the prepared registry.
#[derive(Debug)]
pub(crate) struct SharedUriCache {
    cache: RwLock<CacheMap>,
    shared_ids: SharedIds,
}

impl Clone for SharedUriCache {
    fn clone(&self) -> Self {
        Self {
            cache: RwLock::new(
                self.cache
                    .read()
                    .iter()
                    .map(|(key, value)| (key.clone(), Arc::clone(value)))
                    .collect(),
            ),
            shared_ids: self.shared_ids.clone(),
        }
    }
}

impl SharedUriCache {
    #[inline]
    pub(crate) fn shared_ids(&self) -> &SharedIds {
        &self.shared_ids
    }

    pub(crate) fn resolve_against(
        &self,
        base: &Uri<&str>,
        uri: impl AsRef<str>,
    ) -> Result<Arc<Uri<String>>, Error> {
        let base_str = base.as_str();
        let reference = uri.as_ref();
        let lookup = StrPair(base_str, reference);

        if let Some(cached) = self.cache.read().get(&lookup) {
            return Ok(Arc::clone(cached));
        }

        let cache = self.cache.upgradable_read();
        if let Some(cached) = cache.get(&lookup) {
            return Ok(Arc::clone(cached));
        }

        let resolved = Arc::new(self.shared_ids.resolve_against(base, reference)?);
        let mut cache = RwLockUpgradableReadGuard::upgrade(cache);
        cache.insert(
            (base_str.to_owned(), reference.to_owned()),
            Arc::clone(&resolved),
        );
        Ok(resolved)
    }
}
