//! A PWL table's own points, inline or read from a file, as the source plays
//! them.
//!
//! A table is data, not a shape with a period, and a grid laid over it reads
//! whichever rows the grid lands on: a hundred-thousand-row capture drawn from
//! four thousand grid points misses a glitch one row wide. So a table is drawn
//! from its own points: every point in the window is a vertex where the window
//! can carry them, and where it cannot, each column states the lowest and
//! highest point inside it. Between two points a table is a straight line, so
//! a column's extremes are exactly its points' extremes and the level at its
//! two edges, and nothing is missed.
//!
//! A file is read by the engine's own loader and scaled as the card scales
//! it, as the run reads it, and remembered as the table stands (a file's
//! length and modified time, or the generation of a table kept in the
//! engine's memory), so a preview asking every frame reads it once. The parse
//! is the one every reader of the table shares, so a card that scales it
//! differently scales that parse rather than parsing the table again.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use rspice_core::netlist::SourceSpec;

/// One table, in table time, with how the source plays it.
#[derive(Debug, Clone)]
pub(super) struct Table {
    /// The points, in table time, scaled as the card scales them.
    points: Arc<Vec<(f64, f64)>>,
    /// The card's delay: table time zero plays at this source time.
    delay: f64,
    /// Where repetition starts after the last point, and how long one
    /// repeated pass is, in table time.
    repeat: Option<(f64, f64)>,
}

impl Table {
    /// The table `spec` plays, or `None` for a spec that is not a table.
    /// A file the engine's loader refuses is its refusal.
    pub(super) fn of(spec: &SourceSpec) -> Option<Result<Self, String>> {
        match spec {
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => {
                let first = points.first()?.0;
                let last = points.last()?.0;
                Some(Ok(Self {
                    points: Arc::new(points.clone()),
                    delay: *delay,
                    repeat: rspice_core::numerics::pwl_repeat_geometry(first, last, *repeat_from),
                }))
            }
            SourceSpec::PwlFile {
                path,
                time_scale,
                value_scale,
                time_offset,
                value_offset,
                delay,
                repeat_from,
                wav_channel,
            } => Some(
                read_file(
                    path,
                    [*time_scale, *value_scale, *time_offset, *value_offset],
                    *wav_channel,
                    *repeat_from,
                )
                .map(|(points, repeat)| Self {
                    points,
                    delay: *delay,
                    repeat,
                }),
            ),
            _ => None,
        }
    }

    /// How many points the table holds.
    pub(super) fn rows(&self) -> usize {
        self.points.len()
    }

    /// The first and last point's times, in table time.
    pub(super) fn time_range(&self) -> (f64, f64) {
        let first = self.points.first().map_or(0.0, |(time, _)| *time);
        let last = self.points.last().map_or(first, |(time, _)| *time);
        (first, last)
    }

    /// The lowest and highest level the table holds.
    pub(super) fn level_range(&self) -> (f64, f64) {
        self.points.iter().fold(
            (f64::INFINITY, f64::NEG_INFINITY),
            |(low, high), (_, value)| (low.min(*value), high.max(*value)),
        )
    }

    /// The source time the table's first pass ends at.
    pub(super) fn end(&self) -> f64 {
        self.delay + self.time_range().1
    }

    /// How long one repeated pass is, for a table that repeats.
    pub(super) fn repeated_pass(&self) -> Option<f64> {
        self.repeat.map(|(_, pass)| pass)
    }

    /// Every point the source plays inside `[from, to]`, in source time and
    /// in order, repeated passes included; stops early when `visit` says so.
    pub(super) fn points_between(
        &self,
        from: f64,
        to: f64,
        mut visit: impl FnMut(f64, f64) -> bool,
    ) {
        let points = self.points.as_slice();
        let pass = |offset: f64, from_time: f64, visit: &mut dyn FnMut(f64, f64) -> bool| {
            let ahead = points.partition_point(|(time, _)| offset + time < from);
            for (time, value) in &points[ahead..] {
                if *time < from_time {
                    continue;
                }
                let at = offset + time;
                if at > to {
                    return false;
                }
                if !visit(at, *value) {
                    return false;
                }
            }
            true
        };
        if !pass(self.delay, f64::NEG_INFINITY, &mut visit) {
            return;
        }
        let Some((start, period)) = self.repeat else {
            return;
        };
        let last = self.time_range().1;
        let mut cycle = ((from - self.delay - last) / period).floor().max(1.0);
        loop {
            let offset = self.delay + cycle * period;
            if offset + start > to || !offset.is_finite() {
                return;
            }
            if !pass(offset, start, &mut visit) {
                return;
            }
            cycle += 1.0;
        }
    }

    /// How many points the source plays inside `[from, to]`, counting no
    /// further than `budget`.
    pub(super) fn count_between(&self, from: f64, to: f64, budget: usize) -> usize {
        let mut count = 0;
        self.points_between(from, to, |_, _| {
            count += 1;
            count <= budget
        });
        count
    }

    /// The lowest and highest level the points inside `[from, to]` take; a
    /// pass the interval holds whole is read off the pass rather than point
    /// by point.
    pub(super) fn extremes_between(&self, from: f64, to: f64) -> Option<(f64, f64)> {
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        if let Some((start, period)) = self.repeat
            && to - from >= 2.0 * period
            && from >= self.delay + self.time_range().1
        {
            // Past the first pass the table repeats exactly, so an interval
            // holding a whole pass holds every level a pass takes.
            for (time, value) in self.points.iter() {
                if *time >= start {
                    low = low.min(*value);
                    high = high.max(*value);
                }
            }
        } else {
            self.points_between(from, to, |_, value| {
                low = low.min(value);
                high = high.max(value);
                true
            });
        }
        (low <= high).then_some((low, high))
    }
}

/// What a read table was read with: its path and the table there as it
/// stood, the card's scaling as bits, its channel and its repeat time.
type FileKey = (
    PathBuf,
    crate::simulation::table_route::TableStanding,
    [u64; 4],
    Option<u16>,
    Option<u64>,
);

type ReadTable = Result<(Arc<Vec<(f64, f64)>>, Option<(f64, f64)>), String>;

/// The points of the file `path` as the engine's loader reads them with the
/// card's scaling, and its repeat geometry.
fn read_file(
    path: &str,
    scaling: [f64; 4],
    channel: Option<u16>,
    repeat_from: Option<f64>,
) -> ReadTable {
    /// More files than this at once is not a working set; start over.
    const REMEMBERED: usize = 16;
    static READ: OnceLock<Mutex<HashMap<FileKey, ReadTable>>> = OnceLock::new();

    let standing = crate::simulation::table_route::table_standing(path)?;
    let key = (
        PathBuf::from(path),
        standing,
        scaling.map(f64::to_bits),
        channel,
        repeat_from.map(f64::to_bits),
    );
    let mut read = READ
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(table) = read.get(&key) {
        return table.clone();
    }
    let [time_scale, value_scale, time_offset, value_offset] = scaling;
    let table =
        crate::simulation::table_route::parsed_table(path, standing, channel).map(|parsed| {
            let waveform = rspice_core::device::pwl_file::PwlWaveform::clone(&parsed).with_scaling(
                time_scale,
                value_scale,
                time_offset,
                value_offset,
            );
            let points = waveform
                .scaled_knot_times()
                .map(|time| (time, waveform.value_at(time)))
                .collect::<Vec<_>>();
            (
                Arc::new(points),
                waveform.physical_repeat_geometry(repeat_from),
            )
        });
    if read.len() >= REMEMBERED {
        read.clear();
    }
    read.insert(key, table.clone());
    table
}
