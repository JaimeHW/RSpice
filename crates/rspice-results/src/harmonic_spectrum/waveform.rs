//! The time waveform the lines of a coefficient spectrum add up to, as a plot
//! draws it.
//!
//! The engine keeps DC as a real value and each line above it as the
//! physical peak-amplitude phasor, so the waveform is
//! `x(t) = c₀ + Σ Re(c_k·e^{j2πf_k t})`.
//!
//! Two close tones beat slowly: one beat of two tones 10 kHz apart at 1 GHz
//! holds half a million periods of their fifth harmonic. No plot tells those
//! apart, so past a sample or two to each of its columns the waveform is
//! drawn as its least and greatest value over each, both read off the lines
//! at real instants. Where the lines stand close beside the multiples of one
//! of them, as the products of close tones do, one period of the waveform is
//! much like the next: a column then takes a period here and there instead of
//! all of them, and the work no longer grows as the tones close in.

use super::lines::CoefficientLine;
use std::f64::consts::TAU;
use std::sync::Arc;

/// How many samples the waveform takes per period of its highest line:
/// enough that a line drawn through them shows its shape.
const SAMPLES_PER_PERIOD: f64 = 16.0;
/// How many it takes where only some of a column's periods are gone over: a
/// value is then missed by up to half a step of the period and half a step
/// between two periods, so each step is half as long.
const SAMPLES_PER_SPARSE_PERIOD: f64 = 2.0 * SAMPLES_PER_PERIOD;
/// The fewest samples a waveform takes, so one of DC and a fundamental alone
/// still draws a smooth curve.
const FEWEST_SAMPLES: f64 = 512.0;

/// How long `periods` periods of the lowest line above DC last: the
/// fundamental of one tone, the beat of two. `None` without a line above DC.
#[must_use]
pub fn waveform_span(lines: &[CoefficientLine], periods: f64) -> Option<f64> {
    lines
        .iter()
        .map(|line| line.frequency)
        .filter(|frequency| *frequency > 0.0)
        .min_by(f64::total_cmp)
        .map(|lowest| periods / lowest)
}

/// How long the waveform rebuilt from `lines` is drawn: two periods of the
/// lowest of them.
#[must_use]
pub fn rebuilt_span(lines: &[CoefficientLine]) -> Option<f64> {
    waveform_span(lines, 2.0)
}

/// What `lines` add up to at `time`.
#[must_use]
pub fn waveform_at(lines: &[CoefficientLine], time: f64) -> f64 {
    lines
        .iter()
        .map(|line| {
            if line.frequency > 0.0 {
                let (sin, cos) = (TAU * line.frequency * time).sin_cos();
                line.re * cos - line.im * sin
            } else {
                line.re
            }
        })
        .sum()
}

/// Which instants a stretch of a waveform is read at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveformSampling {
    from: f64,
    /// The columns the stretch is drawn in; `None` when every sample is kept.
    columns: Option<usize>,
    /// A column's width, or the whole stretch's.
    width: f64,
    /// The runs of evenly spaced samples each column takes, evenly spaced.
    runs: usize,
    samples: usize,
    step: f64,
}

impl WaveformSampling {
    /// How the stretch `(from, to)` is read for a plot of `columns` columns:
    /// every sample while there are at most two to a column, else whichever
    /// is the shorter of going over the whole of it and of taking periods of
    /// one of the lines here and there. `None` for a stretch of no length or
    /// lines with none above DC.
    #[must_use]
    pub fn of(lines: &[CoefficientLine], (from, to): (f64, f64), columns: usize) -> Option<Self> {
        let highest = lines
            .iter()
            .map(|line| line.frequency)
            .max_by(f64::total_cmp)
            .filter(|highest| *highest > 0.0)?;
        let span = to - from;
        if !(span > 0.0 && span.is_finite()) || columns == 0 {
            return None;
        }
        let whole = (SAMPLES_PER_PERIOD * highest * span)
            .ceil()
            .max(FEWEST_SAMPLES);
        #[allow(clippy::cast_precision_loss)]
        let count = columns as f64;
        if whole <= 2.0 * count {
            return Some(Self {
                from,
                columns: None,
                width: span,
                runs: 1,
                // The stretch's own end is a sample too.
                samples: at_least_one(whole) + 1,
                step: span / whole,
            });
        }
        let width = span / count;
        let samples = (whole / count).ceil();
        let mut best = Self {
            from,
            columns: Some(columns),
            width,
            runs: 1,
            samples: at_least_one(samples),
            step: width / samples,
        };
        for carrier in lines.iter().map(|line| line.frequency) {
            if carrier <= 0.0 {
                continue;
            }
            // How far the lines stand from the carrier's multiples is how
            // fast its periods change.
            let drift = lines
                .iter()
                .map(|line| (line.frequency - (line.frequency / carrier).round() * carrier).abs())
                .fold(0.0_f64, f64::max);
            let runs = (SAMPLES_PER_SPARSE_PERIOD * drift * width).ceil().max(1.0);
            let samples = (SAMPLES_PER_SPARSE_PERIOD * highest / carrier).ceil();
            let apart = width * carrier >= runs;
            #[allow(clippy::cast_precision_loss)]
            let shortest = (best.runs * best.samples) as f64;
            if apart && runs * samples < shortest {
                best = Self {
                    runs: at_least_one(runs),
                    samples: at_least_one(samples),
                    step: 1.0 / (carrier * samples),
                    ..best
                };
            }
        }
        Some(best)
    }

    /// How many samples it takes in all.
    #[must_use]
    pub fn samples(&self) -> usize {
        self.columns.unwrap_or(1) * self.runs * self.samples
    }

    /// Read `lines` at the sampling's instants. `None` as soon as `wanted`
    /// says nobody waits for it any more.
    #[must_use]
    pub fn read(
        &self,
        lines: &[CoefficientLine],
        wanted: &dyn Fn() -> bool,
    ) -> Option<WaveformOutline> {
        let steady: f64 = lines
            .iter()
            .filter(|line| line.frequency <= 0.0)
            .map(|line| line.re)
            .sum();
        let turning: Vec<&CoefficientLine> =
            lines.iter().filter(|line| line.frequency > 0.0).collect();
        // Each line's turn from one sample of a run to the next.
        let turns: Vec<(f64, f64)> = turning
            .iter()
            .map(|line| (TAU * line.frequency * self.step).sin_cos())
            .collect();
        let mut phasors = vec![(0.0, 0.0); turning.len()];
        // One run of samples from `start`, handed to `visit`.
        let mut run = |start: f64, visit: &mut dyn FnMut(f64, f64)| {
            for (phasor, line) in phasors.iter_mut().zip(&turning) {
                let (sin, cos) = (TAU * line.frequency * start).sin_cos();
                *phasor = (line.re * cos - line.im * sin, line.re * sin + line.im * cos);
            }
            for sample in 0..self.samples {
                let mut value = steady;
                for ((re, im), &(sin, cos)) in phasors.iter_mut().zip(&turns) {
                    value += *re;
                    (*re, *im) = (*re * cos - *im * sin, *re * sin + *im * cos);
                }
                #[allow(clippy::cast_precision_loss)]
                visit(start + sample as f64 * self.step, value);
            }
        };
        let (mut time, mut value) = (Vec::new(), Vec::new());
        let Some(columns) = self.columns else {
            run(self.from, &mut |at, reading| {
                time.push(at);
                value.push(reading);
            });
            return Some(WaveformOutline::of(time, value, true));
        };
        #[allow(clippy::cast_precision_loss)]
        let between = self.width / self.runs as f64;
        for column in 0..columns {
            if !wanted() {
                return None;
            }
            #[allow(clippy::cast_precision_loss)]
            let start = self.from + column as f64 * self.width;
            let mut least: Option<(f64, f64)> = None;
            let mut greatest: Option<(f64, f64)> = None;
            for index in 0..self.runs {
                #[allow(clippy::cast_precision_loss)]
                run(start + index as f64 * between, &mut |at, reading| {
                    if least.is_none_or(|(_, held)| reading < held) {
                        least = Some((at, reading));
                    }
                    if greatest.is_none_or(|(_, held)| reading > held) {
                        greatest = Some((at, reading));
                    }
                });
            }
            let (Some(least), Some(greatest)) = (least, greatest) else {
                continue;
            };
            let (first, second) = if least.0 <= greatest.0 {
                (least, greatest)
            } else {
                (greatest, least)
            };
            time.push(first.0);
            value.push(first.1);
            if second.0 > first.0 {
                time.push(second.0);
                value.push(second.1);
            }
        }
        Some(WaveformOutline::of(time, value, false))
    }
}

/// A count as an index; none this module works out is under one.
fn at_least_one(count: f64) -> usize {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = count as usize;
    count.max(1)
}

/// A stretch of a waveform as a plot draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveformOutline {
    pub time: Arc<[f64]>,
    pub value: Arc<[f64]>,
    /// The finite least and greatest value.
    pub extent: Option<(f64, f64)>,
    /// Whether it holds every sample of the stretch, so that no shorter
    /// stretch shows more of it.
    pub whole: bool,
}

impl WaveformOutline {
    fn of(time: Vec<f64>, value: Vec<f64>, whole: bool) -> Self {
        let extent = value
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .fold(None, |held: Option<(f64, f64)>, value| {
                Some(held.map_or((value, value), |(low, high)| {
                    (low.min(value), high.max(value))
                }))
            });
        Self {
            time: time.into(),
            value: value.into(),
            extent,
            whole,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(frequency: f64, magnitude: f64, degrees: f64) -> CoefficientLine {
        let (sin, cos) = degrees.to_radians().sin_cos();
        CoefficientLine {
            frequency,
            re: magnitude * cos,
            im: magnitude * sin,
        }
    }

    /// Two tones `beat` apart at 1 GHz, their second- and third-order
    /// products and a fifth-harmonic group.
    fn close_tones(beat: f64) -> Vec<CoefficientLine> {
        let (f1, f2) = (1.0e9, 1.0e9 + beat);
        vec![
            line(0.0, 0.1, 0.0),
            line(f2 - f1, 0.05, 40.0),
            line(2.0 * f1 - f2, 0.1, -30.0),
            line(f1, 1.0, 10.0),
            line(f2, 0.9, 70.0),
            line(2.0 * f2 - f1, 0.08, 120.0),
            line(f1 + f2, 0.05, 0.0),
            line(3.0 * f1 + 2.0 * f2, 0.02, 15.0),
        ]
    }

    /// The waveform of DC and two cosines is their sum at every sample, from
    /// the first instant to the last.
    #[test]
    fn the_lines_rebuild_their_waveform() {
        let lines = [
            line(0.0, 0.25, 0.0),
            line(1.0e3, 1.0, -90.0),
            line(3.0e3, 0.2, 0.0),
        ];
        let span = waveform_span(&lines, 2.0).expect("a line above DC");
        let sampling = WaveformSampling::of(&lines, (0.0, span), 8_192).expect("a stretch");
        let outline = sampling.read(&lines, &|| true).expect("wanted");
        assert!(outline.whole);
        assert_eq!(outline.time.len(), sampling.samples());
        assert!((outline.time.last().unwrap() - 2.0e-3).abs() < 1.0e-15);
        for (&t, &v) in outline.time.iter().zip(outline.value.iter()) {
            let expected = 0.25 + (TAU * 1.0e3 * t).sin() + 0.2 * (TAU * 3.0e3 * t).cos();
            assert!(
                (v - expected).abs() < 1.0e-12,
                "{t}: {v} against {expected}"
            );
            assert!((waveform_at(&lines, t) - expected).abs() < 1.0e-12);
        }
    }

    /// Two tones a hertz apart at 1 GHz are read in as many samples as two
    /// tones 10 kHz apart, which is far fewer than their beats hold.
    #[test]
    fn close_tones_cost_no_more_than_far_ones() {
        let samples = |beat: f64| {
            let lines = close_tones(beat);
            let span = waveform_span(&lines, 2.0).expect("a beat");
            WaveformSampling::of(&lines, (0.0, span), 8_192)
                .expect("a stretch")
                .samples()
        };
        // A period of the carrier to each column, at 32 samples to a period
        // of the fifth harmonic.
        assert_eq!(samples(1.0e4), samples(1.0));
        assert!(samples(1.0) <= 8_192 * 170, "{}", samples(1.0));
        let every_sample = 16.0 * 5.0e9 * 2.0 / 1.0;
        assert!((samples(1.0) as f64) < every_sample / 1.0e5);
    }

    /// The least and greatest value of each column are values the waveform
    /// takes there, and no value it takes there is far past them.
    ///
    /// A column goes over whole periods of the carrier, 32 samples to a
    /// period of the highest line. Between an instant and the nearest one
    /// read, a line turns by at most half a step of its place in the period,
    /// and by its drift from the carrier's multiples over the time from one
    /// period gone over to the next.
    #[test]
    fn an_outline_holds_the_least_and_the_greatest_of_each_column() {
        const COLUMNS: usize = 64;
        let lines = close_tones(1.0e6);
        let span = waveform_span(&lines, 2.0).expect("a beat");
        let sampling = WaveformSampling::of(&lines, (0.0, span), COLUMNS).expect("a stretch");
        let every = WaveformSampling::of(&lines, (0.0, span), usize::MAX / 4).expect("a stretch");
        assert!(sampling.samples() < every.samples());
        let outline = sampling.read(&lines, &|| true).expect("wanted");
        let every = every.read(&lines, &|| true).expect("wanted");
        assert!(!outline.whole && every.whole);
        assert!(outline.time.len() <= 2 * COLUMNS);
        assert!(outline.time.windows(2).all(|pair| pair[0] < pair[1]));
        for (&t, &v) in outline.time.iter().zip(outline.value.iter()) {
            assert!((waveform_at(&lines, t) - v).abs() < 1.0e-9, "at {t}");
        }

        let width = span / COLUMNS as f64;
        let between = width / sampling.runs as f64;
        let missed: f64 = lines
            .iter()
            .map(|line| {
                let order = (line.frequency / 1.0e9).round();
                let drift = (line.frequency - order * 1.0e9).abs();
                let place = TAU * order * 1.0e9 * sampling.step / 2.0;
                line.magnitude() * (place + TAU * drift * between)
            })
            .sum();
        let extremes = |outline: &WaveformOutline, column: usize| {
            let from = column as f64 * width;
            outline
                .time
                .iter()
                .zip(outline.value.iter())
                .filter(|(t, _)| (from..from + width).contains(*t))
                .fold(
                    (f64::INFINITY, f64::NEG_INFINITY),
                    |(low, high), (_, &v)| (low.min(v), high.max(v)),
                )
        };
        for column in 0..COLUMNS {
            let (low, high) = extremes(&outline, column);
            let (least, greatest) = extremes(&every, column);
            assert!(
                low - least <= missed && greatest - high <= missed,
                "column {column}: {low}..{high} of {least}..{greatest}, {missed} allowed"
            );
        }
    }

    /// A waveform nobody waits for any more is given up.
    #[test]
    fn an_unwanted_waveform_is_given_up() {
        let lines = close_tones(1.0);
        let span = waveform_span(&lines, 2.0).expect("a beat");
        let sampling = WaveformSampling::of(&lines, (0.0, span), 8_192).expect("a stretch");
        assert_eq!(sampling.read(&lines, &|| false), None);
    }
}
