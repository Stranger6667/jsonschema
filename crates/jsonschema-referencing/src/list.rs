use std::{
    hash::{Hash, Hasher},
    sync::{Arc, LazyLock},
};

/// Keys the hash each node keeps of its value and every value after it.
static NODE_HASHER: LazyLock<ahash::RandomState> = LazyLock::new(ahash::RandomState::new);

/// An immutable singly-linked list.
pub struct List<T> {
    head: Option<Arc<Node<T>>>,
}

impl<T: Clone> Clone for List<T> {
    fn clone(&self) -> Self {
        List {
            head: self.head.clone(),
        }
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for List<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: PartialEq> PartialEq for List<T> {
    fn eq(&self, other: &Self) -> bool {
        let (mut left, mut right) = (self.head.as_ref(), other.head.as_ref());
        while let (Some(one), Some(another)) = (left, right) {
            if Arc::ptr_eq(one, another) {
                return true;
            }
            if one.hash != another.hash || one.value != another.value {
                return false;
            }
            (left, right) = (one.next.as_ref(), another.next.as_ref());
        }
        left.is_none() && right.is_none()
    }
}

impl<T: Eq> Eq for List<T> {}

impl<T: Hash> Hash for List<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.head.as_ref().map(|node| node.hash).hash(state);
    }
}

impl<T> Drop for List<T> {
    fn drop(&mut self) {
        let mut current = self.head.take();
        while let Some(node) = current {
            if let Ok(mut node) = Arc::try_unwrap(node) {
                current = node.next.take();
            } else {
                break;
            }
        }
    }
}

impl<T> List<T> {
    pub(crate) fn new() -> Self {
        Self { head: None }
    }
    /// Returns true if the list contains no elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.head.is_none()
    }
    /// Whether the list is empty or holds only `value`.
    pub(crate) fn holds_only(&self, value: &T) -> bool
    where
        T: PartialEq,
    {
        self.head
            .as_ref()
            .is_none_or(|node| node.next.is_none() && *node.value == *value)
    }
    /// Returns an iterator over references to the list elements.
    #[must_use]
    pub fn iter(&self) -> Iter<'_, T> {
        Iter {
            current: self.head.as_ref(),
        }
    }
    /// An iterator over the shared pointers to the list elements.
    pub(crate) fn iter_shared(&self) -> impl Iterator<Item = &Arc<T>> {
        std::iter::successors(self.head.as_ref(), |node| node.next.as_ref()).map(|node| &node.value)
    }
    /// The first element and the list of those after it.
    pub(crate) fn split_first(&self) -> Option<(&Arc<T>, List<T>)> {
        self.head.as_ref().map(|node| {
            let rest = List {
                head: node.next.clone(),
            };
            (&node.value, rest)
        })
    }
}

impl<T: Hash> List<T> {
    /// Creates a new list with the given value at the front, sharing the rest of the nodes.
    #[must_use]
    pub fn push_front(&self, value: Arc<T>) -> Self {
        let next = self.head.clone();
        let hash = NODE_HASHER.hash_one((next.as_ref().map(|node| node.hash), &*value));
        List {
            head: Some(Arc::new(Node { value, next, hash })),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Node<T> {
    value: Arc<T>,
    next: Option<Arc<Node<T>>>,
    /// Hash of `value` and every value after it, so hashing a list takes constant time.
    hash: u64,
}

/// Iterator over references to elements in a `List`.
#[derive(Debug)]
pub struct Iter<'a, T> {
    current: Option<&'a Arc<Node<T>>>,
}

impl<'a, T> Iterator for Iter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.current.map(|current| {
            let value = &current.value;
            self.current = current.next.as_ref();
            &**value
        })
    }
}

impl<'a, T> IntoIterator for &'a List<T> {
    type IntoIter = Iter<'a, T>;
    type Item = &'a T;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
