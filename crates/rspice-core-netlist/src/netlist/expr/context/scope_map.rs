//! The maps a parameter scope is made of, shared with the scopes cloned from
//! it.
//!
//! A scope is cloned wherever one opens inside another or an expression is
//! evaluated without moving the deck's draws: once for every subcircuit and
//! every model card that is measured. A process kit binds thousands of
//! parameters at its top level and a subcircuit a handful of its own over
//! them, so a clone shares everything bound so far and keeps only what it
//! binds itself.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Index;
use std::sync::Arc;

/// What one scope bound over the layers beneath it; `None` where it removed
/// a binding of theirs.
type Layer<K, V> = HashMap<K, Option<V>>;

/// A map whose clone shares every binding, and whose writes after that copy
/// few of them.
///
/// The bindings are in layers, the newest last, and a read takes the newest
/// layer that names its key. The newest layer is written in place while
/// nothing shares it. A write to a shared one goes into a new layer over it,
/// which first takes in the layers above it that are not several times its
/// size. So a layer is copied only once as many bindings as a fixed part of
/// it have been written, and a read passes a few layers however many scopes
/// were opened and written in turn.
#[derive(Debug)]
pub(super) struct ScopeMap<K, V>(Vec<Arc<Layer<K, V>>>);

/// How many times the bindings above it a layer holds to be left as it is.
const LAYER_GROWTH: usize = 4;

/// The bindings a new layer takes in however few it has.
const SMALL_LAYER: usize = 8;

impl<K, V> Clone for ScopeMap<K, V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<K, V> Default for ScopeMap<K, V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: Eq + Hash, V> ScopeMap<K, V> {
    /// Only the newest layer can change. While observed, Arc::get_mut
    /// in newest() sends even an equal-value write to a fresh layer.
    pub(super) fn observe_newest(&self) -> Option<crate::netlist::ambient::Binding>
    where
        K: Send + Sync + std::panic::RefUnwindSafe + 'static,
        V: Send + Sync + std::panic::RefUnwindSafe + 'static,
    {
        self.0.last().map(|layer| Arc::downgrade(layer) as _)
    }

    pub(super) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.0
            .iter()
            .rev()
            .find_map(|layer| layer.get(key))?
            .as_ref()
    }

    pub(super) fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.get(key).is_some()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.0.iter().enumerate().flat_map(|(depth, layer)| {
            let newer = &self.0[depth + 1..];
            layer
                .iter()
                .filter(|(key, _)| !newer.iter().any(|layer| layer.contains_key(*key)))
                .filter_map(|(key, value)| Some((key, value.as_ref()?)))
        })
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(key, _)| key)
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    pub(super) fn len(&self) -> usize {
        self.iter().count()
    }
}

impl<K: Clone + Eq + Hash, V: Clone> ScopeMap<K, V> {
    pub(super) fn insert(&mut self, key: K, value: V) {
        self.newest().insert(key, Some(value));
    }

    pub(super) fn insert_if_absent(&mut self, key: K, value: impl FnOnce() -> V) {
        if !self.contains_key(&key) {
            self.insert(key, value());
        }
    }

    /// Writes nothing when `key` is not bound.
    pub(super) fn remove<Q>(&mut self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ToOwned<Owned = K> + ?Sized,
    {
        if !self.contains_key(key) {
            return;
        }
        self.newest().remove(key);
        if self.contains_key(key) {
            self.newest().insert(key.to_owned(), None);
        }
    }

    pub(super) fn extend(&mut self, bindings: impl IntoIterator<Item = (K, V)>) {
        for (key, value) in bindings {
            self.insert(key, value);
        }
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    /// The layer this scope writes: the newest while nothing shares it, else
    /// a new one over those it shares.
    fn newest(&mut self) -> &mut Layer<K, V> {
        if self.0.last_mut().and_then(Arc::get_mut).is_none() {
            let mut newest = Layer::new();
            while let Some(below) = self
                .0
                .pop_if(|below| below.len() <= LAYER_GROWTH * newest.len().max(SMALL_LAYER))
            {
                let mut merged = Layer::clone(&below);
                merged.extend(newest);
                newest = merged;
            }
            if self.0.is_empty() {
                // Nothing is beneath a removal any longer.
                newest.retain(|_, value| value.is_some());
            }
            self.0.push(Arc::new(newest));
        }
        self.0
            .last_mut()
            .and_then(Arc::get_mut)
            .expect("the newest layer is this scope's own")
    }
}

impl<K, V, Q> Index<&Q> for ScopeMap<K, V>
where
    K: Borrow<Q> + Eq + Hash,
    Q: Eq + Hash + ?Sized,
{
    type Output = V;

    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scopes opened in turn inside a growing one, each kept, read as maps
    /// copied whole would, and neither copy what they share nor pile up
    /// layers.
    #[test]
    fn scopes_opened_in_turn_read_as_whole_copies_and_share_what_they_do_not_write() {
        let mut outer = ScopeMap::<String, usize>::default();
        let mut whole = HashMap::<String, usize>::new();
        let mut kept = Vec::new();
        for turn in 0..2000 {
            let key = format!("P{}", turn % 700);
            if turn % 5 == 4 {
                outer.remove(&key);
                whole.remove(&key);
            } else {
                outer.insert(key.clone(), turn);
                whole.insert(key, turn);
            }
            if turn % 100 == 0 {
                let mut inner = outer.clone();
                let mut inner_whole = whole.clone();
                inner.insert("W".to_owned(), turn);
                inner_whole.insert("W".to_owned(), turn);
                inner.remove("P3");
                inner_whole.remove("P3");
                inner.insert_if_absent("P3".to_owned(), || 3);
                inner.insert_if_absent("W".to_owned(), || unreachable!("W is bound"));
                inner_whole.insert("P3".to_owned(), 3);
                kept.push((inner, inner_whole));
            }
            if turn % 2 == 0 {
                kept.push((outer.clone(), whole.clone()));
            }
        }
        kept.push((outer, whole));
        for (scope, whole) in &kept {
            let read = scope
                .iter()
                .map(|(key, value)| (key.clone(), *value))
                .collect::<HashMap<_, _>>();
            assert_eq!(&read, whole);
            assert_eq!(scope.len(), whole.len(), "each binding is listed once");
            assert!(scope.0.len() <= 6, "{} layers", scope.0.len());
        }
        let layers = kept
            .iter()
            .flat_map(|(scope, _)| &scope.0)
            .map(|layer| (Arc::as_ptr(layer), layer.len()))
            .collect::<HashMap<_, _>>();
        let held = layers.values().sum::<usize>();
        let whole = kept.iter().map(|(_, whole)| whole.len()).sum::<usize>();
        assert!(held * 10 < whole, "{held} of {whole} bindings are copies");
    }
}
