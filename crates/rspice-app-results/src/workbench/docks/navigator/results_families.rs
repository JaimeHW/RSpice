//! The families of a run in the data browser: the trials of a Monte Carlo
//! study, its corners or the points of a sweep, each under one row after the
//! analyses of the nominal point.
//!
//! A family is folded until the reader opens it or a query finds something
//! in it. The one that is all a run holds, a deck's own sweep, starts open.
//! Of a folded one the browser reads nothing: its members' signals are
//! listed once it is open.

use std::ops::Range;
use std::sync::Arc;

use rspice_results_ui::waves::{FoldedAnalyses, folded_analyses};

use super::results::{
    ResultAnalysis, analysis_label, analysis_names, set_result_browser_dataset_expanded,
    set_result_browser_group_expanded,
};
use crate::product::DatasetId;
use crate::state::{AnalysisResult, RunHistoryRevision, SimulationRun};
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, EvidenceReading, ResultsParts, evidence_reading,
};

/// What the browser reads of the retained runs once, until they change.
pub(super) struct RetainedFolds {
    /// How each run's analyses fold.
    pub(super) runs: Vec<FoldedAnalyses>,
    /// The choices of the "Producing analysis" list: each analysis, how the
    /// list names it, and the count beside its first entry.
    pub(super) producers: Vec<AnalysisPresentationKey>,
    pub(super) producer_names: Vec<String>,
    pub(super) producer_details: Vec<String>,
}

impl RetainedFolds {
    fn of(state: &ResultsParts<'_>) -> Self {
        let runs = &state.model.simulation.retained.runs;
        let folds: Vec<_> = runs
            .iter()
            .map(|run| folded_analyses(&run.analyses))
            .collect();
        let mut producers = Vec::new();
        let mut producer_names = vec!["All analyses".to_owned()];
        for (run, folds) in runs.iter().zip(&folds) {
            for (index, analysis) in run.analyses.iter().enumerate() {
                producers.push(AnalysisPresentationKey::new(run.dataset_id, analysis));
                let member = folds
                    .family_of(index)
                    .and_then(|_| member_name(run, analysis));
                let name = member.map_or_else(
                    || analysis_names(run, analysis).1,
                    |member| whole_name(analysis, &member),
                );
                producer_names.push(format!("{} \u{b7} {name}", run.name()));
            }
        }
        // The count rides as the first entry's detail, which gives way
        // before its words do in a narrow dock.
        let mut producer_details = vec![String::new(); producers.len() + 1];
        producer_details[0] = producers.len().to_string();
        Self {
            runs: folds,
            producers,
            producer_names,
            producer_details,
        }
    }
}

/// [`RetainedFolds`] between frames, with the runs they were read from.
#[derive(Clone)]
struct KeptFolds {
    revision: RunHistoryRevision,
    folds: Arc<RetainedFolds>,
}

/// How the retained runs fold, read again only when they change.
pub(super) fn retained_folds(ctx: &egui::Context, state: &ResultsParts<'_>) -> Arc<RetainedFolds> {
    let id = egui::Id::new("rspice.results.browser.folds");
    let revision = state.model.simulation.retained.runs.revision();
    if let Some(kept) = ctx.data(|data| data.get_temp::<KeptFolds>(id))
        && kept.revision == revision
    {
        return kept.folds;
    }
    let folds = Arc::new(RetainedFolds::of(state));
    ctx.data_mut(|data| {
        data.insert_temp(
            id,
            KeptFolds {
                revision,
                folds: Arc::clone(&folds),
            },
        );
    });
    folds
}

/// Whether the evidence of every member of each run's families is sound: a
/// run's row says so of the ones that are folded too. Kept once it is all
/// sound, for no later look finds otherwise until the runs change; while one
/// is still being read, or is damaged, it is asked again.
pub(super) fn families_sound(
    ctx: &egui::Context,
    state: &ResultsParts<'_>,
    folds: &RetainedFolds,
) -> bool {
    let id = egui::Id::new("rspice.results.browser.families-sound");
    let runs = &state.model.simulation.retained.runs;
    let revision = runs.revision();
    if ctx.data(|data| data.get_temp::<RunHistoryRevision>(id)) == Some(revision.clone()) {
        return true;
    }
    // Each is asked, so that all those to be looked over away from the frame
    // are under way at once.
    let (mut damaged, mut checking) = (false, false);
    for analysis in runs.iter().zip(&folds.runs).flat_map(|(run, folds)| {
        folds
            .families
            .iter()
            .flat_map(|family| family.members.iter().flatten())
            .map(|&analysis| AnalysisPresentationKey::new(run.dataset_id, &run.analyses[analysis]))
    }) {
        match evidence_reading(state.results_reads(), analysis) {
            EvidenceReading::Sound => {}
            EvidenceReading::BeingChecked => checking = true,
            EvidenceReading::Damaged(_) => damaged = true,
        }
    }
    if !damaged && !checking {
        ctx.data_mut(|data| data.insert_temp(id, revision));
    }
    !damaged
}

/// An analysis the browser reads this frame.
#[derive(Clone, Copy)]
pub(super) struct ReadAnalysis {
    /// Its index in the run.
    pub(super) index: usize,
    /// The family and the member of it that it is of, by their places.
    pub(super) member: Option<(usize, usize)>,
    /// Whether it is all its member holds, and so stands for it on one row.
    pub(super) alone: bool,
    /// Whether the counts of signals take it in: a family repeats the
    /// signals of the nominal point, so its own are counted where a filter
    /// tells its members apart.
    pub(super) counted: bool,
}

/// What the browser reads of one run this frame.
pub(super) struct ReadRun {
    /// The analyses of no family, then those of each open family's members.
    pub(super) analyses: Vec<ReadAnalysis>,
    /// Whether each family of the run is open.
    pub(super) open: Vec<bool>,
}

/// What the browser reads of every retained run: under a `query` all of it,
/// since any of it may match, and otherwise what is not folded, with the
/// family the picked `producer` is of.
pub(super) fn read_runs(
    ctx: &egui::Context,
    state: &ResultsParts<'_>,
    folds: &RetainedFolds,
    query: bool,
    producer: Option<AnalysisPresentationKey>,
) -> Vec<ReadRun> {
    let runs = &state.model.simulation.retained.runs;
    runs.iter()
        .zip(&folds.runs)
        .map(|(run, folds)| {
            let picked = producer.and_then(|key| key.resolve(run)).map(|(at, _)| at);
            let mut analyses: Vec<_> = folds
                .outside
                .iter()
                .map(|&index| ReadAnalysis {
                    index,
                    member: None,
                    alone: false,
                    counted: true,
                })
                .collect();
            // With no nominal point the first member stands for the run in
            // the counts, folded or not.
            let stands = folds.outside.is_empty().then_some((0, 0));
            let open: Vec<bool> = folds
                .families
                .iter()
                .enumerate()
                .map(|(at, family)| {
                    query
                        || picked.is_some_and(|picked| folds.family_of(picked) == Some(at))
                        || family_choice(ctx, run.dataset_id, family.key())
                            .unwrap_or(stands == Some((at, 0)))
                })
                .collect();
            for (at, family) in folds.families.iter().enumerate() {
                let read = if open[at] {
                    family.members.len()
                } else {
                    usize::from(stands == Some((at, 0)))
                };
                for (member, solved) in family.members[..read].iter().enumerate() {
                    analyses.extend(solved.iter().map(|&index| ReadAnalysis {
                        index,
                        member: Some((at, member)),
                        alone: solved.len() == 1,
                        counted: query || stands == Some((at, member)) || picked == Some(index),
                    }));
                }
            }
            ReadRun { analyses, open }
        })
        .collect()
}

/// A family's row in the browser, and its members' while it is open.
pub(super) struct ResultFamily {
    pub(super) key: &'static str,
    pub(super) title: String,
    pub(super) open: bool,
    /// Whether the analysis the sheet reads is in it.
    pub(super) shown: bool,
    /// Whether none of its analyses failed, listed or not.
    pub(super) success: bool,
    pub(super) members: Vec<ResultMember>,
}

pub(super) struct ResultMember {
    /// The name on its own row, where several analyses were solved at it;
    /// a member of one analysis is named on that one's row.
    pub(super) name: Option<String>,
    /// Its analyses among those the run lists.
    pub(super) analyses: Range<usize>,
}

/// The families of `run` with those of its members that `listed`, the
/// analyses the filters let through, holds. While something `narrows` the
/// list, a family none of whose members it left is not on it.
pub(super) fn listed_families(
    run: &SimulationRun,
    (folds, open): (&FoldedAnalyses, &[bool]),
    listed: &[ResultAnalysis],
    shown: Option<usize>,
    narrows: bool,
) -> Vec<ResultFamily> {
    let shown = shown.and_then(|analysis| folds.family_of(analysis));
    let mut families: Vec<_> = folds
        .families
        .iter()
        .zip(open)
        .enumerate()
        .map(|(at, (family, &open))| ResultFamily {
            key: family.key(),
            title: family.title(),
            open,
            shown: shown == Some(at),
            success: (family.members.iter().flatten())
                .map(|&analysis| &run.analyses[analysis])
                .all(|analysis| analysis.success || analysis.is_unfinished()),
            members: Vec::new(),
        })
        .collect();
    let mut last = None;
    for (position, analysis) in listed.iter().enumerate() {
        let Some((family, _)) = analysis.member.filter(|(family, _)| open[*family]) else {
            continue;
        };
        let members = &mut families[family].members;
        match members.last_mut().filter(|_| last == analysis.member) {
            Some(member) => member.analyses.end = position + 1,
            None => members.push(ResultMember {
                name: (analysis.level == MEMBER_LEVEL + 1)
                    .then(|| member_name(run, &run.analyses[analysis.analysis_index]))
                    .flatten(),
                analyses: position..position + 1,
            }),
        }
        last = analysis.member;
    }
    families.retain(|family| !narrows || !family.members.is_empty());
    families
}

/// How far in the rows of a run's own analyses and its families stand, and
/// the rows of a family's members under it.
pub(super) const ANALYSIS_LEVEL: usize = 1;
pub(super) const MEMBER_LEVEL: usize = 2;

/// How far in the row of `analysis` stands: under its run, under its family
/// where it is all its member holds, or under its member.
pub(super) const fn level_of(analysis: ReadAnalysis) -> usize {
    match analysis.member {
        None => ANALYSIS_LEVEL,
        Some(_) if analysis.alone => MEMBER_LEVEL,
        Some(_) => MEMBER_LEVEL + 1,
    }
}

/// What the browser calls the member of a family `analysis` of `run` was
/// solved at.
pub(super) fn member_name(run: &SimulationRun, analysis: &AnalysisResult) -> Option<String> {
    rspice_results_ui::waves::member_name(analysis, |point| run.facts.as_ref()?.point_words(point))
}

/// What the browser paints on the row of `read`, an analysis of `run`, and
/// the row's whole name. One that is all its member holds is named by the
/// member, `Trial 3`, its chip telling its kind, with a name of its own
/// after that; one of several under a member's row is named by its kind or
/// its own name alone.
pub(super) fn names(
    run: &SimulationRun,
    analysis: &AnalysisResult,
    read: ReadAnalysis,
    member: Option<&str>,
) -> (String, String) {
    let Some(member) = member else {
        return analysis_names(run, analysis);
    };
    let spoken = whole_name(analysis, member);
    let kind = analysis.kind_display_name();
    let own = analysis
        .family_member()
        .and_then(|member| {
            analysis
                .label
                .strip_suffix(&format!(" \u{b7} {}", member.label()))
        })
        .unwrap_or(&analysis.label);
    let own = if own.eq_ignore_ascii_case(analysis.analysis_type.short_label())
        || own == analysis.analysis_type.display_name()
    {
        kind
    } else {
        own
    };
    let label = match (read.alone, own == kind) {
        (true, true) => member.to_owned(),
        (true, false) => format!("{member} \u{b7} {own}"),
        (false, _) => own.to_owned(),
    };
    (label, spoken)
}

/// The whole name of `analysis`, solved at `member` of a family.
fn whole_name(analysis: &AnalysisResult, member: &str) -> String {
    let label = analysis_label(analysis);
    if analysis.family_member().is_some() {
        label
    } else {
        format!("{label} \u{b7} {member}")
    }
}

fn family_id(dataset: DatasetId, family: &str) -> egui::Id {
    egui::Id::new(("workbench.results.browser-family", dataset, family))
}

/// Whether the reader opened or folded a family of a run; `None` while they
/// have done neither.
fn family_choice(ctx: &egui::Context, dataset: DatasetId, family: &str) -> Option<bool> {
    ctx.data(|data| data.get_temp(family_id(dataset, family)))
}

pub(super) fn set_family_expanded(
    ctx: &egui::Context,
    dataset: DatasetId,
    family: &str,
    expanded: bool,
) {
    ctx.data_mut(|data| data.insert_temp(family_id(dataset, family), expanded));
}

/// Open every row above `analysis`, and its own, so that what it holds is on
/// the list.
pub(super) fn unfold(
    ctx: &egui::Context,
    state: &ResultsParts<'_>,
    folds: &RetainedFolds,
    analysis: AnalysisPresentationKey,
) {
    let runs = &state.model.simulation.retained.runs;
    for (run, folds) in runs.iter().zip(&folds.runs) {
        let Some((at, _)) = analysis.resolve(run) else {
            continue;
        };
        set_result_browser_dataset_expanded(ctx, run.dataset_id, true);
        if let Some(family) = folds.family_of(at).map(|family| &folds.families[family]) {
            set_family_expanded(ctx, run.dataset_id, family.key(), true);
            let solved = family.members.iter().find(|solved| solved.contains(&at));
            if let Some(&first) = solved.and_then(|solved| solved.first()) {
                let first = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[first]);
                set_member_expanded(ctx, first, true);
            }
        }
        set_result_browser_group_expanded(ctx, analysis, true);
    }
}

fn member_id(first: AnalysisPresentationKey) -> egui::Id {
    egui::Id::new(("workbench.results.browser-member", first))
}

/// Whether the member whose first analysis is `first` is open: the reader's
/// choice, or else whether it holds the analysis the sheet reads.
pub(super) fn member_expanded(
    ctx: &egui::Context,
    first: AnalysisPresentationKey,
    shown: bool,
) -> bool {
    ctx.data(|data| data.get_temp::<bool>(member_id(first)))
        .unwrap_or(shown)
}

pub(super) fn set_member_expanded(
    ctx: &egui::Context,
    first: AnalysisPresentationKey,
    expanded: bool,
) {
    ctx.data_mut(|data| data.insert_temp(member_id(first), expanded));
}
