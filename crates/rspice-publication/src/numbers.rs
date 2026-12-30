//! Curves as binary numbers.
//!
//! A curve is cut into blocks, so a page that is zoomed in loads only what it
//! shows. A long one also gets coarser copies that keep the lowest and highest
//! value of each group, so a page draws all of it from a few thousand numbers
//! and no peak is lost.

use std::{borrow::Cow, ops::Range};

use crate::{
    check::PageError,
    format::{BLOCK, Block, Coarse, Data, FileKind, Order},
    pack::Packer,
};

/// Each coarser copy holds one entry for this many of the finer one.
const STEP: u32 = 16;
/// The coarsest copy has at most this many entries. A wide screen shows about
/// 4,000 points.
const COARSEST: u32 = 16_384;
/// A file of numbers is closed once it is this long, so a page with many
/// traces does not load all of them for one.
const FILE_BYTES: usize = 4 * 1024 * 1024;

/// How many times [`Curves::add`] reads each sample of a curve this long.
pub fn passes(length: usize) -> usize {
    match u32::try_from(length) {
        Ok(samples) if samples > BLOCK => 1 + coarser(samples).count(),
        _ => 1,
    }
}

/// How many samples one entry stands for, in each of the coarser copies.
fn coarser(samples: u32) -> impl Iterator<Item = u32> {
    let mut every = 1;
    std::iter::from_fn(move || {
        (samples.div_ceil(every) > COARSEST).then(|| {
            every *= STEP;
            every
        })
    })
}

/// Adds columns that share an x. Every column must be as long as `x`.
///
/// Infinite values and gaps (NaN) are kept.
pub async fn write(packer: &mut Packer, x: &[f64], columns: &[&[f64]]) -> Result<Data, PageError> {
    if columns.iter().any(|column| column.len() != x.len()) {
        return Err(wrong("its columns differ in length"));
    }
    let mut curves = Curves::new(packer);
    let data = curves
        .add(x.len(), columns.len(), async |column, range| {
            let values = match column {
                None => x,
                Some(column) => columns[column],
            };
            Ok(Cow::Borrowed(&values[range]))
        })
        .await?;
    curves.finish()?;
    Ok(data)
}

/// Writes the curves of one figure into files of a few megabytes.
///
/// Short curves share files, so a page does not ask for each run of a stepped
/// result by itself. Each block of a long one has files of its own.
pub struct Curves<'a> {
    packer: &'a mut Packer,
    bytes: Vec<u8>,
}

impl<'a> Curves<'a> {
    pub fn new(packer: &'a mut Packer) -> Self {
        Self {
            packer,
            bytes: Vec::new(),
        }
    }

    /// Bytes on the page so far, with those of these curves.
    pub fn size(&self) -> u64 {
        self.packer.size() + self.bytes.len() as u64
    }

    /// Adds `columns` columns of `length` samples that share an x.
    ///
    /// `read` gives a range of one column, or of x for `None`. It is asked for
    /// each range in turn, more than once for a long curve, so the samples
    /// need not all be in memory, and it can let other work go on in between.
    pub async fn add<'v>(
        &mut self,
        length: usize,
        columns: usize,
        mut read: impl AsyncFnMut(Option<usize>, Range<usize>) -> Result<Cow<'v, [f64]>, PageError>,
    ) -> Result<Data, PageError> {
        let samples = u32::try_from(length).map_err(|_| wrong("it has too many samples"))?;
        let is_short = samples <= BLOCK;
        if !is_short {
            self.close()?;
        }
        let mut data = Data {
            length: samples,
            order: Order::Free,
            x: Vec::new(),
            columns: vec![Vec::new(); columns],
            levels: Vec::new(),
        };
        let mut direction = Direction::default();
        for start in (0..length).step_by(BLOCK as usize) {
            let range = start..length.min(start + BLOCK as usize);
            let x = read(None, range.clone()).await?;
            direction.follow(&x);
            data.x
                .push(self.block(x.iter().flat_map(|v| v.to_le_bytes()))?);
            for (column, blocks) in data.columns.iter_mut().enumerate() {
                let values = read(Some(column), range.clone()).await?;
                blocks.push(self.block(values.iter().flat_map(|v| v.to_le_bytes()))?);
            }
            if !is_short {
                self.close()?;
            }
        }
        data.order = direction.order();
        if data.order == Order::Free || is_short {
            return Ok(data);
        }
        for every in coarser(samples) {
            let mut level = Coarse {
                every,
                x: Vec::new(),
                columns: vec![Vec::new(); columns],
            };
            let group = every as usize;
            for start in (0..length).step_by(BLOCK as usize * group) {
                let end = length.min(start + BLOCK as usize * group);
                // A block of samples is a whole number of groups, so no group
                // is cut by reading one block at a time.
                let blocks = || {
                    (start..end)
                        .step_by(BLOCK as usize)
                        .map(move |from| from..end.min(from + BLOCK as usize))
                };
                let mut bytes = Vec::new();
                for range in blocks() {
                    let x = read(None, range).await?;
                    bytes.extend(x.iter().step_by(group).flat_map(|v| v.to_le_bytes()));
                }
                level.x.push(self.block(bytes)?);
                for (column, coarse) in level.columns.iter_mut().enumerate() {
                    let mut bytes = Vec::new();
                    for range in blocks() {
                        for chunk in read(Some(column), range).await?.chunks(group) {
                            let [low, high] = extent(chunk);
                            bytes.extend(low.to_le_bytes());
                            bytes.extend(high.to_le_bytes());
                        }
                    }
                    coarse.push(self.block(bytes)?);
                }
                self.close()?;
            }
            data.levels.push(level);
        }
        Ok(data)
    }

    /// Completes the last file. The curves can be read from then on.
    pub fn finish(mut self) -> Result<(), PageError> {
        self.close()
    }

    fn block(&mut self, bytes: impl IntoIterator<Item = u8>) -> Result<Block, PageError> {
        if self.bytes.len() >= FILE_BYTES {
            self.close()?;
        }
        let at = self.bytes.len() as u32;
        self.bytes.extend(bytes);
        Ok(Block {
            // The file gets the next free index when it is closed.
            file: self.packer.next(),
            at,
        })
    }

    fn close(&mut self) -> Result<(), PageError> {
        if !self.bytes.is_empty() {
            self.packer
                .add_new(FileKind::Numbers, &std::mem::take(&mut self.bytes))?;
        }
        Ok(())
    }
}

fn wrong(why: &'static str) -> PageError {
    PageError::Invalid {
        at: "curve".into(),
        why,
    }
}

/// Which way x runs, as far as it was read. Repeated values are allowed, as
/// at a step in time.
struct Direction {
    last: Option<f64>,
    rising: bool,
    falling: bool,
}

impl Default for Direction {
    fn default() -> Self {
        Self {
            last: None,
            rising: true,
            falling: true,
        }
    }
}

impl Direction {
    fn follow(&mut self, x: &[f64]) {
        for &value in x {
            if !value.is_finite() {
                self.rising = false;
                self.falling = false;
            } else if let Some(last) = self.last {
                self.rising &= value >= last;
                self.falling &= value <= last;
            }
            self.last = Some(value);
        }
    }

    fn order(&self) -> Order {
        match (self.rising, self.falling) {
            (true, _) => Order::Rising,
            (false, true) => Order::Falling,
            (false, false) => Order::Free,
        }
    }
}

/// The lowest and highest finite value, widened to `f32` so that the exact
/// values lie between them.
fn extent(values: &[f64]) -> [f32; 2] {
    let (low, high) = values
        .iter()
        .filter(|v| v.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), &v| {
            (low.min(v), high.max(v))
        });
    if low > high {
        return [f32::NAN; 2];
    }
    let (mut below, mut above) = (low as f32, high as f32);
    if f64::from(below) > low {
        below = below.next_down();
    }
    if f64::from(above) < high {
        above = above.next_up();
    }
    [
        below.clamp(f32::MIN, f32::MAX),
        above.clamp(f32::MIN, f32::MAX),
    ]
}
