//! BJT transient charge linearization and private Gummel-Poon state solves.

use super::*;
use crate::device::BjtType;
use rspice_veriloga_runtime::transport_delay::DelayAcceptanceError;

pub(super) fn phase_acceptance_error(
    instance: &str,
    error: DelayAcceptanceError,
) -> SimulationError {
    match error {
        DelayAcceptanceError::Validation(detail) => {
            SimulationError::Circuit(format!("BJT '{instance}' phase history: {detail}"))
        }
        DelayAcceptanceError::RecordLimit { requested, limit } => {
            SimulationError::DeviceResourceLimit {
                instance: instance.into(),
                source: crate::ResourceLimitError {
                    resource: crate::ResourceKind::TransportHistoryRecords,
                    requested,
                    limit,
                },
            }
        }
        DelayAcceptanceError::Allocation { bytes, source } => SimulationError::Allocation {
            object: "BJT phase-history growth",
            bytes,
            source,
        },
    }
}

impl Engine {
    #[cfg(test)]
    pub(in crate::engine) fn initialize_bjt_phase_history(
        circuit: &crate::circuit::CircuitData,
        history: &mut BjtTransientHistory,
    ) -> Result<(), SimulationError> {
        Self::initialize_bjt_phase_history_for_model(
            circuit,
            history,
            crate::config::GpTransientPhaseModel::ExactDelay,
            &crate::ResourceLimits::unlimited(),
        )
    }

    pub(in crate::engine::transient) fn initialize_bjt_phase_history_for_model(
        circuit: &crate::circuit::CircuitData,
        history: &mut BjtTransientHistory,
        model: crate::config::GpTransientPhaseModel,
        limits: &crate::ResourceLimits,
    ) -> Result<(), SimulationError> {
        if model == crate::config::GpTransientPhaseModel::ExactDelay {
            let active = circuit
                .bjts
                .devices
                .iter()
                .filter(|bjt| bjt.legacy_excess_phase_delay() != 0.0)
                .count();
            let initial_bytes = rspice_veriloga_runtime::transport_delay::DelayBuffer::new(0)
                .allocation_after_sample(None);
            crate::resource::ResourceLimitError::ensure(
                crate::ResourceKind::TransportHistoryBytes,
                active
                    .saturating_mul(initial_bytes)
                    .saturating_add(history.transport_allocated_bytes()),
                limits.max_transport_history_bytes,
            )?;
        }
        let count = circuit.bjts.devices.len();
        const OBJECT: &str = "BJT phase initialization";
        let mut phase = Vec::new();
        let mut weil_phase = Vec::new();
        let mut outgoing_slopes = Vec::new();
        phase
            .try_reserve_exact(count)
            .map_err(|source| SimulationError::reserve_failed(&phase, count, OBJECT, source))?;
        weil_phase.try_reserve_exact(count).map_err(|source| {
            SimulationError::reserve_failed(&weil_phase, count, OBJECT, source)
        })?;
        outgoing_slopes.try_reserve_exact(count).map_err(|source| {
            SimulationError::reserve_failed(&outgoing_slopes, count, OBJECT, source)
        })?;
        outgoing_slopes.resize(count, None);
        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            let delay = bjt.legacy_excess_phase_delay();
            if delay == 0.0 {
                phase.push(None);
                weil_phase.push(None);
                continue;
            }
            let forward = bjt
                .legacy_forward_transport_branch(&history.dynamic_internal_prev[index])
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "BJT '{}' has no GP forward transport",
                        bjt.name
                    ))
                })?;
            if model == crate::config::GpTransientPhaseModel::NgspiceWeil {
                weil_phase.push(Some(
                    weil::WeilHistory::new(delay, forward.current).map_err(|error| {
                        SimulationError::Circuit(format!(
                            "BJT '{}' phase initialization: {error}",
                            bjt.name
                        ))
                    })?,
                ));
                phase.push(None);
                continue;
            }
            weil_phase.push(None);
            let mut buffer = rspice_veriloga_runtime::transport_delay::DelayBuffer::try_new(4)
                .map_err(|source| SimulationError::Allocation {
                    object: OBJECT,
                    bytes: rspice_veriloga_runtime::transport_delay::DelayBuffer::new(0)
                        .allocation_after_sample(None),
                    source,
                })?;
            buffer
                .accept_sample(0.0, forward.current, delay, None)
                .map_err(|error| phase_acceptance_error(&bjt.name, error))?;
            phase.push(Some(buffer));
        }
        history.phase_outgoing_slopes = outgoing_slopes;
        history.phase = phase;
        history.weil_phase = weil_phase;
        Ok(())
    }

    /// Validate causality before startup effects or checkpoint publication.
    /// Exact transport and the ngspice Weil operator both require a finite,
    /// nonnegative nominal delay. Zero retains the ordinary GP equations.
    /// HB and QPSS, which delay transport exactly, refuse the same decks.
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

    pub(in crate::engine::transient) fn phase_trial(
        &self,
        index: usize,
        time: Value,
    ) -> Option<BjtPhaseTrial<'_>> {
        let history = self.phase[index]
            .as_ref()
            .map(BjtPhaseHistoryRef::Delay)
            .or_else(|| {
                self.weil_phase[index]
                    .as_ref()
                    .map(BjtPhaseHistoryRef::Weil)
            });
        history.map(|history| BjtPhaseTrial {
            history,
            time,
            left_limit: None,
            incoming_from: None,
        })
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

/// Accepted transport memory read by one speculative electrical timepoint.
/// The nonlinear solve cannot append, replace, or prune that memory.
#[derive(Clone, Copy)]
pub(in crate::engine::transient) struct BjtPhaseTrial<'a> {
    pub history: BjtPhaseHistoryRef<'a>,
    pub time: Value,
    /// Forward transport from a separately solved incoming electrical state.
    /// Right-side Newton probes hold this value fixed through every private
    /// solve, reduction and promoted stamp. It is never a mutable history or
    /// a value inferred from the current right-side iterate.
    pub left_limit: Option<Value>,
    /// Select the incoming side of delayed events during the left equation
    /// solve: the first physical clock the solve's landing serves
    /// (`arrival::incoming_clocks`). An incoming solve has no held outgoing
    /// input endpoint.
    pub incoming_from: Option<Value>,
}

#[derive(Clone, Copy)]
pub(in crate::engine::transient) enum BjtPhaseHistoryRef<'a> {
    Delay(&'a rspice_veriloga_runtime::transport_delay::DelayBuffer),
    Weil(&'a weil::WeilHistory),
}

impl<'a> From<&'a rspice_veriloga_runtime::transport_delay::DelayBuffer>
    for BjtPhaseHistoryRef<'a>
{
    fn from(history: &'a rspice_veriloga_runtime::transport_delay::DelayBuffer) -> Self {
        Self::Delay(history)
    }
}

impl BjtPhaseTrial<'_> {
    /// The previous accepted phase current is a physical static DAE term.
    /// OneStep's half-current history must include it even though the generic
    /// static device sampler has no access to the engine's transport memory.
    fn accepted_correction_current(self, bjt: &crate::device::Bjt) -> Result<Value, String> {
        let history = match self.history {
            BjtPhaseHistoryRef::Delay(history) => history,
            BjtPhaseHistoryRef::Weil(history) => {
                return Ok(history
                    .evaluate(history.time, history.input, bjt.legacy_excess_phase_delay())?
                    .correction);
            }
        };
        let (time, forward) = history
            .accepted_samples()
            .next_back()
            .ok_or("GP phase has no accepted forward-current sample")?;
        Ok(history
            .difference_with_coefficients(time, forward, bjt.legacy_excess_phase_delay(), None)?
            .output)
    }

    /// Stamp the phase companion into each of `targets` from one evaluation
    /// of the transport history.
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
            correction.current =
                0.5 * correction.current + 0.5 * self.accepted_correction_current(bjt)?;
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
        if self.incoming_from.is_some() && self.left_limit.is_some() {
            return Err("incoming GP phase trial cannot hold an outgoing input endpoint".into());
        }
        let mut branch = bjt
            .legacy_forward_transport_branch(internal)
            .ok_or_else(|| {
                "GP transport history was attached to a different BJT model".to_owned()
            })?;
        let delay = bjt.legacy_excess_phase_delay();
        if !delay.is_finite() || delay <= 0.0 {
            return Err("GP transport requires a finite positive nominal phase delay".into());
        }
        let history = match self.history {
            BjtPhaseHistoryRef::Delay(history) => history,
            BjtPhaseHistoryRef::Weil(history) => {
                if self.incoming_from.is_some() || self.left_limit.is_some() {
                    return Err("Weil filter cannot use an exact-delay event context".into());
                }
                let evaluation = history.evaluate(self.time, branch.current, delay)?;
                branch.current = evaluation.correction;
                for derivative in branch.d_internal.iter_mut().chain(&mut branch.d_external) {
                    *derivative = evaluation.apply_correction_derivative(*derivative)?;
                }
                return Ok(branch);
            }
        };
        let retained_delay = history.small_signal_delay(self.time, branch.current, delay, None)?;
        if retained_delay.to_bits() != delay.to_bits() {
            return Err("GP transport history belongs to a different nominal phase delay".into());
        }
        let evaluation = if let Some(from) = self.incoming_from {
            let clock = arrival::incoming_clocks(history, from, self.time)?.value;
            history.difference_before_arrival(clock, branch.current, delay, None)?
        } else if let Some(left) = self.left_limit {
            history.difference_at_discontinuity(self.time, left, branch.current, delay, None)?
        } else {
            history.difference_with_coefficients(self.time, branch.current, delay, None)?
        };
        branch.current = evaluation.output;
        for derivative in branch.d_internal.iter_mut().chain(&mut branch.d_external) {
            *derivative = evaluation.apply_input_derivative(*derivative)?;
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

pub(in crate::engine::transient) mod arrival;
mod event_context;
pub(in crate::engine::transient) mod interpolation;
pub(in crate::engine) use event_context::BjtPhaseContext;
mod linearization;
mod snapshot;
pub(in crate::engine::transient) mod weil;

#[cfg(test)]
mod phase_tests;
