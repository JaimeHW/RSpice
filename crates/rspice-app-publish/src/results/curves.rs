//! Writes samples into a page, a block at a time from wherever they are kept.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use rspice_publication::check::{MAX_PAGE_BYTES, PageError};
use rspice_publication::format::{Axis, Colour, Data, PictureLine};
use rspice_publication::numbers::Curves;
use rspice_results::plot_axis::XScale;
use rspice_results::waveform::SharedWaveformValues;

use super::{Progress, Writer};
use crate::BuildError;

/// A curve that is drawn over `x`.
pub(crate) type Column = SharedWaveformValues;

/// The data of one figure, with every x written once for the columns that
/// share it.
#[derive(Default)]
pub(crate) struct Sheaves {
    sheaves: Vec<Sheaf>,
    by_x: HashMap<Samples, usize>,
}

struct Sheaf {
    x: Column,
    columns: Vec<Column>,
    by_y: HashMap<Samples, u32>,
}

/// Which samples a column is, without reading them.
#[derive(PartialEq, Eq, Hash)]
enum Samples {
    Memory(usize, usize),
    Stored(usize, String),
}

impl Samples {
    fn of(column: &Column) -> Self {
        match column.stored_window() {
            Some((source, window)) => Self::Stored(
                std::sync::Arc::as_ptr(source).cast::<()>() as usize,
                format!("{window:?}"),
            ),
            None => {
                let held = column.in_memory().unwrap_or_default();
                Self::Memory(held.as_ptr() as usize, held.len())
            }
        }
    }
}

impl Sheaves {
    /// Adds a curve. The answer is where it is: the data and its column.
    /// `None` for a curve with no samples, or with no y for each x.
    pub fn add(&mut self, x: &Column, y: &Column) -> Option<(u32, u32)> {
        if x.is_empty() || x.len() != y.len() {
            return None;
        }
        let index = *self.by_x.entry(Samples::of(x)).or_insert_with(|| {
            self.sheaves.push(Sheaf {
                x: x.clone(),
                columns: Vec::new(),
                by_y: HashMap::new(),
            });
            self.sheaves.len() - 1
        });
        let sheaf = &mut self.sheaves[index];
        let column = *sheaf.by_y.entry(Samples::of(y)).or_insert_with(|| {
            sheaf.columns.push(y.clone());
            sheaf.columns.len() as u32 - 1
        });
        Some((index as u32, column))
    }

    pub fn write(&self, out: &mut Writer<'_>) -> Result<Vec<Data>, BuildError> {
        let sheaves = self.sheaves.iter();
        out.curves(sheaves.map(|sheaf| (&sheaf.x, sheaf.columns.as_slice())))
    }
}

impl Writer<'_> {
    /// Writes columns that share an x.
    pub fn columns(&mut self, x: &Column, columns: &[Column]) -> Result<Data, BuildError> {
        let mut curves = Curves::new(&mut self.packer);
        let data = add(&mut curves, &self.progress, x, columns)?;
        curves.finish()?;
        Ok(data)
    }

    /// Writes the curves of one figure, each an x and the columns over it.
    pub fn curves<'c>(
        &mut self,
        sheaves: impl Iterator<Item = (&'c Column, &'c [Column])>,
    ) -> Result<Vec<Data>, BuildError> {
        let mut curves = Curves::new(&mut self.packer);
        let data = sheaves
            .map(|(x, columns)| add(&mut curves, &self.progress, x, columns))
            .collect::<Result<_, _>>()?;
        curves.finish()?;
        Ok(data)
    }
}

fn add(
    curves: &mut Curves<'_>,
    progress: &Progress,
    x: &Column,
    columns: &[Column],
) -> Result<Data, BuildError> {
    // A page that cannot fit is refused before its samples are read.
    let bytes = (x.len() as u64) * 8 * (columns.len() as u64 + 1);
    let size = curves.size() + bytes;
    if size > MAX_PAGE_BYTES {
        return Err(BuildError::Page(PageError::PageTooLarge { size }));
    }
    let mut failure = None;
    let read = |column: Option<usize>, range: Range<usize>| -> Result<Cow<'_, [f64]>, _> {
        let values = column.map_or(x, |column| &columns[column]);
        if progress.is_cancelled() {
            failure = Some(BuildError::Cancelled);
        } else {
            progress.advance(range.len() as u64);
            match values.read_range(range) {
                Ok(values) => return Ok(values),
                Err(error) => failure = Some(BuildError::Samples(error.to_string())),
            }
        }
        Err(PageError::Unreadable(String::new()))
    };
    curves
        .add(x.len(), columns.len(), read)
        .map_err(|error| failure.take().unwrap_or(BuildError::Page(error)))
}

/// How many points across a small picture has.
const ACROSS: usize = 64;

/// The small picture of a figure: its first curves, in one frame.
#[derive(Default)]
pub(crate) struct Picture {
    lines: Vec<(Colour, Vec<[f64; 2]>)>,
}

/// More lines than this cannot be told apart in a picture this small.
const PICTURE_LINES: usize = 12;

impl Picture {
    /// Adds a curve by reading a few samples of it.
    pub fn line(&mut self, colour: Colour, x: &Column, y: &Column, scale: XScale) {
        if self.lines.len() >= PICTURE_LINES {
            return;
        }
        let length = x.len().min(y.len());
        let step = length.div_ceil(ACROSS * 2).max(1);
        let points = (0..length)
            .step_by(step)
            .chain(length.checked_sub(1))
            .filter_map(|index| {
                let x = x.sample(index)?;
                let x = match scale {
                    XScale::Log10 => x.log10(),
                    XScale::Linear => x,
                };
                Some([x, y.sample(index)?])
            })
            .filter(|point| point.iter().all(|value| value.is_finite()))
            .collect();
        self.points(colour, points);
    }

    /// Adds a line through points that are worked out already.
    pub fn points(&mut self, colour: Colour, points: Vec<[f64; 2]>) {
        if self.lines.len() < PICTURE_LINES && points.len() > 1 {
            self.lines.push((colour, points));
        }
    }

    /// The lines scaled to one frame: across all of them, and up and down
    /// each strip's own, as a strip is.
    pub fn draw(self) -> Vec<PictureLine> {
        let all = || self.lines.iter().flat_map(|line| &line.1);
        let Some(frame) = Frame::around(all()) else {
            return Vec::new();
        };
        self.lines
            .iter()
            .map(|(colour, points)| PictureLine {
                colour: *colour,
                points: points.iter().map(|point| frame.place(*point)).collect(),
            })
            .collect()
    }
}

struct Frame {
    from: [f64; 2],
    to: [f64; 2],
}

impl Frame {
    fn around<'a>(points: impl Iterator<Item = &'a [f64; 2]>) -> Option<Self> {
        points.fold(None, |frame: Option<Self>, point| {
            let mut frame = frame.unwrap_or(Self {
                from: *point,
                to: *point,
            });
            for (axis, value) in point.iter().enumerate() {
                frame.from[axis] = frame.from[axis].min(*value);
                frame.to[axis] = frame.to[axis].max(*value);
            }
            Some(frame)
        })
    }

    fn place(&self, point: [f64; 2]) -> [u8; 2] {
        let at = |axis: usize| {
            let span = self.to[axis] - self.from[axis];
            if span > 0.0 {
                (point[axis] - self.from[axis]) / span
            } else {
                0.5
            }
        };
        // Room above and below, so a flat top is not cut by the frame.
        [
            (at(0) * 255.0).round() as u8,
            ((1.0 - at(1)) * 215.0 + 20.0).round() as u8,
        ]
    }
}

pub(crate) fn colour(colour: egui::Color32) -> Colour {
    Colour([colour.r(), colour.g(), colour.b()])
}

/// An axis; one without a name takes the name of what its unit measures.
pub(crate) fn axis(name: &str, unit: &str, scale: XScale, range: Option<(f64, f64)>) -> Axis {
    Axis {
        name: match name.trim() {
            "" => quantity(unit).to_owned(),
            name => name.to_owned(),
        },
        unit: unit.to_owned(),
        log: scale == XScale::Log10,
        range: range
            .filter(|(from, to)| from.is_finite() && to.is_finite() && from < to)
            .map(|(from, to)| [from, to]),
    }
}

/// What is measured in `unit`, or nothing for a unit that says too little.
fn quantity(unit: &str) -> &'static str {
    match unit {
        "V" => "Voltage",
        "A" => "Current",
        "W" => "Power",
        "\u{3a9}" => "Impedance",
        "S" => "Admittance",
        "F" => "Capacitance",
        "H" => "Inductance",
        "C" => "Charge",
        "s" => "Time",
        "Hz" => "Frequency",
        "\u{b0}C" => "Temperature",
        "\u{b0}" | "rad" => "Phase",
        "%" => "Share",
        "dBc/Hz" => "Phase noise",
        unit if unit.starts_with("dB") => "Level",
        unit if unit.ends_with("/Hz") || unit.ends_with("/\u{221a}Hz") => "Noise density",
        _ => "",
    }
}
