//! A series kept as its changes: a signal that holds each value over many rows of its axis, as a
//! digital signal read from a dump does. Its memory follows the changes and not the rows, and a
//! view of any length is drawn from the changes in it.

use std::borrow::Cow;
use std::ops::Range;

use super::values::{ColumnTile, WaveformValues};
use crate::sampling::SampleInterpolation;

/// A series of `rows` samples that changes at some of them and holds its value between.
#[derive(Debug, Clone, PartialEq)]
pub struct SampleChanges {
    rows: usize,
    /// The rows it changes at, ascending, the first being row 0.
    at: Vec<usize>,
    /// The value it takes at each.
    values: Vec<f64>,
}

impl SampleChanges {
    /// The series that takes `values[i]` at row `at[i]` and holds it until the next. Refused
    /// when the rows do not start at 0, do not ascend or reach past the last, or when a value is
    /// infinite; an unavailable value is NaN.
    pub fn new(rows: usize, at: Vec<usize>, values: Vec<f64>) -> Result<Self, String> {
        if at.len() != values.len() {
            return Err(format!(
                "a series of {} changes states {} values",
                at.len(),
                values.len()
            ));
        }
        if at.first() != Some(&0) {
            return Err("a series kept as its changes states no value at its first row".to_owned());
        }
        if !at.is_sorted_by(|before, after| before < after) {
            return Err("the changes of a series are not in the order of their rows".to_owned());
        }
        if at.last().is_some_and(|last| *last >= rows) {
            return Err(format!("a series of {rows} rows changes past its last"));
        }
        if values.iter().any(|value| value.is_infinite()) {
            return Err("a series kept as its changes holds an infinite value".to_owned());
        }
        Ok(Self { rows, at, values })
    }

    /// The samples the series stands for.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The rows it changes at.
    pub fn at(&self) -> &[usize] {
        &self.at
    }

    /// The value it takes at each of [`Self::at`].
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    /// The bytes the changes hold.
    pub fn bytes(&self) -> u64 {
        (std::mem::size_of_val(self.at.as_slice()) + std::mem::size_of_val(self.values.as_slice()))
            as u64
    }

    /// The change whose value row `row` holds.
    fn holding(&self, row: usize) -> usize {
        self.at.partition_point(|at| *at <= row).saturating_sub(1)
    }

    /// The samples from row `first` on, into `out`.
    pub(super) fn read(&self, first: usize, out: &mut [f64]) {
        let end = first + out.len();
        let mut change = self.holding(first);
        let mut row = first;
        while row < end {
            let next = self.at.get(change + 1).map_or(end, |next| (*next).min(end));
            out[row - first..next - first].fill(self.values[change]);
            row = next;
            change += 1;
        }
    }

    /// The digest that identifies the series: of its changes, those that repeat the value before
    /// them left out, with each signed zero written as zero and each NaN as the one quiet NaN.
    /// It is told apart from the digest of a column's samples by the words it starts from.
    pub(super) fn digest(&self) -> [u8; 32] {
        use sha2::Digest as _;
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"rspice samples kept as changes\0");
        hasher.update((self.rows as u64).to_le_bytes());
        let mut before = None;
        for (&at, &value) in self.at.iter().zip(&self.values) {
            let bits = super::values::canonical_bits(value);
            if before != Some(bits) {
                hasher.update((at as u64).to_le_bytes());
                hasher.update(bits.to_le_bytes());
                before = Some(bits);
            }
        }
        hasher.finalize().into()
    }

    /// Whether both stand for the same samples, an unavailable one being the same absence as
    /// another.
    pub(super) fn same_samples(&self, other: &Self) -> bool {
        fn distinct(changes: &SampleChanges) -> impl Iterator<Item = (usize, f64)> + '_ {
            let mut before: Option<f64> = None;
            let changes = changes
                .at
                .iter()
                .copied()
                .zip(changes.values.iter().copied());
            changes.filter(move |&(_, value)| {
                let repeats = before
                    .is_some_and(|before| before == value || before.is_nan() && value.is_nan());
                before = Some(value);
                !repeats
            })
        }
        self.rows == other.rows
            && distinct(self)
                .map(|(at, _)| at)
                .eq(distinct(other).map(|(at, _)| at))
            && distinct(self)
                .zip(distinct(other))
                .all(|((_, left), (_, right))| left == right || left.is_nan() && right.is_nan())
    }

    /// The tile of the series over `x` in `x0 ..= x1` at `pixels` pixels, evenly in log10 x when
    /// `log`, as [`WaveformValues::tile_over`] and [`WaveformValues::log_tile_over`] give one: its
    /// rows while there are at most two per pixel, and past that the least and greatest value of
    /// each pixel. `None` when the axis cannot be read.
    pub(super) fn tile<A: AxisRows + ?Sized>(
        &self,
        x: &A,
        log: bool,
        (x0, x1): (f64, f64),
        pixels: usize,
    ) -> Option<ColumnTile> {
        if x.rows() != self.rows {
            return None;
        }
        let first = x.first_not(|x| x < x0)?;
        let end = x.first_not(|x| x <= x1)?;
        let sample = |row: usize| Some((*x.read(row..row + 1)?.first()?, self.value(row)));
        if end - first <= pixels.saturating_mul(2) {
            let mut y = vec![0.0; end - first];
            self.read(first, &mut y);
            return Some(ColumnTile::Samples {
                x: x.read(first..end)?.into_owned(),
                y,
                before: match first.checked_sub(1) {
                    Some(row) => Some(sample(row)?),
                    None => None,
                },
                after: match end < self.rows {
                    true => Some(sample(end)?),
                    false => None,
                },
            });
        }
        let scale = |x: f64| if log { x.log10() } else { x };
        let (u0, u1) = (scale(x0), scale(x1));
        let pixel =
            |x: f64| (((scale(x) - u0) / (u1 - u0) * pixels as f64) as usize).min(pixels - 1);
        let mut min = vec![f64::NAN; pixels];
        let mut max = vec![f64::NAN; pixels];
        let mut touched = vec![false; pixels];
        // Each stretch between two changes is one value over the pixels from its first row in
        // the view to its last.
        let changes = self.holding(first)..self.holding(end - 1) + 1;
        let stretches = changes.clone().map(|change| {
            let last = self.at.get(change + 1).map_or(end, |next| (*next).min(end));
            (self.at[change].max(first), last - 1)
        });
        let mut axis = AxisPicks::new(x, first..end, 2 * changes.len());
        for (change, (from, to)) in changes.zip(stretches) {
            let (from, to) = (pixel(axis.at(from)?), pixel(axis.at(to)?));
            let value = self.values[change];
            for pixel in from..=to {
                touched[pixel] = true;
                if !value.is_nan() {
                    min[pixel] = if min[pixel] <= value {
                        min[pixel]
                    } else {
                        value
                    };
                    max[pixel] = if max[pixel] >= value {
                        max[pixel]
                    } else {
                        value
                    };
                }
            }
        }
        Some(ColumnTile::Envelope { min, max, touched })
    }

    pub(super) fn value(&self, row: usize) -> f64 {
        self.values[self.holding(row)]
    }

    /// The value at `at` on the axis `x` by `interpolation`, read from up to two rows at or
    /// before it and up to two after. `None` when the axis cannot be read.
    pub(super) fn value_at<A: AxisRows + ?Sized>(
        &self,
        x: &A,
        at: f64,
        interpolation: SampleInterpolation,
    ) -> Option<f64> {
        if x.rows() != self.rows {
            return None;
        }
        let after = x.first_not(|x| x <= at)?;
        let (first, end) = (after.saturating_sub(2), (after + 2).min(self.rows));
        let mut y = vec![0.0; end - first];
        self.read(first, &mut y);
        let x = x.read(first..end)?;
        Some(crate::sampling::reading_at(&x, &y, at, interpolation))
    }
}

/// An axis whose rows ascend strictly, read a few rows at a time.
pub(super) trait AxisRows {
    fn rows(&self) -> usize;

    /// The first row `before` does not hold for, the rows it holds for coming first. `None` when
    /// a row cannot be read.
    fn first_not(&self, before: impl Fn(f64) -> bool) -> Option<usize>;

    /// The rows `range`, or `None` when they cannot be read.
    fn read(&self, range: Range<usize>) -> Option<Cow<'_, [f64]>>;
}

impl AxisRows for [f64] {
    fn rows(&self) -> usize {
        self.len()
    }

    fn first_not(&self, before: impl Fn(f64) -> bool) -> Option<usize> {
        Some(self.partition_point(|x| before(*x)))
    }

    fn read(&self, range: Range<usize>) -> Option<Cow<'_, [f64]>> {
        self.get(range).map(Cow::Borrowed)
    }
}

impl AxisRows for WaveformValues {
    fn rows(&self) -> usize {
        self.len()
    }

    fn first_not(&self, before: impl Fn(f64) -> bool) -> Option<usize> {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if before(*self.read_range(middle..middle + 1).ok()?.first()?) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Some(low)
    }

    fn read(&self, range: Range<usize>) -> Option<Cow<'_, [f64]>> {
        self.read_range(range).ok()
    }
}

/// Rows of an axis read in ascending order: each on its own when they are few among the rows
/// they lie in, and otherwise from blocks of those rows read once each.
struct AxisPicks<'a, A: ?Sized> {
    x: &'a A,
    end: usize,
    block: Cow<'a, [f64]>,
    start: usize,
    length: usize,
}

/// The rows a store decodes to read one.
const DECODED_TOGETHER: usize = 256;

impl<'a, A: AxisRows + ?Sized> AxisPicks<'a, A> {
    fn new(x: &'a A, rows: Range<usize>, picks: usize) -> Self {
        let few = picks.saturating_mul(DECODED_TOGETHER) < rows.len();
        Self {
            x,
            end: rows.end,
            block: Cow::Borrowed(&[]),
            start: 0,
            length: if few { 1 } else { super::values::BLOCK_SAMPLES },
        }
    }

    fn at(&mut self, row: usize) -> Option<f64> {
        if !(self.start..self.start + self.block.len()).contains(&row) {
            self.block = self.x.read(row..(row + self.length).min(self.end))?;
            self.start = row;
        }
        self.block.get(row - self.start).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same series kept as its changes and as its samples, over the axis `x`.
    fn series(x: &[f64]) -> (SampleChanges, Vec<f64>) {
        let at: Vec<usize> = (0..x.len())
            .filter(|row| (row * row).is_multiple_of(7) || row % 31 < 2)
            .collect();
        let values: Vec<f64> = at
            .iter()
            .map(|row| {
                if row % 5 == 3 {
                    f64::NAN
                } else {
                    (row % 4) as f64
                }
            })
            .collect();
        let samples = (0..x.len())
            .map(|row| values[at.iter().rposition(|at| *at <= row).unwrap()])
            .collect();
        (SampleChanges::new(x.len(), at, values).unwrap(), samples)
    }

    fn same(left: &[f64], right: &[f64]) -> bool {
        super::super::retained::samples_equal(left, right)
    }

    #[test]
    fn a_series_kept_as_its_changes_reads_as_its_samples() {
        let x: Vec<f64> = (0..200).map(|row| 1.0 + (row * row) as f64).collect();
        let (changes, samples) = series(&x);
        let kept = WaveformValues::from(changes);
        assert_eq!(kept.len(), samples.len());
        assert!(kept.in_memory().is_none());
        for range in [0..200, 0..1, 7..8, 13..140, 199..200, 60..60] {
            assert!(same(
                &kept.read_range(range.clone()).unwrap(),
                &samples[range]
            ));
        }
        assert!(same(&kept.samples(..).collect::<Vec<_>>(), &samples));
        assert_eq!(kept.sample(63).unwrap().to_bits(), samples[63].to_bits());
        assert_eq!(kept.sample(200), None);
        assert!(kept.same_samples(&WaveformValues::from(samples.clone())));
        // A change that repeats the value before it stands for the same samples.
        let once = SampleChanges::new(4, vec![0, 2], vec![1.0, 0.0]).unwrap();
        let twice = SampleChanges::new(4, vec![0, 1, 2], vec![1.0, 1.0, 0.0]).unwrap();
        let (once, twice) = (WaveformValues::from(once), WaveformValues::from(twice));
        assert_eq!(once.samples_identity(), twice.samples_identity());
        assert!(once.same_samples(&twice));
        for (rows, at, values) in [
            (3, vec![1], vec![0.0]),
            (3, vec![0, 3], vec![0.0, 1.0]),
            (3, vec![0, 2, 2], vec![0.0, 1.0, 0.0]),
            (3, vec![0], vec![f64::INFINITY]),
            (3, vec![0, 1], vec![0.0]),
            (0, vec![], vec![]),
        ] {
            assert!(SampleChanges::new(rows, at, values).is_err());
        }
    }

    /// A view's pixels hold the least and greatest sample of the rows in them, whether the axis
    /// is read row by row or whole, and a view of few rows is those rows.
    #[test]
    fn a_view_of_changes_shows_what_the_samples_show() {
        let x: Vec<f64> = (0..5_000).map(|row| 1.0 + row as f64 * 0.5).collect();
        let (changes, samples) = series(&x);
        for (log, x0, x1) in [
            (false, 1.0, 2_500.5),
            (false, 90.2, 1_201.7),
            (true, 3.3, 2_400.0),
        ] {
            const PIXELS: usize = 40;
            let tile = changes.tile(x.as_slice(), log, (x0, x1), PIXELS).unwrap();
            let read = changes
                .tile(&WaveformValues::from(x.clone()), log, (x0, x1), PIXELS)
                .unwrap();
            let ColumnTile::Envelope { min, max, touched } = tile else {
                panic!("a view of many rows is an envelope");
            };
            let ColumnTile::Envelope { min: least, .. } = read else {
                panic!("a view of many rows is an envelope");
            };
            assert!(same(&least, &min));
            let scale = |x: f64| if log { x.log10() } else { x };
            let pixel = |x: f64| {
                let place = (scale(x) - scale(x0)) / (scale(x1) - scale(x0));
                ((place * PIXELS as f64) as usize).min(PIXELS - 1)
            };
            for at in 0..PIXELS {
                let rows = (0..x.len()).filter(|&row| x[row] >= x0 && x[row] <= x1);
                let held: Vec<f64> = rows
                    .filter(|&row| pixel(x[row]) == at)
                    .map(|row| samples[row])
                    .collect();
                // A pixel between two rows of one stretch shows the value the stretch holds.
                if held.is_empty() {
                    assert_eq!(min[at].to_bits(), max[at].to_bits());
                    continue;
                }
                assert!(touched[at]);
                let least = held.iter().copied().fold(f64::NAN, f64::min);
                let greatest = held.iter().copied().fold(f64::NAN, f64::max);
                assert!(same(&[min[at], max[at]], &[least, greatest]), "pixel {at}");
            }
        }
        let tile = changes.tile(x.as_slice(), false, (10.2, 14.0), 40).unwrap();
        let rows = 19..27;
        assert_eq!(
            tile,
            ColumnTile::Samples {
                x: x[rows.clone()].to_vec(),
                y: samples[rows].to_vec(),
                before: Some((x[18], samples[18])),
                after: Some((x[27], samples[27])),
            }
        );
        let between = changes.value_at(x.as_slice(), 11.25, SampleInterpolation::Linear);
        assert_eq!(between, Some((samples[20] + samples[21]) / 2.0));
        assert_eq!((samples[20], samples[21]), (2.0, 1.0));
    }

    /// The axis of a run whose store answers no read at once, as a browser's page finds it, and
    /// the service that reads it for the page: only the axis is asked for.
    #[cfg(feature = "test-support")]
    struct Page {
        rows: Vec<f64>,
        arrived: std::sync::atomic::AtomicBool,
    }

    #[cfg(feature = "test-support")]
    impl super::super::ColumnSource for Page {
        fn name(&self) -> &str {
            "x"
        }

        fn store(&self) -> String {
            "run.rsr".to_owned()
        }

        fn rows(&self) -> u64 {
            self.rows.len() as u64
        }

        fn read(&self, _first: u64, _out: &mut [f64]) -> Result<(), String> {
            Err(super::super::PENDING_READ.to_owned())
        }

        fn ascending(&self) -> bool {
            true
        }
    }

    #[cfg(feature = "test-support")]
    impl super::super::ReadService for Page {
        fn request(
            &self,
            _run: u64,
            values: &WaveformValues,
            _x: &WaveformValues,
            _read: super::super::Read,
        ) -> Option<super::super::ReadValue> {
            assert!(values.is_ascending_axis(), "only the axis is stored");
            self.arrived
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(|| super::super::ReadValue::Samples(self.rows.clone().into()))
        }
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn changes_wait_for_a_stored_axis_and_draw_once_it_has_arrived() {
        use super::super::{Fetched, StoredWindow, WindowLead, read_through};
        let rows: Vec<f64> = (0..5_000).map(|row| row as f64).collect();
        let (changes, samples) = series(&rows);
        let y = WaveformValues::from(changes.clone());
        let page = std::sync::Arc::new(Page {
            rows: rows.clone(),
            arrived: std::sync::atomic::AtomicBool::new(false),
        });
        let window = StoredWindow {
            first: 0,
            rows: rows.len() as u64,
            lead: WindowLead::None,
        };
        let x = WaveformValues::stored(page.clone(), window).unwrap();
        // The service of a thread is never let go of, so the test's is leaked.
        let service: &'static Page = Box::leak(Box::new(Page {
            rows: rows.clone(),
            arrived: std::sync::atomic::AtomicBool::new(false),
        }));
        read_through(service, || {
            let linear = SampleInterpolation::Linear;
            assert!(matches!(
                y.fetch_tile(&x, false, 10.0, 4_000.0, 50),
                Fetched::Pending
            ));
            assert!(y.sample_at(&x, 21.0, linear).is_nan());
            // What a view spans while its axis is on its way is what the whole series spans.
            let whole = y.extent_over(&x, None).unwrap();
            assert_eq!((whole.min, whole.max, whole.min_positive), (0.0, 3.0, 1.0));
            assert_eq!(y.extent_over(&x, Some((21.0, 27.0))), Some(whole));
            service
                .arrived
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let Fetched::Ready(view) = y.fetch_tile(&x, false, 10.0, 4_000.0, 50) else {
                panic!("the axis has arrived");
            };
            assert!(view.exact);
            let drawn = changes.tile(rows.as_slice(), false, (10.0, 4_000.0), 50);
            assert_eq!(
                format!("{:?}", Some(&*view.tile)),
                format!("{:?}", drawn.as_ref())
            );
            assert_eq!(y.sample_at(&x, 21.0, linear), samples[21]);
        });
    }
}
