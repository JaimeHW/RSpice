//! Values the copies of an instance share.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// A value set while an instance is built or configured and only read while
/// it runs, so its copies share it.
///
/// A transient step refreshes its rollback copy of every instance, and a copy
/// that shares the value already costs one comparison there. Writing through
/// it gives the writer a value of its own first, so a kernel must be handed
/// the shared one read-only.
#[derive(Debug, Default, PartialEq)]
pub struct Shared<T>(Arc<T>);

/// Make `own` share what `source` holds, without touching a reference count
/// when it does already.
#[inline]
pub(crate) fn share<T: ?Sized>(own: &mut Arc<T>, source: &Arc<T>) {
    if !Arc::ptr_eq(own, source) {
        *own = Arc::clone(source);
    }
}

impl<T> Shared<T> {
    /// Whether this is the very value `holder` holds. While it is held a
    /// writer takes a value of its own, so it is also as it was then.
    #[inline]
    pub(crate) fn is_held_by(&self, holder: &Self) -> bool {
        Arc::ptr_eq(&self.0, &holder.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    #[inline]
    fn clone_from(&mut self, source: &Self) {
        share(&mut self.0, &source.0);
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self(Arc::new(value))
    }
}

impl<T: FromIterator<A>, A> FromIterator<A> for Shared<T> {
    fn from_iter<I: IntoIterator<Item = A>>(values: I) -> Self {
        Self::from(values.into_iter().collect::<T>())
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::Shared;

    #[test]
    fn a_write_to_a_shared_value_leaves_the_other_copies_as_they_are() {
        let first = Shared::from(vec![1.0, 2.0]);
        let mut second = Shared::from(vec![0.0]);
        second.clone_from(&first);
        assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
        assert!(second.is_held_by(&first));
        second[0] = 3.0;
        assert!(!second.is_held_by(&first));
        assert_eq!(*first, [1.0, 2.0]);
        assert_eq!(*second, [3.0, 2.0]);
    }
}
