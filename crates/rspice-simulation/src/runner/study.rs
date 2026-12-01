//! The deck's own Monte Carlo study, run trial by trial on its varied circuits.

pub(crate) mod monte_carlo;

use super::AnalysisExecutionEnvironment;
use crate::engine_bridge::EngineBridge;
use crate::engine_services as services;
use crate::error::SimulationError;
use rspice_core::abort_signal::{AbortReason, AbortSignal, ModelRunControl};
use rspice_simulation_contract::analysis_spec::McVariationSource;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

struct StudyAbort<'a> {
    parent: &'a dyn AbortSignal,
    failed: AtomicBool,
}
impl AbortSignal for StudyAbort<'_> {
    fn is_aborted(&self) -> bool {
        self.failed.load(Ordering::Acquire) || self.parent.is_aborted()
    }
    fn abort_reason(&self) -> AbortReason {
        self.parent.abort_reason()
    }
    fn model_control(&self) -> Option<&ModelRunControl> {
        self.parent.model_control()
    }
    fn observe_progress(&self, fraction: f64) {
        self.parent.observe_progress(fraction);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::results::SimulationResult;
    use crate::runner::worker_contract::WorkerSpecExecutionOptions;
    use rspice_core::abort_signal::NoAbort;
    use rspice_simulation_contract::analysis_spec::AnalysisSpec;

    fn spec(source: McVariationSource) -> AnalysisSpec {
        AnalysisSpec::MonteCarlo {
            variation_source: source,
            params: vec![],
        }
    }

    #[test]
    fn monte_carlo_trial_ranges_replay_each_sampler_through_studio_dispatch() {
        for source in 0..2 {
            let expression = if source == 1 {
                "{agauss(1, 0.1, 1)}"
            } else {
                "1"
            };
            let run = |first, count| {
                let wire = WorkerSpecExecutionOptions::default();
                let wire: WorkerSpecExecutionOptions =
                    serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
                let deck = format!(
                    "ranges\n.param X={expression}\nV1 out 0 {{X}}\nR1 out 0 1k\n.mc {count} START {first} SEED 18446744073709551615 DIST GAUSS SPREAD 0.1\n.end\n"
                );
                super::super::spec::run_spec_request(
                    &EngineBridge::new(),
                    spec(if source == 0 {
                        McVariationSource::ParameterTolerance
                    } else {
                        McVariationSource::DeckStatistics
                    }),
                    wire.into(),
                    &deck,
                    None,
                    &crate::execution_artifact::ResolvedExecutionDependencies::default(),
                    &NoAbort,
                )
                .unwrap()
            };
            let full = run(0, 8);
            let batch = run(3, 3);
            let (
                SimulationResult::MonteCarlo {
                    variables: full,
                    member_measurements: full_members,
                    ..
                },
                SimulationResult::MonteCarlo {
                    variables: batch,
                    member_measurements: members,
                    runs_requested,
                    runs_completed,
                    ..
                },
            ) = (full, batch)
            else {
                panic!("MC");
            };
            assert_eq!((runs_requested, runs_completed), (3, 3));
            assert_eq!(
                members
                    .iter()
                    .map(|member| member.member.index())
                    .collect::<Vec<_>>(),
                [3, 4, 5]
            );
            for (index, member) in members.iter().enumerate() {
                assert_eq!(member, &full_members[index + 3]);
            }
            for variable in &batch {
                let reference = full
                    .iter()
                    .find(|candidate| candidate.name == variable.name)
                    .unwrap();
                assert_eq!(
                    variable.samples.as_slice(),
                    &reference.samples[3..6],
                    "source={source}"
                );
            }
        }
    }
}
