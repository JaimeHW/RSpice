//! One run held against its reference, a row for each measurement and each
//! waveform at each point the runs solved.
//!
//! The rows are made of what is in memory: names, values and how many samples
//! each waveform has. The samples themselves are read and compared off the
//! frame, one waveform at a time, and each result is put in its row as it
//! comes. A row that could not be compared says why and is counted; it is
//! never quietly taken for a pass.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};

use rspice_app_services::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_results::counterpart::{NoCounterpart, counterparts};
use rspice_results::point_readings::{PointKind, PointPlace};
use rspice_results::waveform::{BEING_READ, HeldColumn, WaveformValues};
use rspice_results::waveform_envelope::{Departure, Envelope, EnvelopeRule, envelope};
use rspice_results::waveform_walk::{Curve, is_degrees};

use super::*;
use crate::state::{
    AnalysisResult, AnalysisResultSourceDomain, RegressionSpecificationPolicy,
    RegressionTargetKind, RegressionTargetSelector, RegressionToleranceRule, RetainedTrace,
    SimulationRun,
};

/// What a row compares.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Values {
    Measurement {
        reference: f64,
        current: f64,
    },
    Waveform {
        reference: WaveformPlace,
        current: WaveformPlace,
        /// The unit of what the current run was swept over, where it states
        /// one.
        x_unit: String,
        /// How the two compare; `None` until that is known.
        found: Option<Result<Found, String>>,
    },
    /// A target the two runs could not be compared on, or a rule whose target
    /// neither run holds.
    Gap {
        detail: String,
        orphan: bool,
    },
}

/// Where in its run a waveform is, and how many samples it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaveformPlace {
    pub(super) analysis: usize,
    pub(super) waveform: usize,
    pub(super) points: usize,
}

/// How two waveforms compare, and the span of X each has samples over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Found {
    pub(super) envelope: Envelope,
    pub(super) reference: (f64, f64),
    pub(super) current: (f64, f64),
    /// The least and the greatest value of the reference.
    pub(super) values: (f64, f64),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ReferenceRow {
    pub(super) target: Option<RegressionTargetSelector>,
    /// The point of the run it was read at; `None` for a rule with no target.
    pub(super) point: Option<PointPlace>,
    pub(super) name: String,
    pub(super) values: Values,
    /// The unit the compared values are in, as their producer states it;
    /// empty when it states none.
    pub(super) unit: String,
    pub(super) rule: Option<RegressionToleranceRule>,
    /// `None` for a row that compares nothing, and until its waveforms are
    /// compared.
    pub(super) verdict: Option<RegressionVerdict>,
}

impl ReferenceRow {
    pub(super) const fn orphan(&self) -> bool {
        matches!(self.values, Values::Gap { orphan: true, .. })
    }

    /// Whether the row's tolerance can be entered: it compares a target.
    pub(super) const fn editable(&self) -> bool {
        self.target.is_some() && !matches!(self.values, Values::Gap { .. })
    }

    /// Whether the row's waveforms are still to be compared.
    pub(super) const fn pending(&self) -> bool {
        matches!(self.values, Values::Waveform { found: None, .. })
    }

    /// How the row's waveforms compare, where that is known.
    pub(super) const fn found(&self) -> Option<&Found> {
        match &self.values {
            Values::Waveform {
                found: Some(Ok(found)),
                ..
            } => Some(found),
            _ => None,
        }
    }

    /// Whether it is of the nominal point, or of a run that names none.
    pub(super) fn at_nominal(&self) -> bool {
        self.point
            .as_ref()
            .is_none_or(|point| point.kind == PointKind::Nominal)
    }

    /// By how much the two runs differ at most, without its sign; `None`
    /// where that is not known.
    pub(super) fn change(&self) -> Option<f64> {
        match &self.values {
            Values::Measurement { reference, current } => Some((current - reference).abs()),
            Values::Waveform { .. } => Some(self.found()?.envelope.largest?.difference),
            Values::Gap { .. } => None,
        }
    }

    /// The least and the greatest value the reference run holds here; `None`
    /// where that is not known.
    pub(super) fn reference_values(&self) -> Option<(f64, f64)> {
        match &self.values {
            Values::Measurement { reference, .. } => Some((*reference, *reference)),
            Values::Waveform { .. } => Some(self.found()?.values),
            Values::Gap { .. } => None,
        }
    }

    /// Whether the two runs hold the same here; `None` where that is not
    /// known.
    pub(super) fn differs(&self) -> Option<bool> {
        match &self.values {
            Values::Measurement { reference, current } => {
                Some(reference.to_bits() != current.to_bits())
            }
            Values::Waveform { .. } => self.found().map(|found| {
                !found.envelope.covered
                    || found
                        .envelope
                        .largest
                        .is_none_or(|largest| largest.difference > 0.0)
            }),
            Values::Gap { .. } => None,
        }
    }

    /// The point as the table and the exported cases name it; `None` in the
    /// row of a run with no points.
    pub(super) fn point_name(&self) -> Option<&str> {
        let point = self.point.as_ref()?;
        match point.kind {
            PointKind::Nominal => Some("Nominal"),
            PointKind::Corner | PointKind::Sweep | PointKind::Trial => point.name.as_deref(),
        }
    }

    /// Put in what comparing the waveforms found, and judge it.
    fn answer(&mut self, answer: Result<Found, String>, runs: Runs) {
        if let Values::Waveform { found, x_unit, .. } = &mut self.values {
            self.verdict = Some(waveform_verdict(&answer, self.rule.as_ref(), x_unit, runs));
            *found = Some(answer);
        }
    }
}

/// The numbers of the reference and the current run, for the sentences that
/// name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Runs {
    pub(super) reference: u64,
    pub(super) current: u64,
}

/// What a tolerance names in `analysis`: the analysis of its test, whatever
/// point it was solved at.
fn selector(
    analysis: &AnalysisResult,
    kind: RegressionTargetKind,
    name: &str,
    occurrence: usize,
) -> Option<RegressionTargetSelector> {
    let provenance = analysis.provenance.as_ref()?;
    Some(RegressionTargetSelector {
        source_domain: provenance.source_domain(),
        source_instance_id: provenance.authored_source_instance_id(),
        kind,
        name: name.to_ascii_lowercase(),
        occurrence: u32::try_from(occurrence).ok()?,
    })
}

/// The names in order, each with how many of the same came before it: what
/// tells two measurements of one name apart. Names differ in more than case.
fn occurrences<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, usize)> {
    let mut seen = HashMap::<String, usize>::new();
    names
        .map(|name| {
            let name = name.to_ascii_lowercase();
            let count = seen.entry(name.clone()).or_default();
            *count += 1;
            (name, *count - 1)
        })
        .collect()
}

/// Every row of `current` held against `reference` under `rules`, the
/// waveforms among them where the plan's policy compares them, their samples
/// not yet read. Each point's rows stand together: the nominal point's, then
/// each corner's, sweep point's and trial's.
pub(super) fn reference_rows(
    reference: &SimulationRun,
    current: &SimulationRun,
    rules: &[RegressionToleranceRule],
    policy: RegressionSpecificationPolicy,
) -> Vec<ReferenceRow> {
    let runs = Runs {
        reference: reference.id,
        current: current.id,
    };
    let waveforms = regression_requires_waveforms(policy);
    let pairs = counterparts(current, reference);
    let mut rows = Vec::new();
    let mut answered = vec![false; reference.analyses.len()];
    let mut alone = Vec::new();
    for (index, pair) in pairs.into_iter().enumerate() {
        match pair {
            Ok(other) => {
                answered[other] = true;
                analysis_rows(
                    (reference, other),
                    (current, index),
                    waveforms,
                    runs,
                    &mut rows,
                );
            }
            Err(why) => alone.push((&current.analyses[index], why, runs.reference)),
        }
    }
    let matched = rows
        .iter()
        .filter_map(|row| row.target.as_ref())
        .map(|target| target.source_instance_id)
        .collect::<HashSet<_>>();
    let current_analyses = current
        .analyses
        .iter()
        .filter_map(authored)
        .collect::<HashSet<_>>();
    alone.extend(
        reference
            .analyses
            .iter()
            .zip(&answered)
            .filter(|(_, answered)| !**answered)
            .map(|(analysis, _)| {
                let why = if authored(analysis).is_some_and(|id| current_analyses.contains(&id)) {
                    NoCounterpart::Point
                } else {
                    NoCounterpart::Analysis
                };
                (analysis, why, runs.current)
            }),
    );
    rows.extend(missing_rows(&alone, &matched));
    // A target has a row at every point, so its rule is looked up once a row
    // rather than its rows once a rule.
    let of_target = rules
        .iter()
        .enumerate()
        .map(|(index, rule)| (TargetKey::of(&rule.target), index))
        .collect::<HashMap<_, _>>();
    let mut known = vec![false; rules.len()];
    for row in &mut rows {
        if let Some(rule) = row
            .target
            .as_ref()
            .and_then(|target| of_target.get(&TargetKey::of(target)).copied())
        {
            row.rule = Some(rules[rule].clone());
            known[rule] = true;
        }
    }
    for (rule, known) in rules.iter().zip(known) {
        let compared = waveforms || rule.target.kind == RegressionTargetKind::Measurement;
        if compared && !known && !holds(reference, &rule.target) && !holds(current, &rule.target) {
            rows.push(ReferenceRow {
                target: Some(rule.target.clone()),
                point: None,
                name: rule.target.name.clone(),
                values: Values::Gap {
                    detail: "Neither run holds this rule's target.".to_owned(),
                    orphan: true,
                },
                unit: String::new(),
                rule: Some(rule.clone()),
                verdict: None,
            });
        }
    }
    for row in &mut rows {
        if let Values::Measurement { reference, current } = row.values {
            row.verdict = Some(measurement_verdict(reference, current, row.rule.as_ref()));
        }
    }
    // Stable: a point's rows keep the order they were found in.
    rows.sort_by_key(|row| {
        row.point
            .as_ref()
            .map_or(4, |point| section(point.kind) as u8)
    });
    rows
}

/// A target as a map looks it up: everything that tells it from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct TargetKey<'a> {
    source_domain: AnalysisResultSourceDomain,
    source_instance_id: crate::product::AnalysisInstanceId,
    waveform: bool,
    name: &'a str,
    occurrence: u32,
}

impl<'a> TargetKey<'a> {
    pub(super) fn of(target: &'a RegressionTargetSelector) -> Self {
        Self {
            source_domain: target.source_domain,
            source_instance_id: target.source_instance_id,
            waveform: target.kind == RegressionTargetKind::Waveform,
            name: &target.name,
            occurrence: target.occurrence,
        }
    }
}

/// The kind of point a row is of, in the order a signal lists its points, as
/// Corners groups them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    Nominal,
    Corners,
    SweepPoints,
    Trials,
}

pub(super) const fn section(kind: PointKind) -> Section {
    match kind {
        PointKind::Nominal => Section::Nominal,
        PointKind::Corner => Section::Corners,
        PointKind::Sweep => Section::SweepPoints,
        PointKind::Trial => Section::Trials,
    }
}

fn authored(analysis: &AnalysisResult) -> Option<crate::product::AnalysisInstanceId> {
    analysis
        .provenance
        .as_ref()
        .map(rspice_results::provenance::AnalysisResultProvenance::authored_source_instance_id)
}

/// Whether any analysis of `run` holds what `target` names.
fn holds(run: &SimulationRun, target: &RegressionTargetSelector) -> bool {
    run.analyses.iter().any(|analysis| {
        authored(analysis) == Some(target.source_instance_id) && {
            let same = |name: &&str| name.eq_ignore_ascii_case(&target.name);
            let count = match target.kind {
                RegressionTargetKind::Measurement => analysis
                    .measurements
                    .iter()
                    .map(|measurement| measurement.name.as_str())
                    .filter(same)
                    .count(),
                RegressionTargetKind::Waveform => analysis
                    .waveforms
                    .iter()
                    .map(|waveform| waveform.name.as_str())
                    .filter(same)
                    .count(),
            };
            count > target.occurrence as usize
        }
    })
}

/// A row for each analysis one run solved and the other did not, or one for
/// all its points where the other solved none of them. `matched` holds the
/// analyses the two have a point of in common.
fn missing_rows(
    alone: &[(&AnalysisResult, NoCounterpart, u64)],
    matched: &HashSet<crate::product::AnalysisInstanceId>,
) -> Vec<ReferenceRow> {
    let mut told = HashSet::new();
    alone
        .iter()
        .filter_map(|(analysis, why, run)| {
            let own = authored(analysis);
            let whole = own.is_none_or(|own| !matched.contains(&own));
            if whole && own.is_some() && !told.insert((own, *run)) {
                return None;
            }
            let run = format!("Run {run}");
            let detail = match why {
                NoCounterpart::Point if whole => {
                    format!("{run} solved it at other points.")
                }
                NoCounterpart::Point => format!("{run} has no result at this point."),
                NoCounterpart::Analysis => format!("{run} has no result of this analysis."),
            };
            let place = PointPlace::of(analysis.provenance.as_ref());
            Some(ReferenceRow {
                target: None,
                point: (!whole || place.kind == PointKind::Nominal).then_some(place),
                name: analysis.label.clone(),
                values: Values::Gap {
                    detail,
                    orphan: false,
                },
                unit: String::new(),
                rule: None,
                verdict: None,
            })
        })
        .collect()
}

/// The rows of one analysis both runs solved: its measurements by name, its
/// waveforms as the run lists them, and then what only one of the two holds.
fn analysis_rows(
    (reference_run, reference_index): (&SimulationRun, usize),
    (current_run, current_index): (&SimulationRun, usize),
    waveforms: bool,
    runs: Runs,
    rows: &mut Vec<ReferenceRow>,
) {
    let (reference, current) = (
        &reference_run.analyses[reference_index],
        &current_run.analyses[current_index],
    );
    let place = PointPlace::of(current.provenance.as_ref());
    let row = |target, name: String, values, unit| ReferenceRow {
        target,
        point: Some(place.clone()),
        name,
        values,
        unit,
        rule: None,
        verdict: None,
    };
    let mut gaps = Vec::new();
    let mut gap = |target: Option<RegressionTargetSelector>, name: String, detail: String| {
        gaps.push(row(
            target,
            name,
            Values::Gap {
                detail,
                orphan: false,
            },
            String::new(),
        ));
    };

    let named = |analysis: &AnalysisResult| {
        occurrences(
            analysis
                .measurements
                .iter()
                .map(|measurement| measurement.name.as_str()),
        )
    };
    let (own, theirs) = (named(current), named(reference));
    let mut others = places(&theirs);
    let mut measured = Vec::new();
    for (index, (name, occurrence)) in own.iter().enumerate() {
        let target = selector(
            current,
            RegressionTargetKind::Measurement,
            name,
            *occurrence,
        );
        let Some(other) = others.remove(&own[index]) else {
            gap(
                target,
                name.clone(),
                format!("Run {} did not measure it.", runs.reference),
            );
            continue;
        };
        let (current, reference) = (&current.measurements[index], &reference.measurements[other]);
        match (
            number(reference, runs.reference),
            number(current, runs.current),
        ) {
            (Ok(reference_value), Ok(current_value)) => {
                // The unit the producer stated the value in, the current run's
                // first; a measurement that states none is shown bare.
                let unit = [current, reference]
                    .into_iter()
                    .find_map(|measurement| {
                        measurement
                            .units
                            .as_ref()
                            .and_then(|units| units.value.symbol())
                    })
                    .unwrap_or_default()
                    .to_owned();
                measured.push(row(
                    target,
                    name.clone(),
                    Values::Measurement {
                        reference: reference_value,
                        current: current_value,
                    },
                    unit,
                ));
            }
            (Err(why), _) | (_, Err(why)) => gap(target, name.clone(), why),
        }
    }
    for key in theirs.iter().filter(|key| others.contains_key(key)) {
        gap(
            selector(reference, RegressionTargetKind::Measurement, &key.0, key.1),
            key.0.clone(),
            format!("Run {} did not measure it.", runs.current),
        );
    }
    measured.sort_by(|left: &ReferenceRow, right| left.name.cmp(&right.name));
    rows.append(&mut measured);

    if waveforms {
        let named = |analysis: &AnalysisResult| {
            occurrences(
                analysis
                    .waveforms
                    .iter()
                    .map(|waveform| waveform.name.as_str()),
            )
        };
        let (own, theirs) = (named(current), named(reference));
        let mut others = places(&theirs);
        for (index, key) in own.iter().enumerate() {
            let waveform = &current.waveforms[index];
            let target = selector(current, RegressionTargetKind::Waveform, &key.0, key.1);
            let Some(other) = others.remove(key) else {
                gap(
                    target,
                    waveform.name.clone(),
                    format!("Run {} has no such waveform.", runs.reference),
                );
                continue;
            };
            let held = &reference.waveforms[other];
            rows.push(row(
                target,
                waveform.name.clone(),
                Values::Waveform {
                    reference: WaveformPlace {
                        analysis: reference_index,
                        waveform: other,
                        points: held.y.len(),
                    },
                    current: WaveformPlace {
                        analysis: current_index,
                        waveform: index,
                        points: waveform.y.len(),
                    },
                    x_unit: current
                        .waveform_coordinate_unit()
                        .unwrap_or_default()
                        .to_owned(),
                    found: None,
                },
                waveform
                    .unit
                    .clone()
                    .or_else(|| held.unit.clone())
                    .unwrap_or_default(),
            ));
        }
        for (index, key) in theirs.iter().enumerate() {
            if others.contains_key(key) {
                gap(
                    selector(reference, RegressionTargetKind::Waveform, &key.0, key.1),
                    reference.waveforms[index].name.clone(),
                    format!("Run {} has no such waveform.", runs.current),
                );
            }
        }
    }
    rows.append(&mut gaps);
}

/// Where each of `names` stands in its list.
fn places(names: &[(String, usize)]) -> HashMap<&(String, usize), usize> {
    names
        .iter()
        .enumerate()
        .map(|(index, name)| (name, index))
        .collect()
}

/// The number `measurement` gave in a run, or why it gave none.
fn number(measurement: &rspice_core::MeasureResult, run: u64) -> Result<f64, String> {
    match measurement.value {
        Some(value) if value.is_finite() => Ok(value),
        Some(_) => Err(format!("Run {run} measured a value that is not finite.")),
        None => Err(match measurement.error.as_deref() {
            Some(why) => format!("Run {run}: {}", why.trim_end_matches('.')),
            None => format!("Run {run} measured no value."),
        }),
    }
}

/// How a compared target was judged.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum RegressionVerdict {
    Pass {
        worst_delta: f64,
        allowed_delta: f64,
    },
    Fail {
        /// The difference that is furthest past what is allowed, and what is
        /// allowed there; `None` where the runs share nothing to subtract.
        delta: Option<(f64, f64)>,
        detail: String,
    },
    /// Compared, with no tolerance to judge by.
    NotConfigured,
    NotEvaluated(String),
}

pub(super) fn permitted_delta(baseline: f64, rule: &RegressionToleranceRule) -> f64 {
    let relative = rule.relative_tolerance * baseline.abs();
    match rule.method {
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope => {
            rule.absolute_tolerance + relative
        }
        crate::state::RegressionComparisonMethod::PointwiseRelative => {
            rule.absolute_tolerance.max(relative)
        }
    }
}

pub(super) fn measurement_verdict(
    reference: f64,
    current: f64,
    rule: Option<&RegressionToleranceRule>,
) -> RegressionVerdict {
    let Some(rule) = rule else {
        return RegressionVerdict::NotConfigured;
    };
    if let Err(error) = rule.validate() {
        return RegressionVerdict::NotEvaluated(error);
    }
    let delta = (current - reference).abs();
    let allowed = permitted_delta(reference, rule);
    if delta <= allowed {
        RegressionVerdict::Pass {
            worst_delta: delta,
            allowed_delta: allowed,
        }
    } else {
        RegressionVerdict::Fail {
            delta: Some((delta, allowed)),
            detail: "The change is larger than the tolerance allows.".to_owned(),
        }
    }
}

/// How what comparing two waveforms `found` is judged by `rule`.
pub(super) fn waveform_verdict(
    found: &Result<Found, String>,
    rule: Option<&RegressionToleranceRule>,
    x_unit: &str,
    runs: Runs,
) -> RegressionVerdict {
    let found = match found {
        Ok(found) => found,
        Err(why) => return RegressionVerdict::NotEvaluated(why.clone()),
    };
    if rule.is_none() {
        return RegressionVerdict::NotConfigured;
    }
    let delta = |at: Departure| (at.difference, at.allowed);
    let at = |x: f64| format_value(x, x_unit);
    if let Some(outside) = found.envelope.outside {
        return RegressionVerdict::Fail {
            delta: Some(delta(outside)),
            detail: format!("It leaves the tolerance furthest at {}.", at(outside.x)),
        };
    }
    if !found.envelope.covered {
        return RegressionVerdict::Fail {
            delta: found.envelope.largest.map(delta),
            detail: coverage_words(found, x_unit, runs),
        };
    }
    let (worst_delta, allowed_delta) = found.envelope.largest.map_or((0.0, 0.0), delta);
    RegressionVerdict::Pass {
        worst_delta,
        allowed_delta,
    }
}

/// Which run does not reach as far as the other: "Run 4 covers 0 s to 5 ms of
/// 0 s to 10 ms."
pub(super) fn coverage_words(found: &Found, x_unit: &str, runs: Runs) -> String {
    let short = |own: (f64, f64), other: (f64, f64)| own.0 > other.0 || own.1 < other.1;
    let (run, own, whole) = if short(found.current, found.reference) {
        (runs.current, found.current, found.reference)
    } else {
        (runs.reference, found.reference, found.current)
    };
    let span = |(first, last): (f64, f64)| {
        format!(
            "{} to {}",
            format_value(first, x_unit),
            format_value(last, x_unit)
        )
    };
    format!("Run {run} covers {} of {}.", span(own), span(whole))
}

/// A waveform's columns as the reader service holds them: its axis and values, and its complex
/// parts when it has them.
#[derive(Debug)]
pub(super) struct HeldWaveform {
    pub(super) x: HeldColumn,
    pub(super) y: HeldColumn,
    pub(super) complex: Option<(HeldColumn, HeldColumn)>,
}

/// Every column of `waveform`, asked of the reader service whole: a stored waveform is read off
/// the frame, and on the thread that draws the window says [`BEING_READ`] until it has arrived.
/// Any other thread waits for it.
pub(super) fn held_waveform(waveform: &RetainedTrace) -> Result<HeldWaveform, String> {
    fn held(values: &WaveformValues) -> Result<HeldColumn, String> {
        values.fetch_whole_or_wait().into_result()
    }
    Ok(HeldWaveform {
        x: held(&waveform.x)?,
        y: held(&waveform.y)?,
        complex: match &waveform.complex {
            Some(complex) => Some((held(&complex.real)?, held(&complex.imag)?)),
            None => None,
        },
    })
}

/// Why a waveform cannot be compared or drawn, after "the waveform": it needs
/// a finite value at every sample of an axis that ascends.
pub(super) fn validate_held_waveform(waveform: &HeldWaveform) -> Result<(), String> {
    let samples = waveform.x.len();
    if samples == 0 || waveform.y.len() != samples {
        return Err(format!(
            "has {samples} samples along its axis and {} values",
            waveform.y.len()
        ));
    }
    if waveform.x.iter().any(|x| !x.is_finite())
        || waveform.x.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err("does not run forward along its axis".to_owned());
    }
    if waveform.y.iter().any(|value| !value.is_finite()) {
        return Err("holds a value that is not finite".to_owned());
    }
    if let Some((real, imag)) = &waveform.complex
        && (real.len() != samples
            || imag.len() != samples
            || real
                .iter()
                .chain(imag.iter())
                .any(|value| !value.is_finite()))
    {
        return Err("holds a complex value that is not whole".to_owned());
    }
    Ok(())
}

/// How far two waveforms, values in `unit`, are apart under `rule`: over all
/// of both, with no skew, where there is none.
pub(super) fn departure(
    current: Curve<'_>,
    reference: Curve<'_>,
    rule: Option<&RegressionToleranceRule>,
    unit: &str,
) -> Result<Envelope, rspice_results::waveform_envelope::PastEnd> {
    envelope(
        current,
        reference,
        EnvelopeRule {
            skew: rule.map_or(0.0, |rule| rule.time_skew_allowance),
            window: rule
                .and_then(|rule| rule.comparison_window)
                .map(|window| (window.start, window.end)),
            degrees: is_degrees(Some(unit)),
        },
        |value| rule.map_or(f64::INFINITY, |rule| permitted_delta(value, rule)),
    )
}

/// One waveform to compare with its reference.
#[derive(Debug, Clone)]
pub(super) struct Task {
    row: usize,
    reference: RetainedTrace,
    current: RetainedTrace,
    rule: Option<RegressionToleranceRule>,
    unit: String,
    x_unit: String,
    runs: Runs,
}

impl Task {
    fn compare(&self) -> Result<Found, String> {
        compare_waveforms(
            &self.reference,
            &self.current,
            self.rule.as_ref(),
            (&self.unit, &self.x_unit),
            self.runs,
        )
    }
}

/// Read both waveforms and compare them, values in the first of `units` over
/// an axis in the second. Why they cannot be compared is a sentence, but for
/// [`BEING_READ`].
pub(super) fn compare_waveforms(
    reference: &RetainedTrace,
    current: &RetainedTrace,
    rule: Option<&RegressionToleranceRule>,
    (unit, x_unit): (&str, &str),
    runs: Runs,
) -> Result<Found, String> {
    if let Some(rule) = rule {
        rule.validate()?;
    }
    let read = |waveform: &RetainedTrace, run: u64| {
        let held = held_waveform(waveform).map_err(|why| {
            if why == BEING_READ {
                why
            } else {
                format!("The waveform of Run {run} cannot be read: {why}")
            }
        })?;
        validate_held_waveform(&held).map_err(|why| format!("The waveform of Run {run} {why}."))?;
        Ok::<_, String>(held)
    };
    let reference = read(reference, runs.reference)?;
    let current = read(current, runs.current)?;
    let span = |held: &HeldWaveform| (held.x[0], held.x[held.x.len() - 1]);
    let values = reference
        .y
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(*value), high.max(*value))
        });
    let envelope = departure(
        Curve::new(&current.x, &current.y),
        Curve::new(&reference.x, &reference.y),
        rule,
        unit,
    )
    .map_err(|past| {
        let run = if past.baseline {
            runs.reference
        } else {
            runs.current
        };
        format!(
            "Run {run} has no value at {}, where the comparison window ends.",
            format_value(past.x, x_unit)
        )
    })?;
    Ok(Found {
        envelope,
        reference: span(&reference),
        current: span(&current),
        values,
    })
}

/// The waveforms of a comparison as they are being worked through, one at a
/// time, so that no more than one pair of them is held in memory.
#[derive(Debug, Clone)]
pub(super) enum Comparing {
    /// On a thread of their own, which hands each result over as it comes.
    Thread {
        job: ResultsJob<()>,
        #[allow(clippy::type_complexity)]
        found: Arc<Mutex<Receiver<(usize, Result<Found, String>)>>>,
    },
    /// In the browser, whose page has one thread: one a frame, the next last.
    Frames(Vec<Task>),
}

impl Comparing {
    /// Compare the waveforms of every row of `rows` that waits for it; `None`
    /// where none does.
    pub(super) fn start(
        rows: &[ReferenceRow],
        reference: &SimulationRun,
        current: &SimulationRun,
    ) -> Option<Self> {
        let runs = Runs {
            reference: reference.id,
            current: current.id,
        };
        let mut tasks = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| match &row.values {
                Values::Waveform {
                    reference: theirs,
                    current: own,
                    x_unit,
                    found: None,
                } => Some(Task {
                    row: index,
                    reference: reference.analyses[theirs.analysis].waveforms[theirs.waveform]
                        .clone(),
                    current: current.analyses[own.analysis].waveforms[own.waveform].clone(),
                    rule: row.rule.clone(),
                    unit: row.unit.clone(),
                    x_unit: x_unit.clone(),
                    runs,
                }),
                _ => None,
            })
            .collect::<Vec<_>>();
        if tasks.is_empty() {
            return None;
        }
        if cfg!(target_arch = "wasm32") {
            tasks.reverse();
            return Some(Self::Frames(tasks));
        }
        let (done, found) = channel();
        let job = ResultsJob::start("reference-comparison", move |context| {
            for task in tasks {
                context.check()?;
                // Nobody waits for the rest once the comparison is dropped.
                if done.send((task.row, task.compare())).is_err() {
                    return Err(JobStop::Cancelled);
                }
            }
            Ok(())
        });
        Some(Self::Thread {
            job,
            found: Arc::new(Mutex::new(found)),
        })
    }

    /// Put what has been found since into `rows`, and which of them it was
    /// for into `answered`; whether more is to come.
    pub(super) fn advance(
        &mut self,
        rows: &mut [ReferenceRow],
        runs: Runs,
        answered: &mut Vec<usize>,
    ) -> bool {
        match self {
            Self::Thread { job, found } => {
                let found = found.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    match found.try_recv() {
                        Ok((row, answer)) => {
                            rows[row].answer(answer, runs);
                            answered.push(row);
                        }
                        Err(TryRecvError::Empty) => return true,
                        Err(TryRecvError::Disconnected) => break,
                    }
                }
                // The thread is done with its list, or could not be started.
                let why = match job.take_outcome() {
                    Some(JobOutcome::Failed(why)) => why,
                    _ => "The comparison stopped before it reached this waveform.".to_owned(),
                };
                for (index, row) in rows.iter_mut().enumerate().filter(|(_, row)| row.pending()) {
                    row.answer(Err(why.clone()), runs);
                    answered.push(index);
                }
                false
            }
            Self::Frames(tasks) => {
                if let Some(task) = tasks.pop() {
                    match task.compare() {
                        Err(why) if why == BEING_READ => tasks.push(task),
                        answer => {
                            rows[task.row].answer(answer, runs);
                            answered.push(task.row);
                        }
                    }
                }
                !tasks.is_empty()
            }
        }
    }

    /// Stop: what has not been compared is not wanted any more.
    pub(super) fn cancel(&self) {
        if let Self::Thread { job, .. } = self {
            job.cancel();
        }
    }
}

/// Whether two runs hold a measurement or a waveform of one name in the same
/// analysis: what makes one a reference for the other. It is asked of names
/// alone, for the samples may still have to be read.
pub(super) fn share_a_target(left: &SimulationRun, right: &SimulationRun) -> bool {
    fn names(
        run: &SimulationRun,
    ) -> impl Iterator<
        Item = (
            AnalysisResultSourceDomain,
            crate::product::AnalysisInstanceId,
            bool,
            String,
        ),
    > {
        run.analyses.iter().flat_map(|analysis| {
            let own = analysis.provenance.as_ref().map(|provenance| {
                (
                    provenance.source_domain(),
                    provenance.authored_source_instance_id(),
                )
            });
            let measured = analysis
                .measurements
                .iter()
                .map(|measurement| (true, measurement.name.to_ascii_lowercase()));
            let drawn = analysis
                .waveforms
                .iter()
                .map(|waveform| (false, waveform.name.to_ascii_lowercase()));
            measured.chain(drawn).filter_map(move |(measured, name)| {
                own.map(|(domain, id)| (domain, id, measured, name))
            })
        })
    }
    let own = names(left).collect::<HashSet<_>>();
    names(right).any(|name| own.contains(&name))
}
