//! The samples of a line that a drawing a number of columns wide shows.

/// The indices of `points` a drawing `columns` columns wide over x in
/// `x0 ..= x1` shows: in each column the first, least, greatest and last
/// sample, in their order, so the line between two columns runs exactly as
/// it would through every sample.
///
/// The points are taken in the order the line runs through them, whichever
/// way that is: a sweep that falls, or one that turns round and comes back,
/// starts a column afresh each time it enters it. A point whose y is NaN is
/// kept, since it is the gap the line breaks at. Points left and right of the
/// window keep their own extremes, which is what a line clipped at the
/// window's edge needs.
#[must_use]
pub fn column_extremes(points: &[(f64, f64)], x0: f64, x1: f64, columns: usize) -> Vec<usize> {
    let span = x1 - x0;
    if points.len() <= 4 || columns == 0 || !(span.is_finite() && span > 0.0) {
        return (0..points.len()).collect();
    }
    let scale = columns as f64 / span;
    let column_of = |x: f64| -> i64 {
        if x < x0 {
            -1
        } else if x > x1 {
            columns as i64
        } else {
            (((x - x0) * scale) as i64).min(columns as i64 - 1)
        }
    };
    let mut kept = Vec::with_capacity(points.len().min(4 * columns + 8));
    let mut bucket: Option<Bucket> = None;
    for (index, &(x, y)) in points.iter().enumerate() {
        if y.is_nan() {
            if let Some(open) = bucket.take() {
                open.flush(&mut kept);
            }
            kept.push(index);
            continue;
        }
        let column = column_of(x);
        match &mut bucket {
            Some(open) if open.column == column => open.take(index, y),
            _ => {
                if let Some(open) = bucket.replace(Bucket::new(column, index, y)) {
                    open.flush(&mut kept);
                }
            }
        }
    }
    if let Some(open) = bucket {
        open.flush(&mut kept);
    }
    kept
}

/// One column's first, least, greatest and last sample.
struct Bucket {
    column: i64,
    first: usize,
    least: (usize, f64),
    greatest: (usize, f64),
    last: usize,
}

impl Bucket {
    fn new(column: i64, index: usize, y: f64) -> Self {
        Self {
            column,
            first: index,
            least: (index, y),
            greatest: (index, y),
            last: index,
        }
    }

    fn take(&mut self, index: usize, y: f64) {
        if y < self.least.1 {
            self.least = (index, y);
        }
        if y > self.greatest.1 {
            self.greatest = (index, y);
        }
        self.last = index;
    }

    fn flush(self, kept: &mut Vec<usize>) {
        let mut indices = [self.first, self.least.0, self.greatest.0, self.last];
        indices.sort_unstable();
        let mut previous = None;
        for index in indices {
            if previous != Some(index) {
                kept.push(index);
                previous = Some(index);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A column keeps its first, least, greatest and last sample, in order,
    /// and nothing else: a million samples over a page are a few per column,
    /// whether the line runs up the axis or down it.
    #[test]
    fn a_dense_trace_keeps_four_samples_a_column_in_their_order() {
        let rising = (0..1_000_000)
            .map(|index| {
                let x = f64::from(index) / 1.0e6;
                (x, (x * 7919.0).sin())
            })
            .collect::<Vec<_>>();
        let falling = rising.iter().rev().copied().collect::<Vec<_>>();
        for points in [rising, falling] {
            let kept = column_extremes(&points, 0.0, 1.0, 1_000);
            assert!(kept.len() <= 4 * 1_000, "{} kept", kept.len());
            assert!(kept.windows(2).all(|pair| pair[0] < pair[1]));
            let column = |index: usize| (points[index].0 * 1_000.0) as usize;
            for at in [0, 499, 999] {
                let inside = kept.iter().filter(|&&index| column(index) == at);
                let least = inside
                    .clone()
                    .map(|&index| points[index].1)
                    .fold(f64::INFINITY, f64::min);
                let truth = points
                    .iter()
                    .filter(|point| (point.0 * 1_000.0) as usize == at)
                    .map(|point| point.1)
                    .fold(f64::INFINITY, f64::min);
                assert_eq!(least, truth, "column {at} keeps its least sample");
            }
        }
    }

    /// A gap stays a gap, and a fold is not merged into the one before it.
    #[test]
    fn a_gap_and_a_fold_each_survive_the_columns() {
        let mut points = (0..100)
            .map(|index| (f64::from(index), f64::from(index)))
            .collect::<Vec<_>>();
        points.push((100.0, f64::NAN));
        points.extend((0..100).map(|index| (f64::from(index), -f64::from(index))));
        let kept = column_extremes(&points, 0.0, 100.0, 10);
        assert!(kept.contains(&100), "the unavailable sample is kept");
        assert!(kept.contains(&101), "the fold starts its own columns");
        assert!(kept.contains(&200), "the fold ends on its own last sample");
    }
}
