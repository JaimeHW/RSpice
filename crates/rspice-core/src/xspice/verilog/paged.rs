//! A table the host's images share page by page.
//!
//! A mixed circuit copies its shared digital host before every trial that
//! writes it (`MixedCell::make_mut_recycling`), and the run-ahead and every
//! checkpoint copy it too. Held in plain vectors, the per-signal and
//! per-process tables made each copy as long as the design: a staggered deck
//! of 300 instances copied 140 µs of tables per trial to change a handful of
//! entries, and a design ten times larger copied more than ten times as much.
//!
//! [`Paged`] holds a table as pages of [`PAGE`] entries behind reference
//! counts. A copy shares every page. The first write to a page after a copy
//! gives the writer a page of its own. Refilling an image from one it shares
//! pages with — a trial's image from the committed one, or back — replaces
//! only the pages that differ. So a trial pays for the pages it writes, not
//! for the size of the design.
//!
//! The value is the vector's: every read, comparison and copy sees the same
//! entries in the same order. Only where they live changes.

use std::sync::Arc;

/// Entries per page, as a shift: 64.
const SHIFT: u32 = 6;
const PAGE: usize = 1 << SHIFT;
const OFFSET: usize = PAGE - 1;

/// A vector whose copies share pages until one of them writes; see the
/// module.
pub(crate) struct Paged<T> {
    /// Full pages, then the last, which holds the rest.
    pages: Vec<Arc<[T]>>,
    len: usize,
}

/// [`Paged::iter`]'s iterator.
pub(crate) type Iter<'a, T> = std::iter::FlatMap<
    std::slice::Iter<'a, Arc<[T]>>,
    std::slice::Iter<'a, T>,
    fn(&'a Arc<[T]>) -> std::slice::Iter<'a, T>,
>;

fn entries<T>(page: &Arc<[T]>) -> std::slice::Iter<'_, T> {
    page.iter()
}

/// `page`'s entries, writable: copied first if another image shares them.
#[inline]
fn own<T: Clone>(page: &mut Arc<[T]>) -> &mut [T] {
    if Arc::get_mut(page).is_none() {
        *page = page.iter().cloned().collect();
    }
    Arc::get_mut(page).expect("a page just copied is not shared")
}

impl<T> Paged<T> {
    pub(crate) const fn new() -> Self {
        Self {
            pages: Vec::new(),
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        (index < self.len).then(|| &self.pages[index >> SHIFT][index & OFFSET])
    }

    pub(crate) fn iter<'a>(&'a self) -> Iter<'a, T> {
        let entries: fn(&'a Arc<[T]>) -> std::slice::Iter<'a, T> = entries;
        self.pages.iter().flat_map(entries)
    }

    /// The entries as a plain vector, for an image that outlives the run.
    pub(crate) fn to_vec(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.iter().cloned().collect()
    }
}

impl<T: Clone> Paged<T> {
    /// The entry at `index`, writable; its page is copied first if another
    /// image shares it.
    #[inline]
    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index >= self.len {
            return None;
        }
        Some(&mut own(&mut self.pages[index >> SHIFT])[index & OFFSET])
    }

    /// Make the table `len` entries long, filling with `value`. Rebuilt
    /// whole: tables are sized while a design is elaborated, not after.
    pub(crate) fn resize(&mut self, len: usize, value: T) {
        let mut entries = self.to_vec();
        entries.resize(len, value);
        *self = entries.into();
    }

    /// Append `value`. The last page is rebuilt one entry longer, so pushing
    /// costs up to a page; the tables that grow after elaboration grow
    /// rarely, a thread at a `fork`.
    pub(crate) fn push(&mut self, value: T) {
        match self.pages.last_mut() {
            Some(last) if self.len & OFFSET != 0 => {
                let mut grown = Vec::with_capacity(last.len() + 1);
                grown.extend(last.iter().cloned());
                grown.push(value);
                *last = grown.into();
            }
            _ => self.pages.push(Arc::from([value])),
        }
        self.len += 1;
    }
}

impl<T> Default for Paged<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> From<Vec<T>> for Paged<T> {
    fn from(entries: Vec<T>) -> Self {
        let len = entries.len();
        let mut pages = Vec::with_capacity(len.div_ceil(PAGE));
        let mut entries = entries.into_iter();
        while entries.len() != 0 {
            pages.push(entries.by_ref().take(PAGE).collect());
        }
        Self { pages, len }
    }
}

impl<T> FromIterator<T> for Paged<T> {
    fn from_iter<I: IntoIterator<Item = T>>(entries: I) -> Self {
        entries.into_iter().collect::<Vec<T>>().into()
    }
}

impl<T> Clone for Paged<T> {
    fn clone(&self) -> Self {
        Self {
            pages: self.pages.clone(),
            len: self.len,
        }
    }

    /// Take `source`'s pages, touching only those this image does not
    /// already share with it.
    fn clone_from(&mut self, source: &Self) {
        self.pages.truncate(source.pages.len());
        for (page, from) in self.pages.iter_mut().zip(&source.pages) {
            if !Arc::ptr_eq(page, from) {
                page.clone_from(from);
            }
        }
        let held = self.pages.len();
        self.pages.extend(source.pages[held..].iter().cloned());
        self.len = source.len;
    }
}

/// A shared page is equal to itself, which only a reflexive equality may
/// assume: hence `Eq`.
impl<T: Eq> PartialEq for Paged<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && self
                .pages
                .iter()
                .zip(&other.pages)
                .all(|(page, other)| Arc::ptr_eq(page, other) || page[..] == other[..])
    }
}

impl<T: Eq> Eq for Paged<T> {}

impl<T: std::fmt::Debug> std::fmt::Debug for Paged<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T> std::ops::Index<usize> for Paged<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: usize) -> &T {
        &self.pages[index >> SHIFT][index & OFFSET]
    }
}

impl<T: Clone> std::ops::IndexMut<usize> for Paged<T> {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut T {
        &mut own(&mut self.pages[index >> SHIFT])[index & OFFSET]
    }
}

impl<'a, T> IntoIterator for &'a Paged<T> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;

    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_shares_pages_until_one_side_writes() {
        let mut table: Paged<u32> = (0..200).collect();
        let copy = table.clone();
        table[130] = 7;
        assert_eq!(copy[130], 130);
        assert_eq!(table[130], 7);
        let shared = table
            .pages
            .iter()
            .zip(&copy.pages)
            .filter(|(page, other)| Arc::ptr_eq(page, other))
            .count();
        assert_eq!(shared, table.pages.len() - 1);
        let mut refilled = copy.clone();
        refilled.clone_from(&table);
        assert_eq!(refilled, table);
        assert!(
            refilled
                .iter()
                .copied()
                .eq((0..200).map(|i| if i == 130 { 7 } else { i }))
        );
    }

    #[test]
    fn pushing_fills_the_last_page_before_opening_another() {
        let mut table = Paged::new();
        for value in 0..(PAGE as u32 + 3) {
            table.push(value);
        }
        assert_eq!(table.len(), PAGE + 3);
        assert_eq!(table.pages.len(), 2);
        assert!(table.iter().copied().eq(0..(PAGE as u32 + 3)));
        assert_eq!(table.get(PAGE + 3), None);
    }
}
