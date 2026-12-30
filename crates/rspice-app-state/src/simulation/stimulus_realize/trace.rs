//! Whether a preview draws a curve or an envelope, and what it draws from.
//!
//! A uniform grid over the window is a false statement about any waveform whose
//! period is shorter than a few of that grid's columns. Four hundred and eighty
//! samples of a `PULSE(5 1 0 1n 1n 1u 2u)` over a 1 ms transient — five hundred
//! cycles — paint about twenty fat ones, at a period the card does not have,
//! with edges nobody authored and a minimum, maximum and midpoint read off
//! whichever twentieth of the cycles the grid happened to land on. The same
//! grid draws a 1 ns edge in a 100 µs window as a ramp across a column, or
//! misses the pulse between two samples entirely. A proof surface may not draw
//! either.
//!
//! So a realization is one of two things and says which:
//!
//! - a CURVE — the uniform grid with the waveform's own breakpoints merged into
//!   it, so every corner the engine schedules is a vertex and an edge is
//!   vertical;
//! - an ENVELOPE — one (minimum, maximum) pair per column, each *measured* over
//!   the time that column covers rather than sampled at a point in it.
//!
//! The envelope is not a decimation of the curve, and that is the whole reason
//! it exists. Each column is measured over its own interval, except that a
//! waveform repeating faster than the column is measured over one of its
//! periods instead — which for a strictly periodic shape is the same set of
//! values, and bounds the work whether the window holds five hundred cycles or
//! five million. `AM` and `SFFM` are measured over one carrier period, so the
//! band follows the modulation rather than collapsing into a beat nobody
//! authored.
//!
//! Both modes answer the same three questions — what does it cover, what does
//! it read at a time, what does it call itself — so no painter has to know
//! which one it was handed in order to state it correctly.

use rspice_core::circuit::PreparedSourceSpec;
use rspice_core::netlist::SourceSpec;

use super::derived::{breakpoints_between, resolution_period};
use super::table::Table;
use super::{PreviewTiming, PreviewWindow, WaveformReadouts, prepared, transient_part};

/// How few columns of a window a period may cover before the window is drawn as
/// an envelope.
///
/// Four columns per cycle is already past the point where a polyline states the
/// shape: the corners land wherever the grid's own phase puts them, and the
/// picture reports a period that is the beat between the waveform and the
/// sampling rather than the waveform's own.
const ENVELOPE_COLUMNS_PER_CYCLE: f64 = 4.0;

/// How many points a curve steps across one column.
///
/// The column count decides the mode, and it is too coarse a grid to read a
/// smooth family's peak off: at the four columns a cycle where a window is
/// still a curve, a sine sampled once a column can state its own crest almost a
/// third low, and the minimum, maximum and levels every surface prints are read
/// off these points. Eight steps a column is thirty-two points a cycle at that
/// worst case, which reads the crest within half a percent; the corners the
/// engine schedules are merged in exactly either way.
const CURVE_STEPS_PER_COLUMN: usize = 8;

/// How many breakpoints a curve will merge before the window is an envelope by
/// construction. A window carrying more corners than this has more corners than
/// the plot has pixels, and a polyline through a decimated subset of them is a
/// shape the source does not have.
const MAX_MERGED_BREAKPOINTS: usize = 2_000;

/// How many of a column's own breakpoints its extremes are measured at. The
/// families that repeat fast enough to reach envelope mode place at most a
/// handful of corners in one column; the ceiling is what keeps a pathological
/// table from turning one column into the whole window's work.
const COLUMN_BREAKPOINTS: usize = 64;

/// How many cycles of the fastest of several tones a column is measured over
/// from its start, and how many more spread over the rest of it. Tones beat,
/// so one cycle does not speak for the next: a beat shorter than the first
/// run lies wholly in it, and a longer one is met at the others.
const BEAT_CYCLES: usize = 12;

/// How finely a column is swept between its breakpoints. A sine measured this
/// way reports a peak within a tenth of a percent of the true one, and the
/// piecewise-linear families take their extremes at the corners regardless.
const COLUMN_SWEEP: usize = 24;

/// One column of an envelope: what the waveform covers over the time the column
/// spans.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnvelopeColumn {
    /// The column's own time, at its centre, which is where it is drawn.
    pub time: f64,
    /// The lowest value the waveform takes over the column.
    pub minimum: f64,
    /// The highest value the waveform takes over the column.
    pub maximum: f64,
}

/// What a preview has to draw.
#[derive(Debug, Clone, PartialEq)]
pub enum WaveformTrace {
    /// One value per time, in increasing time order: the engine's samples on
    /// the uniform grid with every breakpoint in the window merged in.
    Curve(Vec<(f64, f64)>),
    /// One band per column, and how many cycles of the waveform's own period
    /// the window holds where it has one.
    Envelope {
        /// The bands, in increasing time order.
        columns: Vec<EnvelopeColumn>,
        /// Cycles in the window, or `None` for a window that is an envelope
        /// because of how many corners it carries rather than how fast it
        /// repeats.
        cycles: Option<f64>,
    },
}

/// What a trace reads at one time, which is what a hover readout states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TraceReading {
    /// A value the engine produced at a time it produced it at.
    Sample {
        /// When.
        time: f64,
        /// What.
        value: f64,
    },
    /// The range a column covers. A single value here would be a number the
    /// run never produced, picked out of a range the reader cannot see.
    Band {
        /// The column's time.
        time: f64,
        /// Its lowest value.
        minimum: f64,
        /// Its highest value.
        maximum: f64,
    },
}

impl WaveformTrace {
    /// What the trace covers vertically.
    ///
    /// In envelope mode these are the extremes of the measured columns, not of
    /// a grid: the minimum and maximum a reader sees on the axis are the ones
    /// the waveform actually reaches inside the window, which is exactly what
    /// an undersampled grid cannot promise.
    #[must_use]
    pub fn readouts(&self) -> Option<WaveformReadouts> {
        match self {
            Self::Curve(samples) => WaveformReadouts::of(samples),
            Self::Envelope { columns, .. } => {
                if columns.len() < 2 {
                    return None;
                }
                let (minimum, maximum) = columns
                    .iter()
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), column| {
                        (low.min(column.minimum), high.max(column.maximum))
                    });
                WaveformReadouts::spanning(minimum, maximum)
            }
        }
    }

    /// What the trace calls itself, where that is not simply a curve.
    ///
    /// Stated here rather than in either painter because both of them state it,
    /// and a band captioned one way on the instrument and another way in the
    /// properties dialog would be two answers to what the reader is looking at.
    #[must_use]
    pub fn caption(&self) -> Option<String> {
        match self {
            Self::Curve(_) => None,
            Self::Envelope { cycles, .. } => Some(match cycles {
                Some(cycles) => format!("{cycles:.0} cycles \u{b7} envelope"),
                None => "envelope".to_owned(),
            }),
        }
    }

    /// What this trace reads at a time, or `None` when it has nothing to read
    /// there: a time outside what it draws reads nothing, since the value
    /// nearest the edge is a value at another time.
    #[must_use]
    pub fn reading_at(&self, time: f64) -> Option<TraceReading> {
        let (first, last, slack) = match self {
            Self::Curve(samples) => {
                let (first, last) = (samples.first()?.0, samples.last()?.0);
                (first, last, (last - first).abs() * 1e-9)
            }
            Self::Envelope { columns, .. } => {
                let (first, last) = (columns.first()?.time, columns.last()?.time);
                let pitch = (last - first) / columns.len().saturating_sub(1).max(1) as f64;
                (first, last, pitch / 2.0)
            }
        };
        if !(first - slack..=last + slack).contains(&time) {
            return None;
        }
        match self {
            // Nearest rather than interpolated: the curve is the engine's own
            // samples, and a value between two of them is a number the run
            // never produced.
            Self::Curve(samples) => samples
                .iter()
                .min_by(|left, right| (left.0 - time).abs().total_cmp(&(right.0 - time).abs()))
                .map(|(time, value)| TraceReading::Sample {
                    time: *time,
                    value: *value,
                }),
            Self::Envelope { columns, .. } => columns
                .iter()
                .min_by(|left, right| {
                    (left.time - time)
                        .abs()
                        .total_cmp(&(right.time - time).abs())
                })
                .map(|column| TraceReading::Band {
                    time: column.time,
                    minimum: column.minimum,
                    maximum: column.maximum,
                }),
        }
    }
}

/// This spec's waveform over this window, as finely as the window can carry it.
///
/// `window.samples` is the number of columns the plot can resolve, and it is
/// what decides the mode: a window holding more cycles than a quarter of that,
/// or more breakpoints than a polyline can merge, is measured rather than
/// sampled.
pub fn sample_trace(
    spec: &SourceSpec,
    window: PreviewWindow,
    timing: PreviewTiming,
) -> WaveformTrace {
    let span = window.stop - window.start;
    if window.samples < 2 || !window.start.is_finite() || !span.is_finite() || span <= 0.0 {
        return WaveformTrace::Curve(Vec::new());
    }
    let shape = transient_part(spec);
    let source = prepared(spec, timing);
    let pitch = span / (window.samples - 1) as f64;
    if let Some(Ok(table)) = Table::of(shape) {
        return table_trace(&source, shape, &table, window, timing, pitch);
    }
    let period = resolution_period(shape, timing);
    if period.is_some_and(|period| repeats_too_fast(period, window)) {
        return envelope(&source, shape, window, timing, period, pitch);
    }
    let merged = breakpoints_between(
        shape,
        timing,
        window.start,
        window.stop,
        MAX_MERGED_BREAKPOINTS,
    );
    if merged.saturated {
        return envelope(&source, shape, window, timing, period, pitch);
    }
    curve(&source, window, &merged.times)
}

/// Whether a waveform repeating every `period` repeats too often for `window`
/// to draw it as a line: fewer than [`ENVELOPE_COLUMNS_PER_CYCLE`] of the
/// window's columns to a cycle.
pub(super) fn repeats_too_fast(period: f64, window: PreviewWindow) -> bool {
    let span = window.stop - window.start;
    window.samples >= 2
        && span > 0.0
        && period < ENVELOPE_COLUMNS_PER_CYCLE * span / (window.samples - 1) as f64
}

/// A table drawn from its own points: a curve through every one of them where
/// the window can carry them, else one band per column between the lowest and
/// highest level the column holds, which for a table is its points' and its
/// two edges' levels, exactly.
fn table_trace(
    source: &PreparedSourceSpec<'_>,
    shape: &SourceSpec,
    table: &Table,
    window: PreviewWindow,
    timing: PreviewTiming,
    pitch: f64,
) -> WaveformTrace {
    if table.count_between(window.start, window.stop, MAX_MERGED_BREAKPOINTS)
        <= MAX_MERGED_BREAKPOINTS
    {
        let mut times = breakpoints_between(
            shape,
            timing,
            window.start,
            window.stop,
            MAX_MERGED_BREAKPOINTS,
        )
        .times;
        table.points_between(window.start, window.stop, |time, _| {
            times.push(time);
            true
        });
        return curve(source, window, &times);
    }
    let half = pitch * 0.5;
    let columns = (0..window.samples)
        .map(|index| {
            let time = window.start + pitch * index as f64;
            let from = (time - half).max(window.start);
            let to = (time + half).min(window.stop);
            let edges = [source.value_at(from), source.value_at(to)];
            let (mut minimum, mut maximum) = (edges[0].min(edges[1]), edges[0].max(edges[1]));
            if let Some((low, high)) = table.extremes_between(from, to) {
                minimum = minimum.min(low);
                maximum = maximum.max(high);
            }
            EnvelopeColumn {
                time,
                minimum,
                maximum,
            }
        })
        .collect();
    WaveformTrace::Envelope {
        columns,
        cycles: None,
    }
}

/// The uniform grid with the window's own breakpoints merged into it.
fn curve(
    source: &PreparedSourceSpec<'_>,
    window: PreviewWindow,
    breakpoints: &[f64],
) -> WaveformTrace {
    let span = window.stop - window.start;
    let steps = (window.samples - 1) * CURVE_STEPS_PER_COLUMN;
    let mut times = Vec::with_capacity(steps + 1 + breakpoints.len());
    for index in 0..=steps {
        times.push(window.start + span * index as f64 / steps as f64);
    }
    times.extend(
        breakpoints
            .iter()
            .copied()
            .filter(|time| *time > window.start && *time < window.stop),
    );
    times.sort_by(f64::total_cmp);
    times.dedup();
    WaveformTrace::Curve(
        times
            .into_iter()
            .map(|time| (time, source.value_at(time)))
            .collect(),
    )
}

/// One measured band per column.
///
/// `period` shortens the interval a column is measured over, and it is the only
/// thing that keeps the work bounded: a 1 ns period in a 1 ms window would
/// otherwise be a million periods to sweep. Shortening is exact for a strictly
/// periodic waveform, because the values it takes over one period are the ones
/// it takes over any longer stretch; where it is not — the lead-in before a
/// delay, the last period of a bounded `PULSE` train, the modulation of an `AM`
/// carrier — the column reports the period starting at its own time, so a band
/// can lead a transition by at most one period, and never understates one.
///
/// Three kinds do not say everything in one period: see [`stretches`].
fn envelope(
    source: &PreparedSourceSpec<'_>,
    shape: &SourceSpec,
    window: PreviewWindow,
    timing: PreviewTiming,
    period: Option<f64>,
    pitch: f64,
) -> WaveformTrace {
    let half = pitch * 0.5;
    let columns = (0..window.samples)
        .map(|index| {
            let time = window.start + pitch * index as f64;
            let from = (time - half).max(window.start);
            let to = (time + half).min(window.stop);
            // A column is measured over one whole cycle: a column narrower
            // than the cycle would miss the peak in some columns and not in
            // others, and the band's edge would be notched where it missed.
            let (minimum, maximum) = match period {
                Some(period) if period > pitch => extremes(
                    source,
                    shape,
                    timing,
                    (time - period * 0.5).max(window.start),
                    (time + period * 0.5).min(window.stop),
                ),
                _ => stretches(shape, timing, period, from, to)
                    .into_iter()
                    .map(|(from, to)| extremes(source, shape, timing, from, to))
                    .fold(
                        (f64::INFINITY, f64::NEG_INFINITY),
                        |(low, high), (minimum, maximum)| (low.min(minimum), high.max(maximum)),
                    ),
            };
            EnvelopeColumn {
                time,
                minimum,
                maximum,
            }
        })
        .collect();
    WaveformTrace::Envelope {
        columns,
        // A window measured this way because of how many corners it carries
        // may hold less than one cycle of anything, and "0 cycles" would be a
        // count of something that is not there.
        cycles: period
            .map(|period| (window.stop - window.start) / period)
            .filter(|cycles| *cycles >= 1.0),
    }
}

/// The parts of a column that together take every value the column does.
///
/// One period from its start, for a waveform that has one. Tones beat, so
/// they are read over many cycles. A train of exponentials can pause between
/// bursts, so it is read from the first pulse in the column. Random bits have
/// no period worth reading; twice the length of their register always holds a
/// bit of each level.
fn stretches(
    shape: &SourceSpec,
    timing: PreviewTiming,
    period: Option<f64>,
    from: f64,
    to: f64,
) -> Vec<(f64, f64)> {
    let width = to - from;
    match (shape, period) {
        (SourceSpec::Prbs(source), _) => {
            let clock = source.timing();
            let bits = f64::from(2 * source.register_length());
            let run = bits * clock.bit_period + clock.rise.max(clock.fall);
            vec![(from, to.min(from + run))]
        }
        (SourceSpec::MultiTone(_), Some(period)) if BEAT_CYCLES as f64 * period < width => {
            let golden = (5.0_f64.sqrt() - 1.0) / 2.0;
            let spread = |index: usize| {
                let start = from + (width - period) * (index as f64 * golden).fract();
                (start, start + period)
            };
            let in_a_row = |index: usize| {
                let start = from + period * index as f64;
                (start, start + period)
            };
            let row = (0..BEAT_CYCLES).map(in_a_row);
            row.chain((1..=BEAT_CYCLES).map(spread)).collect()
        }
        (SourceSpec::MultiTone(_), Some(period)) if period < width => {
            let cycles = (width / period).ceil() as usize;
            (0..cycles)
                .map(|index| {
                    let start = from + period * index as f64;
                    (start, to.min(start + period))
                })
                .collect()
        }
        (SourceSpec::ExpTrain(_), Some(period)) if period < width => {
            let pulse = breakpoints_between(shape, timing, from, to, 1);
            let from = pulse.times.first().copied().unwrap_or(from);
            vec![(from, from + period)]
        }
        (_, Some(period)) if period < width => vec![(from, from + period)],
        _ => vec![(from, to)],
    }
}

/// The lowest and highest value this waveform takes over one interval.
///
/// Swept uniformly and at its own corners both: the sweep catches the peak of a
/// smooth family, and the corners are where every piecewise-linear family takes
/// its extremes exactly.
fn extremes(
    source: &PreparedSourceSpec<'_>,
    shape: &SourceSpec,
    timing: PreviewTiming,
    from: f64,
    to: f64,
) -> (f64, f64) {
    let mut minimum = f64::INFINITY;
    let mut maximum = f64::NEG_INFINITY;
    let mut read = |time: f64| {
        let value = source.value_at(time);
        minimum = minimum.min(value);
        maximum = maximum.max(value);
    };
    if to > from {
        for index in 0..=COLUMN_SWEEP {
            read(from + (to - from) * index as f64 / COLUMN_SWEEP as f64);
        }
        for time in breakpoints_between(shape, timing, from, to, COLUMN_BREAKPOINTS).times {
            read(time);
        }
    } else {
        read(from);
    }
    (minimum, maximum)
}

#[cfg(test)]
mod tests {
    use super::super::evaluate_at;
    use super::*;

    /// A window of `stop` seconds at the density the instrument asks for.
    fn window(stop: f64) -> PreviewWindow {
        PreviewWindow {
            start: 0.0,
            stop,
            samples: 480,
        }
    }

    fn timing(tstop: f64) -> PreviewTiming {
        PreviewTiming {
            tstep: tstop / 1000.0,
            tstop,
            from_analysis: true,
            ..PreviewTiming::default()
        }
    }

    fn spec(text: &str) -> SourceSpec {
        rspice_core::netlist::parse_source_spec_text(
            text,
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .expect("a card the engine's own parser reads")
    }

    fn columns_of(trace: &WaveformTrace) -> &[EnvelopeColumn] {
        match trace {
            WaveformTrace::Envelope { columns, .. } => columns,
            WaveformTrace::Curve(_) => panic!("this window is a curve, not an envelope"),
        }
    }

    /// Five hundred cycles in four hundred and eighty columns is the defect
    /// this module exists for: the grid paints about twenty of them, at a
    /// period the card does not have. Measured instead, the band states the
    /// levels the source actually holds, and the readouts beside it are the
    /// ones a single period gives.
    #[test]
    fn a_train_with_more_cycles_than_columns_is_measured_rather_than_sampled() {
        let pulse = spec("PULSE(5 1 0 1n 1n 1u 2u)");
        let trace = sample_trace(&pulse, window(1e-3), timing(1e-3));

        let WaveformTrace::Envelope { columns, cycles } = &trace else {
            panic!("a five-hundred-cycle window is an envelope");
        };
        assert!(
            cycles.is_some_and(|cycles| (cycles - 500.0).abs() < 0.5),
            "the window holds five hundred cycles, not {cycles:?}"
        );
        assert_eq!(columns.len(), 480);
        assert_eq!(
            trace.caption().as_deref(),
            Some("500 cycles \u{b7} envelope")
        );

        let readouts = trace.readouts().expect("a band has readouts");
        assert_eq!(readouts.minimum, 1.0);
        assert_eq!(readouts.maximum, 5.0);
        assert_eq!(
            Some(readouts),
            sample_trace(&pulse, window(2e-6), timing(1e-3)).readouts(),
            "a measured window reads what one period of it reads"
        );
    }

    /// An AM carrier whose cycle is a little wider than a column is measured
    /// over a whole cycle at every column, so the band's edge follows the
    /// modulation. Measured over the column alone, one column in five missed
    /// the carrier's peak and the edge was notched a quarter of its height.
    #[test]
    fn an_am_band_states_the_carriers_whole_swing_at_every_column() {
        let am = spec("AM(0 100m 80m 1k 150k)");
        let span = window(2.5e-3);
        let trace = sample_trace(&am, span, timing(1e-3));
        let carrier = 1.0 / 150e3;
        for column in columns_of(&trace) {
            let (from, to) = (column.time - carrier * 0.5, column.time + carrier * 0.5);
            if from < span.start || to > span.stop {
                continue;
            }
            let swing = (0..=400)
                .map(|step| {
                    evaluate_at(
                        &am,
                        from + (to - from) * f64::from(step) / 400.0,
                        timing(1e-3),
                    )
                })
                .fold(f64::NEG_INFINITY, f64::max);
            // A sweep of COLUMN_SWEEP steps a cycle reads a sine's peak to
            // within 1 - cos(pi / 24), under one per cent; a notch was a
            // quarter of the swing.
            assert!(
                (column.maximum - swing).abs() <= swing.abs() * 0.01,
                "at {} s the band reads {} V and the carrier swings to {swing} V",
                column.time,
                column.maximum
            );
        }
    }

    /// A window that can carry its waveform keeps carrying it: the uniform
    /// grid at its eight steps a column, no band, and nothing added to the grid
    /// a sine has no corners to add.
    #[test]
    fn a_sine_the_window_can_carry_stays_a_curve() {
        let trace = sample_trace(&spec("SIN(0 2m 1k)"), window(1e-3), timing(1e-3));

        let WaveformTrace::Curve(samples) = &trace else {
            panic!("one cycle in four hundred and eighty columns is a curve");
        };
        assert_eq!(samples.len(), 479 * CURVE_STEPS_PER_COLUMN + 1);
        assert_eq!(trace.caption(), None);
    }

    /// The numbers a surface prints are read off the curve, so the curve has to
    /// reach the crest. Five columns a cycle is still a curve, and stepped once
    /// a column it states a 2 mV sine as low as 1.9 mV; at eight steps a column
    /// the crest is read within half a percent.
    #[test]
    fn a_curve_near_the_envelope_threshold_still_reads_its_crest() {
        let trace = sample_trace(
            &spec("SIN(0 2m 1k)"),
            PreviewWindow {
                start: 0.0,
                stop: 13e-3,
                samples: 66,
            },
            timing(13e-3),
        );

        assert!(
            matches!(trace, WaveformTrace::Curve(_)),
            "five columns a cycle"
        );
        let readouts = trace.readouts().expect("readouts");
        assert!(
            (readouts.maximum - 2e-3).abs() <= 2e-3 * 0.005,
            "the crest reads {}",
            readouts.maximum
        );
        assert!((readouts.minimum + 2e-3).abs() <= 2e-3 * 0.005);
    }

    /// A 1 ns edge in a 100 µs window falls between two columns of any grid the
    /// plot can afford: the grid draws it as a ramp across a column, or lands
    /// either side of the pulse and misses it. Merged, every edge in the window
    /// has a sample at each of its own endpoints, so it is drawn where it
    /// happens and as steeply as it happens.
    #[test]
    fn a_nanosecond_edge_is_drawn_where_it_happens() {
        let trace = sample_trace(
            &spec("PULSE(0 5 0 1n 1n 1u 2u)"),
            window(1e-4),
            timing(1e-3),
        );

        let WaveformTrace::Curve(samples) = &trace else {
            panic!("fifty cycles in four hundred and eighty columns is a curve");
        };
        // Sought by time to within a femtosecond of a nanosecond edge, and
        // read to within a nanovolt of a five volt swing: the corner times are
        // summed in the card's own order, and the evaluator reconstructs a
        // cycle's phase by subtracting rather than by adding, so the two agree
        // to the last few bits rather than to all of them.
        let at = |time: f64| {
            samples
                .iter()
                .find(|(sampled, _)| (sampled - time).abs() < 1e-15)
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("no sample at {time}"))
        };
        for cycle in 0..50 {
            let base = f64::from(cycle) * 2e-6;
            assert!(at(base) < 1e-9, "cycle {cycle} rises from nowhere");
            assert!(
                at(base + 1e-9) > 5.0 - 1e-9,
                "cycle {cycle} rises to nowhere"
            );
            assert!(
                at(base + 1e-9 + 1e-6) > 5.0 - 1e-9,
                "cycle {cycle} falls from nowhere"
            );
            assert!(
                at(base + 1e-9 + 1e-6 + 1e-9) < 1e-9,
                "cycle {cycle} falls to nowhere"
            );
        }
    }

    /// An `AM` carrier is measured over one carrier period rather than one
    /// modulating period, so the band it draws is the modulation. Measured the
    /// other way it would be one flat pair of levels, which is the beat the
    /// grid draws and not a waveform anyone authored.
    #[test]
    fn an_amplitude_modulated_carrier_bands_its_modulation() {
        let trace = sample_trace(&spec("AM(0 100m 80m 1k 150k)"), window(2e-3), timing(2e-3));

        let columns = columns_of(&trace);
        let quarter = columns
            .iter()
            .min_by(|left, right| {
                (left.time - 0.25e-3)
                    .abs()
                    .total_cmp(&(right.time - 0.25e-3).abs())
            })
            .expect("a column near the quarter period");
        let depth = quarter.maximum - columns[0].maximum;
        assert!(
            (depth - 80e-3).abs() < 8e-3,
            "the band grew by {depth} where the modulation is 80 mV"
        );
    }

    /// A table with more corners than a polyline can merge is measured, and
    /// the measuring costs what the columns cost rather than what the table
    /// does: each column sweeps its own interval and reads at most
    /// [`COLUMN_BREAKPOINTS`] of the knots inside it.
    #[test]
    fn a_table_denser_than_the_grid_is_measured_and_bounded() {
        let points = (0..5_000)
            .map(|index| (index as f64 * 2e-7, f64::from(index % 2)))
            .collect::<Vec<_>>();
        let trace = sample_trace(
            &SourceSpec::Pwl {
                points,
                delay: 0.0,
                repeat_from: None,
            },
            window(1e-3),
            timing(1e-3),
        );

        let columns = columns_of(&trace);
        assert_eq!(columns.len(), 480);
        assert_eq!(trace.caption().as_deref(), Some("envelope"));
        let readouts = trace.readouts().expect("a band has readouts");
        assert_eq!((readouts.minimum, readouts.maximum), (0.0, 1.0));
    }

    /// Ten million random bits in four hundred and eighty columns: every
    /// column holds bits of both levels, and says so. Sampled, they read as a
    /// slow pattern the run never produces.
    #[test]
    fn a_fast_bit_pattern_over_a_long_run_is_a_band_between_its_levels() {
        let bits = spec("LFSR (0 1 0 10p 10p 10g 3 [7, 6])");
        let trace = sample_trace(&bits, window(1e-3), timing(1e-3));
        for column in columns_of(&trace) {
            assert_eq!((column.minimum, column.maximum), (0.0, 1.0), "{column:?}");
        }
        assert_eq!(trace.caption().as_deref(), Some("envelope"));
    }

    /// The edges of the bits a window can carry are drawn where they happen.
    #[test]
    fn a_bit_patterns_edges_are_drawn_where_they_happen() {
        let bits = spec("LFSR (0 1 0 10p 10p 10g 3 [7, 6])");
        let trace = sample_trace(&bits, window(20e-9), timing(1e-3));
        let WaveformTrace::Curve(samples) = &trace else {
            panic!("two hundred bits have fewer edges than a line can carry");
        };
        let source = bits.prbs().unwrap();
        let edges = source.edges_between(0.0, 20e-9).collect::<Vec<_>>();
        assert!(edges.len() > 100, "{}", edges.len());
        for edge in edges.into_iter().filter(|edge| *edge > 0.0) {
            assert!(samples.iter().any(|(time, _)| *time == edge), "{edge}");
        }
    }

    /// Two fast tones beat every ten cycles, far within a column, so every
    /// column reaches their joint crest. The nearest crest is within half a
    /// cycle of the top of the beat, where the beat has lost 1 - cos(pi / 20)
    /// or 1.3 %, and the sweep reads it within 1 - cos(pi / 24) or 0.9 %.
    #[test]
    fn fast_tones_are_a_band_as_high_as_their_beat() {
        let tones = spec("SIN(0 1 1g) TONE(1 1.1g)");
        let trace = sample_trace(&tones, window(1e-3), timing(1e-3));
        for column in &columns_of(&trace)[1..] {
            assert!(column.maximum > 2.0 * 0.978, "{column:?}");
            assert!(column.minimum < -2.0 * 0.978, "{column:?}");
        }
        let caption = trace.caption().unwrap();
        assert_eq!(caption, "1100000 cycles \u{b7} envelope");
    }

    /// A million exponential pulses are measured over one of them a column,
    /// and read what the first few read.
    #[test]
    fn a_fast_exponential_train_is_measured_over_a_pulse() {
        let train = spec("EXP(0 1 0 10n 500n 10n 1u)");
        let trace = sample_trace(&train, window(1.0), timing(1.0));
        assert_eq!(
            trace.caption().as_deref(),
            Some("1000000 cycles \u{b7} envelope")
        );
        let near = sample_trace(&train, window(3e-6), timing(1.0));
        let (near, all) = (near.readouts().unwrap(), trace.readouts().unwrap());
        assert!(
            (near.maximum - all.maximum).abs() < 1e-9,
            "{near:?} {all:?}"
        );
        assert!(
            (near.minimum - all.minimum).abs() < 1e-9,
            "{near:?} {all:?}"
        );
        for column in columns_of(&trace) {
            assert!(column.maximum > 0.99 && column.minimum < 0.01, "{column:?}");
        }
    }

    /// A hover over a band reads the range the column covers. One value out of
    /// that range would be a number the run never produced, picked out of a
    /// spread the reader cannot see.
    #[test]
    fn a_band_reads_its_range_and_a_curve_reads_its_sample() {
        let band = sample_trace(
            &spec("PULSE(5 1 0 1n 1n 1u 2u)"),
            window(1e-3),
            timing(1e-3),
        );
        assert!(matches!(
            band.reading_at(0.5e-3),
            Some(TraceReading::Band {
                minimum, maximum, ..
            }) if minimum == 1.0 && maximum == 5.0
        ));

        let curve = sample_trace(&spec("SIN(0 2m 1k)"), window(1e-3), timing(1e-3));
        assert!(matches!(
            curve.reading_at(0.25e-3),
            Some(TraceReading::Sample { value, .. }) if (value - 2e-3).abs() < 1e-5
        ));
    }

    /// A time outside what a trace draws reads nothing: a cursor left at
    /// 500 µs reads no value off a curve drawn over the first microsecond,
    /// where the nearest sample is a value at another time.
    #[test]
    fn a_time_outside_the_drawn_span_reads_nothing() {
        let curve = sample_trace(&spec("SIN(0 2m 1meg)"), window(1e-6), timing(1e-3));
        assert!(matches!(curve, WaveformTrace::Curve(_)), "{curve:?}");
        assert!(curve.reading_at(0.5e-6).is_some());
        assert_eq!(curve.reading_at(500e-6), None);
        assert_eq!(curve.reading_at(-1e-6), None);

        let band = sample_trace(
            &spec("PULSE(5 1 0 1n 1n 1u 2u)"),
            window(1e-3),
            timing(1e-3),
        );
        assert!(band.reading_at(1e-3).is_some());
        assert_eq!(band.reading_at(2e-3), None);
    }
}
