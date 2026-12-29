//! Curves as binary numbers.
//!
//! A curve is cut into blocks, so a page that is zoomed in loads only what it
//! shows. A long one also gets coarser copies that keep the lowest and highest
//! value of each group, so a page draws all of it from a few thousand numbers
//! and no peak is lost.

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

/// Adds columns that share an x. Every column must be as long as `x`.
///
/// Infinite values and gaps (NaN) are kept.
pub fn write(packer: &mut Packer, x: &[f64], columns: &[&[f64]]) -> Result<Data, PageError> {
    let wrong = |why| PageError::Invalid {
        at: "curve".into(),
        why,
    };
    if columns.iter().any(|column| column.len() != x.len()) {
        return Err(wrong("its columns differ in length"));
    }
    let length = u32::try_from(x.len()).map_err(|_| wrong("it has too many samples"))?;
    let order = order(x);
    let mut data = Data {
        length,
        order,
        x: Vec::new(),
        columns: vec![Vec::new(); columns.len()],
        levels: Vec::new(),
    };
    for start in (0..x.len()).step_by(BLOCK as usize) {
        let range = start..x.len().min(start + BLOCK as usize);
        let mut file = Writer::new(packer);
        data.x
            .push(file.block(x[range.clone()].iter().flat_map(|v| v.to_le_bytes()))?);
        for (column, blocks) in columns.iter().zip(&mut data.columns) {
            blocks.push(file.block(column[range.clone()].iter().flat_map(|v| v.to_le_bytes()))?);
        }
        file.close()?;
    }
    if order == Order::Free || length <= BLOCK {
        return Ok(data);
    }
    let mut every = 1;
    while length.div_ceil(every) > COARSEST {
        every *= STEP;
        let group = every as usize;
        let mut level = Coarse {
            every,
            x: Vec::new(),
            columns: vec![Vec::new(); columns.len()],
        };
        for start in (0..x.len()).step_by(BLOCK as usize * group) {
            let range = start..x.len().min(start + BLOCK as usize * group);
            let mut file = Writer::new(packer);
            let first = x[range.clone()].iter().step_by(group);
            level
                .x
                .push(file.block(first.flat_map(|v| v.to_le_bytes()))?);
            for (column, blocks) in columns.iter().zip(&mut level.columns) {
                let pairs = column[range.clone()].chunks(group).flat_map(|chunk| {
                    let [low, high] = extent(chunk);
                    low.to_le_bytes().into_iter().chain(high.to_le_bytes())
                });
                blocks.push(file.block(pairs)?);
            }
            file.close()?;
        }
        data.levels.push(level);
    }
    Ok(data)
}

/// The direction of x. Repeated values are allowed, as at a step in time.
fn order(x: &[f64]) -> Order {
    if x.iter().any(|v| !v.is_finite()) {
        Order::Free
    } else if x.is_sorted() {
        Order::Rising
    } else if x.is_sorted_by(|a, b| a >= b) {
        Order::Falling
    } else {
        Order::Free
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

/// Collects blocks into files of a few megabytes.
struct Writer<'a> {
    packer: &'a mut Packer,
    bytes: Vec<u8>,
}

impl<'a> Writer<'a> {
    fn new(packer: &'a mut Packer) -> Self {
        Self {
            packer,
            bytes: Vec::new(),
        }
    }

    fn block(&mut self, bytes: impl Iterator<Item = u8>) -> Result<Block, PageError> {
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
