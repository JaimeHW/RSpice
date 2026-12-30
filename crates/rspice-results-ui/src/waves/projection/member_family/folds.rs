//! How a list of a run's analyses folds: the analyses of its nominal point,
//! then one row for the trials of a Monte Carlo study, one for the corners
//! and one for the points of a sweep.
//!
//! The strips draw a family one analysis kind at a time ([`super`]); a list
//! names each member once, with every analysis solved at it.

use std::collections::HashMap;

use rspice_results::analysis_result::AnalysisResult;
use rspice_results::provenance::{
    AnalysisResultFamilyMember, AnalysisResultPvtPoint, trial_point_name,
};
use rspice_results::waveform::RetainedTrace;

use super::{MemberKind, member_count, member_value, pvt_kind, pvt_point};

/// The trials, corners or sweep points of one run.
#[derive(Debug, Clone)]
pub struct PointFamily {
    kind: MemberKind,
    /// Each member's analyses, by index in the run.
    pub members: Vec<Vec<usize>>,
}

impl PointFamily {
    /// What tells the family from the run's others.
    #[must_use]
    pub const fn key(&self) -> &'static str {
        self.kind.plural()
    }

    /// What its row says: `Monte Carlo · 25 trials`, `Corners · 3`,
    /// `Sweep · 25 points`.
    #[must_use]
    pub fn title(&self) -> String {
        let count = self.members.len();
        match self.kind {
            MemberKind::Trial => {
                format!(
                    "Monte Carlo \u{b7} {}",
                    member_count(self.kind, count, false)
                )
            }
            MemberKind::Corner => format!("Corners \u{b7} {count}"),
            MemberKind::Point => format!("Sweep \u{b7} {}", member_count(self.kind, count, false)),
        }
    }
}

/// A run's analyses as a list of them folds.
#[derive(Debug, Clone, Default)]
pub struct FoldedAnalyses {
    /// The analyses of no family, by index in the run: the nominal point's,
    /// and every one of a run solved at one point.
    pub outside: Vec<usize>,
    pub families: Vec<PointFamily>,
    /// The family each analysis is of.
    family_of: Vec<Option<usize>>,
}

impl FoldedAnalyses {
    /// The family the run's analysis at `index` is of, by its place in
    /// [`Self::families`].
    #[must_use]
    pub fn family_of(&self, index: usize) -> Option<usize> {
        self.family_of.get(index).copied().flatten()
    }
}

/// What tells a member from the others of its family.
#[derive(PartialEq, Eq, Hash)]
enum MemberIdentity<'a> {
    /// The trial or point of a deck's own study or sweep, by its number.
    Numbered(usize),
    /// A point of the run set.
    Point(&'a AnalysisResultPvtPoint),
}

/// The members of one family as they are found.
#[derive(Default)]
struct Found<'a> {
    members: Vec<(usize, Vec<usize>)>,
    at: HashMap<MemberIdentity<'a>, usize>,
}

impl<'a> Found<'a> {
    fn add(&mut self, identity: MemberIdentity<'a>, order: usize, analysis: usize) {
        let next = self.members.len();
        let at = *self.at.entry(identity).or_insert(next);
        if at == next {
            self.members.push((order, Vec::new()));
        }
        self.members[at].1.push(analysis);
    }
}

/// How `analyses`, those of one run, fold.
#[must_use]
pub fn folded_analyses<A: AsRef<AnalysisResult<RetainedTrace>>>(analyses: &[A]) -> FoldedAnalyses {
    let mut outside = Vec::new();
    let (mut deck_trials, mut deck_points) = (Found::default(), Found::default());
    let (mut trials, mut points) = (Found::default(), Found::default());
    // The nominal point has its say in what the points beside it are.
    let mut run_set = Vec::new();
    for (index, analysis) in analyses.iter().map(AsRef::as_ref).enumerate() {
        if let Some(member) = analysis.family_member() {
            let found = match member {
                AnalysisResultFamilyMember::MonteCarloTrial { .. } => &mut deck_trials,
                AnalysisResultFamilyMember::StepPoint { .. } => &mut deck_points,
            };
            found.add(
                MemberIdentity::Numbered(member.index()),
                member.index(),
                index,
            );
            continue;
        }
        let Some(point) = pvt_point(analysis) else {
            outside.push(index);
            continue;
        };
        if point.trial().is_some() {
            trials.add(MemberIdentity::Point(point), index, index);
            continue;
        }
        run_set.push(point);
        if point.is_nominal() {
            outside.push(index);
        } else {
            points.add(MemberIdentity::Point(point), index, index);
        }
    }
    let families: Vec<PointFamily> = [
        (MemberKind::Trial, deck_trials),
        (MemberKind::Trial, trials),
        (MemberKind::Point, deck_points),
        (pvt_kind(&run_set), points),
    ]
    .into_iter()
    .filter(|(_, found)| !found.members.is_empty())
    .map(|(kind, mut found)| {
        found.members.sort_by_key(|(order, _)| *order);
        PointFamily {
            kind,
            members: found
                .members
                .into_iter()
                .map(|(_, analyses)| analyses)
                .collect(),
        }
    })
    .collect();
    // A run solved at one point has nothing to fold.
    if outside.is_empty() && matches!(&families[..], [only] if only.members.len() == 1) {
        return FoldedAnalyses {
            outside: (0..analyses.len()).collect(),
            families: Vec::new(),
            family_of: Vec::new(),
        };
    }
    let mut family_of = vec![None; analyses.len()];
    for (at, family) in families.iter().enumerate() {
        for &analysis in family.members.iter().flatten() {
            family_of[analysis] = Some(at);
        }
    }
    FoldedAnalyses {
        outside,
        families,
        family_of,
    }
}

/// What a list calls the member `analysis` was solved at: `Trial 3`, a
/// corner's name, `C1 = 1n`, or `point`'s words for a point of the run set
/// nothing names. `None` for an analysis of no member.
#[must_use]
pub fn member_name<A: AsRef<AnalysisResult<RetainedTrace>>>(
    analysis: &A,
    point_words: impl FnOnce(&AnalysisResultPvtPoint) -> Option<String>,
) -> Option<String> {
    let analysis = analysis.as_ref();
    if let Some(member) = analysis.family_member() {
        if let AnalysisResultFamilyMember::MonteCarloTrial { index } = member {
            let number = rspice_results::family_measurements::trial_number(*index);
            return Some(format!("Trial {number}"));
        }
        let label = member.label();
        return Some(match member_value(&label) {
            Some((quantity, value)) => format!("{quantity} = {value}"),
            None => label,
        });
    }
    let point = pvt_point(analysis)?;
    Some(match (point.corner(), point.trial()) {
        (Some(corner), _) => corner.to_owned(),
        (None, Some(trial)) => trial_point_name("", trial.number),
        (None, None) => point_words(point).unwrap_or_else(|| point.words()),
    })
}
