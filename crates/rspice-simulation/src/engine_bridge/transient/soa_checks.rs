//! The plan's SOA limits, judged on the solve of the transient that carries
//! them, so the transient solves once for its waveforms and its check.

use rspice_core::abort_signal::AbortSignal;
use rspice_results::soa_evidence::SoaEvaluationEvidence;

use crate::engine_services::{SoaRunConfig, SoaSaves, SoaWatch};
use crate::error::SimulationError;
use crate::results::SimulationResult;

/// One transient's SOA check: resolved against its deck before the solve,
/// judged over its accepted samples after.
pub(super) struct SoaCheck<'a> {
    config: &'a SoaRunConfig,
    watch: SoaWatch,
}

impl<'a> SoaCheck<'a> {
    /// Resolve `config` against `netlist` and add to it what the check reads.
    /// `None` when no device of the deck has a rule that applies: the
    /// transient then has nothing to check.
    pub(super) fn observe(
        config: &'a SoaRunConfig,
        netlist: &mut rspice_core::Netlist,
        engine: &rspice_core::Engine,
        limits: rspice_core::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, SimulationError> {
        config.validate().map_err(SimulationError::InvalidConfig)?;
        let Some(mut watch) = SoaWatch::resolve(netlist, config, limits, engine, abort)? else {
            return Ok(None);
        };
        watch.observe(netlist, config, SoaSaves::Alongside, abort)?;
        Ok(Some(Self { config, watch }))
    }

    /// Judge the limits over `result`, the transient's accepted samples.
    pub(super) fn judge(
        self,
        result: &rspice_core::engine::TransientResult,
        netlist: &rspice_core::Netlist,
        limits: rspice_core::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<SoaVerdicts, SimulationError> {
        let probes = self.watch.probe_signals().to_vec();
        let judged = self.watch.evaluate(
            result,
            self.config,
            netlist.ground_policy(),
            &netlist.options,
            limits,
            abort,
        )?;
        Ok(SoaVerdicts {
            evaluations: crate::result_conversion::soa_evaluation_evidence(judged.evaluations),
            probes,
        })
    }
}

/// The verdicts of one transient's SOA check.
pub(super) struct SoaVerdicts {
    evaluations: Vec<SoaEvaluationEvidence>,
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
        }
    }
}
