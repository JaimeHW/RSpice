//! An instance's variables, copied between images of it by what changed.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The value of every variable of one instance.
///
/// The solver keeps an image of each instance to return to when it rejects a
/// trial point, and refreshes it at every one. A compact model declares
/// thousands of variables, of which its compiled evaluation writes a few
/// hundred, so an image that was equal to the instance before takes those
/// alone.
///
/// Two stores of one `revision` hold the same bits in every slot outside
/// `evaluated`. [`Self::write_evaluated`] and [`Self::evaluation_ptr`] write
/// only slots within it. Every other write goes through [`DerefMut`], which
/// gives the store a revision no other store has, so the next image taken of
/// it is a whole one.
#[derive(Debug, Default)]
pub struct Variables {
    values: Vec<f64>,
    /// The slots an evaluation may write.
    evaluated: Arc<[usize]>,
    /// Zero while it is not known which slots an evaluation writes.
    revision: u64,
}

impl Variables {
    /// Declare that an evaluation writes the slots of `evaluated` and no
    /// others.
    #[cfg(any(feature = "native", test))]
    pub(crate) fn set_evaluated_slots(&mut self, mut evaluated: Vec<usize>) {
        evaluated.sort_unstable();
        evaluated.dedup();
        // One by one, most of the values take longer than all of them at once.
        if evaluated.len() <= self.values.len() / 2 {
            self.evaluated = evaluated.into();
            self.revision = new_revision();
        } else {
            self.evaluated = Arc::default();
            self.revision = 0;
        }
    }

    /// Write a slot that evaluations write. A slot past the end is ignored.
    #[inline]
    pub(crate) fn write_evaluated(&mut self, slot: usize, value: f64) {
        debug_assert!(
            self.revision == 0 || self.evaluated.binary_search(&slot).is_ok(),
            "an evaluation writes variable {slot}, which is not declared to be one it writes"
        );
        if let Some(variable) = self.values.get_mut(slot) {
            *variable = value;
        }
    }

    /// The storage for compiled code to evaluate in. It must write no slot
    /// but the declared ones.
    #[cfg(feature = "native")]
    #[inline]
    pub(crate) fn evaluation_ptr(&mut self) -> *mut f64 {
        self.values.as_mut_ptr()
    }
}

/// A revision no store has yet.
fn new_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Clone for Variables {
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            evaluated: Arc::clone(&self.evaluated),
            revision: self.revision,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        if self.revision == source.revision && self.revision != 0 {
            for &slot in &*source.evaluated {
                self.values[slot] = source.values[slot];
            }
            debug_assert!(
                std::iter::zip(&self.values, &source.values)
                    .all(|(own, value)| own.to_bits() == value.to_bits()),
                "an evaluation wrote a variable that is not declared to be one it writes"
            );
            return;
        }
        self.values.clone_from(&source.values);
        super::share(&mut self.evaluated, &source.evaluated);
        self.revision = source.revision;
    }
}

impl Deref for Variables {
    type Target = Vec<f64>;

    #[inline]
    fn deref(&self) -> &Vec<f64> {
        &self.values
    }
}

impl DerefMut for Variables {
    fn deref_mut(&mut self) -> &mut Vec<f64> {
        if self.revision != 0 {
            self.revision = new_revision();
        }
        &mut self.values
    }
}

impl From<Vec<f64>> for Variables {
    fn from(values: Vec<f64>) -> Self {
        Self {
            values,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Variables;

    fn tracked() -> Variables {
        let mut variables = Variables::from(vec![0.0; 6]);
        variables.set_evaluated_slots(vec![4, 1, 4]);
        variables
    }

    #[test]
    fn an_image_follows_evaluations_and_every_other_write() {
        let mut live = tracked();
        let mut image = live.clone();
        live.write_evaluated(1, 1.0);
        live.write_evaluated(4, -0.0);
        image.clone_from(&live);
        assert_eq!(image.revision, live.revision);
        assert_eq!(*image, [0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(image[4].is_sign_negative());

        live[0] = 7.0;
        assert_ne!(image.revision, live.revision);
        live.write_evaluated(1, 2.0);
        image.clone_from(&live);
        assert_eq!(*image, [7.0, 2.0, 0.0, 0.0, -0.0, 0.0]);

        // A write to the image itself is undone as well.
        image[5] = 3.0;
        image.clone_from(&live);
        assert_eq!(*image, *live);
        // An image of another instance is of no use to this one.
        let mut other = tracked();
        other.clone_from(&live);
        assert_eq!(*other, *live);
    }

    #[test]
    fn a_store_whose_evaluation_writes_most_of_it_is_copied_whole() {
        let mut live = Variables::from(vec![0.0; 3]);
        live.set_evaluated_slots(vec![0, 2]);
        let mut image = live.clone();
        assert_eq!(live.revision, 0);
        live.write_evaluated(1, 5.0);
        image.clone_from(&live);
        assert_eq!(*image, [0.0, 5.0, 0.0]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "not declared")]
    fn an_undeclared_evaluation_write_is_caught() {
        tracked().write_evaluated(2, 1.0);
    }
}
