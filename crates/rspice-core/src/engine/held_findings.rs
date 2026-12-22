//! What the biases one analysis holds say about its converters: an input the
//! solver cannot tell from a decision threshold.
//!
//! These are warnings rather than refusals. The held discrete state is a
//! consistent answer, and the warning says what it rests on.

use super::CapabilityAnalysis;
use crate::Value;
#[cfg(feature = "veriloga")]
use crate::circuit::ThresholdFinding;

/// The findings of one held bias.
#[derive(Default)]
pub(in crate::engine) struct HeldFindings {
    #[cfg(feature = "veriloga")]
    pub(in crate::engine) thresholds: Vec<ThresholdFinding>,
}

impl HeldFindings {
    /// Say what one bias holds: for `analysis`, at the operating point or at
    /// the transient state of time `at`.
    pub(in crate::engine) fn report(&self, analysis: CapabilityAnalysis, at: Option<Value>) {
        #[cfg(feature = "veriloga")]
        {
            let time = at.map(|time| format!(" at t = {}", crate::circuit::si(time, "s")));
            let time = time.as_deref().unwrap_or("");
            for finding in &self.thresholds {
                let start = format!("{}{time}", sentence_start(analysis.label()));
                say(&start, &finding.cause(), format!("{start}: {finding}"));
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (analysis, at);
    }
}

/// The findings of a DC sweep's points, one entry per converter input.
#[derive(Default)]
pub(in crate::engine) struct SweptFindings {
    #[cfg(feature = "veriloga")]
    thresholds: Vec<SweptThreshold>,
}

/// A converter input on a decision boundary at some points of a sweep.
#[cfg(feature = "veriloga")]
struct SweptThreshold {
    first: Value,
    points: usize,
    finding: ThresholdFinding,
}

impl SweptFindings {
    /// Take the findings of the point at sweep value `value`.
    pub(in crate::engine) fn note(&mut self, value: Value, found: HeldFindings) {
        #[cfg(feature = "veriloga")]
        {
            for finding in found.thresholds {
                match self.thresholds.iter_mut().find(|known| {
                    known.finding.converter == finding.converter && known.finding.net == finding.net
                }) {
                    Some(known) => known.points += 1,
                    None => self.thresholds.push(SweptThreshold {
                        first: value,
                        points: 1,
                        finding,
                    }),
                }
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (value, found);
    }

    /// Say what the sweep held, once for the whole of it.
    pub(in crate::engine) fn report(&self) {
        #[cfg(feature = "veriloga")]
        {
            for swept in &self.thresholds {
                let first = plain_number(swept.first);
                let points = if swept.points == 1 {
                    format!("at sweep value {first}")
                } else {
                    format!("at {} points, the first at {first}", swept.points)
                };
                say(
                    "DC sweep",
                    &swept.finding.cause(),
                    format!("DC sweep, {points}: {}", swept.finding),
                );
            }
        }
    }
}

/// Say `line` once per run for the same `cause`: a stepped run that finds
/// it again at another supply says nothing new.
#[cfg(feature = "veriloga")]
fn say(start: &str, cause: &str, line: String) {
    if crate::log_scope::first_saying(&format!("{start}: {cause}")) {
        log::warn!("{line}");
    }
}

/// `label` with its first letter a capital.
#[cfg(feature = "veriloga")]
fn sentence_start(label: &str) -> String {
    let mut letters = label.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// A swept value, which has no unit here, to six significant digits.
#[cfg(feature = "veriloga")]
fn plain_number(value: Value) -> String {
    let rounded: Value = format!("{value:.5e}").parse().unwrap_or(value);
    if rounded == 0.0 || (1.0e-3..1.0e6).contains(&rounded.abs()) {
        format!("{rounded}")
    } else {
        format!("{rounded:e}")
    }
}
