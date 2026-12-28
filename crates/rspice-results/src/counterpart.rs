//! Which analysis of another run answers to one of this run.
//!
//! Comparing two runs, drawing one over the other and reading `V(out)@"Run 1"`
//! all ask the same question, and it has one answer: the solve of the same
//! analysis at the same point. A run solves one analysis at many points, its
//! corners, sweeps and trials, and every one of them names the analysis its
//! test holds, so the analysis alone is never enough: read by it, the -40 °C
//! solve of one run would answer to the 125 °C solve of the other.
//!
//! A test keeps its analyses' identities from run to run. A deck has none to
//! keep, for an analysis of a deck is known by the deck's text and an edit
//! makes it another; its analyses answer to each other by their kind and their
//! place among the deck's analyses of that kind.

use std::collections::HashSet;

use crate::analysis_result::AnalysisResult;
use crate::provenance::{
    AnalysisResultFamilyMember, AnalysisResultProvenance, AnalysisResultPvtPoint,
    AnalysisResultSourceDomain, AnalysisResultSweptValue,
};
use crate::run::SimulationRun;

/// Why another run holds no counterpart of an analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCounterpart {
    /// It did not run the analysis.
    Analysis,
    /// It ran the analysis, but not at this point.
    Point,
}

impl NoCounterpart {
    /// The absence in a sentence: `run` is the other run as the reader knows
    /// it, `Run 1`, and `analysis` the one that has no counterpart in it.
    #[must_use]
    pub fn sentence<W>(self, analysis: &AnalysisResult<W>, run: &str) -> String {
        let place = match self {
            Self::Analysis => None,
            Self::Point => analysis.provenance.as_ref().and_then(place_words),
        };
        match place {
            Some(place) => format!("{run} has no result of this analysis at {place}."),
            None => format!("{run} has no result of {}.", analysis.label),
        }
    }
}

/// The analysis of `other` that answers to `analysis` of `run`: the solve of
/// the same analysis at the same corner, sweep point or trial.
///
/// A test's analysis is found by the identity of its solve, and where the
/// point moved in its run set, or a model it reads was edited, by the analysis
/// and the point's own conditions. A deck's analysis is found by its kind and
/// place in the same deck. A run that solved the analysis at other points
/// alone has no counterpart: its nearest point is not an answer.
///
/// # Errors
/// What `other` is missing.
pub fn counterpart<'a, A, B, W>(
    run: &SimulationRun<A>,
    analysis: &AnalysisResult<W>,
    other: &'a SimulationRun<B>,
) -> Result<&'a B, NoCounterpart>
where
    A: AsRef<AnalysisResult<W>>,
    B: AsRef<AnalysisResult<W>>,
{
    let same_kind =
        |candidate: &AnalysisResult<W>| candidate.analysis_type == analysis.analysis_type;
    let Some(own) = analysis.provenance.as_ref() else {
        return unattributed(analysis, other).ok_or(NoCounterpart::Analysis);
    };
    if let Some(solve) = other
        .find_analysis_by_execution(own.source_instance_id())
        .filter(|candidate| same_solve(analysis, (*candidate).as_ref()))
    {
        return Ok(solve);
    }
    let deck = own.source_domain() == AnalysisResultSourceDomain::ManualDeck;
    if deck && !same_deck(run, other) {
        return Err(NoCounterpart::Analysis);
    }
    let mut solved_elsewhere = false;
    let mut candidates = other.analyses.iter().filter(|candidate| {
        let candidate = (*candidate).as_ref();
        let Some(theirs) = candidate.provenance.as_ref() else {
            return false;
        };
        let same_analysis = same_kind(candidate)
            && if deck {
                theirs.source_domain() == AnalysisResultSourceDomain::ManualDeck
            } else {
                theirs.authored_source_instance_id() == own.authored_source_instance_id()
            };
        let here = same_analysis && same_place(own, theirs);
        solved_elsewhere |= same_analysis && !here;
        here
    });
    let found = if deck {
        // The place of this analysis among its deck's of the same kind.
        let before = run
            .analyses
            .iter()
            .map(AsRef::as_ref)
            .take_while(|earlier| earlier.id != analysis.id)
            .filter(|earlier| {
                same_kind(earlier)
                    && earlier
                        .provenance
                        .as_ref()
                        .is_some_and(|theirs| same_place(own, theirs))
            })
            .count();
        candidates.nth(before)
    } else {
        // Two rows of a run set can make one point twice: the one of the
        // same name first, and otherwise either, for they solved the same.
        let name = own.pvt_point().and_then(AnalysisResultPvtPoint::corner);
        let mut first = None;
        candidates
            .find(|candidate| {
                first.get_or_insert(*candidate);
                (*candidate)
                    .as_ref()
                    .provenance
                    .as_ref()
                    .and_then(|theirs| theirs.pvt_point())
                    .and_then(AnalysisResultPvtPoint::corner)
                    == name
            })
            .or(first)
    };
    drop(candidates);
    found.ok_or(if solved_elsewhere {
        NoCounterpart::Point
    } else {
        NoCounterpart::Analysis
    })
}

/// The place in `other` of the counterpart of each analysis of `run`, in
/// order: what [`counterpart`] finds for it, or what `other` is missing.
///
/// Two runs of one test list their analyses alike, so each is looked for at
/// its own place first, and a trial of a seed the other run did not draw from
/// is not looked for among its trials at all: the time this takes grows with
/// the number of analyses, but for the points only one of the two has.
#[must_use]
pub fn counterparts<A, B, W>(
    run: &SimulationRun<A>,
    other: &SimulationRun<B>,
) -> Vec<Result<usize, NoCounterpart>>
where
    A: AsRef<AnalysisResult<W>>,
    B: AsRef<AnalysisResult<W>>,
{
    let seed = |provenance: &AnalysisResultProvenance| trial(provenance).map(|trial| trial.seed);
    let seeds = other
        .analyses
        .iter()
        .filter_map(|analysis| seed(analysis.as_ref().provenance.as_ref()?))
        .collect::<HashSet<_>>();
    run.analyses
        .iter()
        .enumerate()
        .map(|(index, analysis)| {
            let analysis = analysis.as_ref();
            if other
                .analyses
                .get(index)
                .is_some_and(|candidate| same_solve(analysis, candidate.as_ref()))
            {
                return Ok(index);
            }
            if let Some(own) = analysis.provenance.as_ref()
                && seed(own).is_some_and(|seed| !seeds.contains(&seed))
                && other.analyses.iter().any(|candidate| {
                    candidate
                        .as_ref()
                        .provenance
                        .as_ref()
                        .is_some_and(|theirs| {
                            theirs.authored_source_instance_id()
                                == own.authored_source_instance_id()
                        })
                })
            {
                return Err(NoCounterpart::Point);
            }
            let found = counterpart(run, analysis, other)?;
            other
                .analyses
                .iter()
                .position(|candidate| std::ptr::eq(candidate, found))
                .ok_or(NoCounterpart::Analysis)
        })
        .collect()
}

/// Whether two results are of one solve: its identity is made of the analysis
/// and the point's place and conditions, all but the trial it drew.
fn same_solve<W>(own: &AnalysisResult<W>, theirs: &AnalysisResult<W>) -> bool {
    own.analysis_type == theirs.analysis_type
        && match (own.provenance.as_ref(), theirs.provenance.as_ref()) {
            (Some(own), Some(theirs)) => {
                own.source_instance_id() == theirs.source_instance_id()
                    && trial(own) == trial(theirs)
            }
            _ => false,
        }
}

/// The one result of `other` that no run made either, of the same kind and
/// name, or of the same kind where it holds just one: two imported files.
fn unattributed<'a, B, W>(
    analysis: &AnalysisResult<W>,
    other: &'a SimulationRun<B>,
) -> Option<&'a B>
where
    B: AsRef<AnalysisResult<W>>,
{
    let only = |labelled: bool| {
        let mut same = other.analyses.iter().filter(|candidate| {
            let candidate = (*candidate).as_ref();
            candidate.provenance.is_none()
                && candidate.analysis_type == analysis.analysis_type
                && (!labelled || candidate.label == analysis.label)
        });
        let candidate = same.next()?;
        same.next().is_none().then_some(candidate)
    };
    only(true).or_else(|| only(false))
}

/// Whether two runs ran one deck, however it was edited between them. A run
/// that did not record its deck is taken for the other's.
fn same_deck<A, B>(run: &SimulationRun<A>, other: &SimulationRun<B>) -> bool {
    fn deck<A>(run: &SimulationRun<A>) -> Option<&str> {
        let deck = run.facts.as_ref()?.deck.as_str();
        (!deck.is_empty()).then_some(deck)
    }
    match (deck(run), deck(other)) {
        (Some(own), Some(theirs)) => own == theirs,
        _ => true,
    }
}

fn trial(provenance: &AnalysisResultProvenance) -> Option<crate::provenance::AnalysisResultTrial> {
    provenance
        .pvt_point()
        .and_then(AnalysisResultPvtPoint::trial)
}

/// Whether two solves of one analysis were made at the same corner, sweep
/// point, trial and transient state.
fn same_place(own: &AnalysisResultProvenance, theirs: &AnalysisResultProvenance) -> bool {
    let state = |provenance: &AnalysisResultProvenance| {
        provenance.transient_state().map(|state| state.time_s)
    };
    let same_state = match (state(own), state(theirs)) {
        (None, None) => true,
        (Some(own), Some(theirs)) => same_number(own, theirs),
        _ => false,
    };
    same_state
        && same_member(own.family_member(), theirs.family_member())
        && same_point(own.pvt_point(), theirs.pvt_point())
}

/// Whether two members of a `.STEP` sweep or `.MC` study are one: a sweep's
/// by the values they take, for a sweep that gains a value numbers its points
/// anew.
fn same_member(
    own: Option<&AnalysisResultFamilyMember>,
    theirs: Option<&AnalysisResultFamilyMember>,
) -> bool {
    match (own, theirs) {
        (None, None) => true,
        (
            Some(AnalysisResultFamilyMember::StepPoint {
                index: own_index,
                coordinate: own,
            }),
            Some(AnalysisResultFamilyMember::StepPoint {
                index: their_index,
                coordinate: theirs,
            }),
        ) => {
            own.len() == theirs.len()
                && (!own.is_empty() || own_index == their_index)
                && own.iter().all(|axis| {
                    theirs.iter().any(|other| {
                        other.name.eq_ignore_ascii_case(&axis.name)
                            && same_number(other.value, axis.value)
                    })
                })
        }
        (Some(own), Some(theirs)) => own == theirs,
        _ => false,
    }
}

/// Whether two points set the same conditions. The names they are given and
/// what their model files hold are left aside: a corner renamed, or a model
/// edited, is what the two runs are compared for.
fn same_point(
    own: Option<&AnalysisResultPvtPoint>,
    theirs: Option<&AnalysisResultPvtPoint>,
) -> bool {
    let (own, theirs) = match (own, theirs) {
        (None, None) => return true,
        (Some(own), Some(theirs)) => (own, theirs),
        // A solve with no point ran at the design's own conditions, which is
        // what the nominal point of a run set is.
        (Some(point), None) | (None, Some(point)) => {
            return point.is_nominal()
                && point.trial().is_none()
                && point.swept_values().is_empty();
        }
    };
    let same_sections = own.sections() == theirs.sections()
        && (own.sections_by_file().is_chosen()
            || theirs.sections_by_file().is_chosen()
            || own.sections_by_file() == theirs.sections_by_file());
    let same_supply = match (own.supply_voltage(), theirs.supply_voltage()) {
        (None, None) => true,
        (Some(own), Some(theirs)) => same_number(own, theirs),
        // No supply set is the design's own, the nominal one of the other.
        (Some(_), None) => own.is_nominal(),
        (None, Some(_)) => theirs.is_nominal(),
    };
    same_sections
        && same_supply
        && own.trial() == theirs.trial()
        && same_number(own.temperature_celsius(), theirs.temperature_celsius())
        && same_swept_values(own.swept_values(), theirs.swept_values())
}

fn same_swept_values(
    own: &[AnalysisResultSweptValue],
    theirs: &[AnalysisResultSweptValue],
) -> bool {
    own.len() == theirs.len()
        && own.iter().all(|value| {
            theirs.iter().any(|other| {
                other.axis == value.axis
                    && other.name.eq_ignore_ascii_case(&value.name)
                    && other.value.trim().eq_ignore_ascii_case(value.value.trim())
            })
        })
}

/// Whether two conditions are one number, however a sweep's arithmetic came
/// to it: `0.1 + 0.2` and `0.3` are the same point.
fn same_number(own: f64, theirs: f64) -> bool {
    own == theirs || (own - theirs).abs() <= 1e-12 * own.abs().max(theirs.abs())
}

/// What tells a solve from the others of its analysis: `SS_hot (ss, 1.62 V,
/// 125 °C)`, `Trial 7 (27 °C) drawn with seed 3`, `r=2k`. `None` for a solve
/// at no point of its own.
fn place_words(provenance: &AnalysisResultProvenance) -> Option<String> {
    let mut words = Vec::new();
    if let Some(point) = provenance.pvt_point() {
        let conditions = point.words();
        let mut word = match point.corner() {
            Some(corner) => format!("{corner} ({conditions})"),
            None => conditions,
        };
        if let Some(trial) = point.trial() {
            word.push_str(&format!(" drawn with seed {}", trial.seed));
        }
        words.push(word);
    }
    if let Some(member) = provenance.family_member() {
        words.push(member.label());
    }
    if let Some(state) = provenance.transient_state() {
        words.push(crate::number_format::fmt_si_significant(
            state.time_s,
            "s",
            4,
        ));
    }
    (!words.is_empty()).then(|| words.join(", "))
}

#[cfg(test)]
mod tests;
