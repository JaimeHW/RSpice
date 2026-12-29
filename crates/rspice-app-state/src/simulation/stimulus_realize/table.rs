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

use rspice_core::netlist::{PwlDataRule, SourceSpec};

/// Playback points use the engine clock. Readouts keep the authored timing.
#[derive(Debug, Clone)]
pub(super) struct Table {
    points: Arc<Vec<(f64, f64)>>,
    last_table_time: f64,
    span: f64,
    end: f64,
    /// Start of the repeated tail and its period, in source time.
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
                    points: Arc::new(points.iter().map(|&(t, v)| (t + delay, v)).collect()),
                    last_table_time: last,
                    span: last - first,
                    end: last + delay,
                    repeat: rspice_core::numerics::pwl_repeat_geometry(first, last, *repeat_from)
                        .map(|(start, period)| (start + delay, period)),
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
                data_rule,
            } => Some(read_file(
                path,
                [
                    *time_scale,
                    *value_scale,
                    *time_offset,
                    *value_offset,
                    *delay,
                ],
                *wav_channel,
                *data_rule,
                *repeat_from,
            )),
            _ => None,
        }
    }

    /// How many points the table holds.
    pub(super) fn rows(&self) -> usize {
        self.points.len()
    }

    pub(super) fn last_table_time(&self) -> f64 {
        self.last_table_time
    }

    pub(super) fn span(&self) -> f64 {
        self.span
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
        self.end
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
        let Some(&(last, _)) = points.last() else {
            return;
        };
        let (start, period) = self.repeat.unwrap_or((f64::INFINITY, 0.0));
        let pass = |cycle: f64, visit: &mut dyn FnMut(f64, f64) -> bool| {
            let clock =
                |time| rspice_core::numerics::pwl_event_clock(time, start, last, period, cycle);
            let ahead = points
                .partition_point(|&(time, _)| (cycle > 0.0 && time < start) || clock(time) < from);
            for &(time, value) in &points[ahead..] {
                let at = clock(time);
                if at > to || !visit(at, value) {
                    return false;
                }
            }
            true
        };
        if !pass(0.0, &mut visit) || period <= 0.0 || !period.is_finite() {
            return;
        }
        // Include a neighbouring cycle for quotient rounding. Stop if
        // the floating-point cycle counter can no longer advance.
        let mut cycle = (((from - last) / period).floor() - 1.0).max(1.0);
        while last + period * (cycle - 1.0) <= to {
            if !pass(cycle, &mut visit) || cycle + 1.0 == cycle {
                break;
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
            && from >= self.end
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
/// stood, the card's scaling as bits, its channel, table rule and repeat time.
type FileKey = (
    PathBuf,
    crate::simulation::table_route::TableStanding,
    [u64; 5],
    Option<u16>,
    PwlDataRule,
    Option<u64>,
);

type ReadTable = Result<Table, String>;

/// The points of the file `path` as the engine's loader reads them with the
/// card's scaling, and its repeat geometry.
fn read_file(
    path: &str,
    scaling: [f64; 5],
    channel: Option<u16>,
    data_rule: PwlDataRule,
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
        data_rule,
        repeat_from.map(f64::to_bits),
    );
    let mut read = READ
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(table) = read.get(&key) {
        return table.clone();
    }
    let [time_scale, value_scale, time_offset, value_offset, delay] = scaling;
    let table =
        crate::simulation::table_route::parsed_table(path, standing, channel, data_rule).map(
            |parsed| {
                let waveform = rspice_core::device::pwl_file::PwlWaveform::clone(&parsed)
                    .with_scaling(time_scale, value_scale, time_offset, value_offset);
                let (first, last) = parsed.time_range();
                let last_table_time = waveform.time_range().1;
                // Read levels directly. Looking each knot up on the shifted clock
                // loses peaks to rounding and costs a binary search per row.
                let (clocks, repeat) = waveform.event_clocks(repeat_from, delay, true);
                let mut points = Vec::with_capacity(waveform.len());
                points.extend(clocks.zip(waveform.unshifted_points().map(|(_, value)| value)));
                Table {
                    points: Arc::new(points),
                    last_table_time,
                    span: (last - first) * time_scale,
                    end: last_table_time + delay,
                    repeat,
                }
            },
        );
    if read.len() >= REMEMBERED {
        read.clear();
    }
    read.insert(key, table.clone());
    table
}
