//! What the working plan costs, per analysis and in total.
//!
//! Two numbers multiply per analysis instance, and both are per-instance rather
//! than per-plan. The *rate* is how many tasks one point of that analysis costs
//! — one for most kinds, plus a family assembly for the two that own their own
//! point declaration, plus a spectrum for a PSS that retains harmonics. The
//! *participation* is how many points the instance declared itself at, which is
//! where a nominal-only transient stops costing fifteen tasks.
//!
//! This module is the one owner of that arithmetic. The plan's scalar task
//! count is a projection of the table rather than a second derivation of it:
//! [`super::page_runset::exact_plan_task_count`] sums [`PlanWorkload::rows`],
//! so the per-analysis rows an operator reads and the queue a dispatch
//! authorizes cannot come apart. Before the table existed the scalar was
//! computed inline and there was nowhere to ask *which* analysis the tasks
//! belonged to; a per-analysis answer derived separately would have been a
//! second opinion about the same queue.
//!
//! Participation is not decided here either. Every row resolves through
//! [`rspice_simulation_contract::run_set::participating_point_keys`] — the same
//! resolver the prepared expansion mints tasks from, and the same one the Run
//! Set page's [`super::participation::PlanParticipation`] reports. So a row
//! that says an analysis visits four points names four points the queue
//! actually contains. Two reporters of one resolver is not two derivations;
//! two derivations is what the Plan Manager used to have.

use crate::product::AnalysisInstanceId;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use crate::workbench::app_state::Model;
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
use rspice_simulation_contract::run_set::{self, RunSetPoint};

use super::participation::PlanParticipation;

/// Where the pricing body learns each instance's participation from.
///
/// Two entry points, one arithmetic. Both arms answer from
/// [`rspice_simulation_contract::run_set::participating_point_keys`] against the same
/// expansion of the same declaration: `Expansion` calls it here, and `Reported`
/// reads back the call [`PlanParticipation`] already made for the surface it
/// belongs to. Reporting a resolver twice is not deciding twice.
enum ResolvedParticipation<'a> {
    /// A point expansion this pricing owns, for a plan that is not on screen
    /// and therefore has no participation report — a stored plan, or a campaign
    /// row built from one.
    Expansion(Vec<RunSetPoint<'a>>),
    /// A report the caller already resolved, so the declared space is expanded
    /// once for the surface rather than once per reader of it.
    Reported(&'a PlanParticipation),
}

impl ResolvedParticipation<'_> {
    /// Whether the declaration expanded to any point to narrow a
    /// participation against; where it did not, every analysis is priced at
    /// the whole declared space.
    fn expands_exactly(&self) -> bool {
        match self {
            Self::Expansion(points) => !points.is_empty(),
            Self::Reported(participation) => !participation.point_keys.is_empty(),
        }
    }

    /// How many points one instance visits, or `None` where its participation
    /// does not resolve against the declared space.
    ///
    /// An instance the report does not carry is answered `None` too. Both
    /// callers walk the plan's enabled instances, so a miss is an
    /// inconsistency rather than a narrowing — and `None` prices it at the
    /// whole matrix, which is the direction that cannot silently shrink a
    /// budget.
    fn points_for(
        &self,
        instance: &crate::simulation::plan::AnalysisInstance,
        reference: run_set::ReferencePoint,
    ) -> Option<usize> {
        match self {
            Self::Expansion(points) => {
                run_set::participating_point_keys(instance.run_at(), points, reference)
                    .ok()
                    .map(|keys| keys.len())
            }
            Self::Reported(participation) => participation
                .for_instance(instance.id())
                .filter(|entry| entry.refusal.is_none())
                .map(|entry| entry.keys.len()),
        }
    }
}

/// One enabled analysis instance, and what it contributes to the queue.
pub struct AnalysisWorkloadRow {
    pub id: AnalysisInstanceId,
    pub kind: AnalysisKind,
    /// Tasks one point of this analysis costs.
    pub tasks_per_point: usize,
    /// Why the rate is more than one task per point, when it is. `None` is the
    /// ordinary case and the table leaves the cell unannotated rather than
    /// writing "1 task per point" thirty times.
    pub rate_note: Option<&'static str>,
    /// Points this instance is executed at.
    pub points: usize,
    /// The participation as declared, which is what the "At" cell states. The
    /// resolved count alone cannot distinguish an instance scoped to every
    /// point from one whose selection happens to name them all.
    pub run_at: AnalysisRunAt,
    /// Whether the participation refused to resolve against the declared space.
    /// A refused instance is still priced at the whole matrix, because pricing
    /// it at zero is how a budget silently shrinks; the prepared expansion
    /// refuses such an instance by name rather than dispatching a narrowed one.
    pub unresolved: bool,
}

impl AnalysisWorkloadRow {
    /// Tasks this instance contributes: rate × participation.
    pub const fn tasks(&self) -> usize {
        // Both factors are bounded by the run set's task budget, which has
        // already refused anything that could overflow here.
        self.tasks_per_point.saturating_mul(self.points)
    }

    /// The participation cell: `all`, `nominal`, `4/15`.
    ///
    /// Deliberately the spelling [`super::participation::InstanceParticipation::stat`]
    /// uses on the Run Set page's "At" column, because a reader moving between
    /// the two tables is reading one fact.
    pub fn at_cell(&self, matrix: usize) -> String {
        if self.unresolved {
            return "unresolved".to_owned();
        }
        match self.run_at {
            AnalysisRunAt::AllPoints => format!("{} pts", self.points),
            AnalysisRunAt::NominalPoint => "nominal".to_owned(),
            AnalysisRunAt::SelectedPoints(_) => format!("{}/{matrix}", self.points),
        }
    }
}

/// The working plan's queue, analysis by analysis.
pub struct PlanWorkload {
    pub rows: Vec<AnalysisWorkloadRow>,
    /// Every point the declared space resolves to, which is what a partial
    /// participation is a fraction *of*.
    pub matrix_points: usize,
}

impl PlanWorkload {
    /// Price the working plan over its declared space.
    ///
    /// Fails closed: a draft whose workload cannot be read is an error rather
    /// than a row priced at one, because a plan that silently under-counts is
    /// exactly the budget an operator would approve by mistake.
    pub fn resolve(model: &Model) -> Result<Self, String> {
        Self::resolve_for(
            model.sim_setup.enabled_analysis_instances(),
            &model.sim_setup.run_set,
            model.sim_setup.reference_pvt,
        )
    }

    /// Price any plan over any run set.
    ///
    /// Takes the three things the arithmetic actually reads rather than the
    /// application, so a surface holding a *stored* plan — the Plan Manager's
    /// records, and the campaign rows built from them — prices it through this
    /// projection instead of multiplying points by analyses. That second
    /// derivation knew nothing about participation, about a PSS that retains a
    /// spectrum, or about a Temperature or Corner analysis's own point
    /// declaration, so a stored plan's task count could disagree with the queue
    /// the same plan dispatches.
    ///
    /// Expands the declared space itself: a stored plan is not on screen and
    /// has no participation report to read one from.
    pub(super) fn resolve_for<'a>(
        instances: impl Iterator<Item = &'a crate::simulation::plan::AnalysisInstance>,
        run_set: &run_set::RunSetState,
        reference: run_set::ReferencePoint,
    ) -> Result<Self, String> {
        // The same resolver the prepared expansion mints its tasks from, and
        // the one `super::participation::PlanParticipation` reports to the Run
        // Set page. Reporting it twice is fine; deciding it twice would not be.
        let expansion = run_set::resolve(run_set).unwrap_or_default();
        Self::priced(
            instances,
            run_set,
            reference,
            &ResolvedParticipation::Expansion(expansion),
        )
    }

    /// Price the working plan against a participation the caller already has.
    ///
    /// Resolving participation expands the whole declared space, so a surface
    /// that has done it once — the Run Set page's point table does, to fill its
    /// "At" column — must not pay for it again to price the same rows. Reading
    /// that report back is not a second derivation: it is
    /// [`rspice_simulation_contract::run_set::participating_point_keys`] applied to the
    /// same expansion, which is the one call [`Self::resolve_for`] makes too.
    pub fn resolve_with(model: &Model, participation: &PlanParticipation) -> Result<Self, String> {
        Self::priced(
            model.sim_setup.enabled_analysis_instances(),
            &model.sim_setup.run_set,
            model.sim_setup.reference_pvt,
            &ResolvedParticipation::Reported(participation),
        )
    }

    /// The one pricing body. Both entry points differ only in where they learn
    /// each instance's participation from, never in what they do with it.
    fn priced<'a>(
        instances: impl Iterator<Item = &'a crate::simulation::plan::AnalysisInstance>,
        run_set: &run_set::RunSetState,
        reference: run_set::ReferencePoint,
        resolved: &ResolvedParticipation<'_>,
    ) -> Result<Self, String> {
        let instances: Vec<&crate::simulation::plan::AnalysisInstance> = instances.collect();
        let global_axes_active = run_set.enabled_dimensions().next().is_some();
        // Where the declaration expands to no point there is nothing to
        // narrow against, so every analysis is priced at the whole declared
        // space, which is what the validator's own forecast counts.
        // The forecast's own point count, not a validation run to read it: the
        // findings a whole validation allocates are thrown away here, and this
        // card is drawn beside five other things that price against the same
        // space.
        let all_points = if global_axes_active {
            run_set::forecast_point_count(run_set)
        } else {
            1
        };
        let exact = global_axes_active && resolved.expands_exactly();

        let mut rows = Vec::new();
        for instance in instances {
            let (tasks_per_point, rate_note) =
                task_rate(instance.draft(), run_set, reference, global_axes_active)?;
            // A participation that does not resolve against the declared space
            // is priced at the whole matrix rather than at zero: pricing it at
            // zero is how a budget silently shrinks. The prepared expansion
            // refuses such an instance by name a few steps later.
            let participating = resolved.points_for(instance, reference);
            let points = if exact {
                participating.unwrap_or(all_points)
            } else {
                all_points
            };
            rows.push(AnalysisWorkloadRow {
                id: instance.id(),
                kind: instance.kind(),
                tasks_per_point,
                rate_note,
                points,
                run_at: if exact {
                    instance.run_at().clone()
                } else {
                    // With no exactly-expanded space to narrow against, every
                    // instance runs everywhere whatever it declared. Reporting
                    // the declaration here would let the "At" cell claim a
                    // narrowing the queue does not honour.
                    AnalysisRunAt::AllPoints
                },
                unresolved: exact && participating.is_none(),
            });
        }
        Ok(Self {
            rows,
            matrix_points: all_points,
        })
    }

    /// One instance's contribution, as a rail row states it: `15 pts · 15
    /// tasks`.
    ///
    /// A projection of the row this table already holds, not a second count
    /// of the same instance: the points come from the same participation the
    /// prepared expansion mints tasks from. `None` for an instance the table
    /// does not carry, which is every disabled one — a disabled instance adds
    /// nothing to the queue, and a row claiming otherwise would be counting
    /// work that never runs.
    pub(super) fn row_cost_for(&self, id: AnalysisInstanceId) -> Option<String> {
        let row = self.rows.iter().find(|row| row.id == id)?;
        let tasks = row.tasks();
        Some(format!(
            "{} \u{b7} {tasks} tasks",
            row.at_cell(self.matrix_points),
        ))
    }

    /// The plan's exact queue cardinality.
    pub fn total_tasks(&self) -> Result<usize, String> {
        self.rows
            .iter()
            .try_fold(0usize, |total, row| {
                row.tasks_per_point
                    .checked_mul(row.points)
                    .and_then(|tasks| total.checked_add(tasks))
            })
            .ok_or_else(|| "Plan workload exceeds task capacity".to_owned())
    }

    /// Tasks one composed point costs: every instance that visits it, at its
    /// own rate.
    ///
    /// This is the Run Set page's per-point cell, and it is a fold of the same
    /// rows [`Self::total_tasks`] folds — over one point instead of over all of
    /// them. Before it existed the cell printed the enabled-instance count on
    /// every row, which is neither: it ignored participation, so a nominal-only
    /// transient was charged to all fifteen points, and it ignored the rate, so
    /// a PSS retaining a spectrum was charged one task instead of two.
    pub fn tasks_at_point(&self, participation: &PlanParticipation, key: &str) -> usize {
        self.rows
            .iter()
            .filter(|row| participation.instance_visits(row.id, key))
            .fold(0usize, |total, row| {
                total.saturating_add(row.tasks_per_point)
            })
    }
}

/// The tasks one point of one instance costs, for a surface pricing a single
/// instance rather than the whole queue.
///
/// The point picker states how many tasks a selection buys, and a point is not
/// a task: a PSS that retains harmonics mints two. Reading the rate through the
/// one owner keeps the picker's number and this table's from disagreeing about
/// the same instance. `None` where the draft's workload cannot be read at all,
/// which is a plan with no queue to price.
pub fn instance_task_rate(model: &Model, draft: &AnalysisDraft) -> Option<usize> {
    let global_axes_active = model
        .sim_setup
        .run_set
        .enabled_dimensions()
        .next()
        .is_some();
    task_rate(
        draft,
        &model.sim_setup.run_set,
        model.sim_setup.reference_pvt,
        global_axes_active,
    )
    .ok()
    .map(|(rate, _)| rate)
}

/// The tasks one point of `draft` costs, and why it is more than one.
///
/// Lifted verbatim out of the scalar task count rather than re-derived: the two
/// numbers were always the same arithmetic, and the only thing the table adds
/// is somewhere to show the factors separately.
fn task_rate(
    draft: &AnalysisDraft,
    run_set: &run_set::RunSetState,
    reference: run_set::ReferencePoint,
    global_axes_active: bool,
) -> Result<(usize, Option<&'static str>), String> {
    match draft {
        // A temperature or corner sweep owns its own point expansion, in both
        // of the temperature form's axis modes — inheriting the run-set axis
        // authors the numbers once, but this instance still walks them.
        //
        // So these arms are the *only* ones that describe such an instance
        // truthfully, and they are guarded on the global axes being off. With
        // them on, two declarations claim one run and the plan does not compose
        // at all: `validate_for_plan` refuses it and the prepared expansion
        // refuses it again before minting a task. The rate below the guard is
        // therefore a placeholder for a plan that has no queue, never a count:
        // the run set states the refusal instead.
        AnalysisDraft::Temperature(state) if !global_axes_active => {
            let mut state = state.clone();
            state.ensure_initialized();
            let config = state
                .to_config(run_set, reference)
                .map_err(|error| format!("Temperature workload is invalid: {error}"))?;
            let rate = config
                .num_temps()
                .checked_add(1)
                .ok_or_else(|| "Temperature workload exceeds task capacity".to_owned())?;
            Ok((rate, Some("own temperature points, plus one assembly")))
        }
        AnalysisDraft::Corner(state) if !global_axes_active => {
            let mut state = state.clone();
            state.ensure_initialized();
            let config = state
                .to_config(run_set, reference)
                .map_err(|error| format!("Corner workload is invalid: {error}"))?;
            config
                .validate()
                .map_err(|error| format!("Corner workload is invalid: {error}"))?;
            let points = if !config.points.is_empty() {
                config.points.len()
            } else if config.full_matrix {
                config
                    .process_corners
                    .len()
                    .checked_mul(config.voltages.len())
                    .and_then(|count| count.checked_mul(config.temperatures.len()))
                    .ok_or_else(|| "Corner workload exceeds task capacity".to_owned())?
            } else {
                config
                    .process_corners
                    .len()
                    .max(config.voltages.len())
                    .max(config.temperatures.len())
            };
            let rate = points
                .checked_add(1)
                .ok_or_else(|| "Corner workload exceeds task capacity".to_owned())?;
            Ok((rate, Some("own corner points, plus one assembly")))
        }
        AnalysisDraft::Pss(state) => {
            let mut state = state.clone();
            state.ensure_initialized();
            let config = state
                .to_config()
                .map_err(|error| format!("PSS workload is invalid: {error}"))?;
            if config.num_harmonics > 0 {
                Ok((2, Some("steady state, plus a retained spectrum")))
            } else {
                Ok((1, None))
            }
        }
        _ => Ok((1, None)),
    }
}
