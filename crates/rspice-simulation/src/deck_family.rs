//! The members of a deck's Monte Carlo study or `.STEP` sweep.
//!
//! A deck that pairs its `.TRAN` card with a `.MC` study, or its analyses with
//! a `.STEP` sweep or a `.TEMP` list of several temperatures, runs as one task
//! per trial or point, each naming its member ([`FamilyMember`]) and each
//! keeping its full result: one curve per member, the family LTspice and
//! QSPICE draw. This module reads the members off the deck without solving
//! anything, so every route that lowers such a deck — the application's
//! manual-deck run and the corpus runner's headless cases — lowers it to the
//! same members:
//!
//! - a trial is one index of the card's own numbering, from its first trial,
//!   varied as the engine settles for the whole study (the spreads the deck
//!   writes, and the card's own over the parameters it names);
//! - a point is one coordinate of the deck plan, in the plan's order (the
//!   first `.STEP` card varies fastest), with the value each axis takes there.
//!   Nested `.STEP` cards, `.STEP TEMP` among them, are the cross product of
//!   their points.
//!
//! [`member_parameters`] then reads what each member's circuit resolves its
//! top-level `.param` values to — the draw a trial makes, the coordinate a
//! point takes — through the engine's own sampler and sweep materializer.

use std::collections::BTreeMap;
use std::sync::Mutex;

use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::{MonteCarloStudyConfig, SettledSpreads};
use rspice_core::netlist::{AnalysisCommand, MonteCarloCommand};
use rspice_core::{Engine, Netlist, NoAbort, ResourceLimits};

use crate::error::SimulationError;
use crate::execution_options::FamilyMember;

/// The seed a `.MC` card that states none runs with on the prepared route,
/// the configured Monte Carlo study's own default.
pub(crate) const DEFAULT_MONTE_CARLO_SEED: u64 = 0x5EED_5EED;

/// Why a deck's transient study has nothing to vary.
const NOTHING_TO_VARY: &str = "the .mc card has nothing to vary. Name parameters after PARAMS on \
     it, or write a spread in the circuit: gauss(0.05) in a value, or DEV=5% in a .model.";

/// One member of a deck's Monte Carlo study or `.STEP` sweep.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckFamilyMember {
    /// The member a transient task names.
    pub member: FamilyMember,
    /// For a `.STEP` point, the value each swept axis takes there and the
    /// unit it is measured in where the swept thing names one, in axis
    /// order: `("r", 2000.0, "")` for `.STEP PARAM r LIST 1k 2k`,
    /// `("R1", 2000.0, "Ω")` for `.STEP R1 LIST 1k 2k`, every column of the
    /// row for a `.STEP DATA` table. Empty for a Monte Carlo trial.
    pub coordinate: Vec<(String, f64, &'static str)>,
    /// For a `.STEP` point whose only swept axis is the temperature, the
    /// temperature it solves at. Such a point is a PVT point: the run's own
    /// models and supply at one temperature, which a specification can be
    /// scoped to. `None` for a point that also varies anything else, whose
    /// condition no PVT point can name, and for a Monte Carlo trial.
    pub pvt_temperature_celsius: Option<f64>,
}

/// The deck's one `.MC` card.
fn monte_carlo_card(netlist: &Netlist) -> Result<&MonteCarloCommand, String> {
    netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::MonteCarlo(card) => Some(card),
            _ => None,
        })
        .ok_or_else(|| "the deck has no .MC card".to_owned())
}

/// The study that draws `runs` trials of `card` from `first_trial` on: trial
/// `k` of a study of one starting at `k` draws what trial `k` of the whole
/// study draws. `settled` is what the study they belong to varies, where that
/// is known.
pub(crate) fn monte_carlo_study(
    card: &MonteCarloCommand,
    settled: Option<SettledSpreads>,
    first_trial: usize,
    runs: usize,
) -> MonteCarloStudyConfig {
    let seed = card.seed.unwrap_or(DEFAULT_MONTE_CARLO_SEED);
    let whole = MonteCarloStudyConfig::from_card(card, seed, vec!["trial".to_owned()]);
    MonteCarloStudyConfig {
        first_trial,
        num_runs: runs,
        settled,
        // The trials are read one by one, so nothing is said of their mean.
        confidence_pct: 95.0,
        confidence_method: rspice_core::analysis::monte_carlo::MeanConfidenceMethod::StudentT,
        ..whole
    }
}

/// The trials of the deck's `.MC` study, in the card's own numbering.
///
/// The engine settles once, for all of them, what they vary: the spreads the
/// deck writes and its devices use, and the card's own over the parameters it
/// names. A deck that writes none and whose card names no parameter would
/// have every `.param` perturbed by the card's spread, a supply included; that
/// is refused, never run as if it were the design's variation.
pub fn monte_carlo_members(netlist: &Netlist) -> Result<Vec<DeckFamilyMember>, String> {
    let card = monte_carlo_card(netlist)?;
    if card.runs == 0 {
        return Err("the .mc card asks for no trials".to_owned());
    }
    let end = card
        .first_trial
        .checked_add(card.runs)
        .ok_or_else(|| "the .mc card's trial numbers overflow".to_owned())?;
    // The run holds the deck to its own limits; a design it takes is not
    // refused here.
    let nominal = ResourceLimits::default();
    let configuration = rspice_core::SimulationConfig {
        resource_limits: ResourceLimits::unlimited().with(|limits| {
            limits.max_hierarchy_depth = nominal.max_hierarchy_depth;
            limits.max_include_depth = nominal.max_include_depth;
        }),
        ..Default::default()
    };
    let (spreads, writes_its_own) = Engine::new(configuration)
        .resolved_for_netlist(netlist)
        .settle_monte_carlo_spreads(
            netlist,
            &monte_carlo_study(card, None, card.first_trial, card.runs),
            &NoAbort,
        )
        .map_err(|error| error.to_string())?;
    if !writes_its_own && card.params.is_empty() {
        return Err(NOTHING_TO_VARY.to_owned());
    }
    Ok((card.first_trial..end)
        .map(|index| DeckFamilyMember {
            member: FamilyMember::MonteCarloTrial {
                index,
                redraws_functions: spreads.functions,
                varies_parameters: spreads.parameters,
            },
            coordinate: Vec::new(),
            pvt_temperature_celsius: None,
        })
        .collect())
}

/// The points of the deck's `.STEP` sweep, in the deck plan's order, each
/// with the value every swept axis takes there.
///
/// A `.TEMP` card is an axis of the plan too. Listing several temperatures
/// it sweeps them, and its value names each point as `temp`, the way a
/// `.STEP TEMP` names it; one temperature sweeps nothing, so it names none.
pub fn step_members(
    netlist: &Netlist,
    limits: &ResourceLimits,
) -> Result<Vec<DeckFamilyMember>, String> {
    use rspice_core::execution::{AxisKind, DeckPlan, RunAxisValue};
    let plan = DeckPlan::from_netlist(netlist, limits)
        .map_err(|error| format!("the .step plan: {error}"))?;
    if !plan.axes().iter().any(|axis| match axis.kind() {
        AxisKind::Data => true,
        AxisKind::Temperature => axis.step_target().is_some() || axis.values().len() > 1,
        _ => axis.step_target().is_some(),
    }) {
        return Err("the deck has no .STEP card and no .TEMP card of several values".to_owned());
    }
    let coordinates = plan
        .coordinates_with_abort(limits, &NoAbort)
        .map_err(|error| format!("the .step plan: {error}"))?;
    coordinates
        .iter()
        .enumerate()
        .map(|(index, coordinate)| {
            if coordinate.assignments().len() != plan.axes().len() {
                return Err(format!(
                    "point {index} assigns {} axes of the plan's {}",
                    coordinate.assignments().len(),
                    plan.axes().len()
                ));
            }
            let mut values = Vec::new();
            let mut temperature = None;
            let mut varies_more_than_temperature = false;
            for (assignment, axis) in coordinate.assignments().iter().zip(plan.axes()) {
                let swept = axis.step_target().is_some() || axis.values().len() > 1;
                match assignment.value() {
                    RunAxisValue::Numeric(value) if swept => {
                        if axis.kind() == AxisKind::Temperature {
                            temperature = Some(*value);
                        } else {
                            varies_more_than_temperature = true;
                        }
                        values.push((axis_label(assignment), *value, axis_unit(assignment)));
                    }
                    RunAxisValue::Numeric(_) => {}
                    RunAxisValue::DataRow(bindings) => {
                        varies_more_than_temperature = true;
                        values.extend(
                            bindings
                                .iter()
                                .map(|binding| (binding.name().to_owned(), binding.value(), "")),
                        );
                    }
                    RunAxisValue::AlterVariant { label, .. } => {
                        return Err(format!(
                            "point {index} is the .ALTER variant {label}, which a family member cannot solve"
                        ));
                    }
                }
            }
            Ok(DeckFamilyMember {
                member: FamilyMember::StepPoint { index },
                coordinate: values,
                pvt_temperature_celsius: temperature.filter(|_| !varies_more_than_temperature),
            })
        })
        .collect()
}

/// The circuit of point `index` of the sweep `netlist` states, as the
/// engine's own sweep materializes it: the deck's analyses on the values the
/// point's coordinate takes, its temperature among its own options.
///
/// `engine` is resolved for `netlist`. An engine that solves the point is
/// resolved for the point instead, whose temperature may be another.
pub(crate) fn step_point(
    engine: &Engine,
    netlist: &Netlist,
    index: usize,
    abort: &dyn AbortSignal,
) -> Result<Netlist, SimulationError> {
    let refused = |stage: &str, error: &dyn std::fmt::Display| {
        if abort.is_aborted() {
            SimulationError::Aborted
        } else {
            SimulationError::InvalidConfig(format!("point {index}: {stage}: {error}"))
        }
    };
    let plan = rspice_core::execution::DeckPlan::from_netlist_with_abort(
        netlist,
        &engine.config().resource_limits,
        abort,
    )
    .map_err(|error| refused("the sweep's plan", &error))?;
    if plan.axes().is_empty() {
        return Err(SimulationError::InvalidConfig(format!(
            "point {index} names the deck's sweep, and the deck sweeps nothing"
        )));
    }
    let materializer = engine
        .prepare_deck_plan_materializer_with_abort(netlist, &plan, abort)
        .map_err(|error| refused("the sweep's plan", &error))?;
    if index >= materializer.len() {
        return Err(SimulationError::InvalidConfig(format!(
            "point {index} is outside the deck's sweep of {} points",
            materializer.len()
        )));
    }
    let run = materializer
        .materialize_run_with_abort(index, abort)
        .map_err(|error| refused("materializing the point", &error))?;
    let (_, point, _, _) = run.into_parts();
    Ok(point)
}

/// A swept axis named the way the deck names what it sweeps: `r` for
/// `.STEP PARAM r`, `v1` for a source, `2n2222(bf)` for a model parameter.
fn axis_label(assignment: &rspice_core::execution::AxisAssignment) -> String {
    use rspice_core::execution::StepAxisTarget;
    match assignment.step_target() {
        Some(StepAxisTarget::Parameter { name })
        | Some(StepAxisTarget::Device {
            name,
            parameter: None,
        }) => name.clone(),
        Some(StepAxisTarget::Device {
            name,
            parameter: Some(parameter),
        })
        | Some(StepAxisTarget::Model { name, parameter }) => format!("{name}({parameter})"),
        Some(StepAxisTarget::Temperature) => "temp".to_owned(),
        None if assignment.kind() == rspice_core::execution::AxisKind::Temperature => {
            "temp".to_owned()
        }
        None => assignment.name().to_owned(),
    }
}

/// The unit a swept axis is measured in where the swept thing names one: a
/// device's own value by its letter (`R1` in ohms, `V1` in volts) and the
/// temperature in degrees Celsius. A parameter, a model parameter or a
/// device's named parameter states none.
fn axis_unit(assignment: &rspice_core::execution::AxisAssignment) -> &'static str {
    use rspice_core::execution::{AxisKind, StepAxisTarget};
    match assignment.step_target() {
        Some(StepAxisTarget::Device {
            name,
            parameter: None,
        }) => rspice_results::number_format::swept_device_unit(name),
        Some(StepAxisTarget::Temperature) => "°C",
        None if assignment.kind() == AxisKind::Temperature => "°C",
        _ => "",
    }
}

/// Every finite top-level `.param` value each member's circuit resolves,
/// by lowercase name, in member order: the values a trial draws or a point
/// takes, materialized by the engine's own sampler and sweep materializer
/// without solving.
pub fn member_parameters(
    engine: &Engine,
    netlist: &Netlist,
    members: &[DeckFamilyMember],
) -> Result<Vec<BTreeMap<String, f64>>, String> {
    let resolved = |circuit: &Netlist| {
        circuit
            .params
            .all_params()
            .into_iter()
            .filter(|(_, value)| value.is_finite())
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect::<BTreeMap<_, _>>()
    };
    let trials = members
        .iter()
        .filter_map(|member| match member.member {
            FamilyMember::MonteCarloTrial {
                index,
                redraws_functions: functions,
                varies_parameters: parameters,
            } => Some((
                index,
                SettledSpreads {
                    functions,
                    parameters,
                },
            )),
            FamilyMember::StepPoint { .. } => None,
        })
        .collect::<Vec<_>>();
    let mut drawn = BTreeMap::new();
    if let (Some(&(first, spreads)), Some(&(last, _))) = (trials.first(), trials.last()) {
        let card = monte_carlo_card(netlist)?;
        let study = monte_carlo_study(card, Some(spreads), first, last + 1 - first);
        let draws: Mutex<BTreeMap<usize, BTreeMap<String, f64>>> = Mutex::new(BTreeMap::new());
        engine
            .run_monte_carlo_measurements_with_abort(
                netlist,
                &study,
                &NoAbort,
                |_, trial, index, _| {
                    draws
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(index, resolved(trial));
                    Ok(vec![0.0])
                },
            )
            .map_err(|error| format!("the .mc study's draws: {error}"))?;
        drawn = draws
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    let materializer = if members
        .iter()
        .any(|member| matches!(member.member, FamilyMember::StepPoint { .. }))
    {
        let limits = engine.config().resource_limits;
        let plan = rspice_core::execution::DeckPlan::from_netlist(netlist, &limits)
            .map_err(|error| format!("the .step plan: {error}"))?;
        Some(
            engine
                .prepare_deck_plan_materializer_with_abort(netlist, &plan, &NoAbort)
                .map_err(|error| format!("the .step plan: {error}"))?,
        )
    } else {
        None
    };
    members
        .iter()
        .map(|member| match member.member {
            FamilyMember::MonteCarloTrial { index, .. } => drawn.remove(&index).ok_or_else(|| {
                let number = rspice_results::family_measurements::trial_number(index);
                format!("trial {number} drew no parameters")
            }),
            FamilyMember::StepPoint { index } => {
                let Some(materializer) = materializer.as_ref() else {
                    return Err(format!("point {index} has no .STEP plan"));
                };
                let run = materializer
                    .materialize_run_with_abort(index, &NoAbort)
                    .map_err(|error| format!("materialize point {index}: {error}"))?;
                let (_, point, _, _) = run.into_parts();
                Ok(resolved(&point))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
