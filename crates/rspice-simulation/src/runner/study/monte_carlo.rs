//! A Monte Carlo study's trials, solved on the circuits its sampler varies.

use super::*;
use crate::runner::spec;
use rspice_core::engine::MonteCarloStudyConfig;

pub(crate) mod voltages;

fn run_prepared<F>(
    circuit: rspice_core::Netlist,
    study: MonteCarloStudyConfig,
    engine: rspice_core::Engine,
    abort: &dyn AbortSignal,
    evaluate_trial: F,
) -> Result<services::MonteCarloData, SimulationError>
where
    F: Fn(
            &rspice_core::Engine,
            &rspice_core::Netlist,
            &dyn AbortSignal,
        ) -> Result<
            Vec<rspice_results::family_measurements::FamilyMeasurementEvidence>,
            SimulationError,
        > + Sync,
{
    let bridge = EngineBridge::new();
    let signal = StudyAbort {
        parent: abort,
        failed: AtomicBool::new(false),
    };
    let fatal = Mutex::new(None);
    let first_trial_failure = Mutex::new(None);
    let measurement_verdicts = Mutex::new(std::collections::BTreeMap::new());
    let evaluate = |engine: &rspice_core::Engine,
                    trial: &rspice_core::Netlist,
                    trial_index: usize,
                    abort: &dyn AbortSignal| {
        let observations = evaluate_trial(engine, trial, abort).map_err(|error| match error {
            SimulationError::SolverError(_)
            | SimulationError::ConvergenceFailed { .. }
            | SimulationError::Attributed { .. }
            | SimulationError::CircuitError(_) => {
                let message = error.to_string();
                first_trial_failure
                    .lock()
                    .unwrap()
                    .get_or_insert_with(|| message.clone());
                rspice_core::SimulationError::Circuit(message)
            }
            other => {
                let mut failure = fatal.lock().unwrap();
                if failure.is_none() {
                    *failure = Some(other);
                }
                signal.failed.store(true, Ordering::Release);
                rspice_core::SimulationError::Aborted
            }
        })?;
        let mut values = Vec::with_capacity(study.measurements.len());
        let mut verdicts = Vec::new();
        for observation in observations {
            values.push(observation.value.expect("observed study value"));
            // The numerical summary cannot reconstruct physical units, so a
            // typed observation is kept with the trial, as is a failed one.
            if !observation.passed || observation.unit.is_some() {
                verdicts.push(observation);
            }
        }
        if !verdicts.is_empty() {
            measurement_verdicts
                .lock()
                .unwrap()
                .insert(trial_index, verdicts);
        }
        Ok(values)
    };
    let result =
        engine.run_monte_carlo_measurements_with_abort(&circuit, &study, &signal, evaluate);
    if let Some(error) = fatal.into_inner().unwrap() {
        return Err(error);
    }
    spec::ensure_not_aborted(abort)?;
    let result = result.map_err(|error| bridge.translate_error(error))?;
    if result.num_failures == result.num_runs {
        return Err(SimulationError::CircuitError(format!(
            "All {} Monte Carlo trials failed: {}",
            result.num_runs,
            first_trial_failure
                .into_inner()
                .unwrap()
                .unwrap_or_else(|| "no valid measurements".into())
        )));
    }
    let mut data = spec::run_abort_aware_service(abort, || {
        services::finish_monte_carlo_result(
            result,
            engine.config().resource_limits.max_result_values,
            abort,
        )
    })?;
    let mut verdicts = measurement_verdicts.into_inner().unwrap();
    for member in &mut data.trial_measurements {
        spec::ensure_not_aborted(abort)?;
        if let Some(observations) = verdicts.remove(&member.member.index()) {
            for observation in observations {
                if let Some(retained) = member
                    .measurements
                    .iter_mut()
                    .find(|value| value.name == observation.name)
                {
                    *retained = observation;
                }
            }
        }
    }
    Ok(data)
}
