//! An eye folded from a record: what it is folded by, and what came of it.
//!
//! An eye is a picture of one bit period. Which bit period is a question the
//! waveform can usually but not always answer — a pattern whose shortest run
//! is two bits is genuinely indistinguishable from one running at half the
//! rate — so every commercial eye instrument takes the data rate as an input
//! and shows what it is currently folding at. This module carries the
//! reader's choice, the fold, and where the period of the eye came from.

use serde::{Deserialize, Serialize};

use crate::engine_evidence::{
    EyeData, EyeDataBuilder, UiEstimateRejection, centring_delay, clock_trigger, crossing_phase_at,
    estimate_unit_interval, fold_anchor,
};
use crate::number_format::fmt_si_significant;
use crate::waveform::{HeldColumn, RetainedWaveform, WaveformValues};

/// Where the eye's unit interval comes from.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum EyeTimebase {
    /// Recover it from the waveform.
    #[default]
    Auto,
    /// Fold at the unit interval the reader stated, in seconds.
    Explicit { unit_interval: f64 },
}

/// A clock signal an eye is triggered from: each acquisition starts at one
/// of its rising crossings of `threshold`, in volts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EyeClockSignal {
    pub signal: String,
    pub threshold: f64,
}

/// What folds the eye, as ViVA's eye assistant offers it: a recovered or a
/// stated ideal clock, with an optional offset, or a clock signal with a
/// threshold; and the signal folded.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EyeFold {
    /// The signal folded; `None` folds the signal the spectrum reads.
    pub source: Option<String>,
    /// The ideal clock's period, recovered or stated.
    pub timebase: EyeTimebase,
    /// When the ideal clock's first edge falls, in seconds: the time every
    /// acquisition starts at, a period apart. `None` places the data's
    /// crossings half a unit interval in, so the opening is centred.
    pub offset: Option<f64>,
    /// The clock signal the eye is triggered from instead of an ideal
    /// clock.
    pub clock: Option<EyeClockSignal>,
}

impl EyeFold {
    /// Whether the offset and the clock a loaded eye was folded with are
    /// the ones asked for, ignoring the period, which the provenance
    /// answers.
    pub fn same_trigger(&self, other: &Self) -> bool {
        self.source == other.source
            && self.offset.map(f64::to_bits) == other.offset.map(f64::to_bits)
            && self.clock == other.clock
    }
}

/// What the eye on screen was actually folded at.
#[derive(Debug, Clone, PartialEq)]
pub enum EyeTimebaseProvenance {
    /// Recovered from the waveform.
    Auto {
        unit_interval: f64,
        edge_count: usize,
        rms_residual_ui: f64,
        low_confidence: bool,
    },
    /// Stated by the reader.
    Explicit {
        unit_interval: f64,
        /// The record's crossings do not agree on a phase at this rate.
        ///
        /// The eye is folded anyway — the reader asked for this rate, and
        /// refusing it would make the control decorative — but every figure
        /// quoted off it is then a property of the fold rather than of the
        /// signal, so the viewer has to say so.
        ///
        /// This is a fact about the data at the requested rate, not a second
        /// rate: it deliberately takes no part in the staleness comparison
        /// that decides whether the eye on screen still answers the rate
        /// being asked for.
        incoherent: bool,
    },
    /// Triggered from a clock signal's rising edges, at their median
    /// spacing.
    Triggered {
        unit_interval: f64,
        edge_count: usize,
    },
    /// Nothing was folded: the waveform does not carry a recoverable bit
    /// period and the reader has not stated one.
    AutoRejected(UiEstimateRejection),
    /// Nothing was folded: the clock signal does not trigger, or is not in
    /// the result; the reason in the reader's words.
    ClockRejected(String),
    /// Nothing was folded: the record could not be read, its store having failed or the record
    /// being larger than the loaded results may hold.
    Unreadable(String),
}

impl EyeTimebaseProvenance {
    /// Why no eye could be folded, in the reader's terms; asked only where
    /// none was.
    ///
    /// Each says what is missing and what to do about it, because the remedy
    /// is the same in every case and the reader cannot be expected to infer
    /// it from a refusal.
    pub fn rejection_hint(&self, source: &str) -> Option<String> {
        let rejection = match self {
            Self::AutoRejected(rejection) => rejection,
            Self::Unreadable(reason) => {
                return Some(format!("{source} could not be read: {reason}"));
            }
            Self::ClockRejected(reason) => return Some(reason.clone()),
            // The period is known and no acquisition fits in the record.
            Self::Auto { unit_interval, .. }
            | Self::Explicit { unit_interval, .. }
            | Self::Triggered { unit_interval, .. } => {
                let remedy = if matches!(self, Self::Explicit { .. }) {
                    "run a longer transient or set a higher data rate"
                } else {
                    "run a longer transient"
                };
                return Some(format!(
                    "{source} is too short to fold an eye at {} a bit: the first \
                     {EYE_SKIP_INITIAL} bits are left out while the circuit settles — {remedy}",
                    fmt_si_significant(*unit_interval, "s", 3),
                ));
            }
        };
        Some(match rejection {
            UiEstimateRejection::NoSignalSwing => {
                format!("{source} never changes level — an eye needs transitions to fold")
            }
            UiEstimateRejection::TooFewTransitions { crossings } => format!(
                "Only {crossings} transitions in {source} — set the data rate to fold the eye"
            ),
            UiEstimateRejection::NoConsistentFundamental { .. } => {
                format!("No consistent bit period in {source} — set the data rate to fold the eye")
            }
        })
    }
}

/// The time and value columns of a clock signal; `Err` says which clock is
/// not in the result.
pub type ClockColumns = Result<(WaveformValues, WaveformValues), String>;

/// The time and value columns of the clock signal `fold` triggers from,
/// when it names one; `Err` names a clock `waveforms` do not hold.
pub fn clock_of<W: AsRef<RetainedWaveform>>(
    waveforms: &[W],
    fold: &EyeFold,
) -> Option<ClockColumns> {
    fold.clock.as_ref().map(|clock| {
        waveforms
            .iter()
            .map(AsRef::as_ref)
            .find(|waveform| waveform.name == clock.signal)
            .map(|waveform| (waveform.x.clone(), waveform.y.clone()))
            .ok_or_else(|| format!("The clock signal {} is not in this result", clock.signal))
    })
}

/// Number of unit intervals the folded window spans.
const EYE_WINDOW_UI: u32 = 2;
/// Bits skipped at the head of the record while the circuit settles.
const EYE_SKIP_INITIAL: usize = 2;

/// Fold a transient waveform into an eye, and say what it was folded at.
///
/// The one place the eye is built, for its sheet and for a printed page.
pub fn build_eye_from_waveform(
    time: &[f64],
    values: &[f64],
    timebase: EyeTimebase,
) -> (Option<EyeData>, EyeTimebaseProvenance) {
    // The anchor puts the crossings at half-integer phases so the opening
    // lands at the centre of the window, where the height, the noise slice
    // and every compliance mask are measured.
    let (unit_interval, anchor, provenance) = match timebase {
        EyeTimebase::Auto => match estimate_unit_interval(time, values) {
            Ok(estimate) => (
                estimate.unit_interval,
                fold_anchor(estimate.mean_crossing_phase, estimate.unit_interval),
                EyeTimebaseProvenance::Auto {
                    unit_interval: estimate.unit_interval,
                    edge_count: estimate.crossing_count,
                    rms_residual_ui: estimate.rms_residual_ui,
                    low_confidence: estimate.low_confidence,
                },
            ),
            // Nothing is drawn: an eye folded at a period the waveform does
            // not have is a picture of the fold, not of the signal.
            Err(rejection) => {
                return (None, EyeTimebaseProvenance::AutoRejected(rejection));
            }
        },
        EyeTimebase::Explicit { unit_interval } => {
            // The stated rate is folded at either way. Whether the crossings
            // agree with it is a separate fact and the reader's to keep: an
            // eye folded at a rate the data does not run at still draws, and
            // nothing about the picture admits it.
            let fit = crossing_phase_at(time, values, unit_interval);
            (
                unit_interval,
                fit.and_then(|fit| fold_anchor(fit.phase, unit_interval)),
                EyeTimebaseProvenance::Explicit {
                    unit_interval,
                    incoherent: fit.is_some_and(|fit| !fit.is_coherent()),
                },
            )
        }
    };

    let eye_data = EyeDataBuilder::new()
        .bit_period(unit_interval)
        .ui_count(EYE_WINDOW_UI)
        .skip_initial(EYE_SKIP_INITIAL)
        .fold_anchor(anchor)
        .build(time, values);
    ((eye_data.trace_count() > 0).then_some(eye_data), provenance)
}

/// A source's time and value columns, as the reader service holds them.
type SourceColumns = (HeldColumn, HeldColumn);

/// Both columns of an eye's source. An eye folds every sample of the record, so the job asks the
/// reader service for them whole and waits, off the frame; a record past the loaded-results
/// budget is refused.
fn whole_source(time: &WaveformValues, values: &WaveformValues) -> Result<SourceColumns, String> {
    Ok((time.fetch_whole_waiting()?, values.fetch_whole_waiting()?))
}

/// Fold the record `time` and `values` hold at `fold`, on its ideal clock
/// or on the clock signal `clock` holds.
pub fn fold_eye(
    time: &WaveformValues,
    values: &WaveformValues,
    clock: Option<&ClockColumns>,
    fold: &EyeFold,
) -> (Option<EyeData>, EyeTimebaseProvenance) {
    match whole_source(time, values) {
        Ok((time, values)) => match clock {
            None => build_eye_on_ideal_clock(&time, &values, fold),
            Some(Err(reason)) => (None, EyeTimebaseProvenance::ClockRejected(reason.clone())),
            Some(Ok((clock_time, clock_values))) => {
                match (
                    clock_time.fetch_whole_waiting(),
                    clock_values.fetch_whole_waiting(),
                ) {
                    (Ok(clock_time), Ok(clock_values)) => build_eye_on_clock_signal(
                        &time,
                        &values,
                        (&*clock_time, &*clock_values),
                        fold,
                    ),
                    (Err(reason), _) | (_, Err(reason)) => {
                        (None, EyeTimebaseProvenance::Unreadable(reason))
                    }
                }
            }
        },
        Err(reason) => (None, EyeTimebaseProvenance::Unreadable(reason)),
    }
}

/// Fold on an ideal clock: recovered or stated, from the offset the reader
/// stated or with the opening centred.
pub fn build_eye_on_ideal_clock(
    time: &[f64],
    values: &[f64],
    fold: &EyeFold,
) -> (Option<EyeData>, EyeTimebaseProvenance) {
    let Some(offset) = fold.offset else {
        return build_eye_from_waveform(time, values, fold.timebase);
    };
    let unit_interval = match fold.timebase {
        EyeTimebase::Explicit { unit_interval } => unit_interval,
        EyeTimebase::Auto => return build_eye_from_waveform(time, values, fold.timebase),
    };
    let incoherent =
        crossing_phase_at(time, values, unit_interval).is_some_and(|fit| !fit.is_coherent());
    let eye_data = EyeDataBuilder::new()
        .bit_period(unit_interval)
        .ui_count(EYE_WINDOW_UI)
        .skip_initial(EYE_SKIP_INITIAL)
        .fold_anchor(Some(offset))
        .build(time, values);
    (
        (eye_data.trace_count() > 0).then_some(eye_data),
        EyeTimebaseProvenance::Explicit {
            unit_interval,
            incoherent,
        },
    )
}

/// Fold from a clock signal: every acquisition starts at one of its rising
/// crossings of the threshold, delayed by the offset the reader stated or
/// by what centres the data's crossings.
pub fn build_eye_on_clock_signal(
    time: &[f64],
    values: &[f64],
    clock: (&[f64], &[f64]),
    fold: &EyeFold,
) -> (Option<EyeData>, EyeTimebaseProvenance) {
    let Some(signal) = fold.clock.as_ref() else {
        return build_eye_on_ideal_clock(time, values, fold);
    };
    let trigger = match clock_trigger(clock.0, clock.1, signal.threshold) {
        Ok(trigger) => trigger,
        Err(rejection) => {
            return (
                None,
                EyeTimebaseProvenance::ClockRejected(format!(
                    "No eye from the clock {}: {rejection}",
                    signal.signal
                )),
            );
        }
    };
    let (low, high) = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
    let level = 0.5 * (low + high);
    let delay = fold
        .offset
        .or_else(|| centring_delay(&trigger, time, values, level))
        .unwrap_or(0.0);
    let edge_count = trigger.edges.len();
    let starts: Vec<f64> = trigger.edges.iter().map(|edge| edge + delay).collect();
    let eye_data = EyeDataBuilder::new()
        .bit_period(trigger.period)
        .ui_count(EYE_WINDOW_UI)
        .skip_initial(EYE_SKIP_INITIAL)
        .triggers(starts)
        .build(time, values);
    (
        (eye_data.trace_count() > 0).then_some(eye_data),
        EyeTimebaseProvenance::Triggered {
            unit_interval: trigger.period,
            edge_count,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two periods of a pulse carry the four edges a bit period is read from
    /// and are four bits long: too short to cut an acquisition from once the
    /// circuit has had its two bits to settle. The refusal names the signal
    /// and says what to do, for a period recovered and for one stated. Two
    /// periods more fold.
    #[test]
    fn a_record_too_short_for_an_eye_says_so() {
        let pulse = |periods: u32| -> (Vec<f64>, Vec<f64>) {
            (0..=periods * 100)
                .map(|step| {
                    let high = (1..=50).contains(&(step % 100));
                    (f64::from(step) * 1e-6, f64::from(u8::from(high)))
                })
                .unzip()
        };
        let (time, values) = pulse(2);
        let stated = EyeTimebase::Explicit {
            unit_interval: 50e-6,
        };
        for (timebase, remedy) in [
            (EyeTimebase::Auto, "run a longer transient"),
            (stated, "run a longer transient or set a higher data rate"),
        ] {
            let (eye, provenance) = build_eye_from_waveform(&time, &values, timebase);
            assert!(eye.is_none(), "{timebase:?}");
            let hint = provenance.rejection_hint("V(in)").expect("a reason");
            assert!(
                hint.starts_with("V(in) is too short to fold an eye at 50")
                    && hint.ends_with(remedy),
                "{hint}"
            );
        }
        let (time, values) = pulse(4);
        assert!(
            build_eye_from_waveform(&time, &values, EyeTimebase::Auto)
                .0
                .is_some()
        );
    }
}
