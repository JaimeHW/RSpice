//! Monte Carlo: what the run's trials gave each specification, in three
//! views.
//!
//! Yield, as it opens: a row per specification, its limit entered in its
//! cell, its trials drawn small, its yield on a meter beside the interval,
//! then the distribution's mean, spread and capability and how many trials
//! failed it, under a band per analysis it measures; over trials at several
//! points, a band per point stating that point's joint yield. Trials: the
//! sheet of every trial's values, a column per specification, under the
//! Statistics rows that stay put while the trials scroll. Contributors: what
//! each quantity the trials drew does to each specification, a row per
//! instance opening to its quantities. A specification or a trial chosen in
//! Yield or Trials is stated whole in the inspector, as is a quantity or an
//! instance chosen in Contributors, and a trial opens in Results as the one
//! member of its family.
//!
//! Every number is the verification sheet's. A trial passes or fails by the
//! sheet's word, a trial that gave no value among the failures, a yield is
//! the acceptance gate's own count, and a row's yield is judged by the
//! plan's Monte Carlo gate the way the sign-off judges it: an ungated plan
//! holds only when every trial does.
//!
//! The limit is entered in its cell. It is the plan's requirement, the one
//! every view judges against, and the run is judged against it again the
//! frame it changes, with no run.

use rspice_results::number_format::grouped_count;
use rspice_results::specification::{MonteCarloSpecificationGate, SpecificationComparison};
use rspice_results::verification::{
    Evidence, JointYield, Row, Sheet, Statistics, Trial, YieldCount,
};
use rspice_results::yield_analysis::{DistributionStats, monte_carlo_provenance};

use super::super::super::state::{
    MonteCarloChoice, MonteCarloPick, MonteCarloView, YieldLimitDraft,
};
use super::corners::{FactSection, limit_text, open_in_results, point_name};
use super::toolbar::{
    PageToolbar, RunChoice, RunRole, Summary, SummaryInk, ToolbarAction, ToolbarViews, empty_line,
};
use super::*;
use crate::ui::widgets::MenuRow;
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, SortKey,
};
use crate::workbench::simulate::commands::SimulateCommand;

pub(super) mod contributors;
mod explore;
pub(crate) mod inspect;
mod model;
mod plots;
mod spark;
mod trials_view;
mod yield_view;

/// The views' names, in the order the toolbar's segmented group shows them.
const VIEWS: [(MonteCarloView, &str); 3] = [
    (MonteCarloView::Yield, "Yield"),
    (MonteCarloView::Trials, "Trials"),
    (MonteCarloView::Contributors, "Contributors"),
];

/// The trials one row states: every one, or those at the point the reader
/// picked.
#[derive(Debug, Clone)]
pub(super) struct Population<'a> {
    pub(super) statistics: &'a Statistics,
    pub(super) yield_count: Option<YieldCount>,
    pub(super) distribution: &'a DistributionStats,
    /// The trials, by their place in the row's statistics.
    pub(super) trials: Vec<usize>,
}

impl Population<'_> {
    fn trial(&self, position: usize) -> &Trial {
        &self.statistics.trials[position]
    }

    /// The failing trials, by their place in the row's statistics.
    pub(super) fn failing(&self) -> Vec<usize> {
        self.trials
            .iter()
            .copied()
            .filter(|position| !self.trial(*position).passing)
            .collect()
    }

    /// Every trial's finite value and whether it passed, for the histogram.
    fn samples(&self) -> Vec<(f64, bool)> {
        self.trials
            .iter()
            .map(|position| self.trial(*position))
            .filter_map(|trial| Some((trial.value?, trial.passing)))
            .collect()
    }
}

/// The trials of `statistics` at `point`, or every trial for `None`; `None`
/// when no trial of the row ran there.
pub(super) fn population(statistics: &Statistics, point: Option<usize>) -> Option<Population<'_>> {
    let Some(point) = point else {
        return Some(Population {
            statistics,
            yield_count: statistics.yield_count,
            distribution: &statistics.distribution,
            trials: (0..statistics.trials.len()).collect(),
        });
    };
    let trials = (0..statistics.trials.len())
        .filter(|position| statistics.trials[*position].point == Some(point))
        .collect::<Vec<_>>();
    if let Some(here) = statistics
        .per_point
        .iter()
        .find(|here| here.point == Some(point))
    {
        return Some(Population {
            statistics,
            yield_count: here.yield_count,
            distribution: &here.distribution,
            trials,
        });
    }
    (statistics.per_point.is_empty()
        && trials.len() == statistics.trials.len()
        && !trials.is_empty())
    .then_some(Population {
        statistics,
        yield_count: statistics.yield_count,
        distribution: &statistics.distribution,
        trials,
    })
}

/// Whether a yield holds under the plan's Monte Carlo gate: the gate's own
/// predicate when one is set, and every trial when none is.
pub(super) fn yield_holds(count: &YieldCount, gate: &MonteCarloSpecificationGate) -> bool {
    let (passing, total) = (
        u64::try_from(count.passing).unwrap_or(u64::MAX),
        u64::try_from(count.total).unwrap_or(u64::MAX),
    );
    match gate {
        MonteCarloSpecificationGate::NotGated => passing == total,
        MonteCarloSpecificationGate::YieldAtLeast { .. } => gate.clears(passing, total),
    }
}

/// The plan's Monte Carlo gate; ungated when Verify reads no plan.
pub(crate) fn monte_carlo_gate(model: &Model) -> MonteCarloSpecificationGate {
    verification_plan_id(model)
        .and_then(|plan_id| model.workspace.content.plan_data(plan_id))
        .map(|payload| payload.specification_policy.monte_carlo.clone())
        .unwrap_or_default()
}

/// The specifications whose yield does not hold under `gate`, in sheet order.
/// It is the one word on whether Monte Carlo fails: the toolbar names them,
/// and the navigator's line takes its tone from them.
pub(crate) fn yields_below_gate<'s>(
    sheet: &'s Sheet,
    gate: &MonteCarloSpecificationGate,
) -> Vec<&'s Row> {
    sheet
        .rows
        .iter()
        .filter(|row| {
            row.statistics
                .as_ref()
                .and_then(|statistics| statistics.yield_count)
                .is_some_and(|count| !yield_holds(&count, gate))
        })
        .collect()
}

/// The two ends of a yield's interval, in percent, as every line of the page
/// states them: to the tenth, or to whole percent across a wide interval.
fn interval_ends((low, high): (f64, f64)) -> [String; 2] {
    let whole = high - low >= 5.0;
    [low, high].map(|end| {
        if whole {
            format!("{end:.0}")
        } else {
            format!("{end:.1}")
        }
    })
}

/// A Wilson interval as the summary and a hint state it.
pub(super) fn interval_text(interval: (f64, f64)) -> String {
    let [low, high] = interval_ends(interval);
    format!("95 % CI {low}\u{2013}{high} %")
}

/// The yield the gate asks of every specification, as the summary names
/// it: `95 %`.
fn gate_text(gate: &MonteCarloSpecificationGate) -> Option<String> {
    match gate {
        MonteCarloSpecificationGate::NotGated => None,
        MonteCarloSpecificationGate::YieldAtLeast { percent } => Some(format!("{percent} %")),
    }
}

/// The toolbar's summary: the run's joint yield and how many trials pass,
/// over how many corners when they ran at several, its interval, how the
/// plan's gate judges the specifications' yields, how many trials did not
/// finish, and how far a run got that did not run them all; behind the
/// failure mark when a yield does not hold. Its
/// figures stand bright among muted words, what fails in the failing tone.
/// A row too narrow for it takes it without the interval, then without the
/// count.
///
/// The joint yield is the run's, each trial once over every point it ran
/// at, as the gate signs it off: "32 of 40 trials at all 3 corners". Over
/// different trials there is none, and the lowest campaign's stands for it;
/// where one trial ran at corners another did not, there is none at all.
pub(super) fn monte_carlo_summary(
    (sheet, digest): (&Sheet, &model::Digest),
    gate: &MonteCarloSpecificationGate,
) -> Summary {
    let words = |text: &str| (text.to_owned(), SummaryInk::Words);
    let figure = |text: String| (text, SummaryInk::Figure);
    let judged = sheet.rows.iter().any(|row| {
        row.statistics
            .as_ref()
            .is_some_and(|statistics| statistics.yield_count.is_some())
    });
    let failing = yields_below_gate(sheet, gate)
        .into_iter()
        .map(|row| row.name.as_str())
        .collect::<Vec<_>>();
    let campaigns = &digest.campaigns;
    let corners = campaigns
        .iter()
        .map(|campaign| campaign.points().into_iter().flatten().count())
        .max()
        .unwrap_or(0);
    // The corners every trial the joint yield counts ran at, where each
    // trial ran at several.
    let joined = match sheet.joint_yield {
        Some(JointYield::Counted { points, .. }) => points,
        _ => 1,
    };
    let (lead, (count, brief), interval) = match (model::run_joint(sheet), &sheet.joint_yield) {
        (Some(joint), _) => {
            // How many trials pass, in brackets after the yield they make,
            // and the same figures without their noun for a narrow bar.
            let figures = |noun: &str| {
                let mut count = vec![
                    words(" ("),
                    figure(grouped_count(joint.passing)),
                    words(" of "),
                    figure(grouped_count(joint.total)),
                ];
                if !noun.is_empty() {
                    count.push(words(noun));
                }
                if joined == 2 {
                    count.push(words(" at both corners"));
                } else if joined > 2 {
                    count.push(words(&format!(" at all {joined} corners")));
                } else if corners > 1 {
                    count.push(words(&format!(" over {corners} corners")));
                }
                count.push(words(")"));
                count
            };
            let interval = joint.interval.map_or_else(Vec::new, |interval| {
                let [low, high] = interval_ends(interval);
                vec![
                    words(" \u{00b7} 95 % CI "),
                    figure(format!("{low}\u{2013}{high} %")),
                ]
            });
            (
                vec![
                    words("Joint yield "),
                    figure(format!("{} %", model::yield_figure(&joint))),
                ],
                (figures(" trials"), figures("")),
                interval,
            )
        }
        (None, Some(JointYield::DifferentTrials)) if campaigns.len() < 2 => {
            let count = vec![words(" \u{00b7} not every trial ran at every corner")];
            (
                vec![words("No joint yield")],
                (count.clone(), count),
                Vec::new(),
            )
        }
        (None, Some(JointYield::DifferentTrials)) => {
            let lowest = campaigns
                .iter()
                .filter_map(|campaign| campaign.joint(None))
                .filter(|joint| joint.total > 0)
                .min_by(|a, b| a.percent().total_cmp(&b.percent()));
            let lead = lowest.map_or_else(
                || vec![words("Joint yield by campaign")],
                |lowest| {
                    vec![
                        words("Lowest joint yield "),
                        figure(format!("{} %", model::yield_figure(&lowest))),
                    ]
                },
            );
            let count = vec![
                words(" \u{00b7} "),
                figure(campaigns.len().to_string()),
                words(" campaigns over different trials"),
            ];
            (lead, (count.clone(), count), Vec::new())
        }
        (None, _) => {
            let trials = sheet
                .rows
                .iter()
                .filter_map(|row| row.statistics.as_ref())
                .map(|statistics| statistics.draws)
                .max()
                .unwrap_or(0);
            (
                vec![
                    figure(trials.to_string()),
                    words(" trials \u{00b7} no limits"),
                ],
                (Vec::new(), Vec::new()),
                Vec::new(),
            )
        }
    };
    // Each specification's own yield against the gate, said of the
    // specifications so it never reads as the joint yield's verdict.
    let verdict = gate_text(gate)
        .filter(|_| judged)
        .map_or_else(Vec::new, |asked| match failing.as_slice() {
            [] => vec![words(&format!(
                " \u{00b7} each specification yields at least {asked}"
            ))],
            [name] => vec![
                words(" \u{00b7} "),
                (
                    format!("{name} yields less than {asked}"),
                    SummaryInk::Failing,
                ),
            ],
            several => vec![
                words(" \u{00b7} "),
                (
                    format!("{} specifications yield less than {asked}", several.len()),
                    SummaryInk::Failing,
                ),
            ],
        });
    let unfinished = match digest.unfinished {
        0 => Vec::new(),
        count => vec![
            words(" \u{00b7} "),
            (model::unfinished_words(count), SummaryInk::Failing),
        ],
    };
    let mut stopped = sheet.summary.points_ran.map_or_else(Vec::new, |points| {
        vec![words(" \u{00b7} "), figure(points.words())]
    });
    // Trials that are all alike are one trial: said as long as their count
    // is, which would read as that many trials passing.
    if digest.identical {
        let said = digest.identical_words();
        stopped.push(words(" \u{00b7} "));
        stopped.push(figure(said[..1].to_lowercase() + &said[1..]));
    }
    let problem = (!failing.is_empty()).then_some(Problem::Failure);
    let form = |parts: &[&Vec<(String, SummaryInk)>]| {
        Summary::in_runs(
            parts.iter().flat_map(|part| part.iter().cloned()).collect(),
            problem,
        )
    };
    // A narrower bar drops the interval, then the count's noun, then the
    // verdict; the count of trials stays to the last.
    form(&[&lead, &count, &interval, &verdict, &unfinished, &stopped]).or_shorter(vec![
        form(&[&lead, &count, &verdict, &unfinished, &stopped]),
        form(&[&lead, &brief, &verdict, &unfinished, &stopped]),
        form(&[&lead, &brief, &unfinished, &stopped]),
        form(&[&lead, &brief]),
        form(&[&lead]),
    ])
}

/// Apply what the reader typed into a limit cell, or say why it was not.
///
/// The text reads as every limit cell reads it, and the change is the plan's
/// through the one edit every Verify view makes: one plan change with its
/// receipt and its step of the setup's history, the run judged again at once.
fn commit_limit(
    cx: &mut Cx<'_, SimulateFeature>,
    draft: &YieldLimitDraft,
    comparison: &SpecificationComparison,
    unit: &str,
) -> Result<(), String> {
    let policy = cx.model.preferences.quantity_presentation_policy();
    let locale = cx.wb.number_locale;
    let limit = specification_edit::parse_limit(&draft.text, unit, comparison, policy, locale)?;
    let output = draft.output.clone();
    specification_edit::edit_specifications(cx, |definitions| {
        let index = specification_edit::definition_index(definitions, None, &output)
            .ok_or_else(|| format!("{output} has no specification"))?;
        Ok(specification_edit::set_limit(
            &mut definitions[index],
            limit,
        ))
    })
    .map(|_| ())
}

/// Where a trial sits in its analysis's family, for Results to select it
/// there. A Corners & sweeps trial is an analysis of its own, which opens
/// whole.
fn trial_evidence(run: &crate::state::SimulationRun, trial: &Trial) -> Option<Evidence> {
    let analysis = run.analyses.get(trial.analysis)?;
    let sample = match (&trial.member, analysis.family_metadata.as_ref()) {
        (Some(member), Some(family)) => Some(
            family
                .member_measurements()
                .iter()
                .position(|measured| measured.member == *member)?,
        ),
        _ => None,
    };
    Some(Evidence {
        analysis: trial.analysis,
        sample,
    })
}

/// The specification a trial opens Results on where the reader points at none:
/// the first it fails, else the first that judges it, as the inspector lists
/// them.
fn leading_specification<'s>(
    sheet: &'s Sheet,
    campaign: &model::Campaign,
    trial: usize,
) -> Option<&'s Row> {
    let judged = campaign.rows.iter().filter_map(|index| {
        let row = &sheet.rows[*index];
        Some((row, row.statistics.as_ref()?.trials.get(trial)?))
    });
    judged
        .clone()
        .find(|(_, trial)| !trial.passing)
        .or_else(|| judged.clone().next())
        .map(|(row, _)| row)
}

/// A seed in decimal, as the Monte Carlo setup takes it and Results spells
/// it, so a seed read here can be typed back into the setup.
fn seed_text(seed: u64) -> String {
    seed.to_string()
}

/// The Monte Carlo campaigns the view's statistics came from, as the
/// inspector states them: trials completed of those requested, seed,
/// sampling and `duration`. One section per analysis whose trials a
/// specification counts, in the order they first appear, or every Monte
/// Carlo analysis of the run while none is judged; only the analyses `only`
/// names, in ascending order, when it names some. Several are told apart by
/// label, and by the point each ran at where labels repeat. The judged
/// analyses are read from the sheet's `judged_by` campaigns.
pub(crate) fn campaign_facts(
    model: &Model,
    judged_by: &[model::Campaign],
    duration: Option<&str>,
    only: Option<&[usize]>,
) -> Vec<FactSection> {
    let Some(run) = model.simulation.active_run() else {
        return Vec::new();
    };
    let sheet = model.simulation.verification_sheet();
    // Each judged analysis with the sheet point its trials ran at.
    let mut seen = std::collections::HashSet::new();
    let mut judged: Vec<(usize, Option<usize>)> = Vec::new();
    for campaign in judged_by {
        for ((analysis, _), point) in campaign.trials.iter().zip(&campaign.at) {
            if seen.insert(*analysis) {
                judged.push((*analysis, *point));
            }
        }
    }
    let analyses = if judged.is_empty() {
        (0..run.analyses.len()).map(|index| (index, None)).collect()
    } else {
        judged
    }
    .into_iter()
    .filter(|(index, _)| only.is_none_or(|only| only.binary_search(index).is_ok()))
    .collect::<Vec<_>>();
    let campaigns = analyses
        .into_iter()
        .filter_map(|(index, point)| {
            let analysis = run.analyses.get(index)?;
            let provenance = monte_carlo_provenance(run.run_id, run.dataset_id, analysis)?;
            Some((analysis.label.as_str(), point, provenance))
        })
        .collect::<Vec<_>>();
    if campaigns.is_empty() {
        return run_mode_facts(run, duration).into_iter().collect();
    }
    let several = campaigns.len() > 1;
    campaigns
        .iter()
        .map(|(label, point, provenance)| {
            let repeated = campaigns
                .iter()
                .filter(|(other, _, _)| other == label)
                .count()
                > 1;
            let at = point
                .and_then(|point| sheet?.points.get(point))
                .map(point_name)
                .filter(|_| repeated);
            let title = match (several, at) {
                (false, _) => "Campaign".to_owned(),
                (true, Some(at)) => format!("{label} \u{00b7} {at}"),
                (true, None) => (*label).to_owned(),
            };
            let mut rows = vec![
                (
                    "Trials".to_owned(),
                    format!(
                        "{} of {}",
                        provenance.runs_completed, provenance.runs_requested
                    ),
                ),
                ("Seed".to_owned(), seed_text(provenance.seed)),
                (
                    "Sampling".to_owned(),
                    provenance.sampling_mode.display_name().to_owned(),
                ),
            ];
            if let Some(duration) = duration {
                rows.push(("Duration".to_owned(), duration.to_owned()));
            }
            FactSection { title, rows }
        })
        .collect()
}

/// A Monte Carlo run's facts, read from the run itself: how many trials it
/// ran of how many it prepared, the seed they were drawn from, and how they
/// were drawn where the run kept its campaign. `None` for a run with no
/// trials.
fn run_mode_facts(
    run: &crate::state::SimulationRun,
    duration: Option<&str>,
) -> Option<FactSection> {
    let trials = run
        .analyses
        .iter()
        .filter_map(|analysis| {
            let provenance = analysis.provenance()?;
            Some((
                provenance.authored_source_instance_id(),
                provenance.pvt_point()?.trial()?,
            ))
        })
        .collect::<Vec<_>>();
    let (authored, first) = *trials.first()?;
    let mut numbers = trials
        .iter()
        .map(|(_, trial)| trial.number)
        .collect::<Vec<_>>();
    numbers.sort_unstable();
    numbers.dedup();
    let ran = numbers.len();
    let trials = match prepared_trials(run, authored).filter(|prepared| *prepared >= ran) {
        Some(prepared) => format!("{ran} of {prepared}"),
        None => ran.to_string(),
    };
    let mut rows = vec![
        ("Trials".to_owned(), trials),
        ("Seed".to_owned(), seed_text(first.seed)),
    ];
    if let Some(sampling) = run
        .facts
        .as_ref()
        .and_then(|facts| facts.monte_carlo.as_ref())
        .and_then(|campaign| sampling_name(&campaign.method))
    {
        rows.push(("Sampling".to_owned(), sampling.to_owned()));
    }
    if let Some(duration) = duration {
        rows.push(("Duration".to_owned(), duration.to_owned()));
    }
    Some(FactSection {
        title: "Campaign".to_owned(),
        rows,
    })
}

/// How many trials the run prepared of the plan's analysis `authored`: each
/// trial is a task of its own, derived from it in one step, and so is the
/// nominal point a run solves first, which is no trial.
fn prepared_trials(
    run: &crate::state::SimulationRun,
    authored: crate::product::AnalysisInstanceId,
) -> Option<usize> {
    let tasks = run
        .prepared_receipt()?
        .tasks()
        .iter()
        .filter(|task| {
            task.derived_from()
                .is_some_and(|path| path.authored() == authored && path.roles().len() == 1)
        })
        .count();
    let nominal = run
        .analyses
        .iter()
        .filter_map(|analysis| analysis.provenance())
        .filter(|provenance| {
            provenance.authored_source_instance_id() == authored
                && provenance
                    .pvt_point()
                    .is_some_and(|point| point.trial().is_none())
        })
        .count();
    Some(tasks.saturating_sub(nominal)).filter(|prepared| *prepared > 0)
}

/// The Monte Carlo setup's name for the sampling method a run kept in its
/// campaign, which keeps the method as the setup's variant is spelled.
fn sampling_name(method: &str) -> Option<&'static str> {
    rspice_simulation_contract::run_set::SamplingMethod::ALL
        .into_iter()
        .find(|sampling| format!("{sampling:?}") == method)
        .map(rspice_simulation_contract::run_set::SamplingMethod::label)
}

/// Whether the run Verify reads holds Monte Carlo trials, and whether they
/// kept their own records. A Monte Carlo run's trials are its own analyses,
/// each a record of its own.
fn monte_carlo_in_run(model: &Model) -> Option<bool> {
    verification_run(model).and_then(|run| {
        let trials = run.analyses.iter().any(|analysis| {
            analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .and_then(rspice_results::provenance::AnalysisResultPvtPoint::trial)
                .is_some()
        });
        if trials {
            return Some(true);
        }
        run.analyses
            .iter()
            .find_map(|analysis| match &analysis.family_metadata {
                Some(
                    rspice_results::family_metadata::AnalysisResultFamilyMetadata::MonteCarlo {
                        member_measurements,
                        ..
                    },
                ) => Some(!member_measurements.is_empty()),
                _ => None,
            })
    })
}

/// The sets of trials the Trials view shows one at a time: each campaign at
/// each point its trials ran at, by the campaign's place among the run's,
/// with the name its picker gives it.
fn trial_sets(
    model: &Model,
    sheet: &Sheet,
    campaigns: &[model::Campaign],
) -> Vec<(usize, Option<usize>, String)> {
    let run = model.simulation.active_run();
    let several = campaigns.len() > 1;
    campaigns
        .iter()
        .enumerate()
        .flat_map(|(index, campaign)| {
            campaign.points().into_iter().map(move |point| {
                let at = point
                    .and_then(|point| sheet.points.get(point))
                    .map(point_name);
                let label = match (several, at) {
                    (true, Some(at)) => format!(
                        "{} \u{00b7} {at}",
                        model::campaign_name(run, campaign, index)
                    ),
                    (true, None) => model::campaign_name(run, campaign, index),
                    (false, Some(at)) => at,
                    (false, None) => String::new(),
                };
                (index, point, label)
            })
        })
        .collect()
}

/// The set the Trials view shows: the reader's, else the first of the
/// campaign they last chose, else the first.
fn shown_set(sets: &[(usize, Option<usize>, String)], session: &VerificationSessionState) -> usize {
    let campaign = session.monte_carlo_campaign.unwrap_or(0);
    sets.iter()
        .position(|(at, point, _)| *at == campaign && *point == session.monte_carlo_point)
        .or_else(|| sets.iter().position(|(at, _, _)| *at == campaign))
        .unwrap_or(0)
}

/// Choose `choice` for the inspector; a trial stays marked on every
/// histogram of its values until another trial is chosen.
fn choose(session: &mut VerificationSessionState, choice: MonteCarloChoice) {
    if let MonteCarloChoice::Trial { analysis, number } = &choice {
        session.monte_carlo_marked = Some((*analysis, *number));
    }
    session.monte_carlo_chosen = Some(choice);
}

/// The trials a histogram bar holds, said as the Trials view lists them
/// alone: `4 trials with gain from 41.5 to 41.8 dB`.
fn pick_summary(sheet: &Sheet, pick: &MonteCarloPick, listed: usize) -> Summary {
    let words = |text: &str| (text.to_owned(), SummaryInk::Words);
    let figure = |text: String| (text, SummaryInk::Figure);
    let row = sheet
        .rows
        .iter()
        .find(|row| row.measurement == pick.measurement);
    let (name, unit) = row.map_or(("", ""), |row| (row.name.as_str(), row.unit.as_str()));
    let (low, high) = bar_ends(pick.low, pick.high, unit);
    let noun = if listed == 1 { " trial" } else { " trials" };
    Summary::in_runs(
        vec![
            figure(listed.to_string()),
            words(&format!("{noun} with {name} from ")),
            figure(low),
            words(" to "),
            figure(high),
        ],
        None,
    )
    .with_action("Show all trials")
}

/// A bar's two ends as its sentence states them: one prefix and as many
/// decimals for both as the wider end needs to read to 4 significant
/// digits, the unit once after the upper, `42.45` and `42.70 dB`.
fn bar_ends(low: f64, high: f64, unit: &str) -> (String, String) {
    let wider = if high.abs() >= low.abs() { high } else { low };
    let (prefixed, scale) = plots::prefixed_unit(wider, unit);
    let (low, high) = (low / scale, high / scale);
    let largest = low.abs().max(high.abs());
    let places = if largest > 0.0 && largest.is_finite() {
        (3 - largest.log10().floor() as i32).clamp(0, 9) as usize
    } else {
        3
    };
    let spell = |value: f64| {
        let text = format!("{value:.places$}");
        match text.strip_prefix('-') {
            Some(magnitude) => format!("\u{2212}{magnitude}"),
            None => text,
        }
    };
    // A unit set against its figure, `78.73°`, stays against it.
    let gap = if rspice_results::verification::format_value(wider, unit).contains(' ') {
        " "
    } else {
        ""
    };
    let high = if prefixed.is_empty() {
        spell(high)
    } else {
        format!("{}{gap}{prefixed}", spell(high))
    };
    (spell(low), high)
}

/// Which file the reader asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Export {
    Yield,
    Trials,
    Contributors,
}

pub(super) fn monte_carlo(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let recorded = monte_carlo_in_run(cx.model);
    let gate = monte_carlo_gate(cx.model);
    let sheet = cx.model.simulation.verification_sheet();
    let revision = cx.model.simulation.verification_revision();
    let digest = sheet.map(|sheet| {
        model::digest(
            ui.ctx(),
            (sheet, revision),
            cx.model.simulation.active_run(),
        )
    });
    let campaigns: &[model::Campaign] = digest.as_ref().map_or(&[], |digest| &digest.campaigns);
    let view = cx.state.verification.monte_carlo_view;
    let sets = sheet.map_or_else(Vec::new, |sheet| trial_sets(cx.model, sheet, campaigns));
    let set = shown_set(&sets, &cx.state.verification);
    let choice = match view {
        MonteCarloView::Trials | MonteCarloView::Contributors => RunChoice {
            role: if campaigns.len() > 1 {
                RunRole::Campaign
            } else {
                RunRole::Point
            },
            candidates: sets
                .iter()
                .enumerate()
                .map(|(index, (_, _, label))| (index, label.clone()))
                .collect(),
            details: Vec::new(),
            selected: Some(set),
            held: None,
        },
        MonteCarloView::Yield => RunChoice::default(),
    };
    // A bar's trials, listed alone, are what the Trials view's toolbar
    // states.
    let picked = match (view, sheet.zip(digest.as_deref()), sets.get(set)) {
        (MonteCarloView::Trials, Some((sheet, digest)), Some((campaign, point, _))) => cx
            .state
            .verification
            .monte_carlo_pick
            .as_ref()
            .filter(|pick| trials_view::pick_applies(sheet, &campaigns[*campaign], *point, pick))
            .map(|pick| {
                let shown = trials_view::TrialSheet::new(
                    (sheet, digest),
                    &campaigns[*campaign],
                    *point,
                    &cx.state.verification,
                );
                pick_summary(sheet, pick, shown.trials.len())
            }),
        _ => None,
    };
    let summary = picked.or_else(|| {
        sheet
            .zip(digest.as_deref())
            .filter(|_| !campaigns.is_empty())
            .map(|shown| monte_carlo_summary(shown, &gate))
    });
    let summary = summary.map(|summary| summary.of_run(cx.model.changed_since_shown_run()));
    // The Columns menu: every specification of the set the view shows, in
    // the order the view sets them, ticked while shown.
    let columns = match (sheet.zip(digest.as_deref()), sets.get(set)) {
        (Some((sheet, digest)), Some((campaign, point, _))) => {
            model::sheet_columns((sheet, digest), &campaigns[*campaign], *point, &[])
                .into_iter()
                .map(|row| {
                    (
                        sheet.rows[row].measurement.clone(),
                        sheet.rows[row].name.clone(),
                    )
                })
                .collect()
        }
        _ => Vec::new(),
    };
    let session = &cx.state.verification;
    let checks = columns
        .iter()
        .map(|(measurement, name)| {
            MenuRow::check(name, !session.monte_carlo_hidden.contains(measurement)).stays_open()
        })
        .collect::<Vec<_>>();
    let shown = !campaigns.is_empty();
    let actions = match view {
        MonteCarloView::Yield => vec![ToolbarAction::new("Export CSV").enabled(shown)],
        MonteCarloView::Trials => vec![
            ToolbarAction::new("Columns").menu(&checks).enabled(shown),
            ToolbarAction::new("Failing only")
                .toggled(session.monte_carlo_failing_only)
                .enabled(shown),
            ToolbarAction::new("Export CSV").enabled(shown),
        ],
        MonteCarloView::Contributors => vec![
            ToolbarAction::new("Export CSV")
                .enabled(shown && session.monte_carlo_contributors.ready()),
        ],
    };
    let names = VIEWS.map(|(_, name)| name);
    let output = PageToolbar {
        title: VerificationPage::MonteCarlo.label(),
        tests: TestChoice::of(cx.model),
        runs: &choice,
        summary,
        actions: &actions,
        views: Some(ToolbarViews {
            names: &names,
            shown: VIEWS
                .iter()
                .position(|(shown, _)| *shown == view)
                .unwrap_or(0),
        }),
    }
    .show(ui);
    let session = &mut cx.state.verification;
    if let Some((picked, _)) = output.view.and_then(|index| VIEWS.get(index)) {
        session.monte_carlo_view = *picked;
    }
    if let Some((campaign, point, _)) = output.run.and_then(|index| sets.get(index)) {
        session.monte_carlo_campaign = Some(*campaign);
        session.monte_carlo_point = *point;
        session.monte_carlo_trials_table.selection = None;
        session.monte_carlo_pick = None;
    }
    if output.summary_action {
        session.monte_carlo_pick = None;
    }
    if let Some((_, row)) = output.checked
        && let Some((measurement, _)) = columns.get(row)
    {
        let hidden = &mut session.monte_carlo_hidden;
        match hidden.iter().position(|shown| shown == measurement) {
            Some(at) => {
                hidden.remove(at);
            }
            None => hidden.push(measurement.clone()),
        }
    }
    let export = match (view, output.action) {
        (MonteCarloView::Yield, Some(0)) | (MonteCarloView::Trials, Some(2)) => {
            Some(if view == MonteCarloView::Yield {
                Export::Yield
            } else {
                Export::Trials
            })
        }
        (MonteCarloView::Trials, Some(1)) => {
            session.monte_carlo_failing_only = !session.monte_carlo_failing_only;
            None
        }
        (MonteCarloView::Contributors, Some(0)) => Some(Export::Contributors),
        _ => None,
    };
    action_problem_line(ui, cx.model, cx.state);

    let Some(recorded) = recorded else {
        cx.state.verification.yield_limit_draft = None;
        if verification_run(cx.model).is_none() {
            not_run_line(ui, cx, "No run yet. Run the test to see its trials.");
        } else if empty_line(
            ui,
            "This run has no Monte Carlo trials.",
            Some("Set up Monte Carlo"),
        ) {
            cx.execute(SimulateCommand::Page(crate::state::SimulationPage::MonteCarlo).key());
        }
        return;
    };
    if !recorded {
        let _ = crate::ui::widgets::problem_line(
            ui,
            Problem::Warning,
            "This run kept no per-trial records; run it again to judge its yield.",
        );
    }
    let Some(sheet) = cx
        .model
        .simulation
        .verification_sheet()
        .filter(|_| !campaigns.is_empty())
    else {
        cx.state.verification.yield_limit_draft = None;
        if recorded
            && empty_line(
                ui,
                "No specification measures this run's Monte Carlo trials.",
                Some("Open specifications"),
            )
        {
            cx.execute(SimulateCommand::Verify(VerificationPage::Specifications).key());
        }
        return;
    };

    let Some(digest) = digest.as_deref() else {
        return;
    };
    let mut csv = None;
    let mut open = None;
    let mut committed = None;
    match view {
        MonteCarloView::Yield => {
            let asked =
                yield_view::yield_view(ui, (cx.model, digest), &mut cx.state.verification, &gate);
            let session = &mut cx.state.verification;
            let chosen = asked.chosen.or_else(|| {
                session
                    .monte_carlo_chosen
                    .is_none()
                    .then_some(asked.selected)
                    .flatten()
            });
            if let Some(at) = chosen {
                session.monte_carlo_chosen = Some(MonteCarloChoice::Specification {
                    measurement: sheet.rows[at.row].measurement.clone(),
                    point: at.point,
                });
                // The Trials view opens on the trials the row stands for.
                if let Some(campaign) = campaigns
                    .iter()
                    .position(|campaign| campaign.rows.contains(&at.row))
                {
                    session.monte_carlo_campaign = Some(campaign);
                }
                if at.point.is_some() {
                    session.monte_carlo_point = at.point;
                }
            }
            committed = asked.committed;
            if export == Some(Export::Yield) {
                csv = Some((
                    export::YIELD,
                    yield_view::yield_csv(cx.model, (sheet, digest), &gate),
                ));
            }
        }
        MonteCarloView::Trials => {
            let Some((campaign, point, _)) = sets.get(set) else {
                return;
            };
            let campaign = &campaigns[*campaign];
            let shown = trials_view::TrialSheet::new(
                (sheet, digest),
                campaign,
                *point,
                &cx.state.verification,
            );
            let asked =
                trials_view::trials_view(ui, &shown, &mut cx.state.verification, (&gate, revision));
            let session = &mut cx.state.verification;
            if let Some(row) = asked.specification {
                session.monte_carlo_chosen = Some(MonteCarloChoice::Specification {
                    measurement: sheet.rows[row].measurement.clone(),
                    point: *point,
                });
            }
            if let Some((analysis, number)) =
                asked.trial.and_then(|trial| campaign.trials.get(trial))
            {
                choose(
                    session,
                    MonteCarloChoice::Trial {
                        analysis: *analysis,
                        number: *number,
                    },
                );
            }
            open = asked.open.and_then(|(trial, specification)| {
                let run = cx.model.simulation.active_run()?;
                let row = specification.map_or_else(
                    || leading_specification(sheet, campaign, trial),
                    |row| sheet.rows.get(row),
                )?;
                let evidence = trial_evidence(run, row.statistics.as_ref()?.trials.get(trial)?)?;
                Some((evidence, row.measurement.clone()))
            });
            if export == Some(Export::Trials) {
                csv = Some((export::TRIALS, trials_view::trials_csv(&shown)));
            }
        }
        MonteCarloView::Contributors => {
            let Some((campaign, point, _)) = sets.get(set) else {
                return;
            };
            contributors::contributors_view(
                ui,
                cx.model.simulation.active_run(),
                (sheet, digest, revision),
                (*campaign, &campaigns[*campaign], *point),
                &mut cx.state.verification,
            );
            if export == Some(Export::Contributors)
                && let Some(text) = contributors::contributors_csv(
                    sheet,
                    &cx.state.verification.monte_carlo_contributors,
                )
            {
                csv = Some((export::CONTRIBUTORS, text));
            }
        }
    }
    if let Some((kind, csv)) = csv {
        let session = &mut cx.state.verification;
        export::save(ui.ctx(), session, kind, csv.into_bytes());
    }
    if let Some((evidence, measurement)) = open {
        open_in_results(cx, evidence, &measurement);
    }
    if let Some((open, comparison, unit)) = committed {
        match commit_limit(cx, &open, &comparison, &unit) {
            Ok(()) => {
                record_action(&mut cx.state.verification, Ok(()));
                ui.ctx().request_repaint();
            }
            Err(problem) => {
                record_action(
                    &mut cx.state.verification,
                    Err(format!(
                        "The limit of {} was not set: {problem}.",
                        open.output
                    )),
                );
                cx.state.verification.yield_limit_draft = Some(YieldLimitDraft {
                    focus: true,
                    ..open
                });
            }
        }
    }
}

/// Draw the Monte Carlo inspector: what the reader chose in the view that
/// shows.
pub(crate) fn inspector(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    if cx.state.verification.monte_carlo_view == MonteCarloView::Contributors {
        contributors::inspect::show(ui, cx);
    } else {
        inspect::show(ui, cx);
    }
}

/// The inspector's heading while Monte Carlo shows, and the kind of thing it
/// states, from the view that shows; `None` with nothing chosen.
pub(crate) fn heading(
    model: &Model,
    session: &VerificationSessionState,
) -> Option<(String, &'static str)> {
    if session.monte_carlo_view == MonteCarloView::Contributors {
        contributors::inspect::heading(model, session)
    } else {
        inspect::heading(model, session)
    }
}

#[cfg(test)]
mod tests;
