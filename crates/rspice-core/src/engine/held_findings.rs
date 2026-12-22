//! What the biases one analysis holds say about its converters: an input the
//! solver cannot tell from a decision threshold, and an output that is x.
//!
//! Both are warnings rather than refusals. The held discrete state is a
//! consistent answer, and the warning says what it rests on.

use super::CapabilityAnalysis;
#[cfg(feature = "veriloga")]
use crate::circuit::{
    ThresholdFinding, UnknownDrive, UnknownSite, UnknownSpan, unknown_drive_text,
};
use crate::{CircuitData, Value};
#[cfg(feature = "veriloga")]
use std::collections::HashMap;

/// The findings of one held bias.
#[derive(Default)]
pub(in crate::engine) struct HeldFindings {
    #[cfg(feature = "veriloga")]
    pub(in crate::engine) thresholds: Vec<ThresholdFinding>,
    #[cfg(feature = "veriloga")]
    pub(in crate::engine) unknown: Vec<UnknownSite>,
}

impl HeldFindings {
    /// Say what one bias holds: for `analysis`, at the operating point or at
    /// the transient state of time `at`.
    pub(in crate::engine) fn report(
        &self,
        circuit: &CircuitData,
        analysis: CapabilityAnalysis,
        at: Option<Value>,
    ) {
        #[cfg(feature = "veriloga")]
        {
            let time = at.map(|time| format!(" at t = {}", crate::circuit::si(time, "s")));
            let time = time.as_deref().unwrap_or("");
            for finding in &self.thresholds {
                let start = format!("{}{time}", sentence_start(analysis.label()));
                say(&start, [finding.cause()], format!("{start}: {finding}"));
            }
            // Every analysis of one run that starts from the operating point
            // holds the same x, so the notice names the bias.
            let bias = format!(
                "{}{time}",
                if at.is_some() {
                    "Transient state"
                } else {
                    "Operating point"
                }
            );
            let drives = distinct_drives(circuit, &self.unknown);
            if let Some(line) = unknown_drive_text(&drives, UnknownSpan::Bias(&bias)) {
                say(&bias, drives.iter().map(UnknownDrive::cause), line);
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (circuit, analysis, at);
    }
}

/// Say which converters a finished transient drove at their level for x from
/// time zero to its end.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn report_unknown_transient(circuit: &CircuitData) {
    let mut sites = circuit.unknown_sites();
    sites.retain(|site| site.output.from_start);
    let drives = distinct_drives(circuit, &sites);
    if let Some(line) = unknown_drive_text(&drives, UnknownSpan::Transient) {
        say("Transient", drives.iter().map(UnknownDrive::cause), line);
    }
}

/// The findings of a DC sweep's points, one entry per converter input and
/// per net.
#[derive(Default)]
pub(in crate::engine) struct SweptFindings {
    #[cfg(feature = "veriloga")]
    thresholds: Vec<SweptThreshold>,
    #[cfg(feature = "veriloga")]
    unknown: Vec<SweptUnknown>,
    /// The entry of `unknown` each converter output seen so far belongs to,
    /// or `None` where it drives no net.
    #[cfg(feature = "veriloga")]
    outputs: HashMap<(String, usize), Option<usize>>,
    #[cfg(feature = "veriloga")]
    points: usize,
}

/// A converter input on a decision boundary at some points of a sweep.
#[cfg(feature = "veriloga")]
struct SweptThreshold {
    first: Value,
    points: usize,
    finding: ThresholdFinding,
}

/// A net driven at its level for x at some points of a sweep.
#[cfg(feature = "veriloga")]
struct SweptUnknown {
    drive: UnknownDrive,
    points: usize,
    /// The last point counted: two outputs can drive one net from one driver.
    last: usize,
}

impl SweptFindings {
    /// Take the findings of the point at sweep value `value`.
    pub(in crate::engine) fn note(
        &mut self,
        circuit: &CircuitData,
        value: Value,
        found: HeldFindings,
    ) {
        #[cfg(feature = "veriloga")]
        {
            self.points += 1;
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
            self.note_unknown(circuit, found.unknown);
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (circuit, value, found);
    }

    /// Count the x outputs of the present point, looking up what is behind an
    /// output only the first time the sweep meets it.
    #[cfg(feature = "veriloga")]
    fn note_unknown(&mut self, circuit: &CircuitData, sites: Vec<UnknownSite>) {
        let (known, new): (Vec<_>, Vec<_>) = sites
            .into_iter()
            .map(|site| (circuit.unknown_site_key(&site), site))
            .partition(|(key, _)| self.outputs.contains_key(key));
        let (new_keys, new_sites): (Vec<_>, Vec<_>) = new.into_iter().unzip();
        for (key, drive) in new_keys.iter().zip(circuit.unknown_drives(&new_sites)) {
            let entry = drive.map(|drive| {
                let same = |swept: &SweptUnknown| swept.drive.is_same(&drive);
                self.unknown.iter().position(same).unwrap_or_else(|| {
                    self.unknown.push(SweptUnknown {
                        drive,
                        points: 0,
                        last: 0,
                    });
                    self.unknown.len() - 1
                })
            });
            self.outputs.insert(key.clone(), entry);
        }
        for key in known.iter().map(|(key, _)| key).chain(&new_keys) {
            let Some(entry) = self.outputs[key] else {
                continue;
            };
            let swept = &mut self.unknown[entry];
            if swept.last != self.points {
                swept.last = self.points;
                swept.points += 1;
            }
        }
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
                    [swept.finding.cause()],
                    format!("DC sweep, {points}: {}", swept.finding),
                );
            }
            let (drives, points): (Vec<_>, Vec<_>) = self
                .unknown
                .iter()
                .map(|swept| (swept.drive.clone(), swept.points))
                .unzip();
            let span = UnknownSpan::Sweep {
                total: self.points,
                points: &points,
            };
            if let Some(line) = unknown_drive_text(&drives, span) {
                say("DC sweep", drives.iter().map(UnknownDrive::cause), line);
            }
        }
    }
}

/// The nets behind `sites`, once each.
#[cfg(feature = "veriloga")]
fn distinct_drives(circuit: &CircuitData, sites: &[UnknownSite]) -> Vec<UnknownDrive> {
    let mut seen = std::collections::HashSet::new();
    let mut drives: Vec<_> = circuit
        .unknown_drives(sites)
        .into_iter()
        .flatten()
        .collect();
    drives.retain(|drive| seen.insert(drive.cause()));
    drives
}

/// Say `line` once per run for the same `causes`: a stepped run that finds
/// them again at another supply says nothing new.
#[cfg(feature = "veriloga")]
fn say(start: &str, causes: impl IntoIterator<Item = String>, line: String) {
    let causes = causes.into_iter().collect::<Vec<_>>().join("; ");
    if crate::log_scope::first_saying(&format!("{start}: {causes}")) {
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
