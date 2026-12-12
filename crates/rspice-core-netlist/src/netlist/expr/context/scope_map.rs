//! The maps a parameter scope is made of, shared until one is written.
//!
//! A scope is cloned wherever one opens inside another or an expression is
//! evaluated without moving the deck's draws: once for every subcircuit and
//! every model card that is measured. A process kit binds thousands of
//! parameters at its top level, and few clones write any. So a clone shares
//! each map with the scope it came from, and the first write to one of them
//! copies that map alone.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::hash_map::{Entry, Iter};
use std::hash::Hash;
use std::ops::Deref;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct ScopeMap<K, V>(Arc<HashMap<K, V>>);

impl<K, V> Clone for ScopeMap<K, V> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K, V> Default for ScopeMap<K, V> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

/// Reading is the map's own. It has no `DerefMut`, so every write below says
/// when it copies.
impl<K, V> Deref for ScopeMap<K, V> {
    type Target = HashMap<K, V>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a, K, V> IntoIterator for &'a ScopeMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<K: Clone + Eq + Hash, V: Clone> ScopeMap<K, V> {
    pub(super) fn insert(&mut self, key: K, value: V) -> Option<V> {
        Arc::make_mut(&mut self.0).insert(key, value)
    }

    /// Copies nothing when `key` is not bound.
    pub(super) fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        if !self.0.contains_key(key) {
            return None;
        }
        Arc::make_mut(&mut self.0).remove(key)
    }

    pub(super) fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        Arc::make_mut(&mut self.0).entry(key)
    }

    pub(super) fn extend(&mut self, bindings: impl IntoIterator<Item = (K, V)>) {
        let mut bindings = bindings.into_iter().peekable();
        if bindings.peek().is_some() {
            Arc::make_mut(&mut self.0).extend(bindings);
        }
    }

    /// Copies nothing: the scope starts a map of its own.
    pub(super) fn clear(&mut self) {
        if !self.0.is_empty() {
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clone_is_the_same_map_until_one_of_them_writes() {
        let mut outer = ScopeMap::<String, i32>::default();
        outer.insert("VTH".to_owned(), 1);
        let mut inner = outer.clone();
        assert_eq!(inner.remove("W"), None);
        inner.extend([]);
        assert!(Arc::ptr_eq(&outer.0, &inner.0), "nothing was written");

        inner.insert("VTH".to_owned(), 2);
        assert_eq!((outer.get("VTH"), inner.get("VTH")), (Some(&1), Some(&2)));
        inner.clear();
        assert_eq!((outer.len(), inner.len()), (1, 0));
    }
}
