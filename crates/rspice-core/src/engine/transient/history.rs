//! Transient solver limits and per-device accepted-state history.

use super::*;
use crate::device::semiconductor::AcceptedBjtChargeSnapshotCheckpoint;
mod memory;
mod storage;
pub(super) use storage::reserve_values;

/// Maximum allowed per-iteration node update during Newton damping.
///
/// This bound controls nonlinear solve trust-region size.
pub(super) const MAX_NEWTON_ITER_DELTA_V: Value = 1e-2;
/// Initial global trust-region limit for the ngspice legacy-BJT backend.
///
/// Legacy BJTs use ngspice-style local pnjlim limiting internally; this wider
/// nodal leash lets sharp switching steps converge without removing the global
/// guardrail completely.
pub(super) const LEGACY_NGSPICE_BJT_NEWTON_ITER_DELTA_V: Value = 1.5e-2;
/// Largest node trust-region used after repeated finite Newton corrections.
///
/// Device-local junction limiting still governs semiconductor branch voltages;
/// this cap only prevents the global MNA node update limiter from turning a
/// valid large-signal transition into hundreds of identical 10 mV iterations.
pub(super) const MAX_ADAPTIVE_NEWTON_ITER_DELTA_V: Value = STARTUP_RECOVERY_DELTA_V;
/// Number of failed Newton retries at a timepoint before the global node
/// trust region is re-engaged as a rescue.
///
/// ngspice never clamps node updates globally during transient stepping, so
/// the first attempts at each timepoint run pure Newton (with device-level
/// junction limiting) to preserve ngspice waveform and timestep parity. Only
/// when a point has already failed repeatedly does the conservative damping
/// return as a robustness fallback.
pub(super) const CONSERVATIVE_LIMITING_RETRY_THRESHOLD: usize = 2;
/// Maximum allowed node update when committing force-accepted steps.
///
/// This remains tight to avoid committing nonphysical jumps into reactive history.
pub(super) const MAX_FORCE_ACCEPT_DELTA_V: Value = 5e-2;
/// Relaxed trust-region limit used only during early startup when DC OP failed and
/// transient had to begin from a linearized seed.
pub(super) const STARTUP_RECOVERY_DELTA_V: Value = 2e-1;
/// Minimum failed retries required at the effective minimum timestep before a
/// timepoint may be force-accepted.
pub(super) const MIN_RETRIES_AT_MINIMUM_TIMESTEP: usize = 1;
/// Recovery events a force-accepted timepoint keeps the conservative
/// step-recovery caps armed for.
///
/// One rule governs the whole budget: a force-accept arms it to this value,
/// and every *recovery event* after that point spends exactly one unit — a
/// Newton retry the cooldown holds the step width steady for, and every
/// ordinarily accepted point. A force-accepted point re-arms the budget
/// instead of spending it, so a burst of them keeps the caps armed for the
/// burst and the two accepted points that follow it. Counting Newton retries
/// alone left the budget armed to
/// `tstop` whenever the force-accept came from LTE exhaustion in a run that
/// never failed Newton again, and the caps it gates
/// (`Engine::should_apply_active_source_recovery_cap`: the
/// `preferred_min_dt / 8` proposal cap over a moving source and the 1.5x
/// instead of 2x accepted-step growth limit) then held the whole tail of the
/// run to recovery-sized steps. The checkpointed field carries whatever budget
/// is left at the accepted boundary, which `MAX_FORCE_ACCEPT_COOLDOWN` in
/// `transient/checkpoint.rs` clamps a restored value to.
pub(super) const FORCE_ACCEPT_COOLDOWN_RETRIES: usize = 2;
/// Failed Newton retries at a timepoint before the gmin-continuation rescue
/// is attempted (see `transient/rescue.rs`). The first retries stay on the
/// plain dt-cut path so ordinary stiffness keeps ngspice-parity stepping;
/// a knife edge that survives two cuts is dt-independent and goes to
/// continuation before the cut cascade can poison the charge history.
pub(super) const TRANSIENT_GMIN_RESCUE_MIN_RETRIES: usize = 2;
/// Source edge magnitude that triggers transient source-step capping.
pub(super) const SOURCE_ACTIVE_DELTA: Value = 1e-2;
/// Maximum source movement per proactive ramp step for HFET charge models.
pub(super) const HFET_SOURCE_RAMP_TRACKING_DELTA: Value = 5e-2;
/// Local ngspice `NIiter()` raises any smaller iteration limit to 100.
pub(super) const NGSPICE_NIITER_MIN_ITERATIONS: usize = 100;
pub(super) const BJT_VBIC_TRUNCATION_BRANCH_COUNT: usize = BJT_DYNAMIC_CHARGE_COUNT - 3;
pub(super) const BJT_VCX_STATE_INDEX: usize = 0;
pub(super) const BJT_VCI_STATE_INDEX: usize = 1;
pub(super) const BJT_VBX_STATE_INDEX: usize = 2;
pub(super) const BJT_VBI_STATE_INDEX: usize = 3;
pub(super) const BJT_VEI_STATE_INDEX: usize = 4;
pub(super) const BJT_VBP_STATE_INDEX: usize = 5;
pub(super) const BJT_VSI_STATE_INDEX: usize = 6;
pub(super) const BJT_THERMAL_STATE_INDEX: usize = BJT_INTERNAL_STATE_DIM - 3;
pub(super) const BJT_QBE_BRANCH_INDEX: usize = 0;
pub(super) const BJT_QBC_BRANCH_INDEX: usize = 2;
pub(super) const BJT_QBCX_BRANCH_INDEX: usize = 3;
pub(super) const BJT_QBCP_BRANCH_INDEX: usize = 7;
pub(super) const BJT_STATIC_CORE_STATE_DIM: usize = BJT_INTERNAL_STATE_DIM - 2;
pub(super) const BJT_EXT_C_INDEX: usize = 0;
pub(super) const BJT_EXT_B_INDEX: usize = 1;
pub(super) const BJT_EXT_E_INDEX: usize = 2;
pub(super) const BJT_EXT_S_INDEX: usize = 3;

#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::engine) struct JfetTransientHistory {
    pub(super) vgs_prev: Vec<Value>,
    pub(super) vgs_prev_prev: Vec<Value>,
    pub(super) qgs_prev: Vec<Value>,
    pub(super) qgs_prev_prev: Vec<Value>,
    pub(super) qgs_prev_prev_prev: Vec<Value>,
    pub(super) cqgs_prev: Vec<Value>,
    pub(super) vgd_prev: Vec<Value>,
    pub(super) vgd_prev_prev: Vec<Value>,
    pub(super) qgd_prev: Vec<Value>,
    pub(super) qgd_prev_prev: Vec<Value>,
    pub(super) qgd_prev_prev_prev: Vec<Value>,
    pub(super) cqgd_prev: Vec<Value>,
    pub(super) vds_prev: Vec<Value>,
    pub(super) vds_prev_prev: Vec<Value>,
    pub(super) qds_prev: Vec<Value>,
    pub(super) qds_prev_prev: Vec<Value>,
    pub(super) qds_prev_prev_prev: Vec<Value>,
    pub(super) cqds_prev: Vec<Value>,
    pub(super) jfet2_vgstrap_prev: Vec<Value>,
    pub(super) jfet2_vgdtrap_prev: Vec<Value>,
    pub(super) jfet2_power_prev: Vec<Value>,
    // Accepted output currents outlive an order-one restart's numerical
    // derivative reset. They do not participate in the integration formula.
    pub(super) accepted_cqgs: Vec<Value>,
    pub(super) accepted_cqgd: Vec<Value>,
    pub(super) accepted_cqds: Vec<Value>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
}

pub(super) use crate::numerics::integration::TwoTerminalChargeHistory as DiodeTransientHistory;
impl JfetTransientHistory {
    /// Move the clock past an accepted step of `dt`.
    pub(super) fn pass_step(&mut self, dt: Value) {
        self.accepted_dt_prev_prev = std::mem::replace(&mut self.accepted_dt_prev, dt);
    }

    /// Canonical wire order, shared by shape validation, parsing and writing.
    pub(super) fn columns(&self) -> [(&'static str, &[Value]); 24] {
        [
            ("vgs_prev", self.vgs_prev.as_slice()),
            ("vgs_prev_prev", self.vgs_prev_prev.as_slice()),
            ("qgs_prev", self.qgs_prev.as_slice()),
            ("qgs_prev_prev", self.qgs_prev_prev.as_slice()),
            ("qgs_prev_prev_prev", self.qgs_prev_prev_prev.as_slice()),
            ("cqgs_prev", self.cqgs_prev.as_slice()),
            ("vgd_prev", self.vgd_prev.as_slice()),
            ("vgd_prev_prev", self.vgd_prev_prev.as_slice()),
            ("qgd_prev", self.qgd_prev.as_slice()),
            ("qgd_prev_prev", self.qgd_prev_prev.as_slice()),
            ("qgd_prev_prev_prev", self.qgd_prev_prev_prev.as_slice()),
            ("cqgd_prev", self.cqgd_prev.as_slice()),
            ("vds_prev", self.vds_prev.as_slice()),
            ("vds_prev_prev", self.vds_prev_prev.as_slice()),
            ("qds_prev", self.qds_prev.as_slice()),
            ("qds_prev_prev", self.qds_prev_prev.as_slice()),
            ("qds_prev_prev_prev", self.qds_prev_prev_prev.as_slice()),
            ("cqds_prev", self.cqds_prev.as_slice()),
            ("jfet2_vgstrap_prev", self.jfet2_vgstrap_prev.as_slice()),
            ("jfet2_vgdtrap_prev", self.jfet2_vgdtrap_prev.as_slice()),
            ("jfet2_power_prev", self.jfet2_power_prev.as_slice()),
            ("accepted_cqgs", self.accepted_cqgs.as_slice()),
            ("accepted_cqgd", self.accepted_cqgd.as_slice()),
            ("accepted_cqds", self.accepted_cqds.as_slice()),
        ]
    }

    pub(super) fn columns_mut(&mut self) -> [(&'static str, &mut Vec<Value>); 24] {
        [
            ("vgs_prev", &mut self.vgs_prev),
            ("vgs_prev_prev", &mut self.vgs_prev_prev),
            ("qgs_prev", &mut self.qgs_prev),
            ("qgs_prev_prev", &mut self.qgs_prev_prev),
            ("qgs_prev_prev_prev", &mut self.qgs_prev_prev_prev),
            ("cqgs_prev", &mut self.cqgs_prev),
            ("vgd_prev", &mut self.vgd_prev),
            ("vgd_prev_prev", &mut self.vgd_prev_prev),
            ("qgd_prev", &mut self.qgd_prev),
            ("qgd_prev_prev", &mut self.qgd_prev_prev),
            ("qgd_prev_prev_prev", &mut self.qgd_prev_prev_prev),
            ("cqgd_prev", &mut self.cqgd_prev),
            ("vds_prev", &mut self.vds_prev),
            ("vds_prev_prev", &mut self.vds_prev_prev),
            ("qds_prev", &mut self.qds_prev),
            ("qds_prev_prev", &mut self.qds_prev_prev),
            ("qds_prev_prev_prev", &mut self.qds_prev_prev_prev),
            ("cqds_prev", &mut self.cqds_prev),
            ("jfet2_vgstrap_prev", &mut self.jfet2_vgstrap_prev),
            ("jfet2_vgdtrap_prev", &mut self.jfet2_vgdtrap_prev),
            ("jfet2_power_prev", &mut self.jfet2_power_prev),
            ("accepted_cqgs", &mut self.accepted_cqgs),
            ("accepted_cqgd", &mut self.accepted_cqgd),
            ("accepted_cqds", &mut self.accepted_cqds),
        ]
    }

    pub(super) fn validate(&self, count: usize) -> Result<(), String> {
        for (field, values) in self.columns() {
            if values.len() != count {
                return Err(format!(
                    "JFET transient history field '{field}' has {} values, expected {count}",
                    values.len()
                ));
            }
            validate_history_finite_values(field, values.iter().copied())?;
        }
        validate_history_dt("jfet.accepted_dt_prev", self.accepted_dt_prev)?;
        validate_history_dt("jfet.accepted_dt_prev_prev", self.accepted_dt_prev_prev)
    }

    /// Start an integration epoch without erasing physical trap or charge state.
    pub(super) fn normalize_for_order_one(&mut self, dt: Value) {
        self.vgs_prev_prev.clone_from(&self.vgs_prev);
        self.qgs_prev_prev.clone_from(&self.qgs_prev);
        self.qgs_prev_prev_prev.clone_from(&self.qgs_prev);
        self.cqgs_prev.fill(0.0);
        self.vgd_prev_prev.clone_from(&self.vgd_prev);
        self.qgd_prev_prev.clone_from(&self.qgd_prev);
        self.qgd_prev_prev_prev.clone_from(&self.qgd_prev);
        self.cqgd_prev.fill(0.0);
        self.vds_prev_prev.clone_from(&self.vds_prev);
        self.qds_prev_prev.clone_from(&self.qds_prev);
        self.qds_prev_prev_prev.clone_from(&self.qds_prev);
        self.cqds_prev.fill(0.0);
        self.accepted_dt_prev = dt;
        self.accepted_dt_prev_prev = dt;
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::engine) struct BjtTransientHistory {
    /// Physical transport memory is independent of Q/CQ integration epochs.
    pub(super) phase: Vec<Option<rspice_veriloga_runtime::transport_delay::DelayBuffer>>,
    /// Legacy filter memory is independent of integration-order restarts.
    pub(super) weil_phase: Vec<Option<bjt::weil::WeilHistory>>,
    /// Analytic outgoing input slope at the latest physical event anchor.
    pub(super) phase_outgoing_slopes: Vec<Option<Value>>,
    pub(super) vbe_prev: Vec<Value>,
    pub(super) vbe_prev_prev: Vec<Value>,
    pub(super) ibe_prev: Vec<Value>,
    pub(super) vbc_prev: Vec<Value>,
    pub(super) vbc_prev_prev: Vec<Value>,
    pub(super) ibc_prev: Vec<Value>,
    pub(super) vcs_prev: Vec<Value>,
    pub(super) vcs_prev_prev: Vec<Value>,
    pub(super) ics_prev: Vec<Value>,
    pub(super) charge_q_prev: Vec<[Value; BJT_DYNAMIC_CHARGE_COUNT]>,
    pub(super) charge_q_prev_prev: Vec<[Value; BJT_DYNAMIC_CHARGE_COUNT]>,
    pub(super) charge_q_prev_prev_prev: Vec<[Value; BJT_DYNAMIC_CHARGE_COUNT]>,
    pub(super) charge_cq_prev: Vec<[Value; BJT_DYNAMIC_CHARGE_COUNT]>,
    /// Accepted external BC displacement current survives integration resets.
    pub(super) accepted_external_bc_current: Vec<Value>,
    /// Accepted total terminal currents for native GP and VBIC, in C/B/E/S
    /// order. `None` preserves the static operating-point report before a
    /// transient or periodic initializer has supplied physical lead currents.
    pub(super) accepted_terminal_currents: Vec<Option<[Value; BJT_EXTERNAL_STATE_DIM]>>,
    pub(super) dynamic_internal_prev: Vec<[Value; BJT_INTERNAL_STATE_DIM]>,
    pub(super) dynamic_internal_prev_prev: Vec<[Value; BJT_INTERNAL_STATE_DIM]>,
    pub(super) dynamic_linear_prev: Vec<BjtPredictorLinearBranchState>,
    pub(super) dynamic_linear_prev_prev: Vec<BjtPredictorLinearBranchState>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
}

pub(super) const BJT_TRANSIENT_HISTORY_RUNTIME_TAG: &str =
    "legacy-gummel-poon-transient-history-v2";
pub(super) const GP_MNA_TRANSIENT_HISTORY_RUNTIME_TAG: &str =
    "promoted-gummel-poon-transient-history-v1";
pub(super) const GP_PHASE_TRANSIENT_HISTORY_RUNTIME_TAG: &str =
    "legacy-gummel-poon-exact-phase-history-v1";
pub(super) const GP_MNA_PHASE_TRANSIENT_HISTORY_RUNTIME_TAG: &str =
    "promoted-gummel-poon-exact-phase-history-v1";
pub(super) const GP_WEIL_TRANSIENT_HISTORY_RUNTIME_TAG: &str =
    "legacy-gummel-poon-weil-phase-history-v1";
pub(super) const GP_MNA_WEIL_TRANSIENT_HISTORY_RUNTIME_TAG: &str =
    "promoted-gummel-poon-weil-phase-history-v1";
pub(super) const VBIC_TRANSIENT_HISTORY_RUNTIME_TAG: &str = "promoted-vbic-transient-history-v1";

fn bjt_history_runtime_tag(bjt: &crate::device::Bjt, weil: bool) -> &'static str {
    if bjt.legacy_excess_phase_delay() != 0.0 {
        if weil {
            return if bjt.mna_promoted() {
                GP_MNA_WEIL_TRANSIENT_HISTORY_RUNTIME_TAG
            } else {
                GP_WEIL_TRANSIENT_HISTORY_RUNTIME_TAG
            };
        }
        return if bjt.mna_promoted() {
            GP_MNA_PHASE_TRANSIENT_HISTORY_RUNTIME_TAG
        } else {
            GP_PHASE_TRANSIENT_HISTORY_RUNTIME_TAG
        };
    }
    if bjt.mna_promoted() {
        if bjt.uses_legacy_gummel_poon() {
            GP_MNA_TRANSIENT_HISTORY_RUNTIME_TAG
        } else {
            VBIC_TRANSIENT_HISTORY_RUNTIME_TAG
        }
    } else {
        BJT_TRANSIENT_HISTORY_RUNTIME_TAG
    }
}
// V1 could freeze charge history whenever the local charge slope was zero
// or negative. That lost history cannot be reconstructed from a capture.
pub(super) const DIODE_TRANSIENT_HISTORY_RUNTIME_TAG: &str = "native-diode-transient-history-v2";

/// Versionable image of accepted native junction and BSIM3 integration state.
/// BSIM3's device-owned limiter/evaluation image travels with its charge history
/// so neither half can be restored independently.
///
/// The histories remain in their runtime struct-of-arrays form. Parallel name
/// and runtime-tag vectors bind every ordinal to the exact elaborated device;
/// checkpoint wire code can serialize one row at a time without transposing
/// or duplicating the in-memory payload here.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::engine) struct AcceptedJunctionTransientHistoryCheckpoint {
    pub(super) bsim3_states:
        Vec<crate::device::mosfet::bsim3v3::device::checkpoint::AcceptedBsim3NonlinearCheckpoint>,
    pub(super) bsim3_history: Bsim3TransientHistory,
    pub(super) bsim4_states:
        Vec<crate::device::mosfet::bsim4v8::device::checkpoint::AcceptedBsim4NonlinearCheckpoint>,
    pub(super) bsim4_history: Bsim4TransientHistory,
    pub(super) mosfet_states: Vec<crate::device::mosfet::AcceptedMosfetNonlinearCheckpoint>,
    pub(super) mosfet_history: MosfetTransientHistory,
    pub(super) jfet_names: Vec<String>,
    pub(super) jfet_runtime_tags: Vec<String>,
    pub(super) jfet_history: JfetTransientHistory,
    pub(super) available: bool,
    pub(super) resume_blockers: Vec<String>,
    pub(super) bjt_names: Vec<String>,
    pub(super) bjt_runtime_tags: Vec<String>,
    pub(super) bjt_history: BjtTransientHistory,
    pub(super) diode_names: Vec<String>,
    pub(super) diode_runtime_tags: Vec<String>,
    pub(super) diode_history: DiodeTransientHistory,
    pub(super) vbic_snapshot_cache: Vec<Option<AcceptedBjtChargeSnapshotCheckpoint>>,
}

#[derive(Debug, Default)]
pub(super) struct RestoredJunctionTransientHistories {
    pub(super) bsim3: Bsim3TransientHistory,
    pub(super) bsim4: Bsim4TransientHistory,
    pub(super) mosfet: MosfetTransientHistory,
    pub(super) bjt: BjtTransientHistory,
    pub(super) diode: DiodeTransientHistory,
    pub(super) jfet: JfetTransientHistory,
    pub(super) vbic_snapshot_cache: Vec<Option<BjtChargeSnapshot>>,
}

/// Borrow all accepted device histories at one solver boundary.
pub(in crate::engine) struct AcceptedJunctionHistories<'a> {
    pub bjt_history: &'a BjtTransientHistory,
    pub diode_history: &'a DiodeTransientHistory,
    pub jfet_history: &'a JfetTransientHistory,
    pub vbic_snapshot_cache: &'a [Option<BjtChargeSnapshot>],
    pub bsim3_history: &'a Bsim3TransientHistory,
    pub bsim4_history: &'a Bsim4TransientHistory,
    pub mosfet_history: &'a MosfetTransientHistory,
}

impl AcceptedJunctionTransientHistoryCheckpoint {
    pub(super) fn unavailable(blocker: impl Into<String>) -> Self {
        Self {
            available: false,
            resume_blockers: vec![blocker.into()],
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TrapezoidalOrderTrial {
    pub(super) limit: Value,
    pub(super) promote: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BjtTransientLinearization {
    pub(super) g_ii: [[Value; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub(super) g_ie: [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub(super) g_ei: [[Value; BJT_INTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    pub(super) g_ee: [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    pub(super) z_i: [Value; BJT_INTERNAL_STATE_DIM],
    pub(super) z_e: [Value; BJT_EXTERNAL_STATE_DIM],
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct BjtPredictorLinearBranchState {
    pub(super) vrcx: Value,
    pub(super) vrci: Value,
    pub(super) vrbx: Value,
    pub(super) vrbi: Value,
    pub(super) vre: Value,
    pub(super) vrbp: Value,
    pub(super) vrs: Value,
}

fn validate_history_vector_shapes(
    kind: &str,
    expected: usize,
    fields: &[(&str, usize)],
) -> Result<(), String> {
    for &(field, actual) in fields {
        if actual != expected {
            return Err(format!(
                "{kind} transient history field '{field}' shape mismatch: captured {actual} values, runtime requires {expected}"
            ));
        }
    }
    Ok(())
}

fn validate_history_finite_values(
    field: &str,
    values: impl IntoIterator<Item = Value>,
) -> Result<(), String> {
    for (index, value) in values.into_iter().enumerate() {
        if !value.is_finite() {
            return Err(format!(
                "transient history field '{field}' contains a non-finite value at scalar index {index}"
            ));
        }
    }
    Ok(())
}

fn validate_history_dt(field: &str, value: Value) -> Result<(), String> {
    if !value.is_finite() || value < 0.0 {
        return Err(format!(
            "transient history field '{field}' must be finite and nonnegative, got {value}"
        ));
    }
    Ok(())
}

impl Engine {
    /// Capture the accepted engine-owned junction histories without mutating
    /// either the circuit or the runtime histories. A valid non-breakpoint
    /// capture preserves the optional per-BJT snapshot cache exactly.
    pub(in crate::engine) fn capture_accepted_junction_transient_history_checkpoint(
        circuit: &crate::circuit::CircuitData,
        histories: AcceptedJunctionHistories<'_>,
    ) -> Result<AcceptedJunctionTransientHistoryCheckpoint, SimulationError> {
        let AcceptedJunctionHistories {
            bjt_history,
            diode_history,
            jfet_history,
            vbic_snapshot_cache,
            bsim3_history,
            bsim4_history,
            mosfet_history,
        } = histories;
        let mut resume_blockers = Vec::new();
        let mut encoded_snapshot_cache = Vec::with_capacity(vbic_snapshot_cache.len());
        for (index, snapshot) in vbic_snapshot_cache.iter().enumerate() {
            let encoded = match (circuit.bjts.devices.get(index), snapshot) {
                (_, None) => None,
                (Some(bjt), Some(snapshot)) => {
                    match bjt.encode_accepted_charge_snapshot_checkpoint(snapshot) {
                        Ok(checkpoint) => Some(checkpoint),
                        Err(error) => {
                            resume_blockers.push(error);
                            None
                        }
                    }
                }
                (None, Some(_)) => {
                    resume_blockers.push(format!(
                        "BJT transient snapshot cache contains ordinal {index}, but the circuit has only {} BJT instances",
                        circuit.bjts.devices.len()
                    ));
                    None
                }
            };
            encoded_snapshot_cache.push(encoded);
        }

        let mut checkpoint = AcceptedJunctionTransientHistoryCheckpoint {
            bsim3_states: circuit
                .bsim3v3
                .devices
                .iter()
                .filter_map(|device| match device.accepted_nonlinear_checkpoint() {
                    Ok(state) => Some(state),
                    Err(error) => {
                        resume_blockers.push(error);
                        None
                    }
                })
                .collect(),
            bsim3_history: bsim3_history.clone(),
            bsim4_states: circuit
                .bsim4v8
                .devices
                .iter()
                .filter_map(|device| match device.accepted_nonlinear_checkpoint() {
                    Ok(state) => Some(state),
                    Err(error) => {
                        resume_blockers.push(error);
                        None
                    }
                })
                .collect(),
            bsim4_history: bsim4_history.clone(),
            mosfet_states: circuit
                .mosfets
                .devices
                .iter()
                .filter_map(|device| match device.accepted_nonlinear_checkpoint() {
                    Ok(state) => Some(state),
                    Err(error) => {
                        resume_blockers.push(error);
                        None
                    }
                })
                .collect(),
            mosfet_history: mosfet_history.clone(),
            jfet_names: circuit.jfets.iter().map(|jfet| jfet.name.clone()).collect(),
            jfet_runtime_tags: circuit
                .jfets
                .iter()
                .map(|jfet| jfet.checkpoint_runtime_tag().to_string())
                .collect(),
            jfet_history: jfet_history.clone(),
            available: true,
            resume_blockers,
            bjt_names: circuit
                .bjts
                .devices
                .iter()
                .map(|bjt| bjt.name.clone())
                .collect(),
            bjt_runtime_tags: circuit
                .bjts
                .devices
                .iter()
                .enumerate()
                .map(|(index, bjt)| {
                    bjt_history_runtime_tag(
                        bjt,
                        bjt_history
                            .weil_phase
                            .get(index)
                            .is_some_and(Option::is_some),
                    )
                    .to_string()
                })
                .collect(),
            bjt_history: bjt_history.try_clone()?,
            diode_names: circuit
                .diodes
                .devices
                .iter()
                .map(|diode| diode.name.clone())
                .collect(),
            diode_runtime_tags: vec![
                DIODE_TRANSIENT_HISTORY_RUNTIME_TAG.to_string();
                circuit.diodes.devices.len()
            ],
            diode_history: diode_history.clone(),
            vbic_snapshot_cache: encoded_snapshot_cache,
        };

        if let Err(error) =
            Self::validate_accepted_junction_transient_history_payload(circuit, &checkpoint)
            && !checkpoint
                .resume_blockers
                .iter()
                .any(|blocker| blocker == &error)
        {
            checkpoint.resume_blockers.push(error);
        }
        Ok(checkpoint)
    }

    /// Validate availability, capture blockers, identity, runtime family,
    /// fixed shapes and every numeric lane before any caller replaces live
    /// engine state.
    pub(super) fn validate_accepted_junction_transient_history_checkpoint(
        circuit: &crate::circuit::CircuitData,
        checkpoint: &AcceptedJunctionTransientHistoryCheckpoint,
    ) -> Result<(), String> {
        if !checkpoint.available {
            return Err("accepted junction transient history is unavailable".to_string());
        }
        if !checkpoint.resume_blockers.is_empty() {
            return Err(format!(
                "accepted junction transient history is not resumable: {}",
                checkpoint.resume_blockers.join("; ")
            ));
        }
        Self::validate_accepted_junction_transient_history_payload(circuit, checkpoint)
    }

    fn validate_accepted_junction_transient_history_payload(
        circuit: &crate::circuit::CircuitData,
        checkpoint: &AcceptedJunctionTransientHistoryCheckpoint,
    ) -> Result<(), String> {
        if checkpoint.bsim3_states.len() != circuit.bsim3v3.len() {
            return Err("BSIM3 accepted state count does not match the target circuit".to_string());
        }
        for (device, state) in circuit.bsim3v3.devices.iter().zip(&checkpoint.bsim3_states) {
            device.validate_accepted_nonlinear_checkpoint(state)?;
        }
        checkpoint.bsim3_history.validate(circuit.bsim3v3.len())?;
        if checkpoint.bsim4_states.len() != circuit.bsim4v8.len() {
            return Err("BSIM4 accepted state count does not match the target circuit".to_string());
        }
        for (device, state) in circuit.bsim4v8.devices.iter().zip(&checkpoint.bsim4_states) {
            device.validate_accepted_nonlinear_checkpoint(state)?;
        }
        checkpoint.bsim4_history.validate(circuit.bsim4v8.len())?;
        if checkpoint.mosfet_states.len() != circuit.mosfets.len() {
            return Err(
                "MOSFET accepted state count does not match the target circuit".to_string(),
            );
        }
        for (device, state) in circuit
            .mosfets
            .devices
            .iter()
            .zip(&checkpoint.mosfet_states)
        {
            device.validate_accepted_nonlinear_checkpoint(state)?;
        }
        checkpoint.mosfet_history.validate(
            circuit.mosfets.len(),
            circuit
                .mosfets
                .devices
                .iter()
                .any(|mos| mos.uses_legacy_bsim()),
        )?;
        if checkpoint.jfet_names.len() != circuit.jfets.len()
            || checkpoint.jfet_runtime_tags.len() != circuit.jfets.len()
        {
            return Err("JFET transient history identity shape mismatch".to_string());
        }
        for (index, jfet) in circuit.jfets.iter().enumerate() {
            if checkpoint.jfet_names[index] != jfet.name
                || checkpoint.jfet_runtime_tags[index] != jfet.checkpoint_runtime_tag()
            {
                return Err(format!(
                    "JFET '{}' transient history identity/runtime mismatch at ordinal {index}",
                    jfet.name
                ));
            }
        }
        checkpoint.jfet_history.validate(circuit.jfets.len())?;
        let bjt_count = circuit.bjts.devices.len();
        if checkpoint.bjt_names.len() != bjt_count {
            return Err(format!(
                "BJT transient history identity shape mismatch: captured {} names, runtime requires {bjt_count}",
                checkpoint.bjt_names.len()
            ));
        }
        if checkpoint.bjt_runtime_tags.len() != bjt_count {
            return Err(format!(
                "BJT transient history runtime-tag shape mismatch: captured {} tags, runtime requires {bjt_count}",
                checkpoint.bjt_runtime_tags.len()
            ));
        }
        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            let captured_name = &checkpoint.bjt_names[index];
            if captured_name != &bjt.name {
                return Err(format!(
                    "BJT transient history instance mismatch at ordinal {index}: captured '{captured_name}', circuit has '{}'",
                    bjt.name
                ));
            }
            let captured_tag = &checkpoint.bjt_runtime_tags[index];
            let expected_tag = bjt_history_runtime_tag(
                bjt,
                checkpoint
                    .bjt_history
                    .weil_phase
                    .get(index)
                    .is_some_and(Option::is_some),
            );
            if captured_tag != expected_tag {
                return Err(format!(
                    "BJT '{}' transient history runtime mismatch: captured '{captured_tag}', runtime requires '{expected_tag}'",
                    bjt.name
                ));
            }
            if !(bjt.uses_legacy_gummel_poon()
                || (bjt.uses_vbic_dynamic_charges() && bjt.mna_promoted()))
            {
                return Err(format!(
                    "BJT '{}' transient history is not checkpointable; its runtime requires a legacy Gummel-Poon or promoted VBIC history contract",
                    bjt.name
                ));
            }
        }

        let bjt = &checkpoint.bjt_history;
        validate_history_vector_shapes(
            "BJT",
            bjt_count,
            &[
                ("phase", bjt.phase.len()),
                ("weil_phase", bjt.weil_phase.len()),
                ("phase_outgoing_slopes", bjt.phase_outgoing_slopes.len()),
                ("vbe_prev", bjt.vbe_prev.len()),
                ("vbe_prev_prev", bjt.vbe_prev_prev.len()),
                ("ibe_prev", bjt.ibe_prev.len()),
                ("vbc_prev", bjt.vbc_prev.len()),
                ("vbc_prev_prev", bjt.vbc_prev_prev.len()),
                ("ibc_prev", bjt.ibc_prev.len()),
                ("vcs_prev", bjt.vcs_prev.len()),
                ("vcs_prev_prev", bjt.vcs_prev_prev.len()),
                ("ics_prev", bjt.ics_prev.len()),
                ("charge_q_prev", bjt.charge_q_prev.len()),
                ("charge_q_prev_prev", bjt.charge_q_prev_prev.len()),
                ("charge_q_prev_prev_prev", bjt.charge_q_prev_prev_prev.len()),
                ("charge_cq_prev", bjt.charge_cq_prev.len()),
                (
                    "accepted_external_bc_current",
                    bjt.accepted_external_bc_current.len(),
                ),
                (
                    "accepted_terminal_currents",
                    bjt.accepted_terminal_currents.len(),
                ),
                ("dynamic_internal_prev", bjt.dynamic_internal_prev.len()),
                (
                    "dynamic_internal_prev_prev",
                    bjt.dynamic_internal_prev_prev.len(),
                ),
                ("dynamic_linear_prev", bjt.dynamic_linear_prev.len()),
                (
                    "dynamic_linear_prev_prev",
                    bjt.dynamic_linear_prev_prev.len(),
                ),
            ],
        )?;
        for (index, device) in circuit.bjts.devices.iter().enumerate() {
            let delay = device.legacy_excess_phase_delay();
            if let Some(slope) = bjt.phase_outgoing_slopes[index]
                && (!slope.is_finite() || bjt.phase[index].is_none())
            {
                return Err(format!(
                    "BJT '{}' has an invalid outgoing phase slope",
                    device.name
                ));
            }
            match (&bjt.phase[index], &bjt.weil_phase[index], delay == 0.0) {
                (None, None, true) => {}
                (None, Some(weil), false) => {
                    weil.validate()?;
                    if weil.delay.to_bits() != delay.to_bits() {
                        return Err(format!(
                            "BJT '{}' Weil history has a different nominal delay",
                            device.name
                        ));
                    }
                }
                (Some(phase), None, false) => {
                    phase.validate_checkpoint_ready()?;
                    if !matches!(phase.accepted_configuration(),
                        Some(rspice_veriloga_runtime::transport_delay::DelayConfiguration::Fixed { delay: retained })
                            if retained.to_bits() == delay.to_bits())
                    {
                        return Err(format!(
                            "BJT '{}' phase history has a different nominal delay",
                            device.name
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "BJT '{}' phase history presence does not match its model",
                        device.name
                    ));
                }
            }
        }
        for (field, values) in [
            ("bjt.vbe_prev", bjt.vbe_prev.as_slice()),
            ("bjt.vbe_prev_prev", bjt.vbe_prev_prev.as_slice()),
            ("bjt.ibe_prev", bjt.ibe_prev.as_slice()),
            ("bjt.vbc_prev", bjt.vbc_prev.as_slice()),
            ("bjt.vbc_prev_prev", bjt.vbc_prev_prev.as_slice()),
            ("bjt.ibc_prev", bjt.ibc_prev.as_slice()),
            ("bjt.vcs_prev", bjt.vcs_prev.as_slice()),
            ("bjt.vcs_prev_prev", bjt.vcs_prev_prev.as_slice()),
            ("bjt.ics_prev", bjt.ics_prev.as_slice()),
            (
                "bjt.accepted_external_bc_current",
                bjt.accepted_external_bc_current.as_slice(),
            ),
        ] {
            validate_history_finite_values(field, values.iter().copied())?;
        }
        for (field, values) in [
            ("bjt.charge_q_prev", bjt.charge_q_prev.as_slice()),
            ("bjt.charge_q_prev_prev", bjt.charge_q_prev_prev.as_slice()),
            (
                "bjt.charge_q_prev_prev_prev",
                bjt.charge_q_prev_prev_prev.as_slice(),
            ),
            ("bjt.charge_cq_prev", bjt.charge_cq_prev.as_slice()),
        ] {
            validate_history_finite_values(field, values.iter().flatten().copied())?;
        }
        for (index, currents) in bjt.accepted_terminal_currents.iter().enumerate() {
            if let Some(currents) = currents {
                validate_history_finite_values(
                    &format!("bjt.accepted_terminal_currents[{index}]"),
                    currents.iter().copied(),
                )?;
            }
        }
        for (field, values) in [
            (
                "bjt.dynamic_internal_prev",
                bjt.dynamic_internal_prev.as_slice(),
            ),
            (
                "bjt.dynamic_internal_prev_prev",
                bjt.dynamic_internal_prev_prev.as_slice(),
            ),
        ] {
            validate_history_finite_values(field, values.iter().flatten().copied())?;
        }
        for (field, states) in [
            (
                "bjt.dynamic_linear_prev",
                bjt.dynamic_linear_prev.as_slice(),
            ),
            (
                "bjt.dynamic_linear_prev_prev",
                bjt.dynamic_linear_prev_prev.as_slice(),
            ),
        ] {
            validate_history_finite_values(
                field,
                states.iter().flat_map(|state| {
                    [
                        state.vrcx, state.vrci, state.vrbx, state.vrbi, state.vre, state.vrbp,
                        state.vrs,
                    ]
                }),
            )?;
        }
        validate_history_dt("bjt.accepted_dt_prev", bjt.accepted_dt_prev)?;
        validate_history_dt("bjt.accepted_dt_prev_prev", bjt.accepted_dt_prev_prev)?;

        if checkpoint.vbic_snapshot_cache.len() != bjt_count {
            return Err(format!(
                "BJT transient snapshot-cache shape mismatch: captured {} entries, runtime requires {bjt_count}",
                checkpoint.vbic_snapshot_cache.len()
            ));
        }
        for (index, snapshot) in checkpoint.vbic_snapshot_cache.iter().enumerate() {
            if let Some(snapshot) = snapshot {
                circuit.bjts.devices[index]
                    .validate_accepted_charge_snapshot_checkpoint(snapshot)?;
            }
        }

        let diode_count = circuit.diodes.devices.len();
        if checkpoint.diode_names.len() != diode_count {
            return Err(format!(
                "diode transient history identity shape mismatch: captured {} names, runtime requires {diode_count}",
                checkpoint.diode_names.len()
            ));
        }
        if checkpoint.diode_runtime_tags.len() != diode_count {
            return Err(format!(
                "diode transient history runtime-tag shape mismatch: captured {} tags, runtime requires {diode_count}",
                checkpoint.diode_runtime_tags.len()
            ));
        }
        for (index, diode) in circuit.diodes.devices.iter().enumerate() {
            let captured_name = &checkpoint.diode_names[index];
            if captured_name != &diode.name {
                return Err(format!(
                    "diode transient history instance mismatch at ordinal {index}: captured '{captured_name}', circuit has '{}'",
                    diode.name
                ));
            }
            let captured_tag = &checkpoint.diode_runtime_tags[index];
            if captured_tag != DIODE_TRANSIENT_HISTORY_RUNTIME_TAG {
                return Err(format!(
                    "diode '{}' transient history runtime mismatch: captured '{captured_tag}', runtime requires '{DIODE_TRANSIENT_HISTORY_RUNTIME_TAG}'",
                    diode.name
                ));
            }
        }

        let diode = &checkpoint.diode_history;
        validate_history_vector_shapes(
            "diode",
            diode_count,
            &[
                ("vd_prev", diode.vd_prev.len()),
                ("vd_prev_prev", diode.vd_prev_prev.len()),
                ("qd_prev", diode.qd_prev.len()),
                ("qd_prev_prev", diode.qd_prev_prev.len()),
                ("qd_prev_prev_prev", diode.qd_prev_prev_prev.len()),
                ("cqd_prev", diode.cqd_prev.len()),
            ],
        )?;
        for (field, values) in [
            ("diode.vd_prev", diode.vd_prev.as_slice()),
            ("diode.vd_prev_prev", diode.vd_prev_prev.as_slice()),
            ("diode.qd_prev", diode.qd_prev.as_slice()),
            ("diode.qd_prev_prev", diode.qd_prev_prev.as_slice()),
            (
                "diode.qd_prev_prev_prev",
                diode.qd_prev_prev_prev.as_slice(),
            ),
            ("diode.cqd_prev", diode.cqd_prev.as_slice()),
        ] {
            validate_history_finite_values(field, values.iter().copied())?;
        }
        validate_history_dt("diode.accepted_dt_prev", diode.accepted_dt_prev)?;
        validate_history_dt("diode.accepted_dt_prev_prev", diode.accepted_dt_prev_prev)?;
        Ok(())
    }

    /// Normalize an owned, validated physical-breakpoint image into a new
    /// order-one integration epoch. The authoritative current accepted state
    /// remains exact, including diode lead current; older generations are
    /// flattened, unused derivative lanes are cleared, and the
    /// trial snapshot cache is deliberately invalidated.
    pub(in crate::engine) fn normalize_accepted_junction_transient_history_checkpoint_for_order_one(
        circuit: &crate::circuit::CircuitData,
        mut checkpoint: AcceptedJunctionTransientHistoryCheckpoint,
        accepted_dt_seed: Value,
    ) -> Result<AcceptedJunctionTransientHistoryCheckpoint, String> {
        validate_history_dt("accepted_dt_seed", accepted_dt_seed)?;
        Self::validate_accepted_junction_transient_history_checkpoint(circuit, &checkpoint)?;
        let normalized = &mut checkpoint;
        Self::flatten_bjt_and_diode_histories_for_order_one_restart(
            &mut normalized.bjt_history,
            &mut normalized.diode_history,
            accepted_dt_seed,
        );
        normalized.vbic_snapshot_cache.fill(None);
        normalized
            .bsim3_history
            .normalize_for_order_one(accepted_dt_seed);
        normalized
            .bsim4_history
            .normalize_for_order_one(accepted_dt_seed);
        normalized
            .mosfet_history
            .normalize_for_order_one(accepted_dt_seed);
        normalized
            .jfet_history
            .normalize_for_order_one(accepted_dt_seed);
        Self::validate_accepted_junction_transient_history_checkpoint(circuit, normalized)?;
        Ok(checkpoint)
    }

    /// Validate the complete aggregate, then clone/decode its engine-owned
    /// runtime pieces. No circuit/device state is mutated.
    pub(super) fn restore_accepted_junction_transient_history_checkpoint(
        circuit: &crate::circuit::CircuitData,
        checkpoint: &AcceptedJunctionTransientHistoryCheckpoint,
    ) -> Result<RestoredJunctionTransientHistories, SimulationError> {
        Self::validate_accepted_junction_transient_history_checkpoint(circuit, checkpoint)
            .map_err(SimulationError::Circuit)?;
        let mut snapshot_cache = Vec::with_capacity(checkpoint.vbic_snapshot_cache.len());
        for (index, snapshot) in checkpoint.vbic_snapshot_cache.iter().enumerate() {
            snapshot_cache.push(match snapshot {
                Some(snapshot) => Some(
                    circuit.bjts.devices[index]
                        .decode_accepted_charge_snapshot_checkpoint(snapshot)
                        .map_err(SimulationError::Circuit)?,
                ),
                None => None,
            });
        }
        Ok(RestoredJunctionTransientHistories {
            bsim3: checkpoint.bsim3_history.clone(),
            bsim4: checkpoint.bsim4_history.clone(),
            mosfet: checkpoint.mosfet_history.clone(),
            bjt: checkpoint.bjt_history.try_clone()?,
            diode: checkpoint.diode_history.clone(),
            jfet: checkpoint.jfet_history.clone(),
            vbic_snapshot_cache: snapshot_cache,
        })
    }
}

/// Candidate state already evaluated by the ordinary-capacitor CKTterr walk
/// and eligible for an exact accepted-history handoff.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CapacitorAcceptedState {
    pub(super) voltage: Value,
    pub(super) current: Value,
}

/// Path integrals supplying the two preceding accepted Meyer charge changes.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::engine) struct MosfetPeriodicChargeIncrements {
    /// Integrals of physical G-S/G-D/G-B displacement over [-2dt,-dt].
    pub(in crate::engine) older_to_previous: [Value; 3],
    /// Integrals of physical G-S/G-D/G-B displacement over [-dt,0].
    pub(in crate::engine) previous_to_current: [Value; 3],
}

/// Legacy BSIM stores intrinsic/overlap flows [-Qs, -Qd, -Qb] in the
/// three gate histories; body-junction charge retains its separate histories.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::engine) struct MosfetTransientHistory {
    /// Accepted G-S/G-D/G-B/B-S/B-D companion currents at the solved
    /// voltages, kept separately from integration state reset at breakpoints.
    pub(super) accepted_displacement_currents: Vec<[Value; 5]>,
    pub(super) vgs_prev: Vec<Value>,
    pub(super) vgs_prev_prev: Vec<Value>,
    pub(super) capgs_prev_half: Vec<Value>,
    pub(super) qgs_prev: Vec<Value>,
    pub(super) qgs_prev_prev: Vec<Value>,
    pub(super) qgs_prev_prev_prev: Vec<Value>,
    pub(super) cqgs_prev: Vec<Value>,
    pub(super) vgd_prev: Vec<Value>,
    pub(super) vgd_prev_prev: Vec<Value>,
    pub(super) capgd_prev_half: Vec<Value>,
    pub(super) qgd_prev: Vec<Value>,
    pub(super) qgd_prev_prev: Vec<Value>,
    pub(super) qgd_prev_prev_prev: Vec<Value>,
    pub(super) cqgd_prev: Vec<Value>,
    pub(super) vgb_prev: Vec<Value>,
    pub(super) vgb_prev_prev: Vec<Value>,
    pub(super) capgb_prev_half: Vec<Value>,
    pub(super) qgb_prev: Vec<Value>,
    pub(super) qgb_prev_prev: Vec<Value>,
    pub(super) qgb_prev_prev_prev: Vec<Value>,
    pub(super) cqgb_prev: Vec<Value>,
    pub(super) vbs_j_prev: Vec<Value>,
    pub(super) vbs_j_prev_prev: Vec<Value>,
    pub(super) qbs_prev: Vec<Value>,
    pub(super) qbs_prev_prev: Vec<Value>,
    // Allocated only when a legacy BSIM instance needs total-terminal LTE.
    pub(super) qbs_prev_prev_prev: Vec<Value>,
    pub(super) cqbs_prev: Vec<Value>,
    pub(super) vbd_j_prev: Vec<Value>,
    pub(super) vbd_j_prev_prev: Vec<Value>,
    pub(super) qbd_prev: Vec<Value>,
    pub(super) qbd_prev_prev: Vec<Value>,
    pub(super) qbd_prev_prev_prev: Vec<Value>,
    pub(super) cqbd_prev: Vec<Value>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
}

impl MosfetTransientHistory {
    /// Of each gate branch: its charge at the last three accepted points, its
    /// charge current at the last, and half its Meyer capacitance there.
    pub(super) fn gate_columns(&self) -> [[&[Value]; 5]; 3] {
        [
            [
                &self.qgs_prev,
                &self.qgs_prev_prev,
                &self.qgs_prev_prev_prev,
                &self.cqgs_prev,
                &self.capgs_prev_half,
            ],
            [
                &self.qgd_prev,
                &self.qgd_prev_prev,
                &self.qgd_prev_prev_prev,
                &self.cqgd_prev,
                &self.capgd_prev_half,
            ],
            [
                &self.qgb_prev,
                &self.qgb_prev_prev,
                &self.qgb_prev_prev_prev,
                &self.cqgb_prev,
                &self.capgb_prev_half,
            ],
        ]
    }

    pub(super) fn columns(&self) -> [(&'static str, &Vec<Value>); 33] {
        [
            ("vgs_prev", &self.vgs_prev),
            ("vgs_prev_prev", &self.vgs_prev_prev),
            ("capgs_prev_half", &self.capgs_prev_half),
            ("qgs_prev", &self.qgs_prev),
            ("qgs_prev_prev", &self.qgs_prev_prev),
            ("qgs_prev_prev_prev", &self.qgs_prev_prev_prev),
            ("cqgs_prev", &self.cqgs_prev),
            ("vgd_prev", &self.vgd_prev),
            ("vgd_prev_prev", &self.vgd_prev_prev),
            ("capgd_prev_half", &self.capgd_prev_half),
            ("qgd_prev", &self.qgd_prev),
            ("qgd_prev_prev", &self.qgd_prev_prev),
            ("qgd_prev_prev_prev", &self.qgd_prev_prev_prev),
            ("cqgd_prev", &self.cqgd_prev),
            ("vgb_prev", &self.vgb_prev),
            ("vgb_prev_prev", &self.vgb_prev_prev),
            ("capgb_prev_half", &self.capgb_prev_half),
            ("qgb_prev", &self.qgb_prev),
            ("qgb_prev_prev", &self.qgb_prev_prev),
            ("qgb_prev_prev_prev", &self.qgb_prev_prev_prev),
            ("cqgb_prev", &self.cqgb_prev),
            ("vbs_j_prev", &self.vbs_j_prev),
            ("vbs_j_prev_prev", &self.vbs_j_prev_prev),
            ("qbs_prev", &self.qbs_prev),
            ("qbs_prev_prev", &self.qbs_prev_prev),
            ("qbs_prev_prev_prev", &self.qbs_prev_prev_prev),
            ("cqbs_prev", &self.cqbs_prev),
            ("vbd_j_prev", &self.vbd_j_prev),
            ("vbd_j_prev_prev", &self.vbd_j_prev_prev),
            ("qbd_prev", &self.qbd_prev),
            ("qbd_prev_prev", &self.qbd_prev_prev),
            ("qbd_prev_prev_prev", &self.qbd_prev_prev_prev),
            ("cqbd_prev", &self.cqbd_prev),
        ]
    }
    pub(super) fn columns_mut(&mut self) -> [(&'static str, &mut Vec<Value>); 33] {
        [
            ("vgs_prev", &mut self.vgs_prev),
            ("vgs_prev_prev", &mut self.vgs_prev_prev),
            ("capgs_prev_half", &mut self.capgs_prev_half),
            ("qgs_prev", &mut self.qgs_prev),
            ("qgs_prev_prev", &mut self.qgs_prev_prev),
            ("qgs_prev_prev_prev", &mut self.qgs_prev_prev_prev),
            ("cqgs_prev", &mut self.cqgs_prev),
            ("vgd_prev", &mut self.vgd_prev),
            ("vgd_prev_prev", &mut self.vgd_prev_prev),
            ("capgd_prev_half", &mut self.capgd_prev_half),
            ("qgd_prev", &mut self.qgd_prev),
            ("qgd_prev_prev", &mut self.qgd_prev_prev),
            ("qgd_prev_prev_prev", &mut self.qgd_prev_prev_prev),
            ("cqgd_prev", &mut self.cqgd_prev),
            ("vgb_prev", &mut self.vgb_prev),
            ("vgb_prev_prev", &mut self.vgb_prev_prev),
            ("capgb_prev_half", &mut self.capgb_prev_half),
            ("qgb_prev", &mut self.qgb_prev),
            ("qgb_prev_prev", &mut self.qgb_prev_prev),
            ("qgb_prev_prev_prev", &mut self.qgb_prev_prev_prev),
            ("cqgb_prev", &mut self.cqgb_prev),
            ("vbs_j_prev", &mut self.vbs_j_prev),
            ("vbs_j_prev_prev", &mut self.vbs_j_prev_prev),
            ("qbs_prev", &mut self.qbs_prev),
            ("qbs_prev_prev", &mut self.qbs_prev_prev),
            ("qbs_prev_prev_prev", &mut self.qbs_prev_prev_prev),
            ("cqbs_prev", &mut self.cqbs_prev),
            ("vbd_j_prev", &mut self.vbd_j_prev),
            ("vbd_j_prev_prev", &mut self.vbd_j_prev_prev),
            ("qbd_prev", &mut self.qbd_prev),
            ("qbd_prev_prev", &mut self.qbd_prev_prev),
            ("qbd_prev_prev_prev", &mut self.qbd_prev_prev_prev),
            ("cqbd_prev", &mut self.cqbd_prev),
        ]
    }
    pub(super) fn is_extended_column(name: &str) -> bool {
        matches!(name, "qbs_prev_prev_prev" | "qbd_prev_prev_prev")
    }
    pub(super) fn validate(&self, count: usize, extended: bool) -> Result<(), String> {
        for (name, values) in self.columns() {
            let expected = if !extended && Self::is_extended_column(name) {
                0
            } else {
                count
            };
            validate_history_vector_shapes("MOSFET", expected, &[(name, values.len())])?;
            validate_history_finite_values(name, values.iter().copied())?;
        }
        validate_history_vector_shapes(
            "MOSFET",
            count,
            &[(
                "accepted_displacement_currents",
                self.accepted_displacement_currents.len(),
            )],
        )?;
        validate_history_finite_values(
            "mosfet.accepted_displacement_currents",
            self.accepted_displacement_currents
                .iter()
                .flatten()
                .copied(),
        )?;
        validate_history_dt("mosfet.accepted_dt_prev", self.accepted_dt_prev)?;
        validate_history_dt("mosfet.accepted_dt_prev_prev", self.accepted_dt_prev_prev)
    }
    pub(super) fn normalize_for_order_one(&mut self, dt: Value) {
        self.vgs_prev_prev.clone_from(&self.vgs_prev);
        self.qgs_prev_prev.clone_from(&self.qgs_prev);
        self.qgs_prev_prev_prev.clone_from(&self.qgs_prev);
        self.cqgs_prev.fill(0.0);
        self.vgd_prev_prev.clone_from(&self.vgd_prev);
        self.qgd_prev_prev.clone_from(&self.qgd_prev);
        self.qgd_prev_prev_prev.clone_from(&self.qgd_prev);
        self.cqgd_prev.fill(0.0);
        self.vgb_prev_prev.clone_from(&self.vgb_prev);
        self.qgb_prev_prev.clone_from(&self.qgb_prev);
        self.qgb_prev_prev_prev.clone_from(&self.qgb_prev);
        self.cqgb_prev.fill(0.0);
        self.vbs_j_prev_prev.clone_from(&self.vbs_j_prev);
        self.qbs_prev_prev.clone_from(&self.qbs_prev);
        if !self.qbs_prev_prev_prev.is_empty() {
            self.qbs_prev_prev_prev.clone_from(&self.qbs_prev);
        }
        self.cqbs_prev.fill(0.0);
        self.vbd_j_prev_prev.clone_from(&self.vbd_j_prev);
        self.qbd_prev_prev.clone_from(&self.qbd_prev);
        if !self.qbd_prev_prev_prev.is_empty() {
            self.qbd_prev_prev_prev.clone_from(&self.qbd_prev);
        }
        self.cqbd_prev.fill(0.0);
        // Physical lead currents survive an integration-order reset.
        self.accepted_dt_prev = dt;
        self.accepted_dt_prev_prev = dt;
    }

    /// Rotate accepted classic-MOS gate state generations in O(1). The old
    /// oldest buffers become scratch for the caller's new accepted values.
    #[inline]
    pub(super) fn rotate_gate_generations(&mut self, suppress_gate_charge_history: bool) {
        std::mem::swap(&mut self.vgs_prev, &mut self.vgs_prev_prev);
        std::mem::swap(&mut self.vgd_prev, &mut self.vgd_prev_prev);
        std::mem::swap(&mut self.vgb_prev, &mut self.vgb_prev_prev);
        if suppress_gate_charge_history {
            return;
        }

        std::mem::swap(&mut self.qgs_prev_prev, &mut self.qgs_prev_prev_prev);
        std::mem::swap(&mut self.qgs_prev, &mut self.qgs_prev_prev);
        std::mem::swap(&mut self.qgd_prev_prev, &mut self.qgd_prev_prev_prev);
        std::mem::swap(&mut self.qgd_prev, &mut self.qgd_prev_prev);
        std::mem::swap(&mut self.qgb_prev_prev, &mut self.qgb_prev_prev_prev);
        std::mem::swap(&mut self.qgb_prev, &mut self.qgb_prev_prev);
    }
}

#[derive(Debug, Clone, Default)]
pub(in crate::engine) struct VdmosTransientHistory {
    pub(super) vgs_prev: Vec<Value>,
    pub(super) vgs_prev_prev: Vec<Value>,
    pub(super) qgs_prev: Vec<Value>,
    pub(super) qgs_prev_prev: Vec<Value>,
    pub(super) qgs_prev_prev_prev: Vec<Value>,
    pub(super) cqgs_prev: Vec<Value>,
    pub(super) vgd_prev: Vec<Value>,
    pub(super) vgd_prev_prev: Vec<Value>,
    pub(super) qgd_prev: Vec<Value>,
    pub(super) qgd_prev_prev: Vec<Value>,
    pub(super) qgd_prev_prev_prev: Vec<Value>,
    pub(super) cqgd_prev: Vec<Value>,
    pub(super) vgb_prev: Vec<Value>,
    pub(super) vgb_prev_prev: Vec<Value>,
    pub(super) qgb_prev: Vec<Value>,
    pub(super) qgb_prev_prev: Vec<Value>,
    pub(super) qgb_prev_prev_prev: Vec<Value>,
    pub(super) cqgb_prev: Vec<Value>,
    pub(super) vds_prev: Vec<Value>,
    pub(super) vds_prev_prev: Vec<Value>,
    pub(super) qds_prev: Vec<Value>,
    pub(super) qds_prev_prev: Vec<Value>,
    pub(super) qds_prev_prev_prev: Vec<Value>,
    pub(super) cqds_prev: Vec<Value>,
    pub(super) vbs_prev: Vec<Value>,
    pub(super) vbs_prev_prev: Vec<Value>,
    pub(super) qbs_prev: Vec<Value>,
    pub(super) qbs_prev_prev: Vec<Value>,
    pub(super) qbs_prev_prev_prev: Vec<Value>,
    pub(super) cqbs_prev: Vec<Value>,
    pub(super) vbd_prev: Vec<Value>,
    pub(super) vbd_prev_prev: Vec<Value>,
    pub(super) qbd_prev: Vec<Value>,
    pub(super) qbd_prev_prev: Vec<Value>,
    pub(super) qbd_prev_prev_prev: Vec<Value>,
    pub(super) cqbd_prev: Vec<Value>,
    pub(super) vd1_prev: Vec<Value>,
    pub(super) vd1_prev_prev: Vec<Value>,
    pub(super) qd1_prev: Vec<Value>,
    pub(super) qd1_prev_prev: Vec<Value>,
    pub(super) qd1_prev_prev_prev: Vec<Value>,
    pub(super) cqd1_prev: Vec<Value>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
}

impl VdmosTransientHistory {
    /// Move the clock past an accepted step of `dt`.
    pub(super) fn pass_step(&mut self, dt: Value) {
        self.accepted_dt_prev_prev = std::mem::replace(&mut self.accepted_dt_prev, dt);
    }
}

/// Per-instance B3SOIDD (BSIMSOI level 56) charge-integration history.
///
/// The SOI charge model integrates the coupled node charges (qg/qb/qd/qe) with
/// the engine's integration coefficient, mirroring ngspice's `NIintegrate` on
/// `B3SOIDDq{g,b,d,e}`. DD and FD self-heating also integrate
/// `qth = Cth*delTemp`.
/// We keep the last two accepted charges (for Gear/Trap2 history) and the last
/// integrated charge-current `cq*` per node. The SOI body and thermal charges
/// feed LTE exactly as the gate charges do.
#[derive(Debug, Clone, Default)]
pub(super) struct B3SoiTransientHistory {
    pub(super) qg_prev: Vec<Value>,
    pub(super) qg_prev_prev: Vec<Value>,
    pub(super) qg_prev_prev_prev: Vec<Value>,
    pub(super) cqg_prev: Vec<Value>,
    pub(super) qb_prev: Vec<Value>,
    pub(super) qb_prev_prev: Vec<Value>,
    pub(super) qb_prev_prev_prev: Vec<Value>,
    pub(super) cqb_prev: Vec<Value>,
    pub(super) qd_prev: Vec<Value>,
    pub(super) qd_prev_prev: Vec<Value>,
    pub(super) qd_prev_prev_prev: Vec<Value>,
    pub(super) cqd_prev: Vec<Value>,
    pub(super) qe_prev: Vec<Value>,
    pub(super) qe_prev_prev: Vec<Value>,
    pub(super) qe_prev_prev_prev: Vec<Value>,
    pub(super) cqe_prev: Vec<Value>,
    pub(super) qth_prev: Vec<Value>,
    pub(super) qth_prev_prev: Vec<Value>,
    pub(super) qth_prev_prev_prev: Vec<Value>,
    pub(super) cqth_prev: Vec<Value>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
}

/// Per-instance BSIM3v3.3 (MOS level 8/49) charge-integration history.
///
/// Mirrors [`B3SoiTransientHistory`] over the three composite CKTstate
/// charges ngspice integrates for BSIM3 (`BSIM3qg`, `BSIM3qd = qdrn - qbd`,
/// `BSIM3qb = qbulk + qbd + qbs` — the junction depletion charges are folded
/// in, b3ld.c:2796-2801), with the last integrated charge-current `cq*` per
/// state. `b3trunc.c` runs `CKTterr` over exactly these three states.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::engine) struct Bsim3TransientHistory {
    pub(super) qg_prev: Vec<Value>,
    pub(super) qg_prev_prev: Vec<Value>,
    pub(super) qg_prev_prev_prev: Vec<Value>,
    pub(super) cqg_prev: Vec<Value>,
    pub(super) qb_prev: Vec<Value>,
    pub(super) qb_prev_prev: Vec<Value>,
    pub(super) qb_prev_prev_prev: Vec<Value>,
    pub(super) cqb_prev: Vec<Value>,
    pub(super) qd_prev: Vec<Value>,
    pub(super) qd_prev_prev: Vec<Value>,
    pub(super) qd_prev_prev_prev: Vec<Value>,
    pub(super) cqd_prev: Vec<Value>,
    pub(super) qcheq_prev: Vec<Value>,
    pub(super) qcheq_prev_prev: Vec<Value>,
    pub(super) qcheq_prev_prev_prev: Vec<Value>,
    pub(super) cqcheq_prev: Vec<Value>,
    pub(super) qcdump_prev: Vec<Value>,
    pub(super) qcdump_prev_prev: Vec<Value>,
    pub(super) qcdump_prev_prev_prev: Vec<Value>,
    pub(super) cqcdump_prev: Vec<Value>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
}

impl Bsim3TransientHistory {
    pub(super) fn columns(&self) -> [(&'static str, &Vec<Value>); 20] {
        [
            ("qg_prev", &self.qg_prev),
            ("qg_prev_prev", &self.qg_prev_prev),
            ("qg_prev_prev_prev", &self.qg_prev_prev_prev),
            ("cqg_prev", &self.cqg_prev),
            ("qb_prev", &self.qb_prev),
            ("qb_prev_prev", &self.qb_prev_prev),
            ("qb_prev_prev_prev", &self.qb_prev_prev_prev),
            ("cqb_prev", &self.cqb_prev),
            ("qd_prev", &self.qd_prev),
            ("qd_prev_prev", &self.qd_prev_prev),
            ("qd_prev_prev_prev", &self.qd_prev_prev_prev),
            ("cqd_prev", &self.cqd_prev),
            ("qcheq_prev", &self.qcheq_prev),
            ("qcheq_prev_prev", &self.qcheq_prev_prev),
            ("qcheq_prev_prev_prev", &self.qcheq_prev_prev_prev),
            ("cqcheq_prev", &self.cqcheq_prev),
            ("qcdump_prev", &self.qcdump_prev),
            ("qcdump_prev_prev", &self.qcdump_prev_prev),
            ("qcdump_prev_prev_prev", &self.qcdump_prev_prev_prev),
            ("cqcdump_prev", &self.cqcdump_prev),
        ]
    }

    pub(super) fn columns_mut(&mut self) -> [(&'static str, &mut Vec<Value>); 20] {
        [
            ("qg_prev", &mut self.qg_prev),
            ("qg_prev_prev", &mut self.qg_prev_prev),
            ("qg_prev_prev_prev", &mut self.qg_prev_prev_prev),
            ("cqg_prev", &mut self.cqg_prev),
            ("qb_prev", &mut self.qb_prev),
            ("qb_prev_prev", &mut self.qb_prev_prev),
            ("qb_prev_prev_prev", &mut self.qb_prev_prev_prev),
            ("cqb_prev", &mut self.cqb_prev),
            ("qd_prev", &mut self.qd_prev),
            ("qd_prev_prev", &mut self.qd_prev_prev),
            ("qd_prev_prev_prev", &mut self.qd_prev_prev_prev),
            ("cqd_prev", &mut self.cqd_prev),
            ("qcheq_prev", &mut self.qcheq_prev),
            ("qcheq_prev_prev", &mut self.qcheq_prev_prev),
            ("qcheq_prev_prev_prev", &mut self.qcheq_prev_prev_prev),
            ("cqcheq_prev", &mut self.cqcheq_prev),
            ("qcdump_prev", &mut self.qcdump_prev),
            ("qcdump_prev_prev", &mut self.qcdump_prev_prev),
            ("qcdump_prev_prev_prev", &mut self.qcdump_prev_prev_prev),
            ("cqcdump_prev", &mut self.cqcdump_prev),
        ]
    }

    pub(super) fn validate(&self, count: usize) -> Result<(), String> {
        for (name, values) in self.columns() {
            validate_history_vector_shapes("BSIM3", count, &[(name, values.len())])?;
            validate_history_finite_values(name, values.iter().copied())?;
        }
        validate_history_dt("bsim3.accepted_dt_prev", self.accepted_dt_prev)?;
        validate_history_dt("bsim3.accepted_dt_prev_prev", self.accepted_dt_prev_prev)
    }

    pub(super) fn normalize_for_order_one(&mut self, dt: Value) {
        self.qg_prev_prev.clone_from(&self.qg_prev);
        self.qg_prev_prev_prev.clone_from(&self.qg_prev);
        self.cqg_prev.fill(0.0);
        self.qb_prev_prev.clone_from(&self.qb_prev);
        self.qb_prev_prev_prev.clone_from(&self.qb_prev);
        self.cqb_prev.fill(0.0);
        self.qd_prev_prev.clone_from(&self.qd_prev);
        self.qd_prev_prev_prev.clone_from(&self.qd_prev);
        self.cqd_prev.fill(0.0);
        self.qcheq_prev_prev.clone_from(&self.qcheq_prev);
        self.qcheq_prev_prev_prev.clone_from(&self.qcheq_prev);
        self.cqcheq_prev.fill(0.0);
        self.qcdump_prev_prev.clone_from(&self.qcdump_prev);
        self.qcdump_prev_prev_prev.clone_from(&self.qcdump_prev);
        self.cqcdump_prev.fill(0.0);
        self.accepted_dt_prev = dt;
        self.accepted_dt_prev_prev = dt;
    }
}

/// Per-instance BSIM4 v4.8 (MOS level 14/54) charge-integration history.
///
/// The same base shape as [`Bsim3TransientHistory`]: b4ld.c integrates
/// `BSIM4qg`, `BSIM4qd`, and `BSIM4qb`. When `rbodyMod>0`, `qb` becomes the
/// intrinsic bulk charge and b4ld.c also integrates separate junction states
/// `qbs`/`qbd`; when `rgateMod=3`, it also integrates middle-gate overlap
/// charge `qgmid`. `b4trunc.c` runs `CKTterr` over those extra states too.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::engine) struct Bsim4TransientHistory {
    pub(super) qg_prev: Vec<Value>,
    pub(super) qg_prev_prev: Vec<Value>,
    pub(super) qg_prev_prev_prev: Vec<Value>,
    pub(super) cqg_prev: Vec<Value>,
    pub(super) qgmid_prev: Vec<Value>,
    pub(super) qgmid_prev_prev: Vec<Value>,
    pub(super) qgmid_prev_prev_prev: Vec<Value>,
    pub(super) cqgmid_prev: Vec<Value>,
    pub(super) qb_prev: Vec<Value>,
    pub(super) qb_prev_prev: Vec<Value>,
    pub(super) qb_prev_prev_prev: Vec<Value>,
    pub(super) cqb_prev: Vec<Value>,
    pub(super) qd_prev: Vec<Value>,
    pub(super) qd_prev_prev: Vec<Value>,
    pub(super) qd_prev_prev_prev: Vec<Value>,
    pub(super) cqd_prev: Vec<Value>,
    pub(super) qbs_prev: Vec<Value>,
    pub(super) qbs_prev_prev: Vec<Value>,
    pub(super) qbs_prev_prev_prev: Vec<Value>,
    pub(super) cqbs_prev: Vec<Value>,
    pub(super) qbd_prev: Vec<Value>,
    pub(super) qbd_prev_prev: Vec<Value>,
    pub(super) qbd_prev_prev_prev: Vec<Value>,
    pub(super) cqbd_prev: Vec<Value>,
    pub(super) qcheq_prev: Vec<Value>,
    pub(super) qcheq_prev_prev: Vec<Value>,
    pub(super) qcheq_prev_prev_prev: Vec<Value>,
    pub(super) cqcheq_prev: Vec<Value>,
    pub(super) qcdump_prev: Vec<Value>,
    pub(super) qcdump_prev_prev: Vec<Value>,
    pub(super) qcdump_prev_prev_prev: Vec<Value>,
    pub(super) cqcdump_prev: Vec<Value>,
    pub(super) accepted_dt_prev: Value,
    pub(super) accepted_dt_prev_prev: Value,
    /// What the load keeps from the steps before, written for a checkpoint
    /// alone: how strongly the last Newton iterations curved, and the unknowns
    /// each device's linearization was taken at, none for one that may not be
    /// carried on.
    pub(super) newton_curvature: Value,
    pub(super) linearized_at: Vec<Vec<Value>>,
}

impl Bsim4TransientHistory {
    /// Each charge state's accepted charge, the two before it and the current
    /// that integrated it, in [`Bsim4ChargeState`] order.
    pub(super) fn states(&self) -> [[&[Value]; 4]; 8] {
        [
            [
                &self.qg_prev,
                &self.qg_prev_prev,
                &self.qg_prev_prev_prev,
                &self.cqg_prev,
            ],
            [
                &self.qgmid_prev,
                &self.qgmid_prev_prev,
                &self.qgmid_prev_prev_prev,
                &self.cqgmid_prev,
            ],
            [
                &self.qb_prev,
                &self.qb_prev_prev,
                &self.qb_prev_prev_prev,
                &self.cqb_prev,
            ],
            [
                &self.qd_prev,
                &self.qd_prev_prev,
                &self.qd_prev_prev_prev,
                &self.cqd_prev,
            ],
            [
                &self.qbs_prev,
                &self.qbs_prev_prev,
                &self.qbs_prev_prev_prev,
                &self.cqbs_prev,
            ],
            [
                &self.qbd_prev,
                &self.qbd_prev_prev,
                &self.qbd_prev_prev_prev,
                &self.cqbd_prev,
            ],
            [
                &self.qcheq_prev,
                &self.qcheq_prev_prev,
                &self.qcheq_prev_prev_prev,
                &self.cqcheq_prev,
            ],
            [
                &self.qcdump_prev,
                &self.qcdump_prev_prev,
                &self.qcdump_prev_prev_prev,
                &self.cqcdump_prev,
            ],
        ]
    }

    /// Shift every charge state back one accepted step and store `states`,
    /// one per device, as the newest, reached with a step of `dt`.
    pub(super) fn accept(&mut self, states: &[Bsim4ChargeState], dt: Value) {
        for (index, [prev, prev_prev, oldest, current]) in self.states_mut().into_iter().enumerate()
        {
            std::mem::swap(oldest, prev_prev);
            std::mem::swap(prev_prev, prev);
            for ((charge, integrated), state) in prev.iter_mut().zip(current).zip(states) {
                *charge = state.charges[index];
                *integrated = state.currents[index];
            }
        }
        self.accepted_dt_prev_prev = self.accepted_dt_prev;
        self.accepted_dt_prev = dt;
    }

    fn states_mut(&mut self) -> [[&mut Vec<Value>; 4]; 8] {
        [
            [
                &mut self.qg_prev,
                &mut self.qg_prev_prev,
                &mut self.qg_prev_prev_prev,
                &mut self.cqg_prev,
            ],
            [
                &mut self.qgmid_prev,
                &mut self.qgmid_prev_prev,
                &mut self.qgmid_prev_prev_prev,
                &mut self.cqgmid_prev,
            ],
            [
                &mut self.qb_prev,
                &mut self.qb_prev_prev,
                &mut self.qb_prev_prev_prev,
                &mut self.cqb_prev,
            ],
            [
                &mut self.qd_prev,
                &mut self.qd_prev_prev,
                &mut self.qd_prev_prev_prev,
                &mut self.cqd_prev,
            ],
            [
                &mut self.qbs_prev,
                &mut self.qbs_prev_prev,
                &mut self.qbs_prev_prev_prev,
                &mut self.cqbs_prev,
            ],
            [
                &mut self.qbd_prev,
                &mut self.qbd_prev_prev,
                &mut self.qbd_prev_prev_prev,
                &mut self.cqbd_prev,
            ],
            [
                &mut self.qcheq_prev,
                &mut self.qcheq_prev_prev,
                &mut self.qcheq_prev_prev_prev,
                &mut self.cqcheq_prev,
            ],
            [
                &mut self.qcdump_prev,
                &mut self.qcdump_prev_prev,
                &mut self.qcdump_prev_prev_prev,
                &mut self.cqcdump_prev,
            ],
        ]
    }

    pub(super) fn columns(&self) -> [(&'static str, &Vec<Value>); 32] {
        [
            ("qg_prev", &self.qg_prev),
            ("qg_prev_prev", &self.qg_prev_prev),
            ("qg_prev_prev_prev", &self.qg_prev_prev_prev),
            ("cqg_prev", &self.cqg_prev),
            ("qgmid_prev", &self.qgmid_prev),
            ("qgmid_prev_prev", &self.qgmid_prev_prev),
            ("qgmid_prev_prev_prev", &self.qgmid_prev_prev_prev),
            ("cqgmid_prev", &self.cqgmid_prev),
            ("qb_prev", &self.qb_prev),
            ("qb_prev_prev", &self.qb_prev_prev),
            ("qb_prev_prev_prev", &self.qb_prev_prev_prev),
            ("cqb_prev", &self.cqb_prev),
            ("qd_prev", &self.qd_prev),
            ("qd_prev_prev", &self.qd_prev_prev),
            ("qd_prev_prev_prev", &self.qd_prev_prev_prev),
            ("cqd_prev", &self.cqd_prev),
            ("qbs_prev", &self.qbs_prev),
            ("qbs_prev_prev", &self.qbs_prev_prev),
            ("qbs_prev_prev_prev", &self.qbs_prev_prev_prev),
            ("cqbs_prev", &self.cqbs_prev),
            ("qbd_prev", &self.qbd_prev),
            ("qbd_prev_prev", &self.qbd_prev_prev),
            ("qbd_prev_prev_prev", &self.qbd_prev_prev_prev),
            ("cqbd_prev", &self.cqbd_prev),
            ("qcheq_prev", &self.qcheq_prev),
            ("qcheq_prev_prev", &self.qcheq_prev_prev),
            ("qcheq_prev_prev_prev", &self.qcheq_prev_prev_prev),
            ("cqcheq_prev", &self.cqcheq_prev),
            ("qcdump_prev", &self.qcdump_prev),
            ("qcdump_prev_prev", &self.qcdump_prev_prev),
            ("qcdump_prev_prev_prev", &self.qcdump_prev_prev_prev),
            ("cqcdump_prev", &self.cqcdump_prev),
        ]
    }
    pub(super) fn columns_mut(&mut self) -> [(&'static str, &mut Vec<Value>); 32] {
        [
            ("qg_prev", &mut self.qg_prev),
            ("qg_prev_prev", &mut self.qg_prev_prev),
            ("qg_prev_prev_prev", &mut self.qg_prev_prev_prev),
            ("cqg_prev", &mut self.cqg_prev),
            ("qgmid_prev", &mut self.qgmid_prev),
            ("qgmid_prev_prev", &mut self.qgmid_prev_prev),
            ("qgmid_prev_prev_prev", &mut self.qgmid_prev_prev_prev),
            ("cqgmid_prev", &mut self.cqgmid_prev),
            ("qb_prev", &mut self.qb_prev),
            ("qb_prev_prev", &mut self.qb_prev_prev),
            ("qb_prev_prev_prev", &mut self.qb_prev_prev_prev),
            ("cqb_prev", &mut self.cqb_prev),
            ("qd_prev", &mut self.qd_prev),
            ("qd_prev_prev", &mut self.qd_prev_prev),
            ("qd_prev_prev_prev", &mut self.qd_prev_prev_prev),
            ("cqd_prev", &mut self.cqd_prev),
            ("qbs_prev", &mut self.qbs_prev),
            ("qbs_prev_prev", &mut self.qbs_prev_prev),
            ("qbs_prev_prev_prev", &mut self.qbs_prev_prev_prev),
            ("cqbs_prev", &mut self.cqbs_prev),
            ("qbd_prev", &mut self.qbd_prev),
            ("qbd_prev_prev", &mut self.qbd_prev_prev),
            ("qbd_prev_prev_prev", &mut self.qbd_prev_prev_prev),
            ("cqbd_prev", &mut self.cqbd_prev),
            ("qcheq_prev", &mut self.qcheq_prev),
            ("qcheq_prev_prev", &mut self.qcheq_prev_prev),
            ("qcheq_prev_prev_prev", &mut self.qcheq_prev_prev_prev),
            ("cqcheq_prev", &mut self.cqcheq_prev),
            ("qcdump_prev", &mut self.qcdump_prev),
            ("qcdump_prev_prev", &mut self.qcdump_prev_prev),
            ("qcdump_prev_prev_prev", &mut self.qcdump_prev_prev_prev),
            ("cqcdump_prev", &mut self.cqcdump_prev),
        ]
    }
    pub(super) fn validate(&self, count: usize) -> Result<(), String> {
        for (name, values) in self.columns() {
            validate_history_vector_shapes("BSIM4", count, &[(name, values.len())])?;
            validate_history_finite_values(name, values.iter().copied())?;
        }
        validate_history_dt("bsim4.accepted_dt_prev", self.accepted_dt_prev)?;
        validate_history_dt("bsim4.accepted_dt_prev_prev", self.accepted_dt_prev_prev)?;
        validate_history_dt("bsim4.newton_curvature", self.newton_curvature)?;
        if self.linearized_at.len() != count {
            return Err(format!(
                "BSIM4 history holds {} linearizations for {count} instances",
                self.linearized_at.len()
            ));
        }
        validate_history_finite_values(
            "bsim4.linearized_at",
            self.linearized_at.iter().flatten().copied(),
        )
    }

    pub(super) fn normalize_for_order_one(&mut self, dt: Value) {
        self.qg_prev_prev.clone_from(&self.qg_prev);
        self.qg_prev_prev_prev.clone_from(&self.qg_prev);
        self.cqg_prev.fill(0.0);
        self.qb_prev_prev.clone_from(&self.qb_prev);
        self.qb_prev_prev_prev.clone_from(&self.qb_prev);
        self.cqb_prev.fill(0.0);
        self.qd_prev_prev.clone_from(&self.qd_prev);
        self.qd_prev_prev_prev.clone_from(&self.qd_prev);
        self.cqd_prev.fill(0.0);
        self.qcheq_prev_prev.clone_from(&self.qcheq_prev);
        self.qcheq_prev_prev_prev.clone_from(&self.qcheq_prev);
        self.cqcheq_prev.fill(0.0);
        self.qcdump_prev_prev.clone_from(&self.qcdump_prev);
        self.qcdump_prev_prev_prev.clone_from(&self.qcdump_prev);
        self.cqcdump_prev.fill(0.0);
        self.qgmid_prev_prev.clone_from(&self.qgmid_prev);
        self.qgmid_prev_prev_prev.clone_from(&self.qgmid_prev);
        self.cqgmid_prev.fill(0.0);
        self.qbs_prev_prev.clone_from(&self.qbs_prev);
        self.qbs_prev_prev_prev.clone_from(&self.qbs_prev);
        self.cqbs_prev.fill(0.0);
        self.qbd_prev_prev.clone_from(&self.qbd_prev);
        self.qbd_prev_prev_prev.clone_from(&self.qbd_prev);
        self.cqbd_prev.fill(0.0);
        self.accepted_dt_prev = dt;
        self.accepted_dt_prev_prev = dt;
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct CoupledTlineReferenceState {
    pub(super) near_modal: Vec<Value>,
    pub(super) far_modal: Vec<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Netlist;

    fn accepted_junction_history_fixture() -> (
        crate::circuit::CircuitData,
        BjtTransientHistory,
        DiodeTransientHistory,
        Vec<Option<BjtChargeSnapshot>>,
    ) {
        let deck = "\
accepted junction transient history fixture
VCC c 0 1
VB b 0 0.7
Q1 c b 0 QM
D1 b 0 DM
.MODEL QM NPN (CJE=1p CJC=2p)
.MODEL DM D (CJO=3p TT=1n)
.OP
.END
";
        let netlist = Netlist::parse(deck).expect("fixture parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let circuit = engine.build_circuit(&netlist).expect("fixture builds");
        let bjt_history = BjtTransientHistory {
            phase: vec![None],
            weil_phase: vec![None],
            phase_outgoing_slopes: vec![None],
            vbe_prev: vec![1.0],
            vbe_prev_prev: vec![2.0],
            ibe_prev: vec![3.0],
            vbc_prev: vec![4.0],
            vbc_prev_prev: vec![5.0],
            ibc_prev: vec![6.0],
            vcs_prev: vec![7.0],
            vcs_prev_prev: vec![8.0],
            ics_prev: vec![9.0],
            charge_q_prev: vec![std::array::from_fn(|index| 10.0 + index as Value)],
            charge_q_prev_prev: vec![std::array::from_fn(|index| 30.0 + index as Value)],
            charge_q_prev_prev_prev: vec![std::array::from_fn(|index| 50.0 + index as Value)],
            charge_cq_prev: vec![std::array::from_fn(|index| 70.0 + index as Value)],
            accepted_external_bc_current: vec![89.0],
            accepted_terminal_currents: vec![Some(std::array::from_fn(|index| {
                90.0 + index as Value
            }))],
            dynamic_internal_prev: vec![std::array::from_fn(|index| 100.0 + index as Value)],
            dynamic_internal_prev_prev: vec![std::array::from_fn(|index| 130.0 + index as Value)],
            dynamic_linear_prev: vec![BjtPredictorLinearBranchState {
                vrcx: 160.0,
                vrci: 161.0,
                vrbx: 162.0,
                vrbi: 163.0,
                vre: 164.0,
                vrbp: 165.0,
                vrs: 166.0,
            }],
            dynamic_linear_prev_prev: vec![BjtPredictorLinearBranchState {
                vrcx: 170.0,
                vrci: 171.0,
                vrbx: 172.0,
                vrbi: 173.0,
                vre: 174.0,
                vrbp: 175.0,
                vrs: 176.0,
            }],
            accepted_dt_prev: 0.25,
            accepted_dt_prev_prev: 0.5,
        };
        let diode_history = DiodeTransientHistory {
            vd_prev: vec![201.0],
            vd_prev_prev: vec![202.0],
            qd_prev: vec![203.0],
            qd_prev_prev: vec![204.0],
            qd_prev_prev_prev: vec![205.0],
            cqd_prev: vec![206.0],
            accepted_dt_prev: 0.75,
            accepted_dt_prev_prev: 1.0,
        };
        let bjt = &circuit.bjts.devices[0];
        let snapshot = bjt.charge_snapshot(1.0, 0.7, 0.0, 0.0);
        (circuit, bjt_history, diode_history, vec![Some(snapshot)])
    }

    #[test]
    fn accepted_junction_history_capture_and_restore_preserve_every_runtime_field() {
        let (circuit, bjt_history, diode_history, snapshot_cache) =
            accepted_junction_history_fixture();
        let checkpoint = Engine::capture_accepted_junction_transient_history_checkpoint(
            &circuit,
            crate::engine::transient::AcceptedJunctionHistories {
                bjt_history: &bjt_history,
                diode_history: &diode_history,
                jfet_history: &JfetTransientHistory::default(),
                vbic_snapshot_cache: &snapshot_cache,
                bsim3_history: &Default::default(),
                bsim4_history: &Default::default(),
                mosfet_history: &Default::default(),
            },
        )
        .unwrap();
        assert!(checkpoint.available);
        assert!(checkpoint.resume_blockers.is_empty());
        assert_eq!(
            checkpoint.bjt_names,
            vec![circuit.bjts.devices[0].name.clone()]
        );
        assert_eq!(
            checkpoint.bjt_runtime_tags,
            vec![BJT_TRANSIENT_HISTORY_RUNTIME_TAG.to_string()]
        );
        assert_eq!(
            checkpoint.diode_names,
            vec![circuit.diodes.devices[0].name.clone()]
        );
        assert_eq!(
            checkpoint.diode_runtime_tags,
            vec![DIODE_TRANSIENT_HISTORY_RUNTIME_TAG.to_string()]
        );
        Engine::validate_accepted_junction_transient_history_checkpoint(&circuit, &checkpoint)
            .expect("captured history validates");

        let RestoredJunctionTransientHistories {
            bsim3: _,
            bsim4: _,
            mosfet: _,
            bjt: restored_bjt,
            diode: restored_diode,
            jfet: restored_jfet,
            vbic_snapshot_cache: restored_cache,
        } = Engine::restore_accepted_junction_transient_history_checkpoint(&circuit, &checkpoint)
            .expect("history restores");
        assert_eq!(restored_bjt, bjt_history);
        assert_eq!(restored_diode, diode_history);
        assert_eq!(restored_jfet, JfetTransientHistory::default());
        let restored_cache_checkpoint = circuit.bjts.devices[0]
            .encode_accepted_charge_snapshot_checkpoint(
                restored_cache[0]
                    .as_ref()
                    .expect("snapshot remains present"),
            )
            .expect("restored snapshot re-encodes");
        assert_eq!(
            checkpoint.vbic_snapshot_cache[0].as_ref(),
            Some(&restored_cache_checkpoint)
        );
    }

    #[test]
    fn accepted_junction_history_order_one_normalization_reuses_flattening_contract() {
        let (circuit, bjt_history, diode_history, snapshot_cache) =
            accepted_junction_history_fixture();
        let checkpoint = Engine::capture_accepted_junction_transient_history_checkpoint(
            &circuit,
            crate::engine::transient::AcceptedJunctionHistories {
                bjt_history: &bjt_history,
                diode_history: &diode_history,
                jfet_history: &JfetTransientHistory::default(),
                vbic_snapshot_cache: &snapshot_cache,
                bsim3_history: &Default::default(),
                bsim4_history: &Default::default(),
                mosfet_history: &Default::default(),
            },
        )
        .unwrap();
        let mut expected_bjt = bjt_history.clone();
        let mut expected_diode = diode_history.clone();
        Engine::flatten_bjt_and_diode_histories_for_order_one_restart(
            &mut expected_bjt,
            &mut expected_diode,
            0.125,
        );

        let normalized =
            Engine::normalize_accepted_junction_transient_history_checkpoint_for_order_one(
                &circuit,
                checkpoint.clone(),
                0.125,
            )
            .expect("physical-breakpoint history normalizes");
        assert_eq!(normalized.bjt_history, expected_bjt);
        assert_eq!(normalized.diode_history, expected_diode);
        assert_eq!(normalized.diode_history.cqd_prev, [206.0]);
        assert_eq!(normalized.vbic_snapshot_cache, vec![None]);
        assert!(checkpoint.vbic_snapshot_cache[0].is_some());
        assert_eq!(
            normalized.bjt_history.accepted_terminal_currents,
            bjt_history.accepted_terminal_currents
        );
    }

    #[test]
    fn accepted_junction_history_validation_rejects_identity_shape_and_numeric_corruption() {
        let (circuit, bjt_history, diode_history, snapshot_cache) =
            accepted_junction_history_fixture();
        let checkpoint = Engine::capture_accepted_junction_transient_history_checkpoint(
            &circuit,
            crate::engine::transient::AcceptedJunctionHistories {
                bjt_history: &bjt_history,
                diode_history: &diode_history,
                jfet_history: &JfetTransientHistory::default(),
                vbic_snapshot_cache: &snapshot_cache,
                bsim3_history: &Default::default(),
                bsim4_history: &Default::default(),
                mosfet_history: &Default::default(),
            },
        )
        .unwrap();

        let mut wrong_name = checkpoint.clone();
        wrong_name.bjt_names[0].push_str("-wrong");
        assert!(
            Engine::validate_accepted_junction_transient_history_checkpoint(&circuit, &wrong_name)
                .unwrap_err()
                .contains("instance mismatch")
        );

        let mut wrong_shape = checkpoint.clone();
        wrong_shape.diode_history.qd_prev.pop();
        assert!(
            Engine::validate_accepted_junction_transient_history_checkpoint(&circuit, &wrong_shape)
                .unwrap_err()
                .contains("shape mismatch")
        );

        let mut old_runtime = checkpoint.clone();
        old_runtime.diode_runtime_tags[0] = "native-diode-transient-history-v1".to_string();
        let error =
            Engine::validate_accepted_junction_transient_history_checkpoint(&circuit, &old_runtime)
                .unwrap_err();
        assert!(error.contains("runtime mismatch") && error.contains("history-v1"));

        let mut non_finite = checkpoint.clone();
        non_finite.bjt_history.accepted_terminal_currents[0] =
            Some([Value::NAN; BJT_EXTERNAL_STATE_DIM]);
        assert!(
            Engine::validate_accepted_junction_transient_history_checkpoint(&circuit, &non_finite,)
                .unwrap_err()
                .contains("non-finite")
        );

        let mut negative_dt = checkpoint.clone();
        negative_dt.diode_history.accepted_dt_prev = -1.0;
        assert!(
            Engine::validate_accepted_junction_transient_history_checkpoint(
                &circuit,
                &negative_dt,
            )
            .unwrap_err()
            .contains("nonnegative")
        );

        let mut bad_cache = checkpoint.clone();
        bad_cache.vbic_snapshot_cache[0]
            .as_mut()
            .expect("snapshot exists")
            .state_values[0] = Value::INFINITY;
        assert!(
            Engine::validate_accepted_junction_transient_history_checkpoint(&circuit, &bad_cache)
                .unwrap_err()
                .contains("non-finite")
        );

        let unavailable = AcceptedJunctionTransientHistoryCheckpoint::unavailable(
            "checkpoint has no transient history",
        );
        assert!(
            Engine::validate_accepted_junction_transient_history_checkpoint(
                &circuit,
                &unavailable,
            )
            .unwrap_err()
            .contains("unavailable")
        );
    }

    #[test]
    fn mosfet_gate_generation_rotation_preserves_all_three_accepted_levels() {
        let mut history = MosfetTransientHistory {
            vgs_prev: vec![1.0],
            vgs_prev_prev: vec![2.0],
            vgd_prev: vec![3.0],
            vgd_prev_prev: vec![4.0],
            vgb_prev: vec![5.0],
            vgb_prev_prev: vec![6.0],
            qgs_prev: vec![10.0],
            qgs_prev_prev: vec![20.0],
            qgs_prev_prev_prev: vec![30.0],
            qgd_prev: vec![40.0],
            qgd_prev_prev: vec![50.0],
            qgd_prev_prev_prev: vec![60.0],
            qgb_prev: vec![70.0],
            qgb_prev_prev: vec![80.0],
            qgb_prev_prev_prev: vec![90.0],
            ..Default::default()
        };

        history.rotate_gate_generations(false);

        assert_eq!((history.vgs_prev[0], history.vgs_prev_prev[0]), (2.0, 1.0));
        assert_eq!((history.vgd_prev[0], history.vgd_prev_prev[0]), (4.0, 3.0));
        assert_eq!((history.vgb_prev[0], history.vgb_prev_prev[0]), (6.0, 5.0));
        assert_eq!(
            (
                history.qgs_prev[0],
                history.qgs_prev_prev[0],
                history.qgs_prev_prev_prev[0],
            ),
            (30.0, 10.0, 20.0),
        );
        assert_eq!(
            (
                history.qgd_prev[0],
                history.qgd_prev_prev[0],
                history.qgd_prev_prev_prev[0],
            ),
            (60.0, 40.0, 50.0),
        );
        assert_eq!(
            (
                history.qgb_prev[0],
                history.qgb_prev_prev[0],
                history.qgb_prev_prev_prev[0],
            ),
            (90.0, 70.0, 80.0),
        );

        let frozen_charge = history.qgs_prev.clone();
        history.rotate_gate_generations(true);
        assert_eq!(history.qgs_prev, frozen_charge);
        assert_eq!((history.vgs_prev[0], history.vgs_prev_prev[0]), (1.0, 2.0));
    }
}
