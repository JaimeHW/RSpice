//! Native Gummel-Poon and VBIC bipolar transistor models.
//!
//! Static transport, dynamic charge, parasitic topology, temperature scaling
//! and accepted nonlinear state for NPN and PNP devices.

use crate::device::traits::{MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice};
use crate::solver::{CscIndex, StaticMatrix};
use crate::{NodeId, Value};
use std::cell::{Cell, RefCell};

use intrinsic::BjtNodeVoltages;

mod dynamic;
mod event_regularity;
mod intrinsic;
mod mna;
mod params;
pub(super) mod rollback;
mod solve;

/// VBIC 1.3 exponential transition voltages, fixed at instance initialization.
/// Local self-heating changes the junction slopes, not these limits.
#[derive(Debug, Clone, Copy, Default)]
struct VbicJunctionLimits {
    ifi: Value,
    iri: Value,
    ip: Value,
    ibei: Value,
    iben: Value,
    ibci: Value,
    ibcn: Value,
    ibeip: Value,
    ibenp: Value,
    ibcip: Value,
    ibcnp: Value,
    ibbe: Value,
}

/// BJT transistor type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BjtType {
    Npn,
    Pnp,
}

/// Ngspice legacy BJT substrate-charge topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BjtSubstrateTopology {
    Vertical,
    Lateral,
}

impl BjtSubstrateTopology {
    #[inline]
    pub(crate) fn default_for_type(bjt_type: BjtType) -> Self {
        match bjt_type {
            BjtType::Npn => Self::Vertical,
            BjtType::Pnp => Self::Lateral,
        }
    }

    #[inline]
    pub(crate) fn from_ngspice_subs(value: Value, bjt_type: BjtType) -> Self {
        if (value.round() as i32) == -1 {
            Self::Lateral
        } else if (value.round() as i32) == 1 {
            Self::Vertical
        } else {
            Self::default_for_type(bjt_type)
        }
    }

    #[inline]
    pub(crate) fn ngspice_sign(self) -> Value {
        match self {
            Self::Vertical => 1.0,
            Self::Lateral => -1.0,
        }
    }
}

/// Pre-computed stamp indices for O(1) matrix access (3-terminal device)
/// Layout: `[row][col]` where row/col are C, B, E
#[derive(Debug, Clone, Default)]
pub struct BjtIndices {
    // Collector row
    pub cc: Option<CscIndex>,
    pub cb: Option<CscIndex>,
    pub ce: Option<CscIndex>,
    // Base row
    pub bc: Option<CscIndex>,
    pub bb: Option<CscIndex>,
    pub be: Option<CscIndex>,
    // Emitter row
    pub ec: Option<CscIndex>,
    pub eb: Option<CscIndex>,
    pub ee: Option<CscIndex>,
}

#[derive(Debug, Clone, Copy, Default)]
struct BjtLinearization {
    ic: Value,
    ib: Value,
    dic_dvbe: Value,
    dic_dvbc: Value,
    dic_dvrth: Value,
    dib_dvbe: Value,
    dib_dvbc: Value,
    dib_dvrth: Value,
    qb: Value,
    dqb_dvbe: Value,
    dqb_dvbc: Value,
    dqb_dvrth: Value,
}

#[derive(Debug, Clone, Copy, Default)]
struct TransportChargeState {
    q1: Value,
    qb: Value,
    ifi: Value,
    iri: Value,
    gfi: Value,
    gri: Value,
    dq1_dvbe_eff: Value,
    dq1_dvbc_eff: Value,
    itzf: Value,
    itzr: Value,
    dqb_dvbe_eff: Value,
    dqb_dvbc_eff: Value,
    ditzf_dvbe_eff: Value,
    ditzf_dvbc_eff: Value,
    ditzr_dvbe_eff: Value,
    ditzr_dvbc_eff: Value,
}

/// A Gummel-Poon transport state with the effective junction biases it was
/// computed at. A consumer at any other bias computes its own.
#[derive(Debug, Clone, Copy)]
struct BiasedTransport {
    vbe_eff: Value,
    vbc_eff: Value,
    state: TransportChargeState,
}

impl BiasedTransport {
    /// The transport state, if it was computed at exactly these biases.
    #[inline]
    fn at(self, vbe_eff: Value, vbc_eff: Value) -> Option<TransportChargeState> {
        (self.vbe_eff.to_bits() == vbe_eff.to_bits() && self.vbc_eff.to_bits() == vbc_eff.to_bits())
            .then_some(self.state)
    }
}

/// Which of a Gummel-Poon device's stored charges a caller reads. The
/// depletion charge of a branch the device does not have, and the forward
/// transport of a card without TF, are left out of the computation.
#[derive(Debug, Clone, Copy)]
struct LegacyChargeTerms {
    /// The base-collector depletion charge outside the intrinsic base (qbx).
    external_bc: bool,
    /// The substrate junction's depletion charge (qcs).
    substrate: bool,
    /// The forward transport (`ifi`, `gfi` and `qb`). The reverse junction's
    /// current and conductance are always computed.
    forward_transport: bool,
}

impl LegacyChargeTerms {
    const ALL: Self = Self {
        external_bc: true,
        substrate: true,
        forward_transport: true,
    };
}

/// The external terminal rows `update_mna` summed from the evaluation it
/// cached. They are a function of that evaluation alone, so they print as
/// nothing and a device compares equal with or without them.
#[derive(Clone, Copy, Default)]
struct MnaTerminalRows(Option<[BranchLinearization; EXTERNAL_DIM]>);

impl std::fmt::Debug for MnaTerminalRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MnaTerminalRows")
    }
}

/// Early-voltage contribution to thermal-state derivatives. The forward
/// charge entry differentiates If*(1+QTF*q1)/qb before transit-time modulation.
#[derive(Debug, Clone, Copy, Default)]
struct VbicEarlyThermalDerivatives {
    q1: Value,
    qb: Value,
    itzf: Value,
    itzr: Value,
    forward_charge: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BjtThermalVariantKey {
    rise_bits: u64,
    early_anchor_bits: Option<u64>,
    resistance_branches: u16,
}

#[derive(Debug, Clone, Copy)]
struct BaseCollectorCurrentState {
    ibc: Value,
    dibc_dvbe_eff: Value,
    dibc_dvbc_eff: Value,
}

#[derive(Debug, Clone, Copy)]
struct BjtIntrinsicBranches {
    ibe: BranchLinearization,
    ibex: BranchLinearization,
    ibc: BranchLinearization,
    iciei: BranchLinearization,
}

#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct LegacyTransientChargeState {
    pub qbe: Value,
    pub capbe: Value,
    pub capbe_vbc: Value,
    pub qbc: Value,
    pub capbc: Value,
    pub qbx: Value,
    pub capbx: Value,
    pub qcs: Value,
    pub capcs: Value,
}

#[derive(Debug, Clone, Copy)]
struct IntrinsicTerminalState {
    vcx: Value,
    vci: Value,
    vbx: Value,
    vbi: Value,
    vei: Value,
    vbp: Value,
    vsi: Value,
    vrth: Value,
}

#[derive(Debug, Clone, Copy, Default)]
struct VbicNonlinearBranchVoltages {
    vbei: Value,
    vbex: Value,
    vbci: Value,
    vbcx: Value,
    vbep: Value,
    vbcp: Value,
    vrth: Value,
}

#[derive(Debug, Clone, Copy, Default)]
struct LegacyNonlinearBranchVoltages {
    vbe: Value,
    vbc: Value,
    vsub: Value,
}

#[derive(Debug, Clone, Copy, Default)]
struct BranchLinearization {
    current: Value,
    d_internal: [Value; INTERNAL_DIM],
    d_external: [Value; EXTERNAL_DIM],
}

impl BranchLinearization {
    /// Form J*v-I without losing small junction currents to the products
    /// of a large series conductance and absolute terminal voltages.
    fn source(&self, internal: &[Value; INTERNAL_DIM], external: &[Value; EXTERNAL_DIM]) -> Value {
        let mut sum = CompensatedSource::new(self.current);
        for (&derivative, &voltage) in self.d_internal.iter().zip(internal) {
            if derivative != 0.0 {
                sum.add(derivative, voltage);
            }
        }
        for (&derivative, &voltage) in self.d_external.iter().zip(external) {
            if derivative != 0.0 {
                sum.add(derivative, voltage);
            }
        }
        sum.value()
    }

    /// [`Self::source`] about two voltage vectors at once: each lane makes
    /// exactly the operations its own call makes, and the two independent
    /// sums interleave.
    fn source_pair(
        &self,
        internal: [&[Value; INTERNAL_DIM]; 2],
        external: [&[Value; EXTERNAL_DIM]; 2],
    ) -> [Value; 2] {
        let mut sums = [CompensatedSource::new(self.current); 2];
        for (index, &derivative) in self.d_internal.iter().enumerate() {
            if derivative != 0.0 {
                sums[0].add(derivative, internal[0][index]);
                sums[1].add(derivative, internal[1][index]);
            }
        }
        for (index, &derivative) in self.d_external.iter().enumerate() {
            if derivative != 0.0 {
                sums[0].add(derivative, external[0][index]);
                sums[1].add(derivative, external[1][index]);
            }
        }
        sums.map(CompensatedSource::value)
    }
}

/// `-current + sum(derivative * voltage)`, accumulated with an error-free
/// product and a two-sum carry.
#[derive(Clone, Copy)]
struct CompensatedSource {
    sum: Value,
    tail: Value,
}

impl CompensatedSource {
    #[inline(always)]
    fn new(current: Value) -> Self {
        Self {
            sum: -current,
            tail: 0.0,
        }
    }

    #[inline(always)]
    fn add(&mut self, derivative: Value, voltage: Value) {
        let product = derivative * voltage;
        let product_error = derivative.mul_add(voltage, -product);
        let next = self.sum + product;
        let addend = next - self.sum;
        let error = (self.sum - (next - addend)) + (product - addend);
        let carry = self.tail + product_error + error;
        let refined = next + carry;
        self.tail = carry - (refined - next);
        self.sum = refined;
    }

    #[inline(always)]
    fn value(self) -> Value {
        self.sum + self.tail
    }
}

#[doc(hidden)]
pub const BJT_DYNAMIC_CHARGE_COUNT: usize = 11;
#[doc(hidden)]
pub const BJT_INTERNAL_STATE_DIM: usize = DYNAMIC_INTERNAL_DIM;
#[doc(hidden)]
pub const BJT_EXTERNAL_STATE_DIM: usize = EXTERNAL_DIM;
/// Coordinates of the bias a periodic sample presents to a BJT's junctions:
/// its eight internal states, without the excess-phase pair.
#[doc(hidden)]
pub const BJT_PERIODIC_BIAS_DIM: usize = INTERNAL_DIM;
pub(crate) const VBIC_TRANSIENT_CONVERGENCE_VOLTAGE_COUNT: usize = 10;
pub(crate) const VBIC_TRANSIENT_CONVERGENCE_ICIEI_INDEX: usize = 2;

#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct BjtChargeBranch {
    pub charge: Value,
    pub d_internal: [Value; BJT_INTERNAL_STATE_DIM],
    pub d_external: [Value; EXTERNAL_DIM],
    pub pos_internal: Option<usize>,
    pub neg_internal: Option<usize>,
    pub pos_external: Option<usize>,
    pub neg_external: Option<usize>,
}

impl BjtChargeBranch {
    #[doc(hidden)]
    pub fn is_active(&self) -> bool {
        self.pos_internal.is_some()
            || self.neg_internal.is_some()
            || self.pos_external.is_some()
            || self.neg_external.is_some()
    }

    #[doc(hidden)]
    pub fn accumulate_derivatives(
        &self,
        c_ii: &mut [[Value; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
        c_ie: &mut [[Value; EXTERNAL_DIM]; BJT_INTERNAL_STATE_DIM],
        c_ei: &mut [[Value; BJT_INTERNAL_STATE_DIM]; EXTERNAL_DIM],
        c_ee: &mut [[Value; EXTERNAL_DIM]; EXTERNAL_DIM],
    ) {
        for (sign, row) in [(1.0, self.pos_internal), (-1.0, self.neg_internal)] {
            let Some(row) = row else {
                continue;
            };
            for (entry, derivative) in c_ii[row]
                .iter_mut()
                .zip(&self.d_internal)
                .take(BJT_INTERNAL_STATE_DIM)
            {
                *entry += sign * derivative;
            }
            for (entry, derivative) in c_ie[row]
                .iter_mut()
                .zip(&self.d_external)
                .take(EXTERNAL_DIM)
            {
                *entry += sign * derivative;
            }
        }

        for (sign, row) in [(1.0, self.pos_external), (-1.0, self.neg_external)] {
            let Some(row) = row else {
                continue;
            };
            for (entry, derivative) in c_ei[row]
                .iter_mut()
                .zip(&self.d_internal)
                .take(BJT_INTERNAL_STATE_DIM)
            {
                *entry += sign * derivative;
            }
            for (entry, derivative) in c_ee[row]
                .iter_mut()
                .zip(&self.d_external)
                .take(EXTERNAL_DIM)
            {
                *entry += sign * derivative;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct BjtCurrentBranch {
    pub current: Value,
    pub d_internal: [Value; BJT_INTERNAL_STATE_DIM],
    pub d_external: [Value; EXTERNAL_DIM],
    pub pos_internal: Option<usize>,
    pub neg_internal: Option<usize>,
    pub pos_external: Option<usize>,
    pub neg_external: Option<usize>,
}

impl BjtCurrentBranch {
    pub(crate) fn is_active(&self) -> bool {
        self.pos_internal.is_some()
            || self.neg_internal.is_some()
            || self.pos_external.is_some()
            || self.neg_external.is_some()
    }

    #[doc(hidden)]
    pub fn linearization_dot(
        &self,
        internal_voltages: &[Value; BJT_INTERNAL_STATE_DIM],
        external_voltages: &[Value; EXTERNAL_DIM],
    ) -> Value {
        let internal = self
            .d_internal
            .iter()
            .zip(internal_voltages.iter())
            .map(|(d, v)| d * v)
            .sum::<Value>();
        let external = self
            .d_external
            .iter()
            .zip(external_voltages.iter())
            .map(|(d, v)| d * v)
            .sum::<Value>();
        internal + external
    }

    #[doc(hidden)]
    pub fn accumulate_derivatives(
        &self,
        g_ii: &mut [[Value; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
        g_ie: &mut [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
        g_ei: &mut [[Value; BJT_INTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
        g_ee: &mut [[Value; BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
    ) {
        for (sign, row) in [(1.0, self.pos_internal), (-1.0, self.neg_internal)] {
            let Some(row) = row else {
                continue;
            };
            for (entry, derivative) in g_ii[row]
                .iter_mut()
                .zip(&self.d_internal)
                .take(BJT_INTERNAL_STATE_DIM)
            {
                *entry += sign * derivative;
            }
            for (entry, derivative) in g_ie[row]
                .iter_mut()
                .zip(&self.d_external)
                .take(BJT_EXTERNAL_STATE_DIM)
            {
                *entry += sign * derivative;
            }
        }

        for (sign, row) in [(1.0, self.pos_external), (-1.0, self.neg_external)] {
            let Some(row) = row else {
                continue;
            };
            for (entry, derivative) in g_ei[row]
                .iter_mut()
                .zip(&self.d_internal)
                .take(BJT_INTERNAL_STATE_DIM)
            {
                *entry += sign * derivative;
            }
            for (entry, derivative) in g_ee[row]
                .iter_mut()
                .zip(&self.d_external)
                .take(BJT_EXTERNAL_STATE_DIM)
            {
                *entry += sign * derivative;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct BjtDynamicReduction {
    pub internal_voltages: [Value; BJT_INTERNAL_STATE_DIM],
    pub external_voltages: [Value; EXTERNAL_DIM],
    pub g_ii: [[Value; BJT_INTERNAL_STATE_DIM]; BJT_INTERNAL_STATE_DIM],
    pub g_ie: [[Value; EXTERNAL_DIM]; BJT_INTERNAL_STATE_DIM],
    pub g_ei: [[Value; BJT_INTERNAL_STATE_DIM]; EXTERNAL_DIM],
    pub g_ee: [[Value; EXTERNAL_DIM]; EXTERNAL_DIM],
    pub g_reduced: [[Value; EXTERNAL_DIM]; EXTERNAL_DIM],
    pub z_i_static: [Value; BJT_INTERNAL_STATE_DIM],
    pub z_e_static: [Value; EXTERNAL_DIM],
    vbic_transport: TransportChargeState,
    vbic_d_itzf_d_vrth: Value,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BjtReducedLinearization {
    pub internal_voltages: [Value; INTERNAL_DIM],
    pub external_voltages: [Value; EXTERNAL_DIM],
    pub g_ii: [[Value; INTERNAL_DIM]; INTERNAL_DIM],
    pub g_ie: [[Value; EXTERNAL_DIM]; INTERNAL_DIM],
    pub g_ei: [[Value; INTERNAL_DIM]; EXTERNAL_DIM],
    pub g_ee: [[Value; EXTERNAL_DIM]; EXTERNAL_DIM],
    pub g_reduced: [[Value; EXTERNAL_DIM]; EXTERNAL_DIM],
    pub z_i_static: [Value; INTERNAL_DIM],
    pub z_e_static: [Value; EXTERNAL_DIM],
    cached_dynamic_inputs: Option<BjtDynamicChargeInputs>,
}

#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct BjtChargeSnapshot {
    pub reduction: BjtDynamicReduction,
    pub branches: [BjtChargeBranch; BJT_DYNAMIC_CHARGE_COUNT],
}

#[doc(hidden)]
pub struct BjtExternalBcCharge {
    pub nodes: [NodeId; 2],
    pub voltage: Value,
    pub charge: Value,
    pub capacitance: Value,
}

#[doc(hidden)]
pub const BJT_ACCEPTED_NONLINEAR_RUNTIME_TAG: &str = "legacy-gummel-poon-v2";
const GP_MNA_ACCEPTED_NONLINEAR_RUNTIME_TAG: &str = "promoted-gummel-poon-v1";
const VBIC_ACCEPTED_NONLINEAR_RUNTIME_TAG: &str = "promoted-vbic-v4";
const VBIC_DELAY_BRANCH_COUNT: usize = 4;

const BJT_ACCEPTED_SCALAR_VALUE_COUNT: usize = 62;
const BJT_REDUCED_CHECKPOINT_VALUE_COUNT: usize = INTERNAL_DIM
    + EXTERNAL_DIM
    + INTERNAL_DIM * INTERNAL_DIM
    + INTERNAL_DIM * EXTERNAL_DIM
    + EXTERNAL_DIM * INTERNAL_DIM
    + EXTERNAL_DIM * EXTERNAL_DIM
    + EXTERNAL_DIM * EXTERNAL_DIM
    + INTERNAL_DIM
    + EXTERNAL_DIM;
const BJT_DYNAMIC_REDUCTION_CHECKPOINT_VALUE_COUNT: usize = BJT_INTERNAL_STATE_DIM
    + EXTERNAL_DIM
    + BJT_INTERNAL_STATE_DIM * BJT_INTERNAL_STATE_DIM
    + BJT_INTERNAL_STATE_DIM * EXTERNAL_DIM
    + EXTERNAL_DIM * BJT_INTERNAL_STATE_DIM
    + EXTERNAL_DIM * EXTERNAL_DIM
    + EXTERNAL_DIM * EXTERNAL_DIM
    + BJT_INTERNAL_STATE_DIM
    + EXTERNAL_DIM;
const BJT_CHARGE_BRANCH_CHECKPOINT_VALUE_COUNT: usize =
    1 + BJT_INTERNAL_STATE_DIM + EXTERNAL_DIM + 4;
#[doc(hidden)]
pub const BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT: usize =
    BJT_DYNAMIC_REDUCTION_CHECKPOINT_VALUE_COUNT
        + BJT_DYNAMIC_CHARGE_COUNT * BJT_CHARGE_BRANCH_CHECKPOINT_VALUE_COUNT;
#[doc(hidden)]
pub const BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT: usize = BJT_ACCEPTED_SCALAR_VALUE_COUNT
    + 2 * BJT_REDUCED_CHECKPOINT_VALUE_COUNT
    + BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT;
#[doc(hidden)]
pub const VBIC_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT: usize = BJT_ACCEPTED_SCALAR_VALUE_COUNT
    + 2
    + 4
    + EXTERNAL_DIM
    + BJT_INTERNAL_STATE_DIM
    + 12
    + 15 * (1 + INTERNAL_DIM + EXTERNAL_DIM)
    + (VBIC_DELAY_BRANCH_COUNT + 1 + BJT_DYNAMIC_CHARGE_COUNT)
        * BJT_CHARGE_BRANCH_CHECKPOINT_VALUE_COUNT;

/// Fixed-shape wire image of one accepted legacy-GP transient charge snapshot.
///
/// Instance identity and runtime tagging are owned by the enclosing transient
/// history checkpoint. Keeping this payload numeric-only avoids duplicating
/// those strings for an optional cache at the same BJT ordinal. VBIC-only
/// private reduction lanes are excluded: the encoder admits only their
/// canonical zero state and the decoder reconstructs that state directly.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct AcceptedBjtChargeSnapshotCheckpoint {
    pub state_values: Vec<Value>,
}

/// Accepted limiter/evaluation state for a private or promoted BJT.
///
/// `state_values` is a versioned, fixed-shape numeric image rather than a
/// cloned [`Bjt`]: it contains only mutable evaluation, limiter, reduction and
/// charge caches, plus the promoted runtime's effective junction GMIN.
/// Static model parameters, topology, matrix indices and derived temperature
/// variants remain owned by the live device. The outer flags describe GP
/// caches; promoted BJT state carries its own cache flags in the tagged numeric image.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct AcceptedBjtNonlinearCheckpoint {
    pub instance_name: String,
    pub runtime_tag: String,
    pub legacy_junction_limited: bool,
    pub reduced_linearization_valid: bool,
    pub previous_reduced_linearization_valid: bool,
    pub charge_snapshot_valid: bool,
    pub state_values: Vec<Value>,
}

impl AcceptedBjtNonlinearCheckpoint {
    #[doc(hidden)]
    pub fn value_count_for_runtime(runtime: &str) -> Option<usize> {
        match runtime {
            BJT_ACCEPTED_NONLINEAR_RUNTIME_TAG => Some(BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT),
            VBIC_ACCEPTED_NONLINEAR_RUNTIME_TAG | GP_MNA_ACCEPTED_NONLINEAR_RUNTIME_TAG => {
                Some(VBIC_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct EvaluatedBjtState {
    linearized: BjtLinearization,
    ibe: BranchLinearization,
    ibex: BranchLinearization,
    ibc: BranchLinearization,
    iciei: BranchLinearization,
    ircx: BranchLinearization,
    irci: BranchLinearization,
    irbx: BranchLinearization,
    irbi: BranchLinearization,
    ire: BranchLinearization,
    ibep: BranchLinearization,
    irbp: BranchLinearization,
    ibcp: BranchLinearization,
    iccp: BranchLinearization,
    irs: BranchLinearization,
    igcx: BranchLinearization,
}

type BjtRowCoefficients = [Value; EXTERNAL_DIM];
type BjtConductanceMatrix = [BjtRowCoefficients; EXTERNAL_DIM];

#[derive(Debug, Clone, Copy, Default)]
struct ParasiticTransportState {
    qbp: Value,
    d_qbp: [Value; INTERNAL_DIM],
    ifp: Value,
    d_ifp: [Value; INTERNAL_DIM],
    irp: Value,
    d_irp: [Value; INTERNAL_DIM],
}

#[derive(Debug, Clone, Copy, Default)]
struct EpiChargeState {
    kbci: Value,
    d_kbci: [Value; INTERNAL_DIM],
    kbcx: Value,
    d_kbcx: [Value; INTERNAL_DIM],
}

#[derive(Debug, Clone, Copy, Default)]
struct BjtDynamicChargeInputs {
    transport: TransportChargeState,
    parasitic: ParasiticTransportState,
    epi: EpiChargeState,
    qdbe: Value,
    dqdbe_dvbe_eff: Value,
    qdbex: Value,
    dqdbex_dvbex_eff: Value,
    qdbc: Value,
    dqdbc_dvbc_eff: Value,
    qdbep: Value,
    dqdbep_dvbep_eff: Value,
    qdbcp: Value,
    dqdbcp_dvbcp_eff: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BjtChargeModel {
    LegacyGummelPoon,
    Vbic,
}

const INTERNAL_DIM: usize = 8;
const EXTERNAL_DIM: usize = 4;
const IDX_VCX: usize = 0;
const IDX_VCI: usize = 1;
const IDX_VBX: usize = 2;
const IDX_VBI: usize = 3;
const IDX_VEI: usize = 4;
const IDX_VBP: usize = 5;
const IDX_VSI: usize = 6;
const IDX_VRTH: usize = 7;
const DYNAMIC_INTERNAL_DIM: usize = INTERNAL_DIM + 2;
const VBIC_LIMITED_BRANCH_DIM: usize = 6;
/// The internal nodes the six limited junction branches span: everything but
/// the thermal state.
const VBIC_JUNCTION_NODE_DIM: usize = INTERNAL_DIM - 1;
const LEGACY_LIMITED_BRANCH_DIM: usize = 3;
/// The parasitic resistances whose drops enter the VBIC power sum.
const VBIC_PARASITIC_DROP_DIM: usize = 7;
const IDX_VXF1: usize = INTERNAL_DIM;
const IDX_VXF2: usize = INTERNAL_DIM + 1;
const IDX_QCTH: usize = BJT_DYNAMIC_CHARGE_COUNT - 3;
const IDX_QXF1: usize = BJT_DYNAMIC_CHARGE_COUNT - 2;
const IDX_QXF2: usize = BJT_DYNAMIC_CHARGE_COUNT - 1;
const EXT_C: usize = 0;
const EXT_B: usize = 1;
const EXT_E: usize = 2;
const EXT_S: usize = 3;

#[derive(Debug, Clone, Copy)]
enum LegacyCurrent {
    Forward,
    Reverse,
    BaseLeakage,
    CollectorIdealLeakage,
    CollectorLeakage,
    Substrate,
}

/// Retain the coefficient before thermal mapping when its operating value
/// cannot be represented accurately until the junction exponential is applied.
#[derive(Debug, Clone, Copy)]
struct LegacyCurrentScale {
    mantissa: Value,
    binary_exponent: i32,
    thermal_exponent: Value,
}

/// Whole and minimum base resistance share one physical GP branch. Keeping
/// their nominals separate permits independent temperature mapping without
/// interpreting a negative difference as a second physical resistor.
#[derive(Debug, Clone, Copy)]
struct LegacyBaseResistance {
    nominal: [Value; 2],
    operating: [Value; 2],
}

#[derive(Debug, Clone)]
struct LegacyTemperatureParameters {
    emission_coefficients: [[Value; 2]; 5],
    operating_emission: [Value; 5],
    current_law: Value,
    beta_coefficients: [Option<[Value; 2]>; 2],
    current_coefficients: [[Value; 2]; 4],
    capacitance_law: Value,
    // BE, BC, substrate: [capacitance coefficient, potential coefficient].
    junction_coefficients: [[Value; 2]; 3],
    grading_coefficients: [[Value; 2]; 3],
    nominal_grading: [Value; 3],
    linear_coefficients: [Option<[Value; 2]>; 12],
    nominal_early: [Value; 2],
    nominal_transit: [Value; 3],
}

#[derive(Debug, Clone, Default)]
struct LegacyJunctionParameters {
    base: Option<Value>,
    collector: Option<Value>,
    split_saturation: Option<(Value, Value)>,
    substrate_saturation: Option<Value>,
    substrate_emission: Option<Value>,
    // Operating values are independent: IBE may be zero while IBC is not.
    bc_saturation: Option<Value>,
    substrate_current: Value,
    current_scales: Option<Box<[Option<LegacyCurrentScale>; 6]>>,
    temperature_parameters: Option<Box<LegacyTemperatureParameters>>,
    base_resistance: Option<LegacyBaseResistance>,
    // Authored degrees and nominal TF; temperature-scaled storage TF does
    // not change the GP excess-phase delay (ngspice bjttemp.c).
    excess_phase: Option<(Value, Value)>,
    // C2 and C4 authored without ISE and ISC. ngspice aliases them to
    // ISE/ISC (bjt.c:94,102); Xyce scales IS by them (N_DEV_BJT.C
    // `Model::processParams`). The dialect is known only after parsing.
    leakage_coefficients: [Option<Value>; 2],
    quasi_saturation: Option<LegacyQuasiSaturation>,
}

/// ngspice's Gummel-Poon quasi-saturation (Kull epi) card, present when RCO
/// is authored. Defaults are bjtsetup.c:163-175 and :364-381.
#[derive(Debug, Clone, Copy)]
struct LegacyQuasiSaturation {
    /// RCO, floored at 0.01 Ohm.
    rco: Value,
    vo: Value,
    gamma: Value,
    qco: Value,
    /// QUASIMOD=1 selects the bjttemp.c:215-228 temperature law.
    temperature_law: bool,
    vg: Value,
    cn: Value,
    d: Value,
}

/// BJT device using the Ebers-Moll model
///
/// Terminal connections:
/// - Collector (C)
/// - Base (B)
/// - Emitter (E)
#[derive(Debug, Clone)]
pub struct Bjt {
    pub name: String,
    pub bjt_type: BjtType,
    pub substrate_topology: BjtSubstrateTopology,
    charge_model: BjtChargeModel,
    /// Xyce LEVEL=11 omits the electrical substrate network; its optional
    /// fourth terminal is thermal. Other native VBIC levels retain four terminals.
    vbic_three_terminal: bool,
    /// Native Xyce VBIC 1.3 variants (LEVEL=11/12) keep a thermal equation
    /// even with RTH=0 or SW_ET=0; SW_ET controls only generated heat.
    vbic_13: bool,
    vbic_heat_generation: bool,
    vbic_noise_enabled: bool,

    // Node connections
    pub node_collector: NodeId,
    pub node_base: NodeId,
    pub node_emitter: NodeId,
    /// Optional substrate node (4-terminal BJT syntax)
    pub node_substrate: NodeId,

    // The legacy Gummel-Poon builder externalizes constant RC/RB/RE values
    // as ordinary resistors. Keep the original lead and its conductance with
    // the intrinsic device so accepted transient output can report current at
    // the authored terminal, rather than current only at the internal prime
    // node. The tuple is `(external_node, conductance)`; `None` means the
    // authored lead remains the intrinsic terminal.
    legacy_collector_lead: Option<(NodeId, Value)>,
    legacy_base_lead: Option<(NodeId, Value)>,
    legacy_emitter_lead: Option<(NodeId, Value)>,

    // MNA-promoted BJT internal nodes (ngspice vbicsetup.c topology). The
    // circuit builder assigns these through `assign_mna_internal_nodes`,
    // aliasing collapsed states onto their parent nodes (`cx` onto the
    // collector when RCX is zero, `ci` onto `cx` when RCI is zero, and so on)
    // so every state keeps exactly one matrix column. `node_rth` and the
    // excess-phase pair stay zero (ground, dropped by stampers) when
    // self-heating or TD is disabled.
    pub node_cx: NodeId,
    pub node_ci: NodeId,
    pub node_bx: NodeId,
    pub node_bi: NodeId,
    pub node_ei: NodeId,
    pub node_bp: NodeId,
    pub node_si: NodeId,
    pub node_rth: NodeId,
    pub node_xf1: NodeId,
    pub node_xf2: NodeId,
    /// Explicit RBI current avoids subtracting nearly equal base voltages
    /// and assembling a very large qb/RBI conductance into nodal KCL.
    mna_rbi_branch: Option<NodeId>,
    mna_rbi_matrix_node: NodeId,
    /// True when the VBIC thermal rise state is supplied as an external
    /// instance terminal rather than allocated as an internal node.
    vbic_external_thermal_node: bool,
    /// True once the builder has promoted the intrinsic states to MNA
    /// unknowns. GP instances without private states retain the direct stamp.
    mna_promoted: bool,

    // Model parameters (Ebers-Moll)
    /// Saturation current (IS)
    pub is: Value,
    /// Forward current gain (BF)
    pub bf: Value,
    /// Reverse current gain (BR)
    pub br: Value,
    /// Nominal forward current gain before temperature scaling.
    bf_nominal: Value,
    /// Nominal reverse current gain before temperature scaling.
    br_nominal: Value,
    /// Forward/reverse beta temperature exponent (`XTB`/`TB`/`TCB`).
    beta_exp: Value,
    /// Forward emission coefficient (NF)
    pub nf: Value,
    /// Reverse emission coefficient (NR)
    pub nr: Value,
    /// Thermal voltage (VT = kT/q, ~26mV at 300K)
    pub vt: Value,
    /// Nominal model temperature (K)
    pub tnom: Value,
    /// Requested ambient/device temperature before self-heating (K)
    ambient_temperature: Value,
    /// Active device temperature (K)
    pub temperature: Value,
    /// Select Xyce's historical SPICE device constants for `kT/q`.
    xyce_compatibility: bool,
    /// Use the thermal constants embedded in ngspice's native GP model.
    ngspice_compatibility: bool,
    /// Whether the legacy Gummel-Poon load owns Newton junction limiting.
    /// Xyce's global `DEVICE VOLTLIM` defaults this on and may disable both
    /// the initial tVcrit replacement and per-iteration pnjlim path.
    voltage_limiting_enabled: bool,
    /// Saturation-current temperature exponent (XTI)
    pub xti: Value,
    /// Bandgap used for IS temperature scaling (EG, eV)
    pub eg: Value,
    /// Base-emitter built-in potential
    pub vje: Value,
    /// Base-collector built-in potential
    pub vjc: Value,
    /// Forward-bias depletion-cap smoothing coefficient (FC)
    pub fc: Value,
    /// Nominal forward Early voltage (VAF)
    pub vaf: Value,
    /// Nominal reverse Early voltage (VAR)
    pub var: Value,
    /// VBIC 1.3 temperature coefficients of the forward/reverse Early voltages.
    tcvef: Value,
    tcver: Value,
    /// Legacy aggregate base resistance
    pub rb: Value,
    /// Legacy aggregate collector resistance
    pub rc: Value,
    /// Emitter resistance
    pub re: Value,
    /// Extrinsic base resistance (RBX)
    pub rbx: Value,
    /// Intrinsic base resistance (RBI); for a varying GP base branch this
    /// is its positive predictor scale, while RB/RBM determine conductance.
    pub rbi: Value,
    /// Base current at which the intrinsic legacy GP base resistance is
    /// reduced to one half (IRB/JRB/IOB).
    pub irb: Value,
    /// Extrinsic collector resistance (RCX)
    pub rcx: Value,
    /// Intrinsic collector resistance (RCI)
    pub rci: Value,
    /// Substrate resistance (RS)
    pub rs: Value,
    /// Parasitic base resistance (RBP)
    pub rbp: Value,
    /// Epi drift saturation voltage (VO)
    pub vo: Value,
    /// Epi doping parameter (GAMM)
    pub gamm: Value,
    /// High-current collector resistance factor (HRCF)
    pub hrcf: Value,
    /// B-C weak avalanche parameter 1 (AVC1)
    pub avc1: Value,
    /// B-C weak avalanche parameter 2 (AVC2)
    pub avc2: Value,
    /// Temperature exponent of AVC2 (TAVC)
    pub tavc: Value,
    /// Temperature exponent of IS (XIS)
    pub xis: Value,
    /// Temperature exponent of IBEI/IBCI (XII)
    pub xii: Value,
    /// Temperature exponent of IBEN/IBCN (XIN)
    pub xin: Value,
    /// Temperature exponent of ISRR (XISR)
    pub xisr: Value,
    /// Temperature exponent of emitter resistance (XRE)
    pub xre: Value,
    /// Temperature exponent of intrinsic base resistance (XRBI)
    pub xrbi: Value,
    /// Temperature exponent of intrinsic collector resistance (XRCI)
    pub xrci: Value,
    /// Temperature exponent of substrate resistance (XRS)
    pub xrs: Value,
    /// Temperature exponent of epi drift saturation voltage (XVO)
    pub xvo: Value,
    /// Temperature exponent of parasitic base resistance (XRBP)
    pub xrbp: Value,
    /// Temperature exponent of forward emission coefficients NF/NR (TNF)
    pub tnf: Value,
    /// Temperature exponent of forward knee current IKF (XIKF)
    pub xikf: Value,
    /// Temperature exponent of extrinsic collector resistance (XRCX)
    pub xrcx: Value,
    /// Temperature exponent of extrinsic base resistance (XRBX)
    pub xrbx: Value,
    /// Activation energy for IS (EA)
    pub ea: Value,
    /// Activation energy for IBEI (EAIE)
    pub eaie: Value,
    /// Activation energy for IBCI (EAIC)
    pub eaic: Value,
    /// Activation energy for IBCIP (EAIS)
    pub eais: Value,
    /// Activation energy for IBEN (EANE)
    pub eane: Value,
    /// Activation energy for IBCN (EANC)
    pub eanc: Value,
    /// Activation energy for IBCNP (EANS)
    pub eans: Value,
    /// Delta activation energy for ISRR (DEAR)
    pub dear: Value,
    /// Activation energy for ISP (EAP)
    pub eap: Value,

    // Gummel-Poon charge model parameters
    /// Zero-bias B-E junction capacitance (CJE)
    pub cje: Value,
    /// Forward-bias smoothing coefficient for intrinsic B-E depletion charge (AJE)
    pub aje: Value,
    /// B-E built-in potential (VJE)
    pub mje: Value,
    /// Zero-bias B-C junction capacitance (CJC)
    pub cjc: Value,
    /// Fraction of CJC assigned to the internal B-C junction (XCJC)
    pub xcjc: Value,
    /// Zero-bias collector-substrate capacitance (CJCP)
    pub cjcp: Value,
    /// Zero-bias extrinsic B-C capacitance (CJEP)
    pub cjep: Value,
    /// Extrinsic B-E overlap capacitance (CBEO)
    pub cbeo: Value,
    /// Extrinsic B-C overlap capacitance (CBCO)
    pub cbco: Value,
    /// Epi charge parameter (QCO)
    pub qco: Value,
    /// Fixed collector-substrate capacitance (CCSO)
    pub ccso: Value,
    /// Collector-substrate built-in potential (PS)
    pub ps: Value,
    /// Collector-substrate grading coefficient (MS)
    pub ms: Value,
    /// Collector-substrate smoothing coefficient (AJS)
    pub ajs: Value,
    /// Portion of intrinsic B-E depletion charge assigned to Vbei (WBE)
    pub wbe: Value,
    /// VBIC13 reverse B-E breakdown voltage at active temperature (VBBE_T).
    pub vbbe: Value,
    /// VBIC13 reverse B-E breakdown emission coefficient at active temperature (NBBE_T).
    pub nbbe: Value,
    /// Active VBIC13 reverse B-E breakdown current after instance scaling (IBBE).
    pub ibbe: Value,
    /// VBIC13 reverse B-E breakdown equilibrium exponential, recomputed from VBBE/NBBE/Vt.
    pub ebbe: Value,
    /// First-order temperature coefficient for VBBE (TVBBE1).
    pub tvbbe1: Value,
    /// Second-order temperature coefficient for VBBE (TVBBE2).
    pub tvbbe2: Value,
    /// Temperature coefficient for NBBE (TNBBE).
    pub tnbbe: Value,
    /// Circuit-level junction GMIN (ngspice `CKTgmin`): every nonlinear
    /// branch carries a `gmin` parallel in ngspice's bjt/vbic loads, and
    /// gmin stepping ramps this value through the device equations, not
    /// just the matrix diagonal.
    pub junction_gmin: Value,
    /// Explicit Xyce VBIC model-card GMIN override.
    ///
    /// Xyce's generated VBIC 1.3 model uses the device-option GMIN only when
    /// the model card omits `GMIN`; an authored value (including zero) owns
    /// the six nonlinear shunt branches instead.  Keep the override distinct
    /// from `junction_gmin`, which is updated by the engine's continuation
    /// machinery and remains the ngspice/legacy-BJT contract.
    pub vbic_model_gmin: Option<Value>,
    /// Forward-bias smoothing coefficient for B-C depletion charge (AJC)
    pub ajc: Value,
    /// B-C grading coefficient (MJC)
    pub mjc: Value,
    /// Forward transit time (TF)
    pub tf: Value,
    /// Base-width modulation factor for TF (QTF)
    pub qtf: Value,
    /// Bias dependence coefficient for TF (XTF)
    pub xtf: Value,
    /// Voltage giving VBC dependence of TF (VTF)
    pub vtf: Value,
    /// High-current dependence of TF (ITF)
    pub itf: Value,
    /// Reverse transit time (TR)
    pub tr: Value,
    /// Forward excess-phase delay time (TD)
    pub td: Value,
    /// Thermal resistance (RTH)
    pub rth: Value,
    /// Thermal capacitance (CTH)
    pub cth: Value,
    /// VBIC self-heating selector (SELFT): 0 disables internal thermal state, 1 enables it.
    pub selft: Value,
    /// Whether SELFT was explicitly provided in model parameters.
    selft_given: bool,
    /// Knee current for high-level injection (IKF)
    pub ikf: Value,
    /// Reverse knee current (IKR)
    pub ikr: Value,
    /// Selects the SGP high-current qb formulation (QBM)
    pub qbm: Value,
    /// High-current beta roll-off exponent (NKF)
    pub nkf: Value,
    /// Whether NK/NKF was explicitly provided on the model card.
    nkf_given: bool,
    /// Reverse transport scale factor (ISRR in VBIC)
    pub isrr: Value,
    /// Parasitic transport saturation current (ISP)
    pub isp: Value,
    /// Portion of parasitic transport current driven by Vbep (WSP)
    pub wsp: Value,
    /// Parasitic forward emission coefficient (NFP)
    pub nfp: Value,
    /// Nominal parasitic knee current (IKP), before AREA/M scaling
    pub ikp: Value,
    /// Ideal parasitic B-E saturation current (IBEIP)
    pub ibeip: Value,
    /// Non-ideal parasitic B-E saturation current (IBENP)
    pub ibenp: Value,
    /// Ideal parasitic B-C saturation current (IBCIP)
    pub ibcip: Value,
    /// Non-ideal parasitic B-C saturation current (IBCNP)
    pub ibcnp: Value,
    /// Ideal parasitic B-C emission coefficient (NCIP)
    pub ncip: Value,
    /// Non-ideal parasitic B-C emission coefficient (NCNP)
    pub ncnp: Value,
    /// Instance area factor
    pub area: Value,
    /// Optional junction geometry and current controls for ngspice GP devices.
    /// Omitted factors track AREA at each temperature/instance refresh.
    legacy_junction_params: Option<Box<LegacyJunctionParameters>>,
    /// Instance multiplicity factor
    pub m: Value,
    /// Instance OFF flag used for operating-point startup seeding.
    initial_off: bool,
    /// Instance `IC=VBE,VCE` components, each given independently.
    ///
    /// ngspice keeps `BJTicVBEGiven`/`BJTicVCEGiven` apart (`bjt/bjtparam.c:57`)
    /// and fills whichever the deck omitted from the node solution in
    /// `BJTgetic` (`bjt/bjtgetic.c`), so an `IC=` naming only `VBE` leaves
    /// `VCE` at the circuit's own value.
    initial_condition_vbe: Option<Value>,
    initial_condition_vce: Option<Value>,
    /// Flicker noise coefficient (KF)
    pub kf: Value,
    /// Flicker noise current exponent (AF)
    pub af: Value,
    /// Flicker noise frequency exponent (EF)
    pub ef: Value,
    /// Thermal-noise temperature offset in kelvin (ngspice `dtemp`
    /// semantics for the parasitic-resistance thermal sources).
    pub noise_temperature_offset: Value,
    /// VBIC base-emitter flicker noise coefficient (KFN)
    pub kfn: Value,
    /// VBIC base-emitter flicker noise current exponent (AFN)
    pub afn: Value,
    /// VBIC base-emitter flicker noise frequency exponent (BFN)
    pub bfn: Value,
    /// Active ideal base-emitter saturation current.
    ibei: Value,
    /// Active non-ideal base-emitter saturation current.
    iben: Value,
    /// Active ideal base-collector saturation current.
    ibci: Value,
    /// Active non-ideal base-collector saturation current.
    ibcn: Value,
    /// Emission coefficient for ideal BE base current branch.
    nei: Value,
    /// Emission coefficient for non-ideal BE base current branch.
    nen: Value,
    /// Emission coefficient for ideal BC base current branch.
    nci: Value,
    /// Emission coefficient for non-ideal BC base current branch.
    ncn: Value,
    /// Nominal forward emission coefficient before temperature scaling.
    nf_nominal: Value,
    /// Nominal reverse emission coefficient before temperature scaling.
    nr_nominal: Value,

    /// Nominal saturation current before area/multiplicity and temp scaling
    is_nominal: Value,
    /// Nominal B-E built-in potential before temperature scaling.
    vje_nominal: Value,
    /// Nominal B-C built-in potential before temperature scaling.
    vjc_nominal: Value,
    /// Nominal emitter resistance before temperature scaling.
    re_nominal: Value,
    /// Nominal extrinsic base resistance before temperature scaling.
    rbx_nominal: Value,
    /// Nominal intrinsic base resistance before temperature scaling.
    rbi_nominal: Value,
    /// Nominal legacy GP base-current half-resistance current.
    irb_nominal: Value,
    /// Nominal extrinsic collector resistance before temperature scaling.
    rcx_nominal: Value,
    /// Nominal intrinsic collector resistance before temperature scaling.
    rci_nominal: Value,
    /// Nominal epi drift saturation voltage before temperature scaling.
    vo_nominal: Value,
    /// Nominal epi doping parameter before temperature scaling.
    gamm_nominal: Value,
    /// Nominal zero-bias B-E capacitance before area/multiplicity scaling
    cje_nominal: Value,
    /// Nominal zero-bias B-C capacitance before area/multiplicity scaling
    cjc_nominal: Value,
    /// Nominal zero-bias collector-substrate capacitance before scaling
    cjcp_nominal: Value,
    /// Nominal zero-bias extrinsic B-C capacitance before scaling.
    cjep_nominal: Value,
    /// Nominal extrinsic B-E overlap capacitance before scaling.
    cbeo_nominal: Value,
    /// Nominal extrinsic B-C overlap capacitance before scaling.
    cbco_nominal: Value,
    /// Nominal epi charge parameter before scaling.
    qco_nominal: Value,
    /// Nominal fixed collector-substrate capacitance before scaling.
    ccso_nominal: Value,
    /// Nominal collector-substrate built-in potential before temperature scaling.
    ps_nominal: Value,
    /// Nominal forward high-injection knee current before scaling
    ikf_nominal: Value,
    /// Nominal reverse high-injection knee current before scaling
    ikr_nominal: Value,
    /// Nominal reverse transport scale factor before temperature scaling.
    isrr_nominal: Value,
    /// Nominal ideal base-emitter saturation current before scaling.
    ibei_nominal: Value,
    /// Nominal non-ideal base-emitter saturation current before scaling.
    iben_nominal: Value,
    /// Nominal ideal base-collector saturation current before scaling.
    ibci_nominal: Value,
    /// Nominal non-ideal base-collector saturation current before scaling.
    ibcn_nominal: Value,
    /// Nominal VBIC13 reverse B-E breakdown voltage before temperature scaling.
    vbbe_nominal: Value,
    /// Nominal VBIC13 reverse B-E breakdown emission coefficient before temperature scaling.
    nbbe_nominal: Value,
    /// Nominal VBIC13 reverse B-E breakdown current before instance scaling.
    ibbe_nominal: Value,
    /// Nominal parasitic transport saturation current before scaling.
    isp_nominal: Value,
    /// Nominal ideal parasitic B-E saturation current before scaling.
    ibeip_nominal: Value,
    /// Nominal non-ideal parasitic B-E saturation current before scaling.
    ibenp_nominal: Value,
    /// Nominal ideal parasitic B-C saturation current before scaling.
    ibcip_nominal: Value,
    /// Nominal non-ideal parasitic B-C saturation current before scaling.
    ibcnp_nominal: Value,
    /// Nominal substrate resistance before temperature scaling.
    rs_nominal: Value,
    /// Nominal parasitic base resistance before temperature scaling.
    rbp_nominal: Value,
    /// Nominal weak avalanche parameter 2 before temperature scaling.
    avc2_nominal: Value,
    /// VBIC 1.3 extrinsic base-collector avalanche parameters.
    avcx1: Value,
    avcx2_nominal: Value,
    avcx2: Value,
    tavcx: Value,
    mcx: Value,
    /// VBIC 1.3 reach-through voltage, beyond which the intrinsic and
    /// parasitic B-C depletion capacitances stay constant (0 = off).
    vrt: Value,
    /// VBIC 1.3 smoothing of the reach-through transition (AJC > 0 only).
    art: Value,
    /// VBIC 1.3 quasi-neutral base recombination share of IBEI.
    qnibeir: Value,
    /// VBIC 1.3 SiGe base current kink: Vbci reference voltage (0 = off),
    /// reference current, exponent and current factor. The two currents
    /// carry the instance scale once temperature-mapped.
    vpte: Value,
    ibk0_nominal: Value,
    ibk0: Value,
    abk: Value,
    bbk_nominal: Value,
    bbk: Value,
    /// General exponential transition value for VBIC 1.3.
    vbic_maxexp: Value,
    vbic_model_pnjmaxi: Option<Value>,
    vbic_global_pnjmaxi: Value,
    vbic_junction_limits: VbicJunctionLimits,
    /// Nominal thermal resistance before multiplicity scaling.
    rth_nominal: Value,
    /// VBIC 1.3 thermal-resistance temperature coefficient (1/K).
    tcrth: Value,
    /// VBIC 1.3 exponential temperature-limit parameters (Celsius).
    tminclip: Value,
    tmaxclip: Value,
    /// VBIC 1.3 ambient-temperature range (Celsius), outside which the
    /// model warns without changing its result.
    tmin: Value,
    tmax: Value,
    /// Nominal thermal capacitance before multiplicity scaling.
    cth_nominal: Value,
    /// Optional per-instance absolute temperature override (K)
    instance_temp: Option<Value>,
    /// Optional per-instance temperature delta (K)
    instance_dtemp: Value,

    // Operating point values (for linearization)
    vbe: Value,
    vbc: Value,
    vcx: Value,
    vbi: Value,
    vci: Value,
    vbx: Value,
    vei: Value,
    vbp: Value,
    vsi: Value,
    vrth: Value,
    /// Excess-phase network states read from the MNA solution (TD > 0 only).
    vxf1: Value,
    vxf2: Value,
    vc_ext: Value,
    vb_ext: Value,
    ve_ext: Value,
    vs_ext: Value,
    /// External-terminal voltages consistent with the state the cached
    /// linearization and currents were evaluated at. Equal to the raw
    /// solution biases except on iterates where the legacy per-iterate
    /// junction limiter engaged: the companion then anchors at the limited
    /// point (ngspice's `ceqbe` uses the limited junction voltages).
    eval_anchor: [Value; EXTERNAL_DIM],
    /// The last legacy update's pnjlim materially replaced a junction
    /// voltage. ngspice sets `CKTnoncon` for this, forcing another Newton
    /// iteration: the limited companion intentionally disagrees with the
    /// raw solution, so convergence and residual acceptance must wait until
    /// the limiter disengages.
    legacy_junction_limited: bool,
    /// No matrix load and no second `update` has seen the iterate the last
    /// legacy `update` limited yet.
    legacy_update_open: Cell<bool>,
    /// The next legacy load is the operating point's MODEINITJCT load: the
    /// first of a freshly built instance, or the first after
    /// [`Self::reset_legacy_operating_point_history`]. A load that only lacks
    /// a cached linearization, such as the first after a GMIN change, is not:
    /// it limits against the previous iterate.
    legacy_initial_junction_pending: bool,
    ic: Value,
    ib: Value,
    ie: Value,
    isub: Value,
    intrinsic_linearization: BjtLinearization,

    // Previous iteration values (for convergence)
    vbe_prev: Value,
    vbc_prev: Value,
    vcx_prev: Value,
    vbi_prev: Value,
    vci_prev: Value,
    vbx_prev: Value,
    vei_prev: Value,
    vbp_prev: Value,
    vsi_prev: Value,
    vrth_prev: Value,
    ic_prev: Value,
    ib_prev: Value,
    ie_prev: Value,
    isub_prev: Value,
    intrinsic_linearization_prev: BjtLinearization,

    /// Pre-computed matrix indices for O(1) stamping
    pub indices: BjtIndices,
    reduced_linearization_cache: Cell<BjtReducedLinearization>,
    reduced_linearization_cache_valid: Cell<bool>,
    previous_reduced_linearization: BjtReducedLinearization,
    previous_reduced_linearization_valid: bool,
    charge_snapshot_cache: Cell<BjtChargeSnapshot>,
    charge_snapshot_cache_valid: Cell<bool>,
    /// Static linearization at the limited MNA bias, written by
    /// `update_mna` and consumed by the promoted stamp paths.
    mna_eval: Option<EvaluatedBjtState>,
    /// The terminal rows of `mna_eval`, when `update_mna` set both. Every
    /// other path that gives `mna_eval` an evaluation clears them, and the
    /// stamp then sums the rows itself; with no evaluation nothing reads them.
    mna_terminal_rows: MnaTerminalRows,
    mna_rbi_current: Value,
    /// Solution-vector bias `update_mna` last limited: the four terminal
    /// voltages followed by all ten raw internal state values. Re-limiting
    /// the same candidate would advance the pnjlim history twice for one
    /// Newton iterate, so the promoted update reuses its evaluation until
    /// stamping consumes it. The next iterate may have identical voltages
    /// while still needing to advance the limiter toward that candidate.
    mna_limited_from: Cell<Option<[Value; EXTERNAL_DIM + BJT_INTERNAL_STATE_DIM]>>,
    /// Whether `mna_eval` is the model evaluated at exactly the bias the
    /// state holds (`eval_anchor`, the internal voltages and the RBI branch
    /// current) under the junction GMIN in force: an evaluation of that bias
    /// would reproduce it bit for bit.
    mna_eval_at_state: bool,
    /// Whether a promoted instance still owes vbicload.c's MODEINITJCT load.
    /// Set until the first limited evaluation, which is the only one with no
    /// previous iterate to limit against.
    vbic_startup_load_pending: bool,
    /// The parasitic drops the cached evaluation's power sum is expanded
    /// about, when they are not the evaluated state's own: the solution's
    /// drops for a limited load, zero for the MODEINITJCT one.
    mna_dissipation_drops: Option<[Value; VBIC_PARASITIC_DROP_DIM]>,
    /// Excess-phase algebraic rows (delta-iciei, ixf1, ixf2) at the limited
    /// MNA bias (TD > 0 only).
    mna_delay_branches: [BjtCurrentBranch; VBIC_DELAY_BRANCH_COUNT],
    /// Excess-phase correction to the thermal power row (TD > 0 with
    /// self-heating only).
    mna_delay_thermal: BjtCurrentBranch,
    /// Dynamic charge branches at the limited MNA bias, computed on demand
    /// for the transient companion and AC passes.
    mna_charge_cache: [BjtChargeBranch; BJT_DYNAMIC_CHARGE_COUNT],
    mna_charge_cache_valid: Cell<bool>,
    thermal_variant_cache: RefCell<Vec<(BjtThermalVariantKey, Box<Bjt>)>>,
}

impl Bjt {
    const VBIC_CONVERGENCE_BRANCH_COUNT: usize = 11;
    const THERMAL_VARIANT_CACHE_CAPACITY: usize = 4;

    #[inline]
    fn checkpoint_extend_matrix<const ROWS: usize, const COLS: usize>(
        values: &mut Vec<Value>,
        matrix: &[[Value; COLS]; ROWS],
    ) {
        values.extend(matrix.iter().flat_map(|row| row.iter()).copied());
    }

    #[inline]
    fn checkpoint_take_array<const N: usize>(values: &[Value], cursor: &mut usize) -> [Value; N] {
        let end = *cursor + N;
        let result = values[*cursor..end]
            .try_into()
            .expect("validated BJT checkpoint array shape");
        *cursor = end;
        result
    }

    #[inline]
    fn checkpoint_take_matrix<const ROWS: usize, const COLS: usize>(
        values: &[Value],
        cursor: &mut usize,
    ) -> [[Value; COLS]; ROWS] {
        std::array::from_fn(|_| Self::checkpoint_take_array(values, cursor))
    }

    #[inline]
    fn checkpoint_push_linearization(values: &mut Vec<Value>, state: BjtLinearization) {
        values.extend([
            state.ic,
            state.ib,
            state.dic_dvbe,
            state.dic_dvbc,
            state.dic_dvrth,
            state.dib_dvbe,
            state.dib_dvbc,
            state.dib_dvrth,
            state.qb,
            state.dqb_dvbe,
            state.dqb_dvbc,
            state.dqb_dvrth,
        ]);
    }

    #[inline]
    fn checkpoint_take_linearization(values: &[Value], cursor: &mut usize) -> BjtLinearization {
        let value = Self::checkpoint_take_array::<12>(values, cursor);
        BjtLinearization {
            ic: value[0],
            ib: value[1],
            dic_dvbe: value[2],
            dic_dvbc: value[3],
            dic_dvrth: value[4],
            dib_dvbe: value[5],
            dib_dvbc: value[6],
            dib_dvrth: value[7],
            qb: value[8],
            dqb_dvbe: value[9],
            dqb_dvbc: value[10],
            dqb_dvrth: value[11],
        }
    }

    fn checkpoint_push_reduced(values: &mut Vec<Value>, state: BjtReducedLinearization) {
        values.extend(state.internal_voltages);
        values.extend(state.external_voltages);
        Self::checkpoint_extend_matrix(values, &state.g_ii);
        Self::checkpoint_extend_matrix(values, &state.g_ie);
        Self::checkpoint_extend_matrix(values, &state.g_ei);
        Self::checkpoint_extend_matrix(values, &state.g_ee);
        Self::checkpoint_extend_matrix(values, &state.g_reduced);
        values.extend(state.z_i_static);
        values.extend(state.z_e_static);
    }

    fn checkpoint_take_reduced(values: &[Value], cursor: &mut usize) -> BjtReducedLinearization {
        BjtReducedLinearization {
            internal_voltages: Self::checkpoint_take_array(values, cursor),
            external_voltages: Self::checkpoint_take_array(values, cursor),
            g_ii: Self::checkpoint_take_matrix(values, cursor),
            g_ie: Self::checkpoint_take_matrix(values, cursor),
            g_ei: Self::checkpoint_take_matrix(values, cursor),
            g_ee: Self::checkpoint_take_matrix(values, cursor),
            g_reduced: Self::checkpoint_take_matrix(values, cursor),
            z_i_static: Self::checkpoint_take_array(values, cursor),
            z_e_static: Self::checkpoint_take_array(values, cursor),
            // Only the legacy GP runtime is admitted. Its reduced cache never
            // owns the VBIC-only dynamic input bundle.
            cached_dynamic_inputs: None,
        }
    }

    fn checkpoint_push_dynamic_reduction(values: &mut Vec<Value>, state: BjtDynamicReduction) {
        values.extend(state.internal_voltages);
        values.extend(state.external_voltages);
        Self::checkpoint_extend_matrix(values, &state.g_ii);
        Self::checkpoint_extend_matrix(values, &state.g_ie);
        Self::checkpoint_extend_matrix(values, &state.g_ei);
        Self::checkpoint_extend_matrix(values, &state.g_ee);
        Self::checkpoint_extend_matrix(values, &state.g_reduced);
        values.extend(state.z_i_static);
        values.extend(state.z_e_static);
    }

    fn checkpoint_take_dynamic_reduction(
        values: &[Value],
        cursor: &mut usize,
    ) -> BjtDynamicReduction {
        BjtDynamicReduction {
            internal_voltages: Self::checkpoint_take_array(values, cursor),
            external_voltages: Self::checkpoint_take_array(values, cursor),
            g_ii: Self::checkpoint_take_matrix(values, cursor),
            g_ie: Self::checkpoint_take_matrix(values, cursor),
            g_ei: Self::checkpoint_take_matrix(values, cursor),
            g_ee: Self::checkpoint_take_matrix(values, cursor),
            g_reduced: Self::checkpoint_take_matrix(values, cursor),
            z_i_static: Self::checkpoint_take_array(values, cursor),
            z_e_static: Self::checkpoint_take_array(values, cursor),
            // The admitted legacy runtime never consumes these VBIC-only
            // lanes. They are deliberately omitted from the stable wire image
            // and reconstructed in their one canonical state.
            vbic_transport: TransportChargeState::default(),
            vbic_d_itzf_d_vrth: 0.0,
        }
    }

    #[inline]
    fn checkpoint_endpoint_value(endpoint: Option<usize>) -> Value {
        endpoint.map_or(-1.0, |index| index as Value)
    }

    fn checkpoint_push_charge_branch(values: &mut Vec<Value>, branch: BjtChargeBranch) {
        values.push(branch.charge);
        values.extend(branch.d_internal);
        values.extend(branch.d_external);
        values.extend([
            Self::checkpoint_endpoint_value(branch.pos_internal),
            Self::checkpoint_endpoint_value(branch.neg_internal),
            Self::checkpoint_endpoint_value(branch.pos_external),
            Self::checkpoint_endpoint_value(branch.neg_external),
        ]);
    }

    fn checkpoint_decode_endpoint(value: Value, dimension: usize) -> Option<usize> {
        if value < 0.0 {
            None
        } else {
            Some(value as usize).filter(|index| *index < dimension)
        }
    }

    fn checkpoint_take_charge_branch(values: &[Value], cursor: &mut usize) -> BjtChargeBranch {
        let charge = values[*cursor];
        *cursor += 1;
        let d_internal = Self::checkpoint_take_array(values, cursor);
        let d_external = Self::checkpoint_take_array(values, cursor);
        let endpoints = Self::checkpoint_take_array::<4>(values, cursor);
        BjtChargeBranch {
            charge,
            d_internal,
            d_external,
            pos_internal: Self::checkpoint_decode_endpoint(endpoints[0], BJT_INTERNAL_STATE_DIM),
            neg_internal: Self::checkpoint_decode_endpoint(endpoints[1], BJT_INTERNAL_STATE_DIM),
            pos_external: Self::checkpoint_decode_endpoint(endpoints[2], EXTERNAL_DIM),
            neg_external: Self::checkpoint_decode_endpoint(endpoints[3], EXTERNAL_DIM),
        }
    }

    #[inline]
    fn legacy_charge_snapshot_private_state_is_canonical(snapshot: &BjtChargeSnapshot) -> bool {
        Self::legacy_dynamic_reduction_private_state_is_canonical(&snapshot.reduction)
    }

    #[inline]
    fn legacy_dynamic_reduction_private_state_is_canonical(
        reduction: &BjtDynamicReduction,
    ) -> bool {
        let transport = reduction.vbic_transport;
        [
            transport.q1,
            transport.qb,
            transport.ifi,
            transport.iri,
            transport.gfi,
            transport.gri,
            transport.dq1_dvbe_eff,
            transport.dq1_dvbc_eff,
            transport.itzf,
            transport.itzr,
            transport.dqb_dvbe_eff,
            transport.dqb_dvbc_eff,
            transport.ditzf_dvbe_eff,
            transport.ditzf_dvbc_eff,
            transport.ditzr_dvbe_eff,
            transport.ditzr_dvbc_eff,
            reduction.vbic_d_itzf_d_vrth,
        ]
        .iter()
        .all(|value| value.to_bits() == 0.0_f64.to_bits())
    }

    fn validate_charge_snapshot_checkpoint_values(
        &self,
        values: &[Value],
        reduction_start: usize,
        require_canonical_topology: bool,
    ) -> Result<(), String> {
        let endpoint_start = reduction_start + BJT_DYNAMIC_REDUCTION_CHECKPOINT_VALUE_COUNT;
        let mut reduction_cursor = reduction_start;
        let reduction = Self::checkpoint_take_dynamic_reduction(values, &mut reduction_cursor);
        debug_assert_eq!(reduction_cursor, endpoint_start);
        let canonical_charge_branches = if require_canonical_topology {
            Some(self.legacy_dynamic_charge_branches(
                reduction.external_voltages,
                reduction.internal_voltages,
            ))
        } else {
            None
        };

        let mut cursor = endpoint_start;
        for branch in 0..BJT_DYNAMIC_CHARGE_COUNT {
            cursor += 1 + BJT_INTERNAL_STATE_DIM + EXTERNAL_DIM;
            let endpoints = &values[cursor..cursor + 4];
            let dimensions = [
                BJT_INTERNAL_STATE_DIM,
                BJT_INTERNAL_STATE_DIM,
                EXTERNAL_DIM,
                EXTERNAL_DIM,
            ];
            for (lane, (&endpoint, &dimension)) in
                endpoints.iter().zip(dimensions.iter()).enumerate()
            {
                let absent = endpoint.to_bits() == (-1.0_f64).to_bits();
                let present =
                    endpoint >= 0.0 && endpoint.fract() == 0.0 && endpoint < dimension as Value;
                if !absent && !present {
                    return Err(format!(
                        "BJT '{}' charge branch {branch} endpoint {lane} is outside its runtime topology",
                        self.name
                    ));
                }
            }
            if (endpoints[0] >= 0.0 && endpoints[2] >= 0.0)
                || (endpoints[1] >= 0.0 && endpoints[3] >= 0.0)
            {
                return Err(format!(
                    "BJT '{}' charge branch {branch} checkpoint selects both internal and external endpoints",
                    self.name
                ));
            }
            if let Some(canonical_charge_branches) = canonical_charge_branches.as_ref() {
                let canonical = canonical_charge_branches[branch];
                let canonical_endpoints = [
                    Self::checkpoint_endpoint_value(canonical.pos_internal),
                    Self::checkpoint_endpoint_value(canonical.neg_internal),
                    Self::checkpoint_endpoint_value(canonical.pos_external),
                    Self::checkpoint_endpoint_value(canonical.neg_external),
                ];
                if endpoints
                    .iter()
                    .zip(canonical_endpoints)
                    .any(|(captured, expected)| captured.to_bits() != expected.to_bits())
                {
                    return Err(format!(
                        "BJT '{}' charge branch {branch} endpoint pattern does not match the live legacy-GP topology",
                        self.name
                    ));
                }
            }
            cursor += 4;
        }
        debug_assert_eq!(
            cursor,
            reduction_start + BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT
        );
        Ok(())
    }

    /// Guard the private-reduction layout; promoted BJT states use their own image.
    fn accepted_nonlinear_checkpoint_runtime(&self) -> Result<(), String> {
        if self.charge_model == BjtChargeModel::LegacyGummelPoon && !self.mna_promoted {
            return Ok(());
        }
        let runtime = if self.mna_promoted {
            "promoted BJT"
        } else {
            "reduced VBIC"
        };
        Err(format!(
            "BJT '{}': {runtime} private/reduced state is not checkpointable with the legacy Gummel-Poon layout",
            self.name
        ))
    }

    /// Encode an engine-owned accepted charge snapshot without retaining a
    /// cloned device or any static model/topology data.
    #[doc(hidden)]
    pub fn encode_accepted_charge_snapshot_checkpoint(
        &self,
        snapshot: &BjtChargeSnapshot,
    ) -> Result<AcceptedBjtChargeSnapshotCheckpoint, String> {
        self.accepted_nonlinear_checkpoint_runtime()?;
        if !Self::legacy_charge_snapshot_private_state_is_canonical(snapshot) {
            return Err(format!(
                "BJT '{}' legacy charge snapshot contains non-canonical VBIC-only state",
                self.name
            ));
        }

        let mut state_values = Vec::with_capacity(BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT);
        Self::checkpoint_push_dynamic_reduction(&mut state_values, snapshot.reduction);
        for branch in snapshot.branches {
            Self::checkpoint_push_charge_branch(&mut state_values, branch);
        }
        debug_assert_eq!(
            state_values.len(),
            BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT
        );
        let checkpoint = AcceptedBjtChargeSnapshotCheckpoint { state_values };
        self.validate_accepted_charge_snapshot_checkpoint(&checkpoint)?;
        Ok(checkpoint)
    }

    /// Validate a charge-snapshot image against this elaborated BJT before it
    /// can become transient runtime state.
    #[doc(hidden)]
    pub fn validate_accepted_charge_snapshot_checkpoint(
        &self,
        checkpoint: &AcceptedBjtChargeSnapshotCheckpoint,
    ) -> Result<(), String> {
        self.accepted_nonlinear_checkpoint_runtime()?;
        if checkpoint.state_values.len() != BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT {
            return Err(format!(
                "BJT '{}' accepted charge snapshot shape mismatch: captured {} values, runtime requires {}",
                self.name,
                checkpoint.state_values.len(),
                BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT
            ));
        }
        if checkpoint
            .state_values
            .iter()
            .any(|value| !value.is_finite())
        {
            return Err(format!(
                "BJT '{}' accepted charge snapshot contains a non-finite value",
                self.name
            ));
        }
        self.validate_charge_snapshot_checkpoint_values(&checkpoint.state_values, 0, true)
    }

    /// Decode a previously validated legacy-GP charge snapshot. This does not
    /// mutate the device; callers may finish validating an aggregate before
    /// replacing any engine-owned history/cache.
    #[doc(hidden)]
    pub fn decode_accepted_charge_snapshot_checkpoint(
        &self,
        checkpoint: &AcceptedBjtChargeSnapshotCheckpoint,
    ) -> Result<BjtChargeSnapshot, String> {
        self.validate_accepted_charge_snapshot_checkpoint(checkpoint)?;
        let mut cursor = 0;
        let reduction =
            Self::checkpoint_take_dynamic_reduction(&checkpoint.state_values, &mut cursor);
        let branches = std::array::from_fn(|_| {
            Self::checkpoint_take_charge_branch(&checkpoint.state_values, &mut cursor)
        });
        debug_assert_eq!(cursor, checkpoint.state_values.len());
        Ok(BjtChargeSnapshot {
            reduction,
            branches,
        })
    }

    fn checkpoint_push_evaluation_state(&self, values: &mut Vec<Value>) {
        values.extend([
            self.vbe,
            self.vbc,
            self.vcx,
            self.vbi,
            self.vci,
            self.vbx,
            self.vei,
            self.vbp,
            self.vsi,
            self.vrth,
            self.vxf1,
            self.vxf2,
            self.vc_ext,
            self.vb_ext,
            self.ve_ext,
            self.vs_ext,
        ]);
        values.extend(self.eval_anchor);
        values.extend([self.ic, self.ib, self.ie, self.isub]);
        Self::checkpoint_push_linearization(values, self.intrinsic_linearization);
        values.extend([
            self.vbe_prev,
            self.vbc_prev,
            self.vcx_prev,
            self.vbi_prev,
            self.vci_prev,
            self.vbx_prev,
            self.vei_prev,
            self.vbp_prev,
            self.vsi_prev,
            self.vrth_prev,
        ]);
        values.extend([self.ic_prev, self.ib_prev, self.ie_prev, self.isub_prev]);
        Self::checkpoint_push_linearization(values, self.intrinsic_linearization_prev);
    }

    fn checkpoint_restore_evaluation_state(&mut self, values: &[Value], cursor: &mut usize) {
        let evaluated = Self::checkpoint_take_array::<16>(values, cursor);
        [
            self.vbe,
            self.vbc,
            self.vcx,
            self.vbi,
            self.vci,
            self.vbx,
            self.vei,
            self.vbp,
            self.vsi,
            self.vrth,
            self.vxf1,
            self.vxf2,
            self.vc_ext,
            self.vb_ext,
            self.ve_ext,
            self.vs_ext,
        ] = evaluated;
        self.eval_anchor = Self::checkpoint_take_array(values, cursor);
        [self.ic, self.ib, self.ie, self.isub] = Self::checkpoint_take_array(values, cursor);
        self.intrinsic_linearization = Self::checkpoint_take_linearization(values, cursor);
        let previous = Self::checkpoint_take_array::<10>(values, cursor);
        [
            self.vbe_prev,
            self.vbc_prev,
            self.vcx_prev,
            self.vbi_prev,
            self.vci_prev,
            self.vbx_prev,
            self.vei_prev,
            self.vbp_prev,
            self.vsi_prev,
            self.vrth_prev,
        ] = previous;
        [self.ic_prev, self.ib_prev, self.ie_prev, self.isub_prev] =
            Self::checkpoint_take_array(values, cursor);
        self.intrinsic_linearization_prev = Self::checkpoint_take_linearization(values, cursor);
    }

    /// Capture accepted device evaluation state for private or promoted BJT models.
    #[doc(hidden)]
    pub fn accepted_nonlinear_checkpoint(&self) -> Result<AcceptedBjtNonlinearCheckpoint, String> {
        if self.mna_promoted {
            return self.capture_mna_checkpoint();
        }
        self.accepted_nonlinear_checkpoint_runtime()?;
        if self
            .reduced_linearization_cache
            .get()
            .cached_dynamic_inputs
            .is_some()
            || self
                .previous_reduced_linearization
                .cached_dynamic_inputs
                .is_some()
        {
            return Err(format!(
                "BJT '{}': legacy accepted nonlinear cache unexpectedly contains VBIC dynamic inputs",
                self.name
            ));
        }

        let mut values = Vec::with_capacity(BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT);
        self.checkpoint_push_evaluation_state(&mut values);
        Self::checkpoint_push_reduced(&mut values, self.reduced_linearization_cache.get());
        Self::checkpoint_push_reduced(&mut values, self.previous_reduced_linearization);
        let charge_snapshot = self.charge_snapshot_cache.get();
        if !Self::legacy_charge_snapshot_private_state_is_canonical(&charge_snapshot) {
            return Err(format!(
                "BJT '{}' legacy charge snapshot contains non-canonical VBIC-only state",
                self.name
            ));
        }
        Self::checkpoint_push_dynamic_reduction(&mut values, charge_snapshot.reduction);
        for branch in charge_snapshot.branches {
            Self::checkpoint_push_charge_branch(&mut values, branch);
        }
        debug_assert_eq!(values.len(), BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT);

        let checkpoint = AcceptedBjtNonlinearCheckpoint {
            instance_name: self.name.clone(),
            runtime_tag: BJT_ACCEPTED_NONLINEAR_RUNTIME_TAG.to_string(),
            legacy_junction_limited: self.legacy_junction_limited,
            reduced_linearization_valid: self.reduced_linearization_cache_valid.get(),
            previous_reduced_linearization_valid: self.previous_reduced_linearization_valid,
            charge_snapshot_valid: self.charge_snapshot_cache_valid.get(),
            state_values: values,
        };
        self.validate_accepted_nonlinear_checkpoint(&checkpoint)?;
        Ok(checkpoint)
    }

    /// Validate provenance and the complete fixed-shape numeric payload before
    /// a live device is mutated.
    #[doc(hidden)]
    pub fn validate_accepted_nonlinear_checkpoint(
        &self,
        checkpoint: &AcceptedBjtNonlinearCheckpoint,
    ) -> Result<(), String> {
        if self.mna_promoted {
            return self.validate_mna_checkpoint(checkpoint);
        }
        self.accepted_nonlinear_checkpoint_runtime()?;
        if checkpoint.instance_name != self.name {
            return Err(format!(
                "BJT instance name mismatch: captured '{}', circuit has '{}'",
                checkpoint.instance_name, self.name
            ));
        }
        if checkpoint.runtime_tag != BJT_ACCEPTED_NONLINEAR_RUNTIME_TAG {
            return Err(format!(
                "BJT '{}' runtime mismatch: captured '{}', runtime requires '{}'",
                self.name, checkpoint.runtime_tag, BJT_ACCEPTED_NONLINEAR_RUNTIME_TAG
            ));
        }
        if checkpoint.state_values.len() != BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT {
            return Err(format!(
                "BJT '{}' accepted nonlinear state shape mismatch: captured {} values, runtime requires {}",
                self.name,
                checkpoint.state_values.len(),
                BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT
            ));
        }
        if checkpoint
            .state_values
            .iter()
            .any(|value| !value.is_finite())
        {
            return Err(format!(
                "BJT '{}' accepted nonlinear checkpoint contains a non-finite value",
                self.name
            ));
        }

        let reduction_start =
            BJT_ACCEPTED_SCALAR_VALUE_COUNT + 2 * BJT_REDUCED_CHECKPOINT_VALUE_COUNT;
        self.validate_charge_snapshot_checkpoint_values(
            &checkpoint.state_values,
            reduction_start,
            checkpoint.charge_snapshot_valid,
        )
    }

    /// Restore accepted state into the existing elaborated device. Static
    /// model/topology/linkage fields are deliberately untouched.
    #[doc(hidden)]
    pub fn restore_accepted_nonlinear_checkpoint(
        &mut self,
        checkpoint: &AcceptedBjtNonlinearCheckpoint,
    ) -> Result<(), String> {
        self.validate_accepted_nonlinear_checkpoint(checkpoint)?;
        // An accepted transient state lies past the operating point.
        self.legacy_initial_junction_pending = false;
        if self.mna_promoted {
            self.restore_mna_checkpoint(checkpoint);
            return Ok(());
        }
        let values = &checkpoint.state_values;
        let mut cursor = 0;
        self.checkpoint_restore_evaluation_state(values, &mut cursor);
        self.reduced_linearization_cache
            .set(Self::checkpoint_take_reduced(values, &mut cursor));
        self.previous_reduced_linearization = Self::checkpoint_take_reduced(values, &mut cursor);
        let reduction = Self::checkpoint_take_dynamic_reduction(values, &mut cursor);
        let branches =
            std::array::from_fn(|_| Self::checkpoint_take_charge_branch(values, &mut cursor));
        self.charge_snapshot_cache.set(BjtChargeSnapshot {
            reduction,
            branches,
        });
        debug_assert_eq!(cursor, values.len());

        self.legacy_junction_limited = checkpoint.legacy_junction_limited;
        self.legacy_update_open.set(false);
        self.reduced_linearization_cache_valid
            .set(checkpoint.reduced_linearization_valid);
        self.previous_reduced_linearization_valid = checkpoint.previous_reduced_linearization_valid;
        self.charge_snapshot_cache_valid
            .set(checkpoint.charge_snapshot_valid);
        Ok(())
    }

    /// Create a new NPN BJT with default 2N2222 parameters
    pub fn new_npn(name: String, collector: NodeId, base: NodeId, emitter: NodeId) -> Self {
        Self::new(name, BjtType::Npn, collector, base, emitter)
    }

    /// Create a new PNP BJT with default 2N2907 parameters
    pub fn new_pnp(name: String, collector: NodeId, base: NodeId, emitter: NodeId) -> Self {
        Self::new(name, BjtType::Pnp, collector, base, emitter)
    }

    /// Set the circuit-level junction GMIN (ngspice `CKTgmin`) carried in
    /// parallel with every nonlinear branch of the bjt/vbic loads.
    #[inline]
    pub fn set_junction_gmin(&mut self, gmin: Value) {
        let effective = gmin.max(0.0);
        if effective.to_bits() != self.junction_gmin.to_bits() {
            self.junction_gmin = effective;
            // Temperature variants also evaluate junction currents with GMIN.
            self.clear_thermal_variant_cache();
            self.reduced_linearization_cache_valid.set(false);
            self.charge_snapshot_cache_valid.set(false);
            self.mna_limited_from.set(None);
            self.mna_eval_at_state = false;
        }
    }

    fn new(
        name: String,
        bjt_type: BjtType,
        collector: NodeId,
        base: NodeId,
        emitter: NodeId,
    ) -> Self {
        Self {
            name,
            bjt_type,
            substrate_topology: BjtSubstrateTopology::default_for_type(bjt_type),
            charge_model: BjtChargeModel::LegacyGummelPoon,
            vbic_three_terminal: false,
            vbic_13: false,
            vbic_heat_generation: true,
            vbic_noise_enabled: true,
            node_collector: collector,
            node_base: base,
            node_emitter: emitter,
            node_substrate: 0,
            legacy_collector_lead: None,
            legacy_base_lead: None,
            legacy_emitter_lead: None,
            node_cx: 0,
            node_ci: 0,
            node_bx: 0,
            node_bi: 0,
            node_ei: 0,
            node_bp: 0,
            node_si: 0,
            node_rth: 0,
            node_xf1: 0,
            node_xf2: 0,
            mna_rbi_branch: None,
            mna_rbi_matrix_node: 0,
            vbic_external_thermal_node: false,
            mna_promoted: false,

            // Default parameters (2N2222-like for NPN)
            is: 1e-14, // Saturation current
            bf: 200.0, // Forward current gain
            br: 1.0,   // Reverse current gain
            bf_nominal: 200.0,
            br_nominal: 1.0,
            beta_exp: 0.0,
            nf: 1.0,            // Forward emission coefficient
            nr: 1.0,            // Reverse emission coefficient
            vt: 0.025851999786, // Thermal voltage at 300K
            tnom: crate::constants::TEMP_REFERENCE,
            ambient_temperature: crate::constants::TEMP_REFERENCE,
            temperature: crate::constants::TEMP_REFERENCE,
            xyce_compatibility: false,
            ngspice_compatibility: false,
            voltage_limiting_enabled: true,
            xti: 3.0,
            eg: 1.11,
            vje: 0.75, // B-E built-in potential
            vjc: 0.75, // B-C built-in potential
            fc: 0.9,
            vaf: 100.0,         // Forward Early voltage
            var: f64::INFINITY, // Reverse Early voltage
            tcvef: 0.0,
            tcver: 0.0,
            rb: 10.0,  // Base resistance
            rc: 1.0,   // Collector resistance
            re: 0.1,   // Emitter resistance
            rbx: 10.0, // Preserve legacy constant RB via RBX
            rbi: 0.0,
            irb: 0.0,
            rcx: 1.0, // Preserve legacy constant RC via RCX
            rci: 0.0,
            rs: 0.0,
            rbp: 0.1,
            vo: 0.0,
            gamm: 0.0,
            hrcf: 1.0,
            avc1: 0.0,
            avc2: 0.0,
            tavc: 0.0,
            xis: 3.0,
            xii: 3.0,
            xin: 3.0,
            xisr: 0.0,
            xre: 0.0,
            xrbi: 0.0,
            xrci: 0.0,
            xrs: 0.0,
            xvo: 0.0,
            xrbp: 0.0,
            tnf: 0.0,
            xikf: 0.0,
            xrcx: 0.0,
            xrbx: 0.0,
            ea: 1.12,
            eaie: 1.12,
            eaic: 1.12,
            eais: 1.12,
            eane: 1.12,
            eanc: 1.12,
            eans: 1.12,
            dear: 0.0,
            eap: 1.12,

            // Gummel-Poon parameters
            cje: 1e-12, // B-E junction capacitance
            aje: -0.5,
            mje: 0.33,    // B-E grading coefficient
            cjc: 0.5e-12, // B-C junction capacitance
            xcjc: 1.0,
            cjcp: 0.0, // C-S junction capacitance
            cjep: 0.0,
            cbeo: 0.0,
            cbco: 0.0,
            qco: 0.0,
            ccso: 0.0,
            ps: 0.75,
            ms: 0.33,
            ajs: -0.5,
            wbe: 1.0,
            vbbe: 0.0,
            nbbe: 1.0,
            ibbe: 1e-6,
            ebbe: 1.0,
            tvbbe1: 0.0,
            tvbbe2: 0.0,
            tnbbe: 0.0,
            junction_gmin: 0.0,
            vbic_model_gmin: None,
            ajc: -0.5,
            mjc: 0.33, // B-C grading coefficient
            tf: 4e-10, // Forward transit time (400ps)
            qtf: 0.0,
            xtf: 0.0,
            vtf: 0.0,
            itf: 0.0,
            tr: 5e-9, // Reverse transit time (5ns)
            td: 0.0,
            rth: 0.0,
            cth: 0.0,
            selft: 0.0,
            selft_given: false,
            ikf: 0.0,
            ikr: 0.0,
            qbm: 0.0,
            nkf: 0.5,
            nkf_given: false,
            isrr: 1.0,
            isp: 0.0,
            wsp: 1.0,
            nfp: 1.0,
            ikp: 0.0,
            ibeip: 0.0,
            ibenp: 0.0,
            ibcip: 0.0,
            ibcnp: 0.0,
            ncip: 1.0,
            ncnp: 2.0,
            area: 1.0,
            legacy_junction_params: None,
            m: 1.0,
            initial_off: false,
            initial_condition_vbe: None,
            initial_condition_vce: None,
            kf: 0.0,
            af: 1.0,
            ef: 1.0,
            noise_temperature_offset: 0.0,
            kfn: 0.0,
            afn: 1.0,
            bfn: 1.0,
            ibei: 5e-17, // Derived from IS/BF defaults
            iben: 0.0,
            ibci: 1e-14, // Derived from IS/BR defaults
            ibcn: 0.0,
            nei: 1.0,
            nen: 2.0,
            nci: 1.0,
            ncn: 2.0,
            nf_nominal: 1.0,
            nr_nominal: 1.0,
            is_nominal: 1e-14,
            vje_nominal: 0.75,
            vjc_nominal: 0.75,
            re_nominal: 0.1,
            rbx_nominal: 10.0,
            rbi_nominal: 0.0,
            irb_nominal: 0.0,
            rcx_nominal: 1.0,
            rci_nominal: 0.0,
            vo_nominal: 0.0,
            gamm_nominal: 0.0,
            cje_nominal: 1e-12,
            cjc_nominal: 0.5e-12,
            cjcp_nominal: 0.0,
            cjep_nominal: 0.0,
            cbeo_nominal: 0.0,
            cbco_nominal: 0.0,
            qco_nominal: 0.0,
            ccso_nominal: 0.0,
            ps_nominal: 0.75,
            ikf_nominal: 0.0,
            ikr_nominal: 0.0,
            isrr_nominal: 1.0,
            ibei_nominal: 5e-17,
            iben_nominal: 0.0,
            ibci_nominal: 1e-14,
            ibcn_nominal: 0.0,
            vbbe_nominal: 0.0,
            nbbe_nominal: 1.0,
            ibbe_nominal: 1e-6,
            isp_nominal: 0.0,
            ibeip_nominal: 0.0,
            ibenp_nominal: 0.0,
            ibcip_nominal: 0.0,
            ibcnp_nominal: 0.0,
            rs_nominal: 0.0,
            rbp_nominal: 0.1,
            avc2_nominal: 0.0,
            avcx1: 0.0,
            avcx2_nominal: 0.0,
            avcx2: 0.0,
            tavcx: 0.0,
            mcx: 0.33,
            vrt: 0.0,
            art: 0.1,
            qnibeir: 0.0,
            vpte: 0.0,
            ibk0_nominal: 0.0,
            ibk0: 0.0,
            abk: 1.0,
            bbk_nominal: 0.0,
            bbk: 0.0,
            vbic_maxexp: 1e22,
            vbic_model_pnjmaxi: None,
            vbic_global_pnjmaxi: 1.0,
            vbic_junction_limits: VbicJunctionLimits::default(),
            rth_nominal: 0.0,
            tcrth: 0.0,
            tminclip: -100.0,
            tmaxclip: 500.0,
            tmin: -100.0,
            tmax: 500.0,
            cth_nominal: 0.0,
            instance_temp: None,
            instance_dtemp: 0.0,

            vbe: 0.0,
            vbc: 0.0,
            vcx: 0.0,
            vbi: 0.0,
            vci: 0.0,
            vbx: 0.0,
            vei: 0.0,
            vbp: 0.0,
            vsi: 0.0,
            vrth: 0.0,
            vxf1: 0.0,
            vxf2: 0.0,
            vc_ext: 0.0,
            vb_ext: 0.0,
            ve_ext: 0.0,
            vs_ext: 0.0,
            eval_anchor: [0.0; EXTERNAL_DIM],
            legacy_junction_limited: false,
            legacy_update_open: Cell::new(false),
            legacy_initial_junction_pending: true,
            ic: 0.0,
            ib: 0.0,
            ie: 0.0,
            isub: 0.0,
            intrinsic_linearization: BjtLinearization::default(),
            vbe_prev: 0.0,
            vbc_prev: 0.0,
            vcx_prev: 0.0,
            vbi_prev: 0.0,
            vci_prev: 0.0,
            vbx_prev: 0.0,
            vei_prev: 0.0,
            vbp_prev: 0.0,
            vsi_prev: 0.0,
            vrth_prev: 0.0,
            ic_prev: 0.0,
            ib_prev: 0.0,
            ie_prev: 0.0,
            isub_prev: 0.0,
            intrinsic_linearization_prev: BjtLinearization::default(),
            indices: BjtIndices::default(),
            reduced_linearization_cache: Cell::new(BjtReducedLinearization::default()),
            reduced_linearization_cache_valid: Cell::new(false),
            previous_reduced_linearization: BjtReducedLinearization::default(),
            previous_reduced_linearization_valid: false,
            charge_snapshot_cache: Cell::new(BjtChargeSnapshot::default()),
            charge_snapshot_cache_valid: Cell::new(false),
            mna_eval: None,
            mna_terminal_rows: MnaTerminalRows(None),
            mna_rbi_current: 0.0,
            mna_limited_from: Cell::new(None),
            mna_eval_at_state: false,
            vbic_startup_load_pending: true,
            mna_dissipation_drops: None,
            mna_delay_branches: [BjtCurrentBranch::default(); VBIC_DELAY_BRANCH_COUNT],
            mna_delay_thermal: BjtCurrentBranch::default(),
            mna_charge_cache: [BjtChargeBranch::default(); BJT_DYNAMIC_CHARGE_COUNT],
            mna_charge_cache_valid: Cell::new(false),
            thermal_variant_cache: RefCell::new(Vec::new()),
        }
    }

    #[inline]
    fn same_cached_bias(now: Value, cached: Value) -> bool {
        (now - cached).abs() <= f64::EPSILON * now.abs().max(cached.abs()).max(1.0)
    }

    #[inline]
    fn cache_matches_external_biases(&self, vc: Value, vb: Value, ve: Value, vs: Value) -> bool {
        (self.reduced_linearization_cache_valid.get()
            || (self.mna_promoted && self.mna_eval.is_some()))
            && Self::same_cached_bias(vc, self.vc_ext)
            && Self::same_cached_bias(vb, self.vb_ext)
            && Self::same_cached_bias(ve, self.ve_ext)
            && Self::same_cached_bias(vs, self.vs_ext)
    }

    #[inline]
    fn cache_exactly_matches_external_biases(
        &self,
        vc: Value,
        vb: Value,
        ve: Value,
        vs: Value,
    ) -> bool {
        vc == self.vc_ext && vb == self.vb_ext && ve == self.ve_ext && vs == self.vs_ext
    }

    /// External voltages the companion equivalent current anchors at. When
    /// the call matches the cached evaluation, the cached anchor carries the
    /// per-iterate junction-limited point (raw biases otherwise); off-cache
    /// callers evaluate fresh at the raw biases, so those anchor raw.
    #[inline]
    fn companion_anchor(
        &self,
        vc: Value,
        vb: Value,
        ve: Value,
        vs: Value,
    ) -> [Value; EXTERNAL_DIM] {
        if self.reduced_linearization_cache_valid.get()
            && self.cache_matches_external_biases(vc, vb, ve, vs)
        {
            self.eval_anchor
        } else {
            [vc, vb, ve, vs]
        }
    }

    #[inline]
    fn thermal_voltage_at(&self, temp_k: Value) -> Value {
        // The VBIC reference equations define their own k/q pair, shared by
        // ngspice vbicload.c/vbictemp.c and Xyce's generated VBIC13 vtv expression.
        // Xyce 7.10's legacy native device package retains the SPICE
        // constants from N_DEV_Const.h; ngspice retains the pair in const.h.
        // Best-available mode uses current SI constants. The distinction is observable
        // in exponential junction models and is therefore part of dialect
        // compatibility rather than a unit-conversion approximation.
        let (k_boltzmann, q_electron) = if self.charge_model == BjtChargeModel::Vbic {
            (1.380662e-23, 1.602189e-19)
        } else if self.xyce_compatibility {
            (
                crate::constants::XYCE_K_BOLTZMANN,
                crate::constants::XYCE_Q_ELECTRON,
            )
        } else if self.ngspice_compatibility {
            (
                crate::constants::NGSPICE_K_BOLTZMANN,
                crate::constants::NGSPICE_Q_ELECTRON,
            )
        } else {
            (crate::constants::K_BOLTZMANN, crate::constants::Q_ELECTRON)
        };
        k_boltzmann * temp_k.max(1.0) / q_electron
    }

    #[inline]
    fn instance_scale(&self) -> Value {
        self.area * self.m
    }

    /// Conductance carried by each intrinsic nonlinear junction branch.
    ///
    /// Xyce's VBIC 1.3 model chooses an explicitly given model `GMIN` ahead
    /// of the device-option value and multiplies the completed branch current
    /// by instance `M`. Legacy GP multiplies circuit GMIN by M only:
    /// it is a numerical junction parallel, independent of device AREA.
    #[inline]
    fn nonlinear_branch_gmin(&self) -> Value {
        if self.charge_model == BjtChargeModel::LegacyGummelPoon {
            self.junction_gmin * self.m
        } else if self.vbic_13 || self.xyce_compatibility {
            self.vbic_model_gmin.unwrap_or(self.junction_gmin) * self.instance_scale()
        } else {
            self.junction_gmin
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// The instance `IC=VBE,VCE` components, as far as the deck gave them.
    ///
    /// Both references only read these while initializing the transient
    /// operating point that `UIC` replaces: ngspice's `bjtload.c:245-252` arm
    /// requires `MODEINITJCT && MODETRANOP && MODEUIC`, and Xyce's
    /// `N_DEV_BJT.C:2868-2874` arm requires `initJctFlag_`.  Ordinary DC and
    /// AC operating points must ignore them, which they demonstrably do:
    /// ngspice-46 reports the same `V(B) = 7.520859e-01` for `Q1 c b 0 qnpn`
    /// with and without `IC=0.7,3` on an `.op`.
    #[inline]
    #[doc(hidden)]
    pub fn transient_initial_condition(&self) -> Option<(Option<Value>, Option<Value>)> {
        if self.initial_condition_vbe.is_none() && self.initial_condition_vce.is_none() {
            return None;
        }
        Some((self.initial_condition_vbe, self.initial_condition_vce))
    }

    /// Temperature used by the accepted electrical state, including the solved
    /// thermal rise and the same VBIC clipping as the constitutive equations.
    #[doc(hidden)]
    pub fn operating_temperature_kelvin(&self) -> Value {
        if self.thermal_model_enabled() {
            self.mapped_temperature(self.requested_temperature() + self.vrth)
                .0
        } else {
            self.temperature
        }
    }

    #[inline]
    fn requested_temperature(&self) -> Value {
        let raw = self
            .instance_temp
            .unwrap_or(self.ambient_temperature + self.instance_dtemp);
        // VBIC 1.3 clips only after adding the thermal-node rise. Clipping
        // ambient first changes the model when an external node offsets it.
        if self.vbic_13 { raw } else { raw.max(1.0) }
    }

    /// Effective model temperature and derivative with respect to the raw
    /// temperature. This is CMC CLIPB1p0, not a hard clamp: both joins have
    /// unit slope and the tails approach the authored limits exponentially.
    #[inline]
    fn mapped_temperature(&self, raw_kelvin: Value) -> (Value, Value) {
        if !self.vbic_13 {
            return (
                raw_kelvin.max(1.0),
                if raw_kelvin > 1.0 { 1.0 } else { 0.0 },
            );
        }
        let celsius = raw_kelvin - 273.15;
        if celsius < self.tminclip + 1.0 {
            let tail = (celsius - self.tminclip - 1.0).exp();
            (self.tminclip + tail + 273.15, tail)
        } else if celsius > self.tmaxclip - 1.0 {
            let tail = (self.tmaxclip - celsius - 1.0).exp();
            (self.tmaxclip - tail + 273.15, tail)
        } else {
            // Preserve the incoming value in the identity region.
            (raw_kelvin, 1.0)
        }
    }

    #[inline]
    fn thermal_model_enabled(&self) -> bool {
        // This is structural thermal participation, including an externally
        // prescribed temperature. SW_ET must not remove the thermal F/Q rows.
        self.charge_model == BjtChargeModel::Vbic
            && (self.vbic_13
                || (self.rth_nominal > 0.0
                    && (self.vbic_external_thermal_node
                        || (self.selft_given && self.selft >= 0.5))))
    }

    #[inline]
    fn thermal_conductance_at(&self, rise: Value) -> (Value, Value) {
        if !self.thermal_model_enabled() {
            return (0.0, 0.0);
        }
        if !self.vbic_13 {
            return (self.instance_scale() / self.rth_nominal.max(1e-18), 0.0);
        }
        let (temperature, slope) = self.mapped_temperature(self.requested_temperature() + rise);
        let factor = 1.0 + (temperature - self.tnom) * self.tcrth;
        let resistance = self.rth_nominal * factor;
        // The reference gives a constant 1 mK/W branch on this side of the
        // floor; differentiating the unclamped resistance there is incorrect.
        if resistance <= 1e-3 {
            return (self.instance_scale() * 1e3, 0.0);
        }
        let conductance = self.instance_scale() / resistance;
        let derivative = if slope == 0.0 {
            0.0
        } else {
            -conductance * (self.tcrth / factor) * slope
        };
        (conductance, derivative)
    }

    #[inline]
    pub(crate) fn thermal_capacitance(&self) -> Value {
        if !self.thermal_model_enabled() {
            return 0.0;
        }
        self.cth_nominal.max(0.0) * self.instance_scale()
    }

    #[inline]
    fn node_voltage(voltages: &[Value], node: NodeId) -> Value {
        if node == 0 { 0.0 } else { voltages[node - 1] }
    }

    #[inline]
    fn external_terminal_nodes(&self) -> [NodeId; EXTERNAL_DIM] {
        [
            self.node_collector,
            self.node_base,
            self.node_emitter,
            self.node_substrate,
        ]
    }

    #[inline]
    fn external_terminal_voltages(&self, voltages: &[Value]) -> [Value; EXTERNAL_DIM] {
        self.external_terminal_nodes()
            .map(|node| Self::node_voltage(voltages, node))
    }

    #[inline]
    fn branch_from_internal(
        current: Value,
        d_internal: [Value; INTERNAL_DIM],
    ) -> BranchLinearization {
        BranchLinearization {
            current,
            d_internal,
            d_external: [0.0; EXTERNAL_DIM],
        }
    }

    #[inline]
    fn add_branches(lhs: BranchLinearization, rhs: BranchLinearization) -> BranchLinearization {
        let mut branch = BranchLinearization {
            current: lhs.current + rhs.current,
            ..Default::default()
        };
        for idx in 0..INTERNAL_DIM {
            branch.d_internal[idx] = lhs.d_internal[idx] + rhs.d_internal[idx];
        }
        for idx in 0..EXTERNAL_DIM {
            branch.d_external[idx] = lhs.d_external[idx] + rhs.d_external[idx];
        }
        branch
    }

    #[inline]
    fn sub_branches(lhs: BranchLinearization, rhs: BranchLinearization) -> BranchLinearization {
        let mut branch = BranchLinearization {
            current: lhs.current - rhs.current,
            ..Default::default()
        };
        for idx in 0..INTERNAL_DIM {
            branch.d_internal[idx] = lhs.d_internal[idx] - rhs.d_internal[idx];
        }
        for idx in 0..EXTERNAL_DIM {
            branch.d_external[idx] = lhs.d_external[idx] - rhs.d_external[idx];
        }
        branch
    }

    #[inline]
    fn scale_branch(branch: BranchLinearization, factor: Value) -> BranchLinearization {
        let mut scaled = BranchLinearization {
            current: branch.current * factor,
            ..Default::default()
        };
        for idx in 0..INTERNAL_DIM {
            scaled.d_internal[idx] = branch.d_internal[idx] * factor;
        }
        for idx in 0..EXTERNAL_DIM {
            scaled.d_external[idx] = branch.d_external[idx] * factor;
        }
        scaled
    }

    #[inline]
    fn branch_from_vbe_vbc(current: Value, d_dvbe: Value, d_dvbc: Value) -> BranchLinearization {
        let mut branch = BranchLinearization {
            current,
            ..Default::default()
        };
        branch.d_internal[IDX_VBI] = d_dvbe + d_dvbc;
        branch.d_internal[IDX_VCI] = -d_dvbc;
        branch.d_internal[IDX_VEI] = -d_dvbe;
        branch
    }

    #[inline]
    fn power_from_branch(
        current_branch: BranchLinearization,
        voltage: Value,
        d_voltage_internal: [Value; INTERNAL_DIM],
        d_voltage_external: [Value; EXTERNAL_DIM],
    ) -> BranchLinearization {
        let mut power = BranchLinearization {
            current: current_branch.current * voltage,
            ..Default::default()
        };
        for ((slot, &d_current), &d_voltage) in power
            .d_internal
            .iter_mut()
            .zip(&current_branch.d_internal)
            .zip(&d_voltage_internal)
            .take(INTERNAL_DIM)
        {
            *slot = d_current * voltage + current_branch.current * d_voltage;
        }
        for ((slot, &d_current), &d_voltage) in power
            .d_external
            .iter_mut()
            .zip(&current_branch.d_external)
            .zip(&d_voltage_external)
            .take(EXTERNAL_DIM)
        {
            *slot = d_current * voltage + current_branch.current * d_voltage;
        }
        power
    }

    #[inline]
    fn smooth_positive_floor(value: Value, floor: Value) -> (Value, Value) {
        let floor = floor.max(1e-18);
        let shifted = value - floor;
        let radius = (shifted * shifted + floor * floor).sqrt().max(1e-18);
        (
            0.5 * (shifted + radius) + floor,
            0.5 * (1.0 + shifted / radius),
        )
    }

    #[inline]
    #[doc(hidden)]
    pub fn uses_vbic_charge_model(params: &std::collections::HashMap<String, Value>) -> bool {
        if let Some(level) = params
            .get("LEVEL")
            .copied()
            .filter(|level| level.is_finite())
        {
            return [4.0, 9.0, 11.0, 12.0, 13.0]
                .iter()
                .any(|expected| (level - expected).abs() <= 1e-9);
        }

        // XTF, VTF, ITF, PS, and MS are shared by the SPICE Gummel-Poon model
        // and VBIC (PS/MS are Xyce aliases for VJS/MJS), and so are VO and
        // QCO (ngspice's GP quasi-saturation, bjt.c). Their presence
        // therefore cannot select VBIC; explicit VBIC levels and parameters
        // unique to that family remain authoritative.
        [
            "RCX", "RBI", "RCI", "RS", "RBP", "GAMM", "HRCF", "AVC1", "AVC2", "TAVC", "CJEP",
            "CJCP", "AJE", "AJC", "ISP", "WSP", "NFP", "IKP", "IBEIP", "IBENP", "IBCIP", "IBCNP",
            "NCIP", "NCNP", "XRE", "XRBI", "XRCI", "XRS", "XVO", "XRBP", "TNF", "XIKF", "XRCX",
            "XRBX", "EAIS", "EANS", "EAP", "CBEO", "CBCO", "AJS", "WBE", "QTF", "VBBE", "NBBE",
            "IBBE", "TVBBE1", "TVBBE2", "TNBBE", "EBBE", "CCSO", "QBM", "TD", "RTH", "CTH",
            "SELFT",
        ]
        .iter()
        .any(|key| params.contains_key(*key))
    }
}

impl NonlinearDevice for Bjt {
    fn reopen_operating_point(&mut self) {
        self.reset_legacy_operating_point_history();
        self.reset_vbic_operating_point_history();
    }

    fn update(&mut self, voltages: &[Value]) {
        if self.mna_promoted {
            self.update_mna(voltages);
            return;
        }
        let [vc, vb, ve, vs] = self.external_terminal_voltages(voltages);
        let open = self.legacy_update_open.replace(false);
        // A limited state must advance toward the raw bias even when ideal
        // sources or ground keep every terminal unchanged. Matrix loads use
        // this cached evaluation without advancing history; an update after
        // a load starts the next device iterate. Only an unlimited evaluation
        // can be reused indefinitely. GMIN changes invalidate the cache
        // separately.
        if self.reduced_linearization_cache_valid.get()
            && self.cache_exactly_matches_external_biases(vc, vb, ve, vs)
            && !self.legacy_junction_limited
        {
            // The solver can revisit the stamped candidate without changing
            // any BJT terminal bias (for example, when only voltage-source
            // branch-current unknowns changed). Advance the convergence
            // comparison to the identical cached evaluation so legacy GP
            // devices do not remain non-converged after their first load.
            if self.charge_model == BjtChargeModel::LegacyGummelPoon {
                self.previous_reduced_linearization_valid = true;
                self.vbe_prev = self.vbe;
                self.vbc_prev = self.vbc;
                self.intrinsic_linearization_prev = self.intrinsic_linearization;
            }
            return;
        }
        // One Newton iterate reaches `update` twice, after its solve and again
        // before its stamp. bjtload.c limits each load once against
        // CKTstate0, so the second pass of a pnjlim-limited iterate keeps the
        // first pass's evaluation instead of limiting the same raw junctions
        // again against its own output. (The startup state, which replaces
        // the junctions outright, is released by the next update as before.)
        if open
            && self.legacy_junction_limited
            && self.previous_reduced_linearization_valid
            && self.reduced_linearization_cache_valid.get()
            && self.cache_exactly_matches_external_biases(vc, vb, ve, vs)
        {
            return;
        }
        let previous_linearization_available = self.reduced_linearization_cache_valid.get();
        self.previous_reduced_linearization = if previous_linearization_available {
            self.reduced_linearization_cache.get()
        } else {
            BjtReducedLinearization::default()
        };
        self.previous_reduced_linearization_valid = previous_linearization_available;

        self.vbe_prev = self.vbe;
        self.vbc_prev = self.vbc;
        self.vcx_prev = self.vcx;
        self.vbi_prev = self.vbi;
        self.vci_prev = self.vci;
        self.vbx_prev = self.vbx;
        self.vei_prev = self.vei;
        self.vbp_prev = self.vbp;
        self.vsi_prev = self.vsi;
        self.vrth_prev = self.vrth;
        self.ic_prev = self.ic;
        self.ib_prev = self.ib;
        self.ie_prev = self.ie;
        self.isub_prev = self.isub;
        self.intrinsic_linearization_prev = self.intrinsic_linearization;

        let mut state = self.solve_intrinsic_terminal_state(vc, vb, ve, vs);
        // ngspice bjtload.c: each NIiter iteration limits the junction
        // voltages via pnjlim against the previous iterate's limited values
        // and evaluates the model there. With the constant series
        // resistances externalized the junctions are external matrix
        // unknowns, so this per-iterate replacement is the junction step
        // control (the engine-side external scale clamp skips GP devices).
        // The companion anchor follows the limited point: ngspice's ceqbe
        // subtracts conductance times the LIMITED junction voltages, so on
        // terminals whose internal node is identity-collapsed the anchor is
        // the limited state value rather than the raw solution bias.
        let mut anchor = [vc, vb, ve, vs];
        self.legacy_junction_limited = false;
        // Only the operating point's MODEINITJCT load lacks a previous
        // iterate. A GMIN change invalidates the cached linearization but
        // keeps the junction voltages of the last load, and ngspice limits
        // against exactly those: every gmin stage after the first runs in
        // `continuemode`, MODEINITFLOAT (cktop.c:203 and :392), where
        // bjtload.c:410-419 applies pnjlim against CKTstate0 instead of
        // reassigning tVcrit.
        let previous_iterate_available =
            previous_linearization_available || !self.legacy_initial_junction_pending;
        // OFF initialization applies even with VOLTLIM disabled. Its replaced
        // bias owns the first load and must be released on the next update.
        if self.uses_legacy_junction_limiting()
            || (self.charge_model == BjtChargeModel::LegacyGummelPoon
                && self.initial_off
                && !previous_iterate_available)
        {
            let raw_vbe = state.vbi - state.vei;
            let raw_vbc = state.vbi - state.vci;
            state =
                self.limit_legacy_terminal_state_against_iterate(state, previous_iterate_available);
            // A replaced iterate is a non-converged one, and the MODEINITJCT
            // device state counts: ngspice sets `icheck` before its whole
            // initialization chain and never clears it on those arms, so
            // bjtload.c:833 raises CKTnoncon for the first load too. It has to
            // be reported here rather than left to the missing previous
            // linearization, because an instance whose terminals ideal sources
            // pin sees its own first load again as an unchanged candidate, and
            // the advance above would then settle it on the startup state
            // instead of on its bias.
            self.legacy_junction_limited = (state.vbi - state.vei - raw_vbe).abs() > 1e-12
                || (state.vbi - state.vci - raw_vbc).abs() > 1e-12;
            if !Self::series_active(self.rcx) && !Self::series_active(self.rci) {
                anchor[EXT_C] = state.vci;
            }
            if !Self::series_active(self.rbx) && !Self::series_active(self.rbi) {
                anchor[EXT_B] = state.vbi;
            }
            if !Self::series_active(self.re) {
                anchor[EXT_E] = state.vei;
            }
            if !self.has_substrate_resistance() {
                anchor[EXT_S] = state.vsi;
            }
        }
        self.legacy_initial_junction_pending = false;
        self.eval_anchor = anchor;
        let eval = self.evaluate_state(
            BjtNodeVoltages {
                vc,
                vb,
                ve,
                vs,
                vcx: state.vcx,
                vci: state.vci,
                vbx: state.vbx,
                vbi: state.vbi,
                vei: state.vei,
                vbp: state.vbp,
                vsi: state.vsi,
            },
            state.vrth,
        );
        let reduced = self.reduced_linearization_from_state_and_eval(state, eval, vc, vb, ve, vs);
        let terminal_currents = self.external_terminal_branches(&eval);
        self.vc_ext = vc;
        self.vb_ext = vb;
        self.ve_ext = ve;
        self.vs_ext = vs;
        self.vcx = state.vcx;
        self.vci = state.vci;
        self.vbx = state.vbx;
        self.vbi = state.vbi;
        self.vei = state.vei;
        self.vbp = state.vbp;
        self.vsi = state.vsi;
        self.vrth = state.vrth;
        self.vbe = self.vbi - self.vei;
        self.vbc = self.vbi - self.vci;
        self.ic = terminal_currents[EXT_C].current;
        self.ib = terminal_currents[EXT_B].current;
        self.ie = terminal_currents[EXT_E].current;
        self.isub = terminal_currents[EXT_S].current;
        self.intrinsic_linearization = eval.linearized;
        self.reduced_linearization_cache.set(reduced);
        self.reduced_linearization_cache_valid.set(true);
        self.charge_snapshot_cache_valid.set(false);
        self.legacy_update_open.set(true);
    }

    fn stamp_nonlinear(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        if self.mna_promoted {
            // The promoted stamp is linearized at the limited bias cached by
            // `update`, exactly like ngspice's limited-Vbei companion load.
            self.stamp_mna(matrix);
            return;
        }
        // The load closes the iterate: an update at the same raw voltages
        // after it is the next Newton iteration.
        self.legacy_update_open.set(false);
        let biases = self.external_terminal_voltages(voltages);
        let (rows, rhs) = self.stamped_reduced_external_system(
            biases[EXT_C],
            biases[EXT_B],
            biases[EXT_E],
            biases[EXT_S],
        );
        let nodes = self.external_terminal_nodes();

        for row_idx in 0..EXTERNAL_DIM {
            for col_idx in 0..EXTERNAL_DIM {
                matrix.stamp(nodes[row_idx], nodes[col_idx], rows[row_idx][col_idx]);
            }
            matrix.stamp_rhs(nodes[row_idx], rhs[row_idx]);
        }
    }

    /// Check Newton-Raphson convergence using SPICE-style voltage criteria.
    ///
    /// Uses the standard SPICE convergence test:
    ///   |delta(V)| < RELTOL * max(|V_new|, |V_old|) + VNTOL
    ///
    /// `tolerance` is VNTOL from solver configuration.
    fn is_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        if self.charge_model == BjtChargeModel::Vbic {
            return self.vbic_is_converged(criteria);
        }

        self.legacy_bjt_is_converged(criteria)
    }
}

impl Bjt {
    /// Forget Newton/limiter history before a fresh legacy operating-point
    /// startup attempt. Model parameters and accepted transient charge state
    /// are preserved; the next `update` follows the MODEINITJCT seed path.
    #[doc(hidden)]
    pub fn reset_legacy_operating_point_history(&mut self) {
        if self.charge_model != BjtChargeModel::LegacyGummelPoon {
            return;
        }
        self.reduced_linearization_cache_valid.set(false);
        self.previous_reduced_linearization_valid = false;
        self.charge_snapshot_cache_valid.set(false);
        self.legacy_junction_limited = false;
        self.legacy_update_open.set(false);
        self.legacy_initial_junction_pending = true;
        if self.mna_promoted {
            self.mna_eval = None;
            self.mna_terminal_rows = MnaTerminalRows(None);
            self.mna_limited_from.set(None);
            self.mna_charge_cache_valid.set(false);
        }
    }

    /// Forget a native VBIC's Newton and limiter history, so the next load is
    /// vbicload.c's MODEINITJCT load. A VBIC that kept its history would
    /// limit an aid's first iterate against wherever the failed direct Newton
    /// left it, a thermal rise DEVlimitlog walks back only 100 K per iterate.
    /// Model parameters and accepted transient charge state are preserved.
    fn reset_vbic_operating_point_history(&mut self) {
        if self.charge_model != BjtChargeModel::Vbic {
            return;
        }
        self.reduced_linearization_cache_valid.set(false);
        self.previous_reduced_linearization_valid = false;
        self.charge_snapshot_cache_valid.set(false);
        self.vbe = 0.0;
        self.vbc = 0.0;
        self.vcx = 0.0;
        self.vci = 0.0;
        self.vbx = 0.0;
        self.vbi = 0.0;
        self.vei = 0.0;
        self.vbp = 0.0;
        self.vsi = 0.0;
        self.vrth = 0.0;
        self.vxf1 = 0.0;
        self.vxf2 = 0.0;
        self.mna_eval = None;
        self.mna_terminal_rows = MnaTerminalRows(None);
        self.mna_limited_from.set(None);
        self.mna_charge_cache_valid.set(false);
        self.mna_dissipation_drops = None;
        self.vbic_startup_load_pending = true;
    }

    /// Re-linearize promoted native VBIC devices directly at a static
    /// residual/validation candidate.
    #[doc(hidden)]
    pub fn update_static_linearization(&mut self, voltages: &[Value]) {
        if self.mna_promoted {
            self.update_mna_static_probe(voltages);
            return;
        }
        // A device built afresh still owes its first Newton load, which
        // replaces the junctions with the critical voltage whatever the bias.
        // A probe of the equations at a solution this instance never iterated
        // to has to read them there, so it stands the device at that solution
        // as a converged solve leaves it: limiting against its own bias then
        // changes nothing.
        if !self.legacy_initial_junction_pending {
            return;
        }
        let [vc, vb, ve, vs] = self.external_terminal_voltages(voltages);
        let state = self.solve_intrinsic_terminal_state(vc, vb, ve, vs);
        self.vcx = state.vcx;
        self.vci = state.vci;
        self.vbx = state.vbx;
        self.vbi = state.vbi;
        self.vei = state.vei;
        self.vbp = state.vbp;
        self.vsi = state.vsi;
        self.vrth = state.vrth;
        self.legacy_initial_junction_pending = false;
    }

    /// Diagnostic accessor for DC iteration tracing.
    #[doc(hidden)]
    pub fn legacy_junction_limited_for_trace(&self) -> bool {
        self.legacy_junction_limited
    }

    /// Whether this device runs the legacy Gummel-Poon iterate-replacement
    /// junction limiting (ngspice bjtload.c pnjlim discipline). Newton must
    /// take full node steps for these devices: the per-iterate junction
    /// replacement is the globalization, and merit-based step shrinking
    /// fights it (junction turn-on transiently raises the raw residual).
    #[doc(hidden)]
    pub fn uses_legacy_gummel_poon(&self) -> bool {
        self.charge_model == BjtChargeModel::LegacyGummelPoon
    }

    /// Where the substrate junction joins the device. Xyce's level-1 BJT has
    /// no SUBS parameter (it warns and ignores one): its substrate junction
    /// always joins the substrate to the intrinsic collector, a PNP's too.
    /// Everywhere else this is ngspice's topology: vertical for an NPN,
    /// lateral for a PNP, unless SUBS says otherwise.
    #[inline]
    pub(crate) fn effective_substrate_topology(&self) -> BjtSubstrateTopology {
        if self.xyce_compatibility && self.uses_legacy_gummel_poon() {
            BjtSubstrateTopology::Vertical
        } else {
            self.substrate_topology
        }
    }

    /// Whether no DC terminal current of this device can flow towards the
    /// higher potential, the no-gain element of Willson's theorem. The
    /// transport current `IS/qb * (exp(vbe/(NF*Vt)) - exp(vbc/(NR*Vt)))`
    /// vanishes at `vce = 0` for any `qb` only when both exponentials share
    /// their operating saturation current and emission coefficient. With
    /// `NF < NR`, a saturated collector draws current at `vce <= 0`, and its
    /// node settles below every source potential. VBIC's weak avalanche drives
    /// collector current into the base by `vbc` alone, and its parasitic
    /// transistor carries a second transport current.
    #[doc(hidden)]
    pub fn has_reciprocal_transport(&self) -> bool {
        match self.charge_model {
            BjtChargeModel::LegacyGummelPoon => {
                let forward = self.legacy_current_scale(LegacyCurrent::Forward);
                let reverse = self.legacy_current_scale(LegacyCurrent::Reverse);
                let same_scale = match (forward, reverse) {
                    (None, None) => true,
                    (Some(forward), Some(reverse)) => {
                        forward.mantissa == reverse.mantissa
                            && forward.binary_exponent == reverse.binary_exponent
                            && forward.thermal_exponent == reverse.thermal_exponent
                    }
                    _ => false,
                };
                same_scale
                    && self.is == self.legacy_reverse_saturation_current()
                    && self.legacy_junction_emission(LegacyCurrent::Forward, self.nf)
                        == self.legacy_junction_emission(LegacyCurrent::Reverse, self.nr)
            }
            BjtChargeModel::Vbic => {
                self.nf == self.nr && self.isrr == 1.0 && self.avc1 <= 0.0 && self.isp <= 0.0
            }
        }
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    #[test]
    fn promoted_vbic_refreshes_when_only_excess_phase_or_rbi_current_changes() {
        let params = [("LEVEL", 4.0), ("TD", 1e-9), ("RBI", 5.0)]
            .map(|(name, value)| (name.to_owned(), value))
            .into_iter()
            .collect();
        let mut bjt = Bjt::new_npn("qxf".into(), 1, 2, 3).with_params(&params);
        let mut last_node = 3;
        bjt.assign_vbic_internal_nodes(|_| {
            last_node += 1;
            last_node
        });
        bjt.assign_mna_rbi_branch(1);
        bjt.resolve_mna_rbi_branch(last_node);
        let mut solution = vec![0.0; last_node + 1];
        solution[bjt.node_xf1 - 1] = 1e-4;
        solution[bjt.node_xf2 - 1] = 2e-4;
        bjt.update(&solution);
        bjt.update_mna_static_probe(&solution);
        bjt.update(&solution);
        let previous_delay = bjt.mna_delay_branches[1].current;
        solution[bjt.node_xf1 - 1] = 3e-4;
        solution[bjt.node_xf2 - 1] = 4e-4;
        bjt.update(&solution);
        assert_eq!(bjt.vxf1, 3e-4);
        assert_eq!(bjt.vxf2, 4e-4);
        assert!((bjt.mna_delay_branches[1].current - previous_delay - 2e-4).abs() < 1e-15);
        let updated = bjt.mna_charge_state();
        bjt.update(&solution);
        let repeated = bjt.mna_charge_state();
        assert_eq!(
            updated.0.map(|branch| branch.charge.to_bits()),
            repeated.0.map(|branch| branch.charge.to_bits())
        );
        assert_eq!(
            updated.1.map(Value::to_bits),
            repeated.1.map(Value::to_bits)
        );
        solution[last_node] = 2e-5;
        bjt.update(&solution);
        assert_eq!(bjt.mna_eval.unwrap().irbi.current, 2e-5);
        bjt.update(&solution);
        assert_eq!(bjt.mna_eval.unwrap().irbi.current, 2e-5);
    }

    #[test]
    fn promoted_vbic_checkpoint_restores_all_cached_states_and_subsequent_loads() {
        for polarity in [1.0, -1.0] {
            let params = [
                ("LEVEL", 4.0),
                ("RCX", 2.0),
                ("RCI", 3.0),
                ("RBX", 4.0),
                ("RBI", 5.0),
                ("RE", 1.0),
                ("RS", 6.0),
                ("RBP", 7.0),
                ("CJE", 1e-12),
                ("CJC", 2e-12),
                ("CJEP", 3e-12),
                ("CJCP", 4e-12),
                ("CBEO", 1e-13),
                ("CBCO", 2e-13),
                ("TF", 1e-10),
                ("TR", 2e-10),
                ("TD", 3e-11),
                ("SELFT", 1.0),
                ("RTH", 300.0),
                ("CTH", 1e-12),
            ]
            .map(|(name, value)| (name.to_owned(), value))
            .into_iter()
            .collect();
            let mut source = if polarity > 0.0 {
                Bjt::new_npn("qmna".into(), 1, 2, 3)
            } else {
                Bjt::new_pnp("qmna".into(), 1, 2, 3)
            }
            .with_params(&params);
            source.node_substrate = 4;
            let mut last_node = 4;
            source.assign_vbic_internal_nodes(|_| {
                last_node += 1;
                last_node
            });
            source.assign_mna_rbi_branch(1);
            source.resolve_mna_rbi_branch(last_node);
            let mut restored = source.clone();
            let initial = source.accepted_nonlinear_checkpoint().unwrap();
            restored
                .restore_accepted_nonlinear_checkpoint(&initial)
                .unwrap();
            assert_eq!(restored.accepted_nonlinear_checkpoint().unwrap(), initial);
            let mut solution = vec![0.0; last_node + 1];
            solution[last_node] = polarity * 2e-5;
            solution[0] = polarity * 1.2;
            solution[1] = polarity * 0.7;
            let internal = [
                1.19 * polarity,
                1.18 * polarity,
                0.6999 * polarity,
                0.6998 * polarity,
                0.002 * polarity,
                1.18 * polarity,
                0.0,
                0.25,
                4e-4,
                3.8e-4,
            ];
            for (index, value) in internal.into_iter().enumerate() {
                assert_ne!(source.mna_internal_node(index), 0, "state {index} enabled");
                solution[source.mna_internal_node(index) - 1] = value;
            }
            source.update(&solution);
            source.update_mna_static_probe(&solution);
            source.update(&solution);
            // A policy change invalidates the raw candidate key, while the
            // previous cached equations still belong to the preceding load.
            source.set_junction_gmin(2e-12);
            let checkpoint = source
                .accepted_nonlinear_checkpoint()
                .expect("promoted state captures");
            restored.set_junction_gmin(9e-8);
            restored.update(&vec![0.0; last_node + 1]);
            restored
                .restore_accepted_nonlinear_checkpoint(&checkpoint)
                .expect("promoted state restores");
            for step in 0..4 {
                let expected = source.accepted_nonlinear_checkpoint().unwrap();
                let actual = restored.accepted_nonlinear_checkpoint().unwrap();
                for (lane, (actual, expected)) in actual
                    .state_values
                    .iter()
                    .zip(&expected.state_values)
                    .enumerate()
                {
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "polarity {polarity}, load {step}, checkpoint lane {lane}: {actual:e} vs {expected:e}"
                    );
                }
                solution[source.node_xf1 - 1] += 1e-5;
                solution[source.node_xf2 - 1] -= 1e-5;
                solution[last_node] += polarity * 1e-6;
                if step > 0 {
                    solution[source.node_rth - 1] += 0.1;
                }
                source.update(&solution);
                restored.update(&solution);
            }
            let before = restored.accepted_nonlinear_checkpoint().unwrap();
            let branch_start = VBIC_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT
                - 1
                - (4 + BJT_DYNAMIC_CHARGE_COUNT) * BJT_CHARGE_BRANCH_CHECKPOINT_VALUE_COUNT;
            let endpoint_start = 1 + BJT_INTERNAL_STATE_DIM + EXTERNAL_DIM;
            for (lane, value) in [
                (BJT_ACCEPTED_SCALAR_VALUE_COUNT + 1, 0.5),
                (BJT_ACCEPTED_SCALAR_VALUE_COUNT, -1.0),
                (0, Value::NAN),
                (
                    VBIC_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT - 1,
                    Value::INFINITY,
                ),
                (
                    branch_start + endpoint_start,
                    BJT_INTERNAL_STATE_DIM as Value,
                ),
                (branch_start + endpoint_start, IDX_VBI as Value),
                (
                    branch_start + 4 * BJT_CHARGE_BRANCH_CHECKPOINT_VALUE_COUNT + endpoint_start,
                    IDX_VCX as Value,
                ),
            ] {
                let mut corrupt = checkpoint.clone();
                corrupt.state_values[lane] = value;
                assert!(
                    restored
                        .restore_accepted_nonlinear_checkpoint(&corrupt)
                        .is_err(),
                    "corrupt lane {lane} must be rejected"
                );
                assert_eq!(restored.accepted_nonlinear_checkpoint().unwrap(), before);
            }
        }
    }

    fn evaluated_legacy_bjt() -> Bjt {
        let mut bjt = Bjt::new_npn("qcheckpoint".to_string(), 1, 2, 3);
        bjt.set_xyce_compatibility(true);
        bjt.update(&[1.4, 0.76, 0.02]);
        let _ = bjt.charge_snapshot(1.4, 0.76, 0.02, 0.0);
        bjt
    }

    #[test]
    fn legacy_accepted_nonlinear_checkpoint_restores_first_newton_and_charge_caches() {
        let source = evaluated_legacy_bjt();
        let checkpoint = source
            .accepted_nonlinear_checkpoint()
            .expect("legacy accepted state captures");
        assert_eq!(
            checkpoint.state_values.len(),
            BJT_ACCEPTED_NONLINEAR_STATE_VALUE_COUNT
        );

        let mut restored = Bjt::new_npn("qcheckpoint".to_string(), 1, 2, 3);
        restored.set_xyce_compatibility(true);
        restored.update(&[-0.3, 0.1, 0.4]);
        restored
            .restore_accepted_nonlinear_checkpoint(&checkpoint)
            .expect("legacy accepted state restores");
        assert_eq!(
            restored
                .accepted_nonlinear_checkpoint()
                .expect("restored state recaptures"),
            checkpoint
        );

        let mut uninterrupted = source.clone();
        let next = [1.31, 0.70, 0.02];
        uninterrupted.update(&next);
        restored.update(&next);
        let _ = uninterrupted.charge_snapshot(next[0], next[1], next[2], 0.0);
        let _ = restored.charge_snapshot(next[0], next[1], next[2], 0.0);
        assert_eq!(
            restored
                .accepted_nonlinear_checkpoint()
                .expect("resumed next-Newton state captures"),
            uninterrupted
                .accepted_nonlinear_checkpoint()
                .expect("uninterrupted next-Newton state captures")
        );
    }

    #[test]
    fn legacy_checkpoint_validation_rejects_shape_and_topology_corruption() {
        let bjt = evaluated_legacy_bjt();
        let checkpoint = bjt
            .accepted_nonlinear_checkpoint()
            .expect("legacy accepted state captures");

        let mut wrong_shape = checkpoint.clone();
        wrong_shape.state_values.pop();
        assert!(
            bjt.validate_accepted_nonlinear_checkpoint(&wrong_shape)
                .unwrap_err()
                .contains("shape mismatch")
        );

        // The private VBIC-only lanes are absent from the stable legacy wire
        // contract, so an attempted appended lane is rejected by shape before
        // decode can construct runtime state.
        let mut hidden_lane_injection = checkpoint.clone();
        hidden_lane_injection.state_values.push(1.0);
        assert!(
            bjt.validate_accepted_nonlinear_checkpoint(&hidden_lane_injection)
                .unwrap_err()
                .contains("shape mismatch")
        );

        let mut wrong_endpoint = checkpoint.clone();
        let first_endpoint = BJT_ACCEPTED_SCALAR_VALUE_COUNT
            + 2 * BJT_REDUCED_CHECKPOINT_VALUE_COUNT
            + BJT_DYNAMIC_REDUCTION_CHECKPOINT_VALUE_COUNT
            + 1
            + BJT_INTERNAL_STATE_DIM
            + EXTERNAL_DIM;
        wrong_endpoint.state_values[first_endpoint] = BJT_INTERNAL_STATE_DIM as Value;
        assert!(
            bjt.validate_accepted_nonlinear_checkpoint(&wrong_endpoint)
                .unwrap_err()
                .contains("outside its runtime topology")
        );

        let mut wrong_in_range_endpoint = checkpoint;
        wrong_in_range_endpoint.state_values[first_endpoint] = 0.0;
        let error = bjt
            .validate_accepted_nonlinear_checkpoint(&wrong_in_range_endpoint)
            .expect_err("an in-range endpoint outside the live branch pattern must fail");
        assert!(
            error.contains("does not match the live legacy-GP topology"),
            "unexpected error: {error}"
        );

        let corrupt_live_bjt = evaluated_legacy_bjt();
        let mut corrupt_live_snapshot = corrupt_live_bjt.charge_snapshot_cache.get();
        corrupt_live_snapshot.reduction.vbic_transport.q1 = 1.0;
        corrupt_live_bjt
            .charge_snapshot_cache
            .set(corrupt_live_snapshot);
        assert!(
            corrupt_live_bjt
                .accepted_nonlinear_checkpoint()
                .unwrap_err()
                .contains("non-canonical VBIC-only state")
        );
    }

    #[test]
    fn legacy_charge_snapshot_checkpoint_round_trips_exactly() {
        let bjt = evaluated_legacy_bjt();
        let snapshot = bjt.charge_snapshot(1.4, 0.76, 0.02, 0.0);
        let checkpoint = bjt
            .encode_accepted_charge_snapshot_checkpoint(&snapshot)
            .expect("legacy charge snapshot encodes");
        assert_eq!(
            checkpoint.state_values.len(),
            BJT_ACCEPTED_CHARGE_SNAPSHOT_STATE_VALUE_COUNT
        );
        let decoded = bjt
            .decode_accepted_charge_snapshot_checkpoint(&checkpoint)
            .expect("legacy charge snapshot decodes");
        assert!(Bjt::legacy_charge_snapshot_private_state_is_canonical(
            &decoded
        ));
        assert_eq!(
            bjt.encode_accepted_charge_snapshot_checkpoint(&decoded)
                .expect("decoded charge snapshot re-encodes"),
            checkpoint
        );
    }

    #[test]
    fn legacy_charge_snapshot_checkpoint_rejects_private_and_wire_corruption() {
        let bjt = evaluated_legacy_bjt();
        let snapshot = bjt.charge_snapshot(1.4, 0.76, 0.02, 0.0);

        let mut private_corruption = snapshot;
        private_corruption.reduction.vbic_transport.q1 = 1.0;
        assert!(
            bjt.encode_accepted_charge_snapshot_checkpoint(&private_corruption)
                .unwrap_err()
                .contains("non-canonical VBIC-only state")
        );

        let checkpoint = bjt
            .encode_accepted_charge_snapshot_checkpoint(&snapshot)
            .expect("legacy charge snapshot encodes");
        let mut wrong_shape = checkpoint.clone();
        wrong_shape.state_values.pop();
        assert!(
            bjt.validate_accepted_charge_snapshot_checkpoint(&wrong_shape)
                .unwrap_err()
                .contains("shape mismatch")
        );

        let mut non_finite = checkpoint.clone();
        non_finite.state_values[0] = Value::NAN;
        assert!(
            bjt.validate_accepted_charge_snapshot_checkpoint(&non_finite)
                .unwrap_err()
                .contains("non-finite")
        );

        let mut hidden_lane_injection = checkpoint.clone();
        hidden_lane_injection.state_values.push(1.0);
        assert!(
            bjt.validate_accepted_charge_snapshot_checkpoint(&hidden_lane_injection)
                .unwrap_err()
                .contains("shape mismatch")
        );

        let first_endpoint = BJT_DYNAMIC_REDUCTION_CHECKPOINT_VALUE_COUNT
            + 1
            + BJT_INTERNAL_STATE_DIM
            + EXTERNAL_DIM;
        let mut wrong_endpoint = checkpoint;
        wrong_endpoint.state_values[first_endpoint] = 0.0;
        assert!(
            bjt.validate_accepted_charge_snapshot_checkpoint(&wrong_endpoint)
                .unwrap_err()
                .contains("does not match the live legacy-GP topology")
        );
    }

    #[test]
    fn vbic_runtime_returns_an_explicit_checkpoint_blocker() {
        let mut bjt = Bjt::new_npn("qvbic".to_string(), 1, 2, 3);
        bjt.charge_model = BjtChargeModel::Vbic;
        let error = bjt.accepted_nonlinear_checkpoint().unwrap_err();
        assert!(error.contains("qvbic"));
        assert!(error.contains("reduced VBIC"));
        assert!(error.contains("not checkpointable"));
    }
}
