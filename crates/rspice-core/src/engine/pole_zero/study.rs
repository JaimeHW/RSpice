//! Optional sampled and approximate studies share port resolution, bias,
//! matrix admission and numerical extraction with exact pole-zero analysis.

use super::*;
use crate::analysis::pole_zero::{PzMethod, PzOperator, PzSite, PzStudyResult};

impl StudyContext {
    pub(super) fn record(
        &mut self,
        instance: &str,
        operators: Vec<PzOperator>,
    ) -> Result<(), SimulationError> {
        for operator in operators {
            if let PzOperator::Sampled {
                period_s,
                first_sample_s,
                ..
            } = operator
                && let Some(first) = self.sites.first()
                && let PzOperator::Sampled {
                    period_s: period,
                    first_sample_s: start,
                    ..
                } = first.operator
                && (period != period_s || first_sample_s != start)
            {
                return Err(SimulationError::Circuit(format!(
                    "sampled pole-zero study needs a common period and phase; {instance} ({period_s} s, start {first_sample_s} s) differs from {} ({period} s, start {start} s). Multirate clocks require a lifted realization",
                    first.instance,
                )));
            }
            self.sites.push(PzSite {
                instance: instance.to_owned(),
                operator,
            });
        }
        Ok(())
    }

    pub(super) fn check_clock_domain(
        &self,
        circuit: &CircuitData,
        c: &crate::solver::ComplexMatrix,
    ) -> Result<(), SimulationError> {
        if self.method.is_some() && self.sites.is_empty() {
            return Err(SimulationError::Circuit(
                "no participating Verilog-A operators for the requested pole-zero method".into(),
            ));
        }
        if !matches!(self.method, Some(PzMethod::Sampled { .. })) {
            return Ok(());
        }
        let mut dynamic = false;
        c.for_each_stored(|_, _, value| dynamic |= value.im != 0.0);
        if dynamic
            || Engine::pz_ac_nqs_state_count(circuit) != 0
            || circuit
                .bjts
                .devices
                .iter()
                .any(|bjt| bjt.uses_vbic_dynamic_charges())
        {
            return Err(SimulationError::Circuit(
                "sampled pole-zero study requires algebraic surrounding circuitry; continuous states need a lifted realization".into()
            ));
        }
        Ok(())
    }
}

impl Engine {
    /// Run the authored `.pz` card as a single-rate sampled system or as
    /// a bounded approximation to each Verilog-A transport delay.
    ///
    /// A fresh operating point is prepared for each call. No transient
    /// checkpoint, stored exact pole-zero result or accepted history is reused.
    pub fn run_pz_study_with_abort(
        &self,
        netlist: &Netlist,
        card: &crate::netlist::AnalysisCommand,
        method: PzMethod,
        abort: &dyn AbortSignal,
    ) -> Result<PzStudyResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        if self.small_signal_state.is_some()
            || netlist.analyses.iter().enumerate().any(|(index, command)| {
                matches!(command, crate::netlist::AnalysisCommand::PoleZero { .. })
                    && netlist.small_signal_state(index).is_some()
            })
        {
            return Err(SimulationError::Netlist(
                "sampled and Padé pole-zero studies require a fresh operating point. ACTIMES and CHECKPOINT are unsupported".into()
            ));
        }
        method
            .validate()
            .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        let mut study = StudyContext {
            method: Some(method),
            ..Default::default()
        };
        let engine = self.resolved_for_netlist(netlist);
        let ports = PzPorts::resolve(&engine, netlist, card, abort)?;
        let mut result = engine.extract_pz_ports(netlist, ports, &mut study, abort)?;
        engine.ensure_result_values(
            result
                .retained_value_count()
                .saturating_add(study.sites.len().saturating_mul(3))
                .saturating_add(if study.reference.is_some() { 3 } else { 0 }),
        )?;
        if matches!(method, PzMethod::Sampled { .. }) {
            // The pencil variable u=z−1 places sampled DC at u=0.
            for root in result.poles.iter_mut().chain(&mut result.zeros) {
                root.re += 1.0;
            }
        }
        Ok(PzStudyResult {
            method,
            sites: study.sites,
            input: result.input,
            output: result.output,
            poles: result.poles,
            zeros: result.zeros,
            dc_gain: result.dc_gain,
            leading_gain: result.hf_gain,
            reference: study.reference,
            gain_unit: result.gain_unit,
        })
    }

    /// Non-cancellable version of [`Self::run_pz_study_with_abort`].
    pub fn run_pz_study(
        &self,
        netlist: &Netlist,
        card: &crate::netlist::AnalysisCommand,
        method: PzMethod,
    ) -> Result<PzStudyResult, SimulationError> {
        self.run_pz_study_with_abort(netlist, card, method, &NoAbort)
    }
}
