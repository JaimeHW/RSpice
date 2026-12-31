//! The points one run solved, named the way a verification sheet heads them.
//!
//! An AC analysis and a transient at the same conditions share one point.
//! A task expanded by the run set carries the point's record. A deck
//! step records its coordinates on the analysis, while a corner or sweep
//! family solved inside one analysis names each member instead.
//! Evidence from an analysis that was attributed to no point was solved at the
//! deck's own conditions, and those are one point too.

use std::collections::HashMap;

use rspice_vocabulary::product::{ContentDigest, FileSections, ModelSections};

use crate::analysis_result::AnalysisResult;
use crate::family_measurements::FamilyMemberId;
use crate::family_metadata::AnalysisResultFamilyMetadata;
use crate::provenance::{
    AnalysisResultFamilyMember, AnalysisResultPvtPoint, AnalysisResultStepCoordinate,
    AnalysisResultSweptAxis, AnalysisResultSweptValue,
};
use crate::run::UnrunSolve;
use crate::specification_verdict::{Candidate, CandidateSource};
use crate::waveform::RetainedWaveform;

/// Where a point's identity comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum PointSource {
    /// The deck's own conditions: evidence attributed to no point.
    Deck,
    /// A point the run set expanded a task to, as its results record it.
    Attributed(AnalysisResultPvtPoint),
    /// A member of a corner or sweep family solved inside one analysis.
    Member(FamilyMemberId),
    /// A deck `.STEP` whose coordinates belong to the analysis itself.
    Step(AnalysisResultFamilyMember),
}

/// One point the run solved.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// The name the run set gave the point, where a named corner made it.
    pub corner: Option<String>,
    /// The model sections the point read in place of the test's own
    /// choice, when it read any.
    pub sections: Option<String>,
    /// The same sections file by file, where the point's record says which
    /// file each was read from.
    pub sections_by_file: ModelSections,
    /// The supply, when the run swept one.
    pub supply_voltage: Option<f64>,
    /// The temperature, when the point names one.
    pub temperature_celsius: Option<f64>,
    /// The design-variable and source values, in declaration order.
    pub swept_values: Vec<AnalysisResultSweptValue>,
    /// Whether this is the run's own reference point.
    pub nominal: bool,
    /// The point named by what varies across the run: `ss 125 °C`, or by its
    /// corner, `SS_hot`.
    pub label: String,
    /// Its corner and every coordinate the point has:
    /// `SS_hot · ss · 1.62 V · 125 °C`.
    pub detail: String,
    pub source: PointSource,
}

impl Point {
    /// The sections the point read from `file`, joined by `+`; `None` where
    /// its record names none for that file.
    #[must_use]
    pub fn file_sections(&self, file: &str) -> Option<String> {
        self.sections_by_file
            .files()
            .iter()
            .find(|held| held.file.eq_ignore_ascii_case(file))
            .map(FileSections::words)
    }
}

/// A coordinate that varies across a run's points, so a view heads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointAxis {
    /// The named corner that made the point; first wherever a point of the
    /// run has one.
    Corner,
    /// The model sections a point read, where its record does not say
    /// which file each was read from.
    Sections,
    /// The sections a point read from one model file, named by the file.
    File {
        file: String,
    },
    Supply,
    Temperature,
    /// A design variable or source the run set swept, or the target of a
    /// sweep family.
    Swept {
        axis: AnalysisResultSweptAxis,
        name: String,
    },
}

/// The points of one run, in run order with the nominal point first, and
/// where each analysis's evidence sits among them.
#[derive(Debug, Clone, Default)]
pub(crate) struct RunPoints {
    pub(crate) points: Vec<Point>,
    /// The point of each analysis's own evidence, by its position in the run;
    /// `None` for an analysis the run's points were not collected from.
    own: Vec<Option<usize>>,
    /// The point of each family member, by analysis position and member.
    members: HashMap<(usize, MemberKey), usize>,
    /// The analyses whose evidence sits at each point, by position.
    analyses_at: Vec<Vec<usize>>,
    /// The point of each solve the run never made, in the order given.
    unrun: Vec<usize>,
}

impl RunPoints {
    /// Collect the points of every analysis `admits` accepts, and then those
    /// of the solves in `unrun`, which the run was to make and did not.
    pub(crate) fn collect<'a, W: AsRef<RetainedWaveform> + 'a>(
        analyses: impl IntoIterator<Item = &'a AnalysisResult<W>>,
        admits: impl Fn(&AnalysisResult<W>) -> bool,
        unrun: &[UnrunSolve<'_>],
    ) -> Self {
        let mut index: HashMap<PointKey, usize> = HashMap::new();
        let mut points: Vec<Point> = Vec::new();
        let mut own = Vec::new();
        let mut members = HashMap::new();
        let mut place = |key: PointKey, point: &dyn Fn() -> Point| -> usize {
            *index.entry(key).or_insert_with(|| {
                points.push(point());
                points.len() - 1
            })
        };
        for (position, analysis) in analyses.into_iter().enumerate() {
            if !admits(analysis) {
                own.push(None);
                continue;
            }
            let attributed = analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point());
            let family = family_points(analysis);
            // A family whose members are its points holds evidence of its own
            // only when it measured something as a whole.
            let own_point = (family.is_empty() || !analysis.scalar_evidence_names().is_empty())
                .then(|| match attributed {
                    Some(record) => {
                        place(PointKey::attributed(record), &|| attributed_point(record))
                    }
                    None => match analysis.family_member() {
                        Some(member @ AnalysisResultFamilyMember::StepPoint { coordinate, .. }) => {
                            // Several analyses can share a step. Its coordinates, not the
                            // analysis or the position in the sweep, identify the point.
                            let key = coordinate
                                .iter()
                                .map(|axis| {
                                    (
                                        axis.name.to_ascii_uppercase(),
                                        axis.value.to_bits(),
                                        axis.unit.clone(),
                                    )
                                })
                                .collect();
                            place(PointKey::Step(key), &|| step_point(member, coordinate))
                        }
                        _ => place(PointKey::Deck, &deck_point),
                    },
                });
            own.push(own_point);
            for (member, key, point) in family {
                let at = place(key, &|| point.clone());
                members.insert((position, member), at);
            }
        }
        let unrun = unrun
            .iter()
            .map(|solve| match solve.pvt_point {
                Some(record) => place(PointKey::attributed(record), &|| attributed_point(record)),
                None => place(PointKey::Deck, &deck_point),
            })
            .collect();
        let mut run = Self {
            points,
            own,
            members,
            analyses_at: Vec::new(),
            unrun,
        };
        run.join_deck_to_nominal();
        run.join_trials_to_nominal();
        run.order_nominal_first();
        run.name_points();
        run.index_analyses();
        run
    }

    /// The analyses whose evidence sits at one point, in run order.
    pub(crate) fn analyses_at(&self, point: usize) -> &[usize] {
        self.analyses_at.get(point).map_or(&[], Vec::as_slice)
    }

    /// The point an analysis's own evidence sits at.
    pub(crate) fn of_analysis(&self, analysis: usize) -> Option<usize> {
        self.own.get(analysis).copied().flatten()
    }

    /// The point one member of an analysis's family is, when it is one.
    pub(crate) fn of_member(&self, analysis: usize, member: &FamilyMemberId) -> Option<usize> {
        let key = MemberKey::of(member)?;
        self.members.get(&(analysis, key)).copied()
    }

    /// The solves the run never made at one point, by their place in the
    /// list the points were collected from.
    pub(crate) fn unrun_at(&self, point: usize) -> impl Iterator<Item = usize> {
        self.unrun
            .iter()
            .enumerate()
            .filter(move |(_, at)| **at == point)
            .map(|(solve, _)| solve)
    }

    /// The point a candidate sits at: its family member's, when that member is
    /// a point, otherwise its analysis's own, or where a solve that never ran
    /// was to be.
    pub(crate) fn of_candidate(&self, candidate: &Candidate) -> Option<usize> {
        let analysis = match candidate.source {
            CandidateSource::Analysis(analysis) => analysis,
            CandidateSource::Unrun(solve) => return self.unrun.get(solve).copied(),
        };
        candidate
            .member
            .as_ref()
            .and_then(|member| self.of_member(analysis, member))
            .or_else(|| self.of_analysis(analysis))
    }

    /// The coordinates that vary across these points, in heading order.
    pub(crate) fn varying_axes(&self) -> Vec<PointAxis> {
        varying_axes(&self.points)
    }

    /// Make one point of the run's nominal point and the point of the
    /// analyses that state none: an analysis that was given no conditions was
    /// solved under the test's own, which are the nominal ones. A run with no
    /// nominal point, or several, keeps them apart.
    fn join_deck_to_nominal(&mut self) {
        let mut nominals = (0..self.points.len()).filter(|index| self.points[*index].nominal);
        let (Some(nominal), None) = (nominals.next(), nominals.next()) else {
            return;
        };
        let Some(deck) = self
            .points
            .iter()
            .position(|point| point.source == PointSource::Deck)
        else {
            return;
        };
        self.join(deck, nominal);
    }

    /// Make one point of the nominal point and the trials drawn at its
    /// conditions. A trial's record is not the nominal solve's, but where it
    /// was drawn is the same place.
    fn join_trials_to_nominal(&mut self) {
        let conditions = |point: &Point, nominal| match &point.source {
            PointSource::Attributed(record) if record.trial().is_none() != nominal => None,
            PointSource::Attributed(record) => Some(PointKey::drawn_at(record)),
            PointSource::Deck | PointSource::Member(_) | PointSource::Step(_) => None,
        };
        let joined = self.points.iter().enumerate().find_map(|(trials, point)| {
            let drawn_at = conditions(point, false)?;
            let nominal = self.points.iter().position(|point| {
                point.nominal && conditions(point, true).as_ref() == Some(&drawn_at)
            })?;
            Some((trials, nominal))
        });
        if let Some((trials, nominal)) = joined {
            self.join(trials, nominal);
        }
    }

    /// Put everything at the point `from` at the point `to`, and drop `from`.
    fn join(&mut self, from: usize, to: usize) {
        self.points.remove(from);
        let own = self.own.iter_mut().flatten();
        for slot in own.chain(self.members.values_mut()).chain(&mut self.unrun) {
            if *slot == from {
                *slot = to;
            }
            if *slot > from {
                *slot -= 1;
            }
        }
    }

    fn order_nominal_first(&mut self) {
        let mut order = (0..self.points.len()).collect::<Vec<_>>();
        order.sort_by_key(|index| !self.points[*index].nominal);
        let mut moved_to = vec![0; order.len()];
        for (to, from) in order.iter().enumerate() {
            moved_to[*from] = to;
        }
        let mut points = std::mem::take(&mut self.points)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        self.points = order
            .iter()
            .filter_map(|from| points[*from].take())
            .collect();
        for slot in self.own.iter_mut().flatten() {
            *slot = moved_to[*slot];
        }
        for slot in self.members.values_mut().chain(&mut self.unrun) {
            *slot = moved_to[*slot];
        }
    }

    fn index_analyses(&mut self) {
        let mut analyses_at = vec![Vec::new(); self.points.len()];
        let own = self
            .own
            .iter()
            .enumerate()
            .filter_map(|(position, point)| Some((position, (*point)?)));
        let members = self
            .members
            .iter()
            .map(|((position, _), point)| (*position, *point));
        for (position, point) in own.chain(members) {
            analyses_at[point].push(position);
        }
        for analyses in &mut analyses_at {
            analyses.sort_unstable();
            analyses.dedup();
        }
        self.analyses_at = analyses_at;
    }

    fn name_points(&mut self) {
        let axes = varying_axes(&self.points);
        for point in &mut self.points {
            point.label = short_label(point, &axes);
        }
    }
}

/// Which family member a candidate is, as a point: a corner by its label, a
/// sweep point by its index. Monte Carlo trials are not points.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MemberKey {
    Corner(usize),
    Sweep(usize),
}

impl MemberKey {
    fn of(member: &FamilyMemberId) -> Option<Self> {
        match member {
            FamilyMemberId::Corner { index, .. } => Some(Self::Corner(*index)),
            FamilyMemberId::SweepPoint { index, .. } => Some(Self::Sweep(*index)),
            FamilyMemberId::MonteCarloTrial { .. }
            | FamilyMemberId::MonteCarloSequenceTrial { .. } => None,
        }
    }
}

/// The identity two analyses share when they solved the same point.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PointKey {
    Deck,
    Step(Vec<(String, u64, String)>),
    Attributed {
        sections: String,
        sections_by_file: ModelSections,
        supply_voltage: Option<u64>,
        temperature_celsius: u64,
        corner_contract: Option<ContentDigest>,
        nominal: bool,
        swept_values: Vec<AnalysisResultSweptValue>,
        corner: Option<String>,
    },
    Corner(String),
    Sweep {
        target: String,
        value: u64,
    },
}

impl PointKey {
    /// Exactly the record's own equality, bit for bit, save that a Monte
    /// Carlo run's trials, drawn at one point's conditions, are that one
    /// point: the trials a run drew at each of its corners are that corner.
    fn attributed(record: &AnalysisResultPvtPoint) -> Self {
        Self::conditions(record, record.trial().is_none() && record.is_nominal())
    }

    /// The conditions a record was solved at, whether or not they are the
    /// nominal ones.
    fn drawn_at(record: &AnalysisResultPvtPoint) -> Self {
        Self::conditions(record, false)
    }

    fn conditions(record: &AnalysisResultPvtPoint, nominal: bool) -> Self {
        Self::Attributed {
            sections: record.sections().to_owned(),
            sections_by_file: record.sections_by_file().clone(),
            supply_voltage: record.supply_voltage().map(f64::to_bits),
            temperature_celsius: record.temperature_celsius().to_bits(),
            corner_contract: record.corner_contract(),
            nominal,
            swept_values: record.swept_values().to_vec(),
            corner: record.drawn_at().map(str::to_owned),
        }
    }
}

/// The target a sweep family names a temperature sweep by.
const TEMPERATURE_TARGET: &str = "TEMP";

/// The members of a corner or sweep family solved inside one analysis, each
/// with the point it names.
fn family_points<W>(analysis: &AnalysisResult<W>) -> Vec<(MemberKey, PointKey, Point)> {
    let Some(metadata) = &analysis.family_metadata else {
        return Vec::new();
    };
    let target = match metadata {
        AnalysisResultFamilyMetadata::Parametric { target, .. } => Some(target.as_str()),
        _ => None,
    };
    let temperatures = match metadata {
        AnalysisResultFamilyMetadata::Corner { temperatures_c, .. } => temperatures_c.as_slice(),
        _ => &[],
    };
    metadata
        .member_measurements()
        .iter()
        .filter_map(|member| match &member.member {
            FamilyMemberId::Corner { index, label } => Some((
                MemberKey::Corner(*index),
                PointKey::Corner(label.clone()),
                corner_point(&member.member, label, temperatures.get(*index).copied()),
            )),
            FamilyMemberId::SweepPoint { index, value } => {
                let target = target.unwrap_or_default();
                Some((
                    MemberKey::Sweep(*index),
                    PointKey::Sweep {
                        target: target.to_ascii_uppercase(),
                        value: value.to_bits(),
                    },
                    sweep_point(&member.member, target, *value),
                ))
            }
            FamilyMemberId::MonteCarloTrial { .. }
            | FamilyMemberId::MonteCarloSequenceTrial { .. } => None,
        })
        .collect()
}

fn deck_point() -> Point {
    Point {
        corner: None,
        sections: None,
        sections_by_file: ModelSections::chosen(),
        supply_voltage: None,
        temperature_celsius: None,
        swept_values: Vec::new(),
        nominal: false,
        label: String::new(),
        detail: "The deck's own conditions".to_owned(),
        source: PointSource::Deck,
    }
}

/// A parameter sweep may also vary temperature. Preserve every axis without
/// turning the step into a PVT attribution for a scoped specification.
fn step_point(
    member: &AnalysisResultFamilyMember,
    coordinate: &[AnalysisResultStepCoordinate],
) -> Point {
    let mut point = Point {
        source: PointSource::Step(member.clone()),
        ..deck_point()
    };
    for axis in coordinate {
        if axis.name.eq_ignore_ascii_case(TEMPERATURE_TARGET) && axis.unit == "°C" {
            point.temperature_celsius = Some(axis.value);
        } else {
            point.swept_values.push(AnalysisResultSweptValue {
                axis: AnalysisResultSweptAxis::Parameter,
                name: axis.name.clone(),
                value: crate::number_format::spice_coordinate(axis.value, &axis.unit),
            });
        }
    }
    point.detail = full_label(&point);
    point
}

fn attributed_point(record: &AnalysisResultPvtPoint) -> Point {
    let mut point = Point {
        corner: record.drawn_at().map(str::to_owned),
        sections: Some(record.sections().to_owned()).filter(|sections| !sections.is_empty()),
        sections_by_file: record.sections_by_file().clone(),
        supply_voltage: record.supply_voltage(),
        temperature_celsius: Some(record.temperature_celsius()),
        swept_values: record.swept_values().to_vec(),
        nominal: record.is_nominal(),
        label: String::new(),
        detail: String::new(),
        source: PointSource::Attributed(record.clone()),
    };
    point.detail = full_label(&point);
    point
}

/// A corner member, read from the label the executor writes,
/// `{sections}_{volts}V_{celsius}C`, or `{volts}V_{celsius}C` for the
/// sections the test chooses; a label in any other shape names the point by
/// itself, with the family's temperature for it.
fn corner_point(member: &FamilyMemberId, label: &str, temperature: Option<f64>) -> Point {
    let parsed = parse_corner_label(label);
    let mut point = Point {
        corner: None,
        sections: parsed.as_ref().and_then(|corner| corner.0.clone()),
        sections_by_file: ModelSections::chosen(),
        supply_voltage: parsed.as_ref().map(|corner| corner.1),
        temperature_celsius: parsed.as_ref().map(|corner| corner.2).or(temperature),
        swept_values: Vec::new(),
        nominal: false,
        label: String::new(),
        detail: String::new(),
        source: PointSource::Member(member.clone()),
    };
    point.detail = if parsed.is_some() {
        full_label(&point)
    } else {
        label.to_owned()
    };
    point
}

fn parse_corner_label(label: &str) -> Option<(Option<String>, f64, f64)> {
    let mut parts = label.rsplitn(3, '_');
    let temperature = parts.next()?.strip_suffix('C')?.parse::<f64>().ok()?;
    let voltage = parts.next()?.strip_suffix('V')?.parse::<f64>().ok()?;
    let sections = parts
        .next()
        .map(str::trim)
        .filter(|sections| !sections.is_empty())
        .map(str::to_owned);
    (temperature.is_finite() && voltage.is_finite()).then_some((sections, voltage, temperature))
}

/// A sweep member: a temperature when the family swept `TEMP`, otherwise the
/// value its target took.
fn sweep_point(member: &FamilyMemberId, target: &str, value: f64) -> Point {
    let temperature = target.eq_ignore_ascii_case(TEMPERATURE_TARGET);
    let mut point = Point {
        corner: None,
        sections: None,
        sections_by_file: ModelSections::chosen(),
        supply_voltage: None,
        temperature_celsius: temperature.then_some(value),
        swept_values: if temperature {
            Vec::new()
        } else {
            vec![AnalysisResultSweptValue {
                axis: AnalysisResultSweptAxis::Parameter,
                name: target.to_owned(),
                value: number(value),
            }]
        },
        nominal: false,
        label: String::new(),
        detail: String::new(),
        source: PointSource::Member(member.clone()),
    };
    point.detail = full_label(&point);
    point
}

/// A coordinate as few digits as it needs, with a true minus sign.
fn number(value: f64) -> String {
    let rounded = (value * 1.0e6).round() / 1.0e6;
    format!("{rounded}").replace('-', "\u{2212}")
}

fn sections_text(point: &Point) -> Option<String> {
    point.sections.clone()
}

fn supply_text(point: &Point) -> Option<String> {
    point
        .supply_voltage
        .map(|volts| format!("{} V", number(volts)))
}

fn temperature_text(point: &Point) -> Option<String> {
    point
        .temperature_celsius
        .map(|celsius| format!("{} \u{00b0}C", number(celsius)))
}

fn swept_text(value: &AnalysisResultSweptValue) -> String {
    format!("{} = {}", value.name, value.value)
}

fn full_label(point: &Point) -> String {
    let mut parts = [
        point.corner.clone(),
        sections_text(point),
        supply_text(point),
        temperature_text(point),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    parts.extend(point.swept_values.iter().map(swept_text));
    parts.join(" \u{00b7} ")
}

/// A point's head: only the coordinates that vary across the run, and the
/// sections alone when nothing does.
fn short_label(point: &Point, axes: &[PointAxis]) -> String {
    if point.source == PointSource::Deck {
        return "Deck".to_owned();
    }
    if let Some(corner) = &point.corner {
        return corner.clone();
    }
    if let PointSource::Member(FamilyMemberId::Corner { label, .. }) = &point.source
        && point.sections.is_none()
    {
        return label.clone();
    }
    let parts = axes
        .iter()
        .filter_map(|axis| match axis {
            PointAxis::Corner => point.corner.clone(),
            PointAxis::Sections => sections_text(point),
            PointAxis::File { file } => point.file_sections(file),
            PointAxis::Supply => supply_text(point),
            PointAxis::Temperature => temperature_text(point),
            PointAxis::Swept { axis, name } => point
                .swept_values
                .iter()
                .find(|value| value.axis == *axis && value.name == *name)
                .map(swept_text),
        })
        .collect::<Vec<_>>();
    if parts.is_empty() {
        sections_text(point).unwrap_or_else(|| point.detail.clone())
    } else {
        parts.join(" ")
    }
}

fn varying_axes(points: &[Point]) -> Vec<PointAxis> {
    fn varies<T: PartialEq>(values: impl Iterator<Item = T>) -> bool {
        let mut seen: Vec<T> = Vec::new();
        for value in values {
            if !seen.contains(&value) {
                seen.push(value);
            }
            if seen.len() > 1 {
                return true;
            }
        }
        false
    }
    let mut axes = Vec::new();
    if varies(points.iter().map(|point| point.corner.clone())) {
        axes.push(PointAxis::Corner);
    }
    // A record that says which file each section came from heads a column
    // per file; one that names its sections alone heads one for them all.
    if points
        .iter()
        .any(|point| point.sections.is_some() && point.sections_by_file.is_chosen())
    {
        if varies(points.iter().map(|point| point.sections.clone())) {
            axes.push(PointAxis::Sections);
        }
    } else {
        let mut files: Vec<&str> = Vec::new();
        for held in points
            .iter()
            .flat_map(|point| point.sections_by_file.files())
        {
            if !files
                .iter()
                .any(|file| file.eq_ignore_ascii_case(&held.file))
            {
                files.push(&held.file);
            }
        }
        files.sort_by_key(|file| file.to_ascii_lowercase());
        for file in files {
            if varies(points.iter().map(|point| point.file_sections(file))) {
                axes.push(PointAxis::File {
                    file: file.to_owned(),
                });
            }
        }
    }
    if varies(
        points
            .iter()
            .map(|point| point.supply_voltage.map(f64::to_bits)),
    ) {
        axes.push(PointAxis::Supply);
    }
    if varies(
        points
            .iter()
            .map(|point| point.temperature_celsius.map(f64::to_bits)),
    ) {
        axes.push(PointAxis::Temperature);
    }
    let mut swept: Vec<(AnalysisResultSweptAxis, String)> = Vec::new();
    for value in points.iter().flat_map(|point| &point.swept_values) {
        if !swept
            .iter()
            .any(|(axis, name)| *axis == value.axis && *name == value.name)
        {
            swept.push((value.axis, value.name.clone()));
        }
    }
    for (axis, name) in swept {
        let values = points.iter().map(|point| {
            point
                .swept_values
                .iter()
                .find(|value| value.axis == axis && value.name == name)
                .map(|value| value.value.clone())
        });
        if varies(values) {
            axes.push(PointAxis::Swept { axis, name });
        }
    }
    axes
}
