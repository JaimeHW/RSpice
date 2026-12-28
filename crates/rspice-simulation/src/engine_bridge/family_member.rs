//! One member of the deck's `.MC` study or `.STEP` sweep, solved as an
//! ordinary analysis.
//!
//! The member is materialized by the engine entries its whole family runs
//! through: a Monte Carlo trial by the engine's trial sampler at the trial's
//! own index (a population of one starting there, which draws what that index
//! draws in the whole population), and a point of a `.STEP` or `.TEMP` sweep
//! by the deck plan's materializer at the point's coordinate
//! ([`crate::deck_family::step_point`]). The materialized circuit then runs
//! the task's analysis through the same dispatch every analysis takes, so the
//! member keeps its waveforms, events, `.MEAS` results, assertions and finish
//! exactly as a plain analysis of that circuit would: a transient its
//! waveforms, a `.DC` its whole sweep, an `.AC` or `.NOISE` its whole
//! frequency response.

use rspice_results::family_measurements::trial_number;
use std::path::Path;
use std::sync::Mutex;

use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::SettledSpreads;
use rspice_core::netlist::AnalysisCommand;
use rspice_simulation_contract::config::AnalysisConfig;

use super::{EngineBridge, SimulationInput, ensure_not_aborted};
use crate::error::SimulationError;
use crate::execution_options::FamilyMember;
use crate::results::SimulationResult;

impl EngineBridge {
    /// Solve `member` of the deck's own study or sweep with `config`: a
    /// transient for a trial, and any analysis for a point.
    pub(crate) fn run_family_member(
        &self,
        config: &AnalysisConfig,
        netlist_str: &str,
        source_path: Option<&Path>,
        environment: Option<crate::runner::AnalysisExecutionEnvironment>,
        member: FamilyMember,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        let netlist = self.materialize_input(
            &SimulationInput {
                config,
                netlist_str,
                source_path,
                supply_corner: None,
                environment,
            },
            abort,
        )?;
        match member {
            FamilyMember::MonteCarloTrial {
                index,
                redraws_functions: functions,
                varies_parameters: parameters,
            } => {
                let spreads = SettledSpreads {
                    functions,
                    parameters,
                };
                self.run_monte_carlo_trial(config, &netlist, index, spreads, abort)
            }
            FamilyMember::StepPoint { index } => {
                let (bridge, point) = self.at_step_point(&netlist, index, abort)?;
                bridge.dispatch_analysis(config, &point, abort)
            }
        }
    }

    /// The circuit of point `index` of the sweep `netlist` states, and this
    /// bridge resolved for it. A temperature point states its temperature in
    /// its own options, so an engine resolved for the deck would solve every
    /// point at the deck's.
    pub(super) fn at_step_point(
        &self,
        netlist: &rspice_core::Netlist,
        index: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(EngineBridge, rspice_core::Netlist), SimulationError> {
        let engine = self.engine.resolved_for_netlist(netlist);
        let point = crate::deck_family::step_point(&engine, netlist, index, abort)?;
        let bridge = EngineBridge {
            engine: self.engine.resolved_for_netlist(&point),
            measurement_references: self.measurement_references.clone(),
            soa_checks: self.soa_checks.clone(),
            compression: self.compression,
            member: index as u64,
        };
        Ok((bridge, point))
    }

    fn run_monte_carlo_trial(
        &self,
        config: &AnalysisConfig,
        netlist: &rspice_core::Netlist,
        index: usize,
        spreads: SettledSpreads,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        let number = trial_number(index);
        let card = netlist
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                AnalysisCommand::MonteCarlo(card) => Some(card),
                _ => None,
            })
            .ok_or_else(|| {
                SimulationError::InvalidConfig(format!(
                    "trial {number} names the deck's .MC study, and the deck has no .MC card"
                ))
            })?;
        let first = card.first_trial;
        let end = first.saturating_add(card.runs);
        if !(first..end).contains(&index) {
            return Err(SimulationError::InvalidConfig(format!(
                "trial {number} is outside the deck's .MC study, whose trials are {} to {end}",
                trial_number(first)
            )));
        }
        // The study's first trial settles for itself what they all vary, and
        // its log says it.
        let settled = (index != first).then_some(spreads);
        let study = crate::deck_family::monte_carlo_study(card, settled, index, 1);
        let solved: Mutex<Option<Result<SimulationResult, SimulationError>>> = Mutex::new(None);
        let engine = self.engine.resolved_for_netlist(netlist);
        let outcome = engine.run_monte_carlo_measurements_with_abort(
            netlist,
            &study,
            abort,
            |engine, trial, _, abort| {
                let bridge = EngineBridge {
                    engine: engine.resolved_for_netlist(trial),
                    measurement_references: self.measurement_references.clone(),
                    soa_checks: self.soa_checks.clone(),
                    compression: self.compression,
                    member: index as u64,
                };
                let result = bridge.dispatch_analysis(config, trial, abort);
                let failed = result.is_err();
                *solved
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                if failed {
                    Err(rspice_core::SimulationError::Circuit(format!(
                        "Monte Carlo trial {number} failed"
                    )))
                } else {
                    Ok(vec![0.0])
                }
            },
        );
        ensure_not_aborted(abort)?;
        let solved = solved
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match (solved, outcome) {
            // The trial's own result or its own failure, whatever the study
            // around it made of that.
            (Some(result), _) => result,
            (None, Err(error)) => Err(self.translate_error(error)),
            (None, Ok(_)) => Err(SimulationError::InvalidConfig(format!(
                "Monte Carlo trial {number} was never solved"
            ))),
        }
    }
}
