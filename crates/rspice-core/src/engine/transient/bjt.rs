//! BJT transient charge linearization and private Gummel-Poon state solves.

use super::*;
use crate::device::BjtType;

pub(in crate::engine::transient) fn excess_phase_error(
    bjt: &crate::device::Bjt,
    error: &str,
) -> SimulationError {
    SimulationError::Circuit(format!("The excess phase of BJT '{}': {error}", bjt.name))
}

impl Engine {
    /// Give each transistor with excess phase its network, at rest with the
    /// forward current of the state the transient starts from.
    pub(in crate::engine) fn initialize_bjt_excess_phase(
        circuit: &crate::circuit::CircuitData,
        history: &mut BjtTransientHistory,
    ) -> Result<(), SimulationError> {
        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            let delay = bjt.legacy_excess_phase_delay();
            history.excess_phase[index] = if delay == 0.0 {
                None
            } else {
                let internal = &history.dynamic_internal_prev[index];
                let state = bjt
                    .legacy_forward_transport_branch(internal)
                    .ok_or_else(|| "it has no forward transport current".to_owned())
                    .and_then(|forward| {
                        excess_phase::ExcessPhaseState::at_rest(0.0, delay, forward.current)
                    })
                    .map_err(|error| excess_phase_error(bjt, &error))?;
                Some(state)
            };
        }
        Ok(())
    }

    /// Validate causality before startup effects or checkpoint publication.
    /// The excess-phase network needs a finite, nonnegative nominal delay.
    /// Zero retains the ordinary GP equations. HB and QPSS, which delay
    /// transport exactly, refuse the same decks.
    pub(in crate::engine) fn ensure_bjt_phase_causality(
        circuit: &crate::circuit::CircuitData,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            bjt.validate_legacy_excess_phase()
                .map_err(SimulationError::Circuit)?;
            let delay = bjt.legacy_excess_phase_delay();
            if delay < 0.0 {
                return Err(SimulationError::ParameterDomain(format!(
                    "BJT '{}': GP PTF and nominal TF must define a finite, nonnegative causal delay; found {delay:.17e} s",
                    bjt.name
                )));
            }
        }
        Ok(())
    }
}

impl BjtTransientHistory {
    /// Move the clock past an accepted step of `dt`.
    pub(in crate::engine::transient) fn pass_step(&mut self, dt: Value) {
        self.accepted_dt_prev_prev = std::mem::replace(&mut self.accepted_dt_prev, dt);
    }

    /// The excess phase of one transistor in a step that ends at `time`.
    pub(in crate::engine::transient) fn trial(
        &self,
        index: usize,
        time: Value,
    ) -> Option<BjtPhaseTrial<'_>> {
        self.excess_phase[index]
            .as_ref()
            .map(|network| BjtPhaseTrial { network, time })
    }
}

/// The integration state a BJT charge solve steps from: the companion
/// coefficients and the step they were derived for, plus the two accepted
/// charge samples and the companion current that the integrator differences
/// against. A solve that had four of these and not the fifth would be
/// integrating against a step it was not built for, so they travel together.
#[derive(Clone, Copy)]
pub(in crate::engine::transient) struct BjtChargeStep<'a> {
    pub coeff: &'a CompanionCoefficients,
    pub dt: Value,
    pub q_prev: &'a [Value; BJT_DYNAMIC_CHARGE_COUNT],
    pub q_prev_prev: &'a [Value; BJT_DYNAMIC_CHARGE_COUNT],
    pub cq_prev: &'a [Value; BJT_DYNAMIC_CHARGE_COUNT],
    pub phase: Option<BjtPhaseTrial<'a>>,
}

/// The accepted excess-phase network one trial step to `time` starts from.
/// The nonlinear solve cannot change it.
#[derive(Clone, Copy)]
pub(in crate::engine::transient) struct BjtPhaseTrial<'a> {
    pub network: &'a excess_phase::ExcessPhaseState,
    pub time: Value,
}

impl BjtPhaseTrial<'_> {
    /// Stamp the phase companion into each of `targets` from one step of the
    /// network.
    pub(in crate::engine::transient) fn stamp_promoted<
        N: crate::device::MatrixStamper,
        C: crate::device::MatrixStamper,
    >(
        self,
        bjt: &crate::device::Bjt,
        targets: &mut super::charge_stamper::BjtLoadTargets<'_, N, C>,
        xyce_one_step_order2: bool,
    ) -> Result<(), String> {
        let internal = bjt.mna_internal_state();
        let mut correction = self.correction(bjt, &internal)?;
        let weight = if xyce_one_step_order2 {
            // OneStep's static term is half at each end of the step, and the
            // generic static sampler does not know the accepted network.
            let accepted = self.network.states[1] - self.network.input;
            correction.current = 0.5 * correction.current + 0.5 * accepted;
            for derivative in correction
                .d_internal
                .iter_mut()
                .chain(&mut correction.d_external)
            {
                *derivative *= 0.5;
            }
            0.5
        } else {
            1.0
        };
        bjt.stamp_legacy_mna_phase_correction(
            &mut *targets.newton,
            &correction,
            weight,
            targets.anchor,
        )?;
        if let Some((stamper, anchor)) = targets.correction.as_mut() {
            bjt.stamp_legacy_mna_phase_correction(
                &mut super::charge_stamper::RhsOnly(&mut **stamper),
                &correction,
                weight,
                Some(anchor),
            )?;
        }
        Ok(())
    }

    pub(in crate::engine::transient) fn correction(
        self,
        bjt: &crate::device::Bjt,
        internal: &[Value; BJT_INTERNAL_STATE_DIM],
    ) -> Result<crate::device::semiconductor::BjtCurrentBranch, String> {
        let mut branch = bjt
            .legacy_forward_transport_branch(internal)
            .ok_or("an excess-phase network belongs to another BJT model")?;
        let step = self.network.step(self.time, branch.current)?;
        branch.current = step.correction;
        for derivative in branch.d_internal.iter_mut().chain(&mut branch.d_external) {
            *derivative *= step.correction_slope;
        }
        Ok(branch)
    }
}

/// Accepted state for the private BJT predictor: the latest internal nodes,
/// the previous two linear branch states, and the step size separating them.
#[derive(Clone, Copy)]
pub(in crate::engine::transient) struct BjtPredictorHistory<'a> {
    pub internal_prev: Option<&'a [Value; BJT_INTERNAL_STATE_DIM]>,
    pub linear_prev: Option<&'a BjtPredictorLinearBranchState>,
    pub linear_prev_prev: Option<&'a BjtPredictorLinearBranchState>,
    pub previous_dt: Value,
}

/// The partitioned companion system a legacy BJT branch stamps into: the four
/// conductance blocks of the internal/external split and the two equivalent
/// current vectors that go with them. A branch always writes the block its
/// terminals fall in and the vector on that side, so the six are one
/// destination, not six.
pub(in crate::engine::transient) struct BjtCompanionSystem<'a> {
    pub g_ii: &'a mut [[Value; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub g_ie: &'a mut [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub g_ei: &'a mut [[Value; BJT_INTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    pub g_ee: &'a mut [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    pub z_i: &'a mut [Value; BJT_INTERNAL_STATE_DIM],
    pub z_e: &'a mut [Value; BJT_EXTERNAL_STATE_DIM],
}

pub(in crate::engine::transient) mod excess_phase;

mod linearization;
mod snapshot;

#[cfg(test)]
mod phase_tests;
