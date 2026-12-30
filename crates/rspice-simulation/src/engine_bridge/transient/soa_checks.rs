//! The plan's SOA limits, judged on the solve of the transient that carries
//! them, so the transient solves once for its waveforms and its check.

use rspice_core::abort_signal::AbortSignal;
use rspice_results::soa_evidence::{SoaEvaluationEvidence, SoaUnchecked};

use crate::engine_services::{SoaRunConfig, SoaWatch};
use crate::error::SimulationError;
use crate::results::SimulationResult;

/// One transient's SOA check: resolved against its deck before the solve,
/// judged over its accepted samples after.
pub(super) struct SoaCheck<'a> {
    config: &'a SoaRunConfig,
    watch: SoaWatch,
}

impl<'a> SoaCheck<'a> {
    /// Resolve `config` against `netlist` and add to it what the check reads:
    /// nothing, when no device of the deck has a rule that applies.
    pub(super) fn observe(
        config: &'a SoaRunConfig,
        netlist: &mut rspice_core::Netlist,
        engine: &rspice_core::Engine,
        limits: rspice_core::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        config.validate().map_err(SimulationError::InvalidConfig)?;
        let mut watch = SoaWatch::resolve(netlist, config, limits, engine, abort)?;
        if !watch.checks_nothing() {
            watch.observe(netlist, config, abort)?;
        }
        Ok(Self { config, watch })
    }

    /// Whether the check reads the transient's samples: not where no limit
    /// applies to a device of the deck.
    pub(super) fn reads_samples(&self) -> bool {
        !self.watch.checks_nothing()
    }

    /// Judge the limits over `result`, the transient's accepted samples, and
    /// name the devices they leave out.
    pub(super) fn judge(
        self,
        result: &rspice_core::engine::TransientResult,
        netlist: &rspice_core::Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<SoaVerdicts, SimulationError> {
        let probes = self.watch.probe_signals().to_vec();
        let ground = netlist.ground_policy();
        let judged = if self.reads_samples() {
            self.watch.evaluate(result, self.config, ground, abort)?
        } else {
            Vec::new()
        };
        Ok(SoaVerdicts {
            evaluations: crate::result_conversion::soa_evaluation_evidence(judged),
            unchecked: self.watch.unchecked(result, self.config, ground),
            probes,
        })
    }
}

/// The verdicts of one transient's SOA check.
pub(super) struct SoaVerdicts {
    evaluations: Vec<SoaEvaluationEvidence>,
    /// The devices no limit applies to.
    unchecked: Vec<SoaUnchecked>,
    /// The signals the check's probes added, which are no signal of the deck.
    probes: Vec<String>,
}

impl SoaVerdicts {
    /// Keep the verdicts with the transient's checks, and drop the probes'
    /// signals from its waveforms.
    pub(super) fn record(self, converted: &mut SimulationResult) {
        if let SimulationResult::Transient {
            waveforms, checks, ..
        } = converted
        {
            waveforms.retain(|name, _| {
                !self
                    .probes
                    .iter()
                    .any(|probe| probe.eq_ignore_ascii_case(name))
            });
            checks.soa = self.evaluations;
            checks.soa_unchecked = Some(self.unchecked);
        }
    }
}
