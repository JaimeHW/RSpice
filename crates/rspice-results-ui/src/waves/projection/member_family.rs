//! The members of a deck's Monte Carlo study or `.STEP` sweep, drawn as one
//! family on one strip.
//!
//! A study or sweep runs as one task per trial or point, and each keeps its
//! own result, so the run holds one analysis per member: a transient per
//! trial, and a transient, DC sweep, AC or noise analysis per point. Stacked
//! as analyses they would be one strip per member; drawn as a family they are
//! one strip, hosted by the first member, on which every member's curve of a
//! signal is a family trace of that signal — one Id–Vds curve per gate
//! voltage, one Bode curve per capacitor — and the strip's family overlay,
//! its envelope and its per-member hide controls all apply. Each curve of a
//! plain value is the member's own retained samples, shared rather than
//! copied; a decibel, phase or noise-density curve is the member's samples
//! through the same projection the host's curve takes.
//!
//! The runs of an imported LTspice `stepped` rawfile are members the same
//! way: each states its run on its import source, and
//! [`AnalysisResult::family_member`] answers for either origin. So are the
//! points one authored analysis was solved at across PVT corners: five
//! corners of an AC analysis are five Bode curves on one strip.
//!
//! A swept family's members are told apart the way ADS sequences a swept
//! dataset's traces: the first swept quantity picks a member's colour, the
//! second its dash, the third its marker, and the legend names each member
//! by its point, `V(out) · r=2k`. A Monte Carlo population keeps its
//! signal's hue, thin, so it reads as a band.
//!
use std::collections::HashMap;

use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::family_projection::{FamilyColorStyle, FamilyPart};
use rspice_results::provenance::{AnalysisResultFamilyMember, AnalysisResultPvtPoint};
use rspice_results::result_presentation::AnalysisPresentationKey;
use rspice_results::run::SimulationRun;
use rspice_results::sweep_table::{NOMINAL_POINT, SweptAxis, point_axes, point_names};
use rspice_results::waveform::RetainedTrace;

use super::{
    FamilyTraceStyle, FamilyTraceVisibilityKey, HiddenFamilyTraces, ProjectionContext, StripTrace,
    TraceKind,
};
use super::{curve_shape, displayed_phase_series, shape_key, stable_hash};
use crate::derived::DerivedSeries;

mod folds;
pub use folds::{FoldedAnalyses, PointFamily, folded_analyses, member_name};

/// One member of a family, as its host's strip draws it.
#[derive(Debug, Clone)]
pub(super) struct MemberSlot {
    /// The member's analysis in the run.
    pub analysis: usize,
    /// How the legend names the member: `r=2k`, `trial 3`, `ff, temp=125 °C`.
    pub label: String,
    /// The identity every curve of the member shares on the strip.
    pub key: u64,
    /// How the member's curves are told apart from its siblings'.
    pub style: FamilyTraceStyle,
}

/// What a family's members are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberKind {
    /// Draws of a Monte Carlo population.
    Trial,
    /// Points of a `.STEP` sweep or of the run set's sweep, or a mix of
    /// corners and sweep points, which "points" names both.
    Point,
    /// Points one authored analysis was solved at across PVT corners: the
    /// run set's named corners, or process corners.
    Corner,
}

impl MemberKind {
    /// What one member is called.
    const fn noun(self) -> &'static str {
        match self {
            Self::Trial => "trial",
            Self::Point => "point",
            Self::Corner => "corner",
        }
    }

    /// What several members are called.
    const fn plural(self) -> &'static str {
        match self {
            Self::Trial => "trials",
            Self::Point => "points",
            Self::Corner => "corners",
        }
    }

    /// What one member is called at the head of a column of them.
    const fn head(self) -> &'static str {
        match self {
            Self::Trial => "Trial",
            Self::Point => "Point",
            Self::Corner => "Corner",
        }
    }
}

/// A family of members drawn on one strip.
#[derive(Debug, Clone)]
pub(super) struct Family {
    kind: MemberKind,
    /// A Monte Carlo run's nominal point is a member beside its trials,
    /// and is not one of them.
    nominal: bool,
    /// The members in family order, the host first.
    pub members: Vec<MemberSlot>,
}

impl Family {
    /// The family as its analyses' details name it; none for one member on
    /// its own.
    pub fn named(&self) -> Option<FamilyMembers> {
        (self.members.len() > 1).then(|| FamilyMembers {
            kind: self.kind,
            nominal: self.nominal,
            members: self
                .members
                .iter()
                .map(|slot| (slot.analysis, slot.label.clone()))
                .collect(),
        })
    }
}

/// A trial is one draw of a population: every trial of a signal takes the
/// signal's hue, thinner, so the population reads as a band, and fainter
/// where its nominal is among them.
const fn trial_style(beside_nominal: bool) -> FamilyTraceStyle {
    FamilyTraceStyle {
        part: FamilyPart::Trial { beside_nominal },
        color: None,
        dash_ordinal: None,
        marker_ordinal: None,
        width_points: Some(1.0),
    }
}

/// How one analysis of the active run takes part in a member family.
pub(super) enum FamilyRole {
    /// The first member: its strip draws every member, itself included.
    Host(Family),
    /// A later member, drawn on its host's strip.
    Member,
}

/// Whether a member of a `kind` analysis draws on its family's strip: one
/// whose strip plots curves over a swept axis, time, the swept source or
/// frequency.
const fn draws_as_family(kind: AnalysisType) -> bool {
    kind.is_time_domain()
        || matches!(
            kind,
            AnalysisType::DcSweep | AnalysisType::Ac | AnalysisType::Noise
        )
}

/// The analyses of one kind under one name that name a member, each with the
/// member it names.
type NamedFamily<'a> = (
    AnalysisType,
    &'a str,
    Vec<(usize, &'a AnalysisResultFamilyMember)>,
);

/// The member families among `analyses`, by analysis index.
///
/// A family is every retained analysis of one kind and one name that names a
/// member of the same kind of family, trial or point, or every analysis one
/// authored analysis was solved into at PVT corners; a run lowers at most one
/// study and one sweep, and two cards it solves at each member are named
/// apart. A member that failed keeps no waveforms and is simply absent, never
/// drawn as a flat line.
pub(super) fn member_families<A: AsRef<AnalysisResult<RetainedTrace>>>(
    analyses: &[A],
) -> HashMap<usize, FamilyRole> {
    let mut families: Vec<NamedFamily<'_>> = Vec::new();
    let mut corners: Vec<(AnalysisType, u64, Vec<usize>)> = Vec::new();
    for (index, analysis) in analyses.iter().map(AsRef::as_ref).enumerate() {
        if !draws_as_family(analysis.analysis_type) || analysis.waveforms.is_empty() {
            continue;
        }
        let Some(member) = analysis.family_member() else {
            if let Some(provenance) = analysis
                .provenance()
                .filter(|provenance| provenance.pvt_point().is_some())
            {
                let authored = stable_hash(&provenance.authored_source_instance_id());
                match corners
                    .iter_mut()
                    .find(|(kind, id, _)| *kind == analysis.analysis_type && *id == authored)
                {
                    Some((_, _, family)) => family.push(index),
                    None => corners.push((analysis.analysis_type, authored, vec![index])),
                }
            }
            continue;
        };
        // What is left of the title without the member names the card.
        let name = analysis
            .label
            .strip_suffix(&format!(" · {}", member.label()))
            .unwrap_or_default();
        match families.iter_mut().find(|(kind, named, family)| {
            *kind == analysis.analysis_type
                && *named == name
                && family[0].1.same_family_kind(member)
        }) {
            Some((_, _, family)) => family.push((index, member)),
            None => families.push((analysis.analysis_type, name, vec![(index, member)])),
        }
    }
    let mut roles = HashMap::new();
    let mut host = |family: Family| {
        for slot in &family.members[1..] {
            roles.insert(slot.analysis, FamilyRole::Member);
        }
        roles.insert(family.members[0].analysis, FamilyRole::Host(family));
    };
    for (_, _, mut family) in families {
        family.sort_by_key(|(_, member)| member.index());
        if matches!(
            family[0].1,
            AnalysisResultFamilyMember::MonteCarloTrial { .. }
        ) {
            host(Family {
                kind: MemberKind::Trial,
                nominal: false,
                members: family
                    .iter()
                    .map(|&(analysis, member)| MemberSlot {
                        analysis,
                        label: member.label(),
                        key: member_key(member),
                        style: trial_style(false),
                    })
                    .collect(),
            });
        } else {
            let points: Vec<&AnalysisResult<RetainedTrace>> = family
                .iter()
                .map(|&(analysis, _)| analyses[analysis].as_ref())
                .collect();
            let styles = swept_styles(&points);
            host(Family {
                kind: MemberKind::Point,
                nominal: false,
                members: family
                    .iter()
                    .zip(styles)
                    .map(|(&(analysis, member), (style, _))| MemberSlot {
                        analysis,
                        label: member.label(),
                        key: member_key(member),
                        style,
                    })
                    .collect(),
            });
        }
    }
    for (_, authored, family) in corners {
        if family.len() < 2 {
            continue;
        }
        let points: Vec<&AnalysisResult<RetainedTrace>> = family
            .iter()
            .map(|&analysis| analyses[analysis].as_ref())
            .collect();
        let kind = pvt_kind(
            &points
                .iter()
                .filter_map(|point| pvt_point(point))
                .collect::<Vec<_>>(),
        );
        let trial = |row: usize| pvt_point(points[row]).and_then(AnalysisResultPvtPoint::trial);
        // The run set names each trial's point as a corner of its own, so
        // the trials are left out of what tells the swept points apart.
        let swept: Vec<&AnalysisResult<RetainedTrace>> = (0..points.len())
            .filter(|&row| trial(row).is_none())
            .map(|row| points[row])
            .collect();
        let mut styles = swept_styles(&swept).into_iter();
        let nominal =
            kind == MemberKind::Trial && (0..points.len()).any(|row| trial(row).is_none());
        host(Family {
            kind,
            nominal,
            members: family
                .iter()
                .enumerate()
                .map(|(row, &analysis)| {
                    // A trial is named by its number. A point no varying
                    // quantity names is the nominal, or is numbered as what
                    // the family's points are.
                    let (style, label) = if let Some(trial) = trial(row) {
                        (trial_style(nominal), format!("trial {}", trial.number))
                    } else {
                        let (mut style, label) = styles.next().unwrap_or_default();
                        if nominal {
                            style.part = FamilyPart::Nominal;
                        }
                        let label = if !label.is_empty() {
                            label
                        } else if pvt_point(points[row])
                            .is_some_and(AnalysisResultPvtPoint::is_nominal)
                        {
                            NOMINAL_POINT.to_owned()
                        } else {
                            format!("{} {}", kind.noun(), row + 1)
                        };
                        (style, label)
                    };
                    MemberSlot {
                        analysis,
                        label,
                        key: stable_hash(&("pvt-family-member", authored, row)),
                        style,
                    }
                })
                .collect(),
        });
    }
    roles
}

/// The run-set point an analysis was solved at, where it was solved at one.
fn pvt_point(analysis: &AnalysisResult<RetainedTrace>) -> Option<&AnalysisResultPvtPoint> {
    analysis
        .provenance()
        .and_then(|provenance| provenance.pvt_point())
}

/// What a family of run-set points is called: trials when every point but
/// the nominal is a Monte Carlo trial; corners when every point but the
/// nominal is a corner, the run set's named corner or one of points laid
/// across process corners; points otherwise, for a sweep over temperature,
/// supply or a design value is not corners, and "points" names a mix of
/// corners and sweep points alike. The nominal is whatever its siblings are,
/// except among trials, which it is not one of.
fn pvt_kind(points: &[&AnalysisResultPvtPoint]) -> MemberKind {
    // The run set names a trial's point as its corner, "Trial 3"; the
    // trial it drew is what makes it a trial, not a corner.
    if points.iter().any(|point| point.trial().is_some())
        && points
            .iter()
            .all(|point| point.trial().is_some() || point.is_nominal())
    {
        return MemberKind::Trial;
    }
    let mut unnamed = points
        .iter()
        .filter(|point| point.corner().is_none())
        .map(|point| point.sections());
    let first = unnamed.next();
    let section_corners = unnamed.any(|sections| Some(sections) != first);
    let swept: Vec<_> = points.iter().filter(|point| !point.is_nominal()).collect();
    if !swept.is_empty()
        && swept
            .iter()
            .all(|point| point.corner().is_some() || section_corners)
    {
        MemberKind::Corner
    } else {
        MemberKind::Point
    }
}

/// Each point's style and name: its value of the first swept quantity picks
/// its colour, of the second its dash and of the third its marker, and it is
/// named by every quantity that differs between points.
fn swept_styles(points: &[&AnalysisResult<RetainedTrace>]) -> Vec<(FamilyTraceStyle, String)> {
    let axes = point_axes(points);
    let levels: Vec<Vec<usize>> = axes.iter().take(3).map(SweptAxis::row_levels).collect();
    point_names(&axes, points.len())
        .into_iter()
        .enumerate()
        .map(|(row, name)| {
            let level = |axis: usize| levels.get(axis)?.get(row).copied();
            let style = FamilyTraceStyle {
                part: FamilyPart::Member,
                color: level(0).map(|ordinal| FamilyColorStyle { ordinal }),
                dash_ordinal: level(1),
                marker_ordinal: level(2),
                width_points: None,
            };
            (style, name)
        })
        .collect()
}

/// What the family's strip says it holds: the host's label without its own
/// member, then the count, `Transient · 3 trials`, `AC · 5 points`.
pub(super) fn family_subtitle(host_label: &str, family: &Family) -> String {
    let Some(first) = family.members.first() else {
        return host_label.to_owned();
    };
    counted_title(
        host_label,
        &first.label,
        &member_count(family.kind, family.members.len(), family.nominal),
    )
}

fn counted_title(host_label: &str, host: &str, count: &str) -> String {
    format!("{} · {count}", host_base(host_label, host))
}

/// An analysis' title with its member named as the family's legend names
/// it, `AC · C1=1nF` as `AC · C1 = 1n`, so a member reads one way in the
/// browser, the legend and the details. A title of an analysis drawn on
/// its own, or of a member no single quantity names, stands as it is.
pub fn member_title<A: AsRef<AnalysisResult<RetainedTrace>>>(
    analysis: &A,
) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let analysis = analysis.as_ref();
    let title = analysis.label.as_str();
    let Some(member) = analysis.family_member() else {
        return Cow::Borrowed(title);
    };
    let label = member.label();
    let base = host_base(title, &label);
    match member_value(&label) {
        Some((quantity, value)) if base.len() < title.len() => {
            Cow::Owned(format!("{base} \u{b7} {quantity} = {value}"))
        }
        _ => Cow::Borrowed(title),
    }
}

/// The host's label without its own member: `AC` of `AC · C1=1nF`.
fn host_base<'l>(host_label: &'l str, member: &str) -> &'l str {
    host_label
        .strip_suffix(&format!(" · {member}"))
        .unwrap_or(host_label)
}

/// How many members a family has, in words: `3 trials`, `5 points` of a
/// sweep, `7 corners`; with a Monte Carlo run's `nominal` point, which is
/// no trial, named before them, `nominal and 12 trials`.
fn member_count(kind: MemberKind, count: usize, nominal: bool) -> String {
    let count = count - usize::from(nominal);
    let counted = format!(
        "{count} {}",
        if count == 1 {
            kind.noun()
        } else {
            kind.plural()
        }
    );
    if nominal {
        format!("nominal and {counted}")
    } else {
        counted
    }
}

/// A member's label as its family's legend names it: the quantity it is
/// stepped in, and its value there without the unit the quantity's name
/// already implies, `("C1", "1n")` for `C1=1nF`. None for a label naming
/// several quantities, a trial or a corner by name.
pub(crate) fn member_value(label: &str) -> Option<(&str, String)> {
    if label.contains(", ") {
        return None;
    }
    let (quantity, value) = label.split_once('=')?;
    let value = value.trim();
    let digits = value
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | '\u{2212}')))
        .unwrap_or(value.len());
    let (number, rest) = value.split_at(digits);
    if number.is_empty() {
        return None;
    }
    // A decade the value is stepped on stays; a unit after it goes.
    let rest = rest.trim_start();
    let prefix = [
        "Meg", "a", "f", "p", "n", "u", "\u{b5}", "m", "k", "M", "G", "T",
    ]
    .into_iter()
    .find(|prefix| rest.starts_with(prefix))
    .unwrap_or_default();
    Some((quantity.trim(), format!("{number}{prefix}")))
}

/// The members of the family an analysis is drawn in, as its details name
/// them.
#[derive(Debug, Clone)]
pub struct FamilyMembers {
    kind: MemberKind,
    /// A Monte Carlo run's nominal point is a member beside its trials.
    nominal: bool,
    /// Each member's analysis in the run and its label, in family order,
    /// the host first.
    pub members: Vec<(usize, String)>,
}

impl FamilyMembers {
    /// Whether the run's analysis at `index` is a member.
    #[must_use]
    pub fn holds(&self, index: usize) -> bool {
        self.members.iter().any(|(member, _)| *member == index)
    }

    /// How many members the family has, in words: `5 points`, `nominal and
    /// 12 trials`.
    #[must_use]
    pub fn count(&self) -> String {
        member_count(self.kind, self.members.len(), self.nominal)
    }

    /// What the members are called together, the noun [`Self::count`]
    /// counts in: `points`, `trials`, `corners`.
    #[must_use]
    pub const fn plural(&self) -> &'static str {
        self.kind.plural()
    }

    /// What one member is called at the head of a column of them:
    /// `Point`, `Trial`, `Corner`.
    #[must_use]
    pub const fn noun(&self) -> &'static str {
        self.kind.head()
    }

    /// The quantity the members are stepped in and the values they run
    /// from and to, `C1 = 1n … 5n`, when one quantity names them.
    #[must_use]
    pub fn span(&self) -> Option<String> {
        let (_, first) = self.members.first()?;
        let (_, last) = self.members.last()?;
        let (quantity, from) = member_value(first)?;
        let (last_quantity, to) = member_value(last)?;
        (quantity == last_quantity).then(|| format!("{quantity} = {from} \u{2026} {to}"))
    }

    /// The quantities the members step and each member's values in them,
    /// `(Some("C1"), ["1n", "2n"])`, or `(Some("temp, rload"), ["−40, 1k",
    /// …])` for a sweep over two; no quantities and the members' labels
    /// when the same quantities do not name every member.
    #[must_use]
    pub fn by_value(&self) -> (Option<String>, Vec<String>) {
        let values: Option<Vec<Vec<(&str, String)>>> = self
            .members
            .iter()
            .map(|(_, label)| label.split(", ").map(member_value).collect())
            .collect();
        fn quantities<'l>(member: &[(&'l str, String)]) -> Vec<&'l str> {
            member.iter().map(|(quantity, _)| *quantity).collect()
        }
        match values {
            Some(values)
                if values.first().is_some_and(|first| {
                    values
                        .iter()
                        .all(|member| quantities(member) == quantities(first))
                }) =>
            {
                let quantity = quantities(&values[0]).join(", ");
                (
                    Some(quantity),
                    values
                        .into_iter()
                        .map(|member| {
                            member
                                .into_iter()
                                .map(|(_, value)| value)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .collect(),
                )
            }
            _ => (
                None,
                self.members
                    .iter()
                    .map(|(_, label)| label.clone())
                    .collect(),
            ),
        }
    }

    /// The family in few words, its analysis and its count: `AC · 5 points`.
    /// `host_label` is the host member's own label.
    #[must_use]
    pub fn title(&self, host_label: &str) -> String {
        let host = self.members.first().map_or("", |(_, label)| label.as_str());
        counted_title(host_label, host, &self.count())
    }

    /// The pane drawing the family, named by its analysis, its span and
    /// its count: `AC · C1 = 1n … 5n (5 points)`. `host_label` is the
    /// host member's own label, `AC · C1=1nF`. The count's number and noun
    /// are joined by a no-break space, so a name wrapped onto two lines
    /// breaks before the count, never inside it.
    #[must_use]
    pub fn pane_name(&self, host_label: &str) -> String {
        let base = self
            .members
            .first()
            .map_or(host_label, |(_, label)| host_base(host_label, label));
        let mut count = self.count();
        if let Some(space) = count.rfind(' ') {
            count.replace_range(space..=space, "\u{a0}");
        }
        match self.span() {
            Some(span) => format!("{base} · {span} ({count})"),
            None => format!("{base} ({count})"),
        }
    }
}

/// The family `analysis` is drawn in among `analyses`, host or member;
/// none for an analysis drawn on its own. It names every member of every
/// family of the run: a strip's own is kept on its model
/// ([`super::StripModel::family`]), which is where a frame reads it.
pub fn family_of<A: AsRef<AnalysisResult<RetainedTrace>>>(
    analyses: &[A],
    analysis: usize,
) -> Option<FamilyMembers> {
    families_of(analyses).find(|family| family.holds(analysis))
}

/// Every family of `analyses`, each drawn on one strip.
pub fn families_of<A: AsRef<AnalysisResult<RetainedTrace>>>(
    analyses: &[A],
) -> impl Iterator<Item = FamilyMembers> {
    member_families(analyses)
        .into_values()
        .filter_map(|role| match role {
            FamilyRole::Host(family) => family.named(),
            FamilyRole::Member => None,
        })
}

/// Leave of the family `analysis` of `run` is drawn in that member's own
/// curves alone, of every signal and however each is drawn: the others are
/// `hidden`, as if each had been hidden by hand, and its own are not.
/// Whether the analysis is drawn in a family at all.
pub fn show_member_alone<A: AsRef<AnalysisResult<RetainedTrace>>>(
    run: &SimulationRun<A>,
    analysis: usize,
    hidden: &mut HiddenFamilyTraces,
) -> bool {
    let families = member_families(&run.analyses);
    let Some((host, member)) = families.values().find_map(|role| match role {
        FamilyRole::Host(family) if family.members.len() > 1 => family
            .members
            .iter()
            .find(|member| member.analysis == analysis)
            .map(|member| (family.members[0].analysis, member.key)),
        _ => None,
    }) else {
        return false;
    };
    let host = run.analyses[host].as_ref();
    hidden.show_alone(AnalysisPresentationKey::new(run.dataset_id, host), member);
    true
}

/// The identity a member's curves share on the strip, the same for every
/// signal of that member.
fn member_key(member: &AnalysisResultFamilyMember) -> u64 {
    let trial = matches!(member, AnalysisResultFamilyMember::MonteCarloTrial { .. });
    stable_hash(&("transient-family-member", trial, member.index()))
}

/// Replace the host's signal traces with one family trace per member per
/// signal, members in order under each signal.
///
/// A curve of a member keeps the host's source identity (its waveform
/// index, name, unit and kind) so the signal's visibility, palette place and
/// selection read as one signal, and takes its samples from the member's own
/// waveform of that name, through the host curve's projection when it has
/// one: decibels, displayed phase or noise density.
pub(super) fn member_traces<A: AsRef<AnalysisResult<RetainedTrace>>>(
    host_traces: Vec<StripTrace>,
    family: &Family,
    analyses: &[A],
    derived: &mut DerivedSeries,
    context: &ProjectionContext<'_>,
) -> Vec<StripTrace> {
    let members = &family.members;
    let mut traces = Vec::with_capacity(host_traces.len() * members.len());
    for trace in host_traces {
        if trace.family_group_ordinal.is_some() {
            traces.push(trace);
            continue;
        }
        for (ordinal, member) in members.iter().enumerate() {
            let Some(analysis) = analyses.get(member.analysis).map(AsRef::as_ref) else {
                continue;
            };
            let Some(waveform) = analysis
                .waveforms
                .iter()
                .find(|waveform| waveform.name == trace.source_waveform_name)
            else {
                continue;
            };
            let samples = match trace.kind {
                TraceKind::Real => waveform.complex.as_ref().map(|complex| &complex.real),
                TraceKind::Imaginary => waveform.complex.as_ref().map(|complex| &complex.imag),
                _ => Some(&waveform.y),
            };
            let Some(samples) = samples else {
                continue;
            };
            let presentation_key = member.key;
            let derived_key = stable_hash(&(
                context.analysis_key,
                &trace.source_waveform_name,
                trace.kind as u8,
            )) ^ context.selection_key
                ^ presentation_key.rotate_left(23);
            let y = match trace.kind {
                TraceKind::MagnitudeDb => derived.db(derived_key, samples),
                TraceKind::NoiseDensity => derived.noise_density_nv(derived_key, samples),
                TraceKind::PhaseDeg => {
                    displayed_phase_series(derived, derived_key, samples, context.phase_continuous)
                }
                TraceKind::Value
                | TraceKind::Real
                | TraceKind::Imaginary
                | TraceKind::NoisePower => samples.clone(),
                // A projection a strip asks for is made after the families,
                // for every member ([`super::project_strips`]).
                TraceKind::GroupDelay => continue,
            };
            let visibility_key = FamilyTraceVisibilityKey::new(
                context.analysis_key,
                presentation_key,
                &trace.source_waveform_name,
                trace.kind,
            );
            let x = waveform.x.clone();
            let shape = curve_shape(
                derived,
                shape_key(
                    context.analysis_key,
                    &trace.source_waveform_name,
                    trace.kind,
                    presentation_key,
                    context.run_id,
                    false,
                ),
                &x,
                true,
            );
            traces.push(StripTrace {
                waveform_index: trace.waveform_index,
                source_waveform_name: trace.source_waveform_name.clone(),
                base_name: trace.base_name.clone(),
                name: format!("{} · {}", trace.base_name, member.label),
                unit: trace.unit.clone(),
                signal_color: trace.signal_color,
                color: super::family_color(member.style, trace.signal_color, context.traces),
                palette_slot: trace.palette_slot,
                x,
                y,
                shape,
                kind: trace.kind,
                visible: trace.visible && !context.hidden_family_traces.contains(&visibility_key),
                run_id: trace.run_id,
                overlay: false,
                other_run: None,
                picked: None,
                expression_member: 0,
                presentation_key,
                family_group_ordinal: Some(ordinal),
                family_style: Some(member.style),
                family_visibility_key: Some(visibility_key),
                style: trace.style,
            });
        }
    }
    traces
}

#[cfg(test)]
mod tests;
