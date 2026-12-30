//! Bounds of a drawing's objects, binned by where they lie.

use rspice_design::fast_hash::FastMap;
use rspice_design_model::Point;

const CELL: i32 = 256;
const MAX_CELLS: i64 = 4_096;

/// The bounds of a list of objects, in list order, with bins of world space
/// that say which of them reach into each: a question about one place then
/// asks the few objects near it rather than the whole list.
#[derive(Debug, Default)]
pub struct Bins {
    bounds: Vec<(Point, Point)>,
    cells: FastMap<(i32, i32), Vec<usize>>,
    /// Objects as long as a whole drawing are cheaper to ask directly than to
    /// repeat in every bin they cross.
    oversized: Vec<usize>,
}

impl FromIterator<(Point, Point)> for Bins {
    fn from_iter<T: IntoIterator<Item = (Point, Point)>>(bounds: T) -> Self {
        let mut bins = Self::default();
        for (min, max) in bounds {
            bins.push(min, max);
        }
        bins
    }
}

impl Bins {
    fn push(&mut self, min: Point, max: Point) {
        let index = self.bounds.len();
        self.bounds.push((min, max));
        let (low_x, high_x) = (min.x.div_euclid(CELL), max.x.div_euclid(CELL));
        let (low_y, high_y) = (min.y.div_euclid(CELL), max.y.div_euclid(CELL));
        if cells(low_x, high_x).saturating_mul(cells(low_y, high_y)) > MAX_CELLS {
            self.oversized.push(index);
            return;
        }
        for x in low_x..=high_x {
            for y in low_y..=high_y {
                self.cells.entry((x, y)).or_default().push(index);
            }
        }
    }

    /// Each object's bounds as (min, max), in list order.
    pub fn bounds(&self) -> &[(Point, Point)] {
        &self.bounds
    }

    /// The indices, in list order, of the objects whose bounds may reach into
    /// a box of world space. A box of more bins than there are objects gets
    /// the whole list rather than a walk over empty bins.
    pub fn near(&self, min: Point, max: Point) -> Vec<usize> {
        let (low_x, high_x) = (min.x.div_euclid(CELL), max.x.div_euclid(CELL));
        let (low_y, high_y) = (min.y.div_euclid(CELL), max.y.div_euclid(CELL));
        let whole_list = i64::try_from(self.bounds.len())
            .unwrap_or(i64::MAX)
            .saturating_mul(4)
            .max(MAX_CELLS);
        if cells(low_x, high_x).saturating_mul(cells(low_y, high_y)) > whole_list {
            return (0..self.bounds.len()).collect();
        }
        let mut indices = self.oversized.clone();
        for x in low_x..=high_x {
            for y in low_y..=high_y {
                if let Some(cell) = self.cells.get(&(x, y)) {
                    indices.extend_from_slice(cell);
                }
            }
        }
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    /// The indices, in list order, of the objects whose bounds reach into a
    /// box of world space, its edges included.
    pub fn touching(&self, min: Point, max: Point) -> Vec<usize> {
        let mut indices = self.near(min, max);
        indices.retain(|index| {
            let (low, high) = self.bounds[*index];
            low.x <= max.x && high.x >= min.x && low.y <= max.y && high.y >= min.y
        });
        indices
    }
}

/// How many bins lie from `low` to `high`; none for an object with no extent.
fn cells(low: i32, high: i32) -> i64 {
    (i64::from(high) - i64::from(low) + 1).max(0)
}
