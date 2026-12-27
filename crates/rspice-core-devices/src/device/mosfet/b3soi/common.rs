//! Constants and helpers shared by the BSIM3SOI family (FD/DD/PD).
//!
//! Values are transcribed from ngspice-46 `b3soiddld.c` / `b3soiddset.c` /
//! `b3soiddtemp.c` (the FD and PD sources use the same numeric constants).

use crate::device::mosfet::bsim_junction_depletion;
use crate::op_label::OpLabel;
use crate::{NodeId, Value, device::traits::MatrixStamper};
use std::collections::HashMap;

pub mod params;
pub mod temp;

/// `Deref`/`DerefMut` from a variant's card or size record to the core it
/// embeds as `core`, so `p.field` reads the same for shared and own fields.
macro_rules! deref_core {
    ($outer:ty => $core:ty) => {
        impl std::ops::Deref for $outer {
            type Target = $core;
            #[inline]
            fn deref(&self) -> &$core {
                &self.core
            }
        }
        impl std::ops::DerefMut for $outer {
            #[inline]
            fn deref_mut(&mut self) -> &mut $core {
                &mut self.core
            }
        }
    };
}
pub(crate) use deref_core;

/// The companion currents one SOI charge stamp injects at a time step: one per
/// stored charge (gate, body, drain, back gate and the self-heating thermal
/// node). The integrator produces them together and the stamp is only correct
/// if all five come from the same step, so they travel as one record rather
/// than five interchangeable `Value`s.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct SoiCompanionCurrents {
    pub cqg: Value,
    pub cqb: Value,
    pub cqd: Value,
    pub cqe: Value,
    pub cqth: Value,
}

/// Charge-model output for one B3SOI instance (DD, FD or PD).
///
/// Mirrors the `here->B3SOI*q*` node charges and the `here->B3SOI*c*` intrinsic
/// capacitance matrix that ngspice fills at the end of `B3SOI*load`
/// (b3soi*ld.c:3387-3429) plus the extrinsic S/D-to-substrate spline charges
/// (b3soi*ld.c:3438-3609) and the gate overlap charges (b3soi*ld.c:3655-3784).
///
/// The electrical node charges (`qg/qb/qd/qe`) include the overlap and extrinsic
/// lumps exactly as ngspice does in the `mode>0` branch at b3soi*ld.c:3722-3729,
/// so `qg+qb+qd+qe+qs == 0`. `qth` is the optional self-heating temperature
/// charge (`Cth * delTemp`) filled by the device wrapper. Capacitances are the
/// `gc**b`-style derivatives *before* multiplication by the integration
/// coefficient `ag0` (the device applies `ag0` when it forms the transient
/// companion). All quantities are in device polarity with `mtype` already folded
/// in where ngspice folds it.
#[derive(Debug, Clone, Default)]
pub struct SoiCharge {
    /// Channel direction at evaluation (`here->B3SOI*mode`).
    pub mode: i32,

    // Node charges (after overlap + extrinsic lumping, b3soi*ld.c:3722-3729).
    pub qg: Value,
    pub qb: Value,
    pub qd: Value,
    pub qe: Value,
    pub qth: Value,

    // Intrinsic + overlap capacitance matrix (the `gc**`/ag0 coefficients).
    // Row = charge node, col = controlling node. Drain/source are the *primes*
    // (== external in the supported decks). Already includes overlap and
    // extrinsic S/D-substrate derivatives, matching b3soi*ld.c:3680-3766.
    pub gcggb: Value,
    pub gcgdb: Value,
    pub gcgsb: Value,
    pub gcgeb: Value,
    pub gcbgb: Value,
    pub gcbdb: Value,
    pub gcbsb: Value,
    pub gcbeb: Value,
    pub gcdgb: Value,
    pub gcddb: Value,
    pub gcdsb: Value,
    pub gcdeb: Value,
    pub gcsgb: Value,
    pub gcsdb: Value,
    pub gcssb: Value,
    pub gcseb: Value,
    pub gcegb: Value,
    pub gcedb: Value,
    pub gcesb: Value,
    pub gceeb: Value,

    // Self-heating charge derivatives with respect to the temperature-rise node.
    pub gcg_t: Value,
    pub gcb_t: Value,
    pub gcd_t: Value,
    pub gce_t: Value,
}

impl SoiCharge {
    // Keep current history, AC capacitances and the transient Jacobian in
    // aggregate units. The wrapper fills qth from the total Cth afterwards.
    pub(super) fn scale_electrical(&mut self, m: Value) {
        if m == 1.0 {
            return;
        }
        self.qg *= m;
        self.qb *= m;
        self.qd *= m;
        self.qe *= m;
        self.gcggb *= m;
        self.gcgdb *= m;
        self.gcgsb *= m;
        self.gcgeb *= m;
        self.gcbgb *= m;
        self.gcbdb *= m;
        self.gcbsb *= m;
        self.gcbeb *= m;
        self.gcdgb *= m;
        self.gcddb *= m;
        self.gcdsb *= m;
        self.gcdeb *= m;
        self.gcsgb *= m;
        self.gcsdb *= m;
        self.gcssb *= m;
        self.gcseb *= m;
        self.gcegb *= m;
        self.gcedb *= m;
        self.gcesb *= m;
        self.gceeb *= m;
        self.gcg_t *= m;
        self.gcb_t *= m;
        self.gcd_t *= m;
        self.gce_t *= m;
    }
}

/// Intrinsic electrical and thermal equations for parallel copies. Both
/// thermal power and thermal conductance scale, preserving the temperature
/// rise of a single copy. IC voltage constraints are stamped separately.
pub(super) struct ParallelDc<'a, S> {
    pub(super) matrix: &'a mut S,
    pub(super) m: Value,
}

impl<S: MatrixStamper> MatrixStamper for ParallelDc<'_, S> {
    fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
        self.matrix.stamp(row, col, self.m * value);
    }

    fn stamp_rhs(&mut self, index: NodeId, value: Value) {
        self.matrix.stamp_rhs(index, self.m * value);
    }
}

/// Input branch voltages for the DC eval, already in device polarity
/// (`mtype` folded in by the caller) and *before* the normal/inverse swap.
///
/// `vbs`,`vgs`,`vds`,`ves`,`vps` correspond to the ngspice `vbs`/`vgs`/`vds`/
/// `ves`/`vps` after limiting (b3soi*ld.c:836).
#[derive(Debug, Clone, Copy, Default)]
pub struct SoiBias {
    pub vbs: Value,
    pub vgs: Value,
    pub vds: Value,
    pub ves: Value,
    pub vps: Value,
    pub del_temp: Value,
}

/// Whether two biases are the same point, field for field.
#[inline]
pub(crate) fn biases_match(a: SoiBias, b: SoiBias) -> bool {
    a.vbs == b.vbs
        && a.vgs == b.vgs
        && a.vds == b.vds
        && a.ves == b.ves
        && a.vps == b.vps
        && a.del_temp == b.del_temp
}

/// The OP-report region, judged in the channel's operating frame: `vgs`/`vds`
/// in normal mode, `vgd`/`vsd` in inverse mode (`mode < 0`).
pub(crate) fn op_report_region(bias: SoiBias, mode: i32, von: Value, vdsat: Value) -> OpLabel {
    let (vgs_mode, vds_mode) = if mode >= 0 {
        (bias.vgs, bias.vds)
    } else {
        (bias.vgs - bias.vds, -bias.vds)
    };
    if vgs_mode < von {
        OpLabel::SUBTHRESHOLD
    } else if vds_mode > vdsat {
        OpLabel::SATURATION
    } else {
        OpLabel::LINEAR
    }
}

/// Instance geometry inputs needed by the B3SOIDD and B3SOIPD sizing passes.
#[derive(Debug, Clone, Copy)]
pub struct SoiGeometry {
    pub l: Value,
    pub w: Value,
    pub drain_area: Value,
    pub source_area: Value,
    pub drain_squares: Value,
    pub source_squares: Value,
    pub drain_perimeter: Value,
    pub source_perimeter: Value,
    pub body_squares: Value,
    pub rth0: Value,
    pub cth0: Value,
    pub nseg: Value,
    pub frbody: Value,
}

pub(crate) const B3SOI_MOBMOD_VALUES: &[i32] = &[0, 1, 2, 3];
pub(crate) const B3SOI_CAPMOD_VALUES: &[i32] = &[0, 1, 2, 3];
pub(crate) const B3SOI_SHMOD_VALUES: &[i32] = &[0, 1];
pub(crate) const B3SOI_BINUNIT_VALUES: &[i32] = &[0, 1, 2];
pub(crate) const B3SOI_PARAMCHK_VALUES: &[i32] = &[0, 1];

/// Source-dialect compatibility for native BSIMSOI models.
///
/// Ngspice exposes the BSIMSOI families as LEVEL=55/56/57. Xyce exposes
/// BSIMSOI3 as LEVEL=10 and uses SOIMOD to select the same physical family, but
/// a few equations and setup formulas differ from the ngspice ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum B3SoiDialect {
    Ngspice,
    Xyce,
}

pub(crate) fn model_selector(
    params: &HashMap<String, Value>,
    name: &str,
    default: i32,
    allowed: &[i32],
) -> Result<i32, String> {
    let Some(value) = params.get(name).copied() else {
        return Ok(default);
    };

    let rounded = value.round();
    if !value.is_finite() || (value - rounded).abs() > 1.0e-12 {
        return Err(format!(
            "{name} selector must be a finite integer, got {name}={value}"
        ));
    }

    for candidate in allowed {
        if (rounded - *candidate as Value).abs() <= 1.0e-12 {
            return Ok(*candidate);
        }
    }

    Err(format!(
        "{name}={value} is unsupported; supported finite integer values are {}",
        selector_values(allowed)
    ))
}

pub(crate) fn mobmod_selector(
    params: &HashMap<String, Value>,
    default: i32,
    allowed: &[i32],
) -> Result<i32, String> {
    let Some(value) = params.get("MOBMOD").copied() else {
        return Ok(default);
    };

    if !value.is_finite() {
        return Err(format!(
            "MOBMOD selector must be finite for ngspice integer coercion, got MOBMOD={value}"
        ));
    }

    let selected = (value + 0.5).floor();
    for candidate in allowed {
        if (selected - *candidate as Value).abs() <= 1.0e-12 {
            return Ok(*candidate);
        }
    }

    Err(format!(
        "MOBMOD={value} coerces to unsupported integer {selected:.0}; supported values are {}",
        selector_values(allowed)
    ))
}

fn selector_values(allowed: &[i32]) -> String {
    allowed
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join("/")
}

/// Binned model parameter: nominal value plus L/W/cross-term dependence.
///
/// `b3soi{dd,fd,pd}temp.c` evaluate every binned family as
/// `v + l*Inv_L + w*Inv_W + p*Inv_LW`.
#[derive(Debug, Clone, Copy)]
pub struct Binned {
    pub v: Value,
    pub l: Value,
    pub w: Value,
    pub p: Value,
}

impl Binned {
    #[inline]
    pub fn eval(&self, inv_l: Value, inv_w: Value, inv_lw: Value) -> Value {
        self.v + self.l * inv_l + self.w * inv_w + self.p * inv_lw
    }
}

/// A finite model-card value, or `None` when the card omits it.
#[inline]
pub(crate) fn get(map: &HashMap<String, Value>, key: &str) -> Option<Value> {
    map.get(key).copied().filter(|v| v.is_finite())
}

#[inline]
pub(crate) fn val(map: &HashMap<String, Value>, key: &str, default: Value) -> Value {
    get(map, key).unwrap_or(default)
}

/// Fetch a binned family: `name`, `L<name>`, `W<name>`, `P<name>`.
pub(crate) fn binned(
    map: &HashMap<String, Value>,
    name: &str,
    v_def: Value,
    l_def: Value,
    w_def: Value,
    p_def: Value,
) -> Binned {
    Binned {
        v: val(map, name, v_def),
        l: val(map, &format!("L{name}"), l_def),
        w: val(map, &format!("W{name}"), w_def),
        p: val(map, &format!("P{name}"), p_def),
    }
}

/// `exp(34.0)` guard value (ngspice `MAX_EXP`).
pub const MAX_EXP: Value = 5.834617425e14;
/// `exp(-34.0)` guard value (ngspice `MIN_EXP`).
pub const MIN_EXP: Value = 1.713908431e-15;
/// Exponent magnitude threshold (ngspice `EXP_THRESHOLD`).
pub const EXP_THRESHOLD: Value = 34.0;
/// `exp(100.0)` guard value (ngspice `MAX_EXPL`, used by the PD threshold chain).
pub const MAX_EXPL: Value = 2.688117142e43;
/// `exp(-100.0)` guard value (ngspice `MIN_EXPL`).
pub const MIN_EXPL: Value = 3.720075976e-44;
/// PD exponent magnitude threshold (ngspice `EXPL_THRESHOLD`).
pub const EXPL_THRESHOLD: Value = 100.0;
/// Oxide permittivity used by the Berkeley source (F/m).
pub const EPSOX: Value = 3.453133e-11;
/// Silicon permittivity used by the Berkeley source (F/m).
pub const EPSSI: Value = 1.03594e-10;
/// Electron charge used by the Berkeley source (C).
pub const CHARGE_Q: Value = 1.60219e-19;
/// Boltzmann constant over charge, `Kb / q` (V/K).
pub const KB_OVER_Q: Value = 8.617087e-5;
/// Energy gap at 300K used by the diode/BJT blocks (eV).
pub const EG300: Value = 1.115;
/// Pi as written in the Berkeley source (`#define PI 3.141592654`);
/// using the full-precision constant would break bit-parity with the
/// reference model equations.
#[allow(clippy::approx_constant)]
pub const PI: Value = 3.141592654;

// Smoothing deltas from b3soiddld.c (kept with their original names).
pub const DELTA_1: Value = 0.02;
pub const DELTA_3: Value = 0.02;
pub const DELTA_4: Value = 0.02;
pub const DELT_VBS0EFF: Value = 0.02;
pub const DELT_VBSMOS: Value = 0.005;
pub const DELT_VBSEFF: Value = 0.005;
pub const DELT_XCSAT: Value = 0.2;
pub const DELT_VBS0DIO: Value = 1e-7;
pub const DELTA_VCSCV: Value = 0.0004;
pub const DELT_VBSDIO: Value = 0.01;
pub const CONST_2OV3: Value = 0.6666666666;
pub const OFF_VBSDIO: Value = 2e-2;
pub const QEX_FACT: Value = 20.0;

/// Per-iteration absolute voltage limiter (`B3SOIDDlimit`, b3soiddld.c:76).
///
/// Limits the change of an absolute node voltage between Newton iterations.
/// Sets `*check = true` when limiting kicks in (ngspice increments
/// `CKTnoncon`).
#[inline]
pub fn soi_limit(vnew: Value, vold: Value, limit: Value, check: &mut bool) -> Value {
    let mut vnew = vnew;
    if vnew.is_nan() || vold.is_nan() {
        // ngspice resets the prediction to 0.0 and flags non-convergence.
        vnew = 0.0;
        *check = true;
        return vnew;
    }
    let t0 = vnew - vold;
    if t0.abs() > limit {
        vnew = if t0 > 0.0 { vold + limit } else { vold - limit };
        *check = true;
    }
    vnew
}

/// One Xyce-style instance initial-condition voltage constraint.
///
/// Xyce models explicit MOS `IC=` entries as internal branch-current unknowns
/// during the operating-point solve. The branch enforces `V(pos)-V(neg)=value`
/// in DC/OP mode and is reduced to an isolated identity equation outside OP so
/// the additional unknown remains well-conditioned without constraining the
/// transient waveform.
#[derive(Debug, Clone, Copy)]
pub struct B3SoiIcConstraint {
    pub node_pos: NodeId,
    pub node_neg: NodeId,
    pub value: Value,
    branch_ordinal: NodeId,
    branch_matrix_index: NodeId,
}

impl B3SoiIcConstraint {
    pub fn new(node_pos: NodeId, node_neg: NodeId, value: Value, branch_ordinal: NodeId) -> Self {
        Self {
            node_pos,
            node_neg,
            value,
            branch_ordinal,
            branch_matrix_index: 0,
        }
    }

    #[inline]
    pub fn branch_ordinal(self) -> NodeId {
        self.branch_ordinal
    }

    #[inline]
    pub fn branch_matrix_index(self) -> NodeId {
        self.branch_matrix_index
    }

    #[inline]
    fn with_branch_matrix_index(mut self, num_nodes: NodeId) -> Self {
        self.branch_matrix_index = num_nodes + self.branch_ordinal;
        self
    }
}

/// Parsed B3SOI instance `IC=` constraints.
#[derive(Debug, Clone, Copy, Default)]
pub struct B3SoiInstanceIc {
    constraints: [Option<B3SoiIcConstraint>; 5],
}

impl B3SoiInstanceIc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_vds(
        &mut self,
        node_drain: NodeId,
        node_source: NodeId,
        value: Value,
        branch_ordinal: NodeId,
    ) {
        self.constraints[0] = Some(B3SoiIcConstraint::new(
            node_drain,
            node_source,
            value,
            branch_ordinal,
        ));
    }

    pub fn set_vgs(
        &mut self,
        node_gate: NodeId,
        node_source: NodeId,
        value: Value,
        branch_ordinal: NodeId,
    ) {
        self.constraints[1] = Some(B3SoiIcConstraint::new(
            node_gate,
            node_source,
            value,
            branch_ordinal,
        ));
    }

    pub fn set_vbs(
        &mut self,
        node_body: NodeId,
        node_source: NodeId,
        value: Value,
        branch_ordinal: NodeId,
    ) {
        self.constraints[2] = Some(B3SoiIcConstraint::new(
            node_body,
            node_source,
            value,
            branch_ordinal,
        ));
    }

    pub fn set_ves(
        &mut self,
        node_e: NodeId,
        node_source: NodeId,
        value: Value,
        branch_ordinal: NodeId,
    ) {
        self.constraints[3] = Some(B3SoiIcConstraint::new(
            node_e,
            node_source,
            value,
            branch_ordinal,
        ));
    }

    pub fn set_vps(
        &mut self,
        node_p: NodeId,
        node_source: NodeId,
        value: Value,
        branch_ordinal: NodeId,
    ) {
        self.constraints[4] = Some(B3SoiIcConstraint::new(
            node_p,
            node_source,
            value,
            branch_ordinal,
        ));
    }

    pub fn constraints(&self) -> &[Option<B3SoiIcConstraint>; 5] {
        &self.constraints
    }

    pub fn is_empty(&self) -> bool {
        self.constraints.iter().all(Option::is_none)
    }

    pub fn resolve_branch_matrix_indices(&mut self, num_nodes: NodeId) {
        for constraint in self.constraints.iter_mut().flatten() {
            *constraint = constraint.with_branch_matrix_index(num_nodes);
        }
    }

    pub fn stamp(&self, operating_point_mode: bool, matrix: &mut impl MatrixStamper) {
        for constraint in self.constraints.iter().flatten().copied() {
            let branch = constraint.branch_matrix_index();
            if branch == 0 {
                continue;
            }

            if operating_point_mode {
                stamp_voltage_constraint(
                    matrix,
                    constraint.node_pos,
                    constraint.node_neg,
                    branch,
                    constraint.value,
                );
            } else {
                matrix.stamp(branch, branch, 1.0);
            }
        }
    }
}

#[inline]
fn stamp_voltage_constraint(
    matrix: &mut impl MatrixStamper,
    node_pos: NodeId,
    node_neg: NodeId,
    branch: NodeId,
    value: Value,
) {
    if node_pos != 0 {
        matrix.stamp(branch, node_pos, 1.0);
        matrix.stamp(node_pos, branch, 1.0);
    }
    if node_neg != 0 {
        matrix.stamp(branch, node_neg, -1.0);
        matrix.stamp(node_neg, branch, -1.0);
    }
    matrix.stamp_rhs(branch, value);
}

/// The instance state every B3SOI variant keeps the same way: the terminal
/// GMIN, the bypass and limiter flags, the `OFF`, `DEBUG` and startup flags,
/// and the instance `IC=` constraints. Each variant embeds it as `core`, so
/// `self.field` and these methods read the same on DD, FD and PD.
#[derive(Debug, Clone)]
pub struct SoiInstanceCore {
    /// Number of equivalent parallel devices, each with its own geometry.
    pub multiplier: Value,
    /// Xyce-style BSIMSOI3 terminal GMIN for the variant's GMIN branches.
    pub(crate) eval_gmin: Value,
    /// DC/operating-point mode, set by the engine before each analysis phase.
    /// It gates the variant's DC-only convergence aids.
    pub(crate) dc_mode: std::cell::Cell<bool>,
    /// The operating-point startup holds the temperature-rise node at zero
    /// before the self-heated solve.
    pub(crate) self_heating_startup_disabled: std::cell::Cell<bool>,
    /// The deck marked this instance `OFF`, so its MODEINITJCT startup bias is
    /// the load's zero-junction arm.
    pub(crate) initial_off: bool,
    /// Xyce's global `DEVICE VOLTLIM`: the first operating-point load takes
    /// the gate seed and every Newton iterate is limited. Cleared, each load
    /// reads the solution as it stands.
    pub(crate) voltage_limiting: bool,
    /// Transient device-bypass tolerances `(reltol, current abstol, vntol)`,
    /// the ngspice `CKTreltol`/`CKTabstol`/`CKTvoltTol` triple. `None`
    /// disables bypass (DC operating point never bypasses).
    pub(crate) bypass_tolerances: std::cell::Cell<Option<(Value, Value, Value)>>,
    /// Bypass engaged for the current Newton iterate (ngspice `ByPass`): the
    /// device state (`bias`, `op`, mode, charge partition) is frozen and the
    /// stamps reuse the previous evaluation.
    pub(crate) bypass_active: std::cell::Cell<bool>,
    /// Running count of Newton iterates this device answered from the frozen
    /// linearization. An accuracy comparison between bypass off and on is
    /// vacuous unless this is non-zero, so the count is the evidence that the
    /// option did anything at all.
    pub(crate) bypass_hits: std::cell::Cell<u64>,
    /// Set at the start of every timestep attempt (ngspice `MODEINITPRED`):
    /// the next `update` must perform a full evaluation so the bypass anchor
    /// always belongs to the current timestep.
    pub(crate) force_full_eval: std::cell::Cell<bool>,
    /// The previous full evaluation engaged a limiter (ngspice `Check != 0`),
    /// which disqualifies the next iterate from bypassing.
    pub(crate) last_limited: std::cell::Cell<bool>,
    /// `DEBUG=-1` instance flag (ngspice `debugMod`): the charge state is
    /// still evaluated for probes, but `ChargeComputationNeeded` is forced to
    /// zero before the companion assembly, so the device contributes no
    /// dynamic charges to the matrix, RHS, or LTE - the transient runs
    /// quasi-statically.
    pub(crate) charges_suppressed: bool,
    /// Xyce-style explicit instance `IC=` constraints, loaded as internal MNA
    /// branch equations during the operating-point solve.
    pub(crate) instance_ic: B3SoiInstanceIc,
}

impl SoiInstanceCore {
    /// A fresh instance's state. `dc_mode` is the variant's starting mode
    /// (cleared for DD, set for FD and PD) until the engine sets it.
    pub(crate) fn new(dc_mode: bool) -> Self {
        Self {
            multiplier: 1.0,
            eval_gmin: 0.0,
            dc_mode: std::cell::Cell::new(dc_mode),
            self_heating_startup_disabled: std::cell::Cell::new(false),
            initial_off: false,
            voltage_limiting: true,
            bypass_tolerances: std::cell::Cell::new(None),
            bypass_active: std::cell::Cell::new(false),
            bypass_hits: std::cell::Cell::new(0),
            force_full_eval: std::cell::Cell::new(true),
            last_limited: std::cell::Cell::new(false),
            charges_suppressed: false,
            instance_ic: B3SoiInstanceIc::new(),
        }
    }

    /// Enable the ngspice transient device bypass with the engine's
    /// `(reltol, current abstol, vntol)` triple, or disable it with `None`.
    ///
    /// This is a speed option and nothing more. ngspice ships `CKTbypass = 0`
    /// (cktinit.c:54, cktntask.c:105) and its own SOI decks never set it, so
    /// the bypass blocks (b3soiddld.c:589-647, b3soifdld.c:560-618,
    /// b3soipdld.c:515-565) are not on the path by which ngspice converges
    /// anything; they are opt-in through `.options bypass`. Freezing a
    /// stationary device trades a bounded accuracy risk for skipped
    /// evaluations, so the default stays off and a run being compared against
    /// another should leave it off.
    pub fn set_bypass_tolerances(&self, tolerances: Option<(Value, Value, Value)>) {
        self.bypass_tolerances.set(tolerances);
        self.bypass_active.set(false);
    }

    /// Newton iterates this device answered from its frozen linearization.
    pub fn bypass_hits(&self) -> u64 {
        self.bypass_hits.get()
    }

    /// `DEBUG=-1` (ngspice `debugMod == -1`): evaluate charges for probes but
    /// contribute no dynamic charges to the matrix, RHS, or LTE.
    pub fn set_debug_mod(&mut self, debug_mod: i32) {
        self.charges_suppressed = debug_mod == -1;
    }

    /// The deck marked this instance `OFF`, so its first DC load is the
    /// zero-junction MODEINITJCT arm (b3soiddld.c:407, b3soifdld.c:377,
    /// b3soipdld.c:376).
    pub fn set_initially_off(&mut self, off: bool) {
        self.initial_off = off;
    }

    /// True when the deck marked this instance `OFF`.
    pub fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// Apply Xyce's global `DEVICE VOLTLIM` policy. Xyce's `voltageLimiterFlag`
    /// gates both the initJct gate seed and the per-iterate node, body and
    /// temperature-rise limiters (N_DEV_MOSFET_B3SOI.C:8866, 8981, 9022); an
    /// `OFF` instance opens at zero junction bias either way (:8896).
    #[doc(hidden)]
    pub fn set_voltage_limiting_enabled(&mut self, enabled: bool) {
        self.voltage_limiting = enabled;
    }

    pub fn set_instance_ic(&mut self, instance_ic: B3SoiInstanceIc) {
        self.instance_ic = instance_ic;
    }

    pub fn instance_ic(&self) -> &B3SoiInstanceIc {
        &self.instance_ic
    }

    pub fn resolve_instance_ic_branches(&mut self, num_nodes: NodeId) {
        self.instance_ic.resolve_branch_matrix_indices(num_nodes);
    }

    pub fn set_eval_gmin(&mut self, gmin: Value) {
        self.eval_gmin = if gmin.is_finite() && gmin > 0.0 {
            gmin
        } else {
            0.0
        };
    }

    pub fn eval_gmin(&self) -> Value {
        self.eval_gmin
    }

    /// Whether `DEBUG=-1` suppresses this device's charge contributions.
    pub fn charges_suppressed(&self) -> bool {
        self.charges_suppressed
    }

    /// Hold the temperature-rise node at zero (`true`) for the isothermal
    /// operating-point startup, or release it.
    #[doc(hidden)]
    pub fn set_self_heating_startup_disabled(&self, disabled: bool) {
        self.self_heating_startup_disabled.set(disabled);
        self.bypass_active.set(false);
        self.force_full_eval.set(true);
        self.last_limited.set(false);
    }

    pub(crate) fn stamp_instance_ic(&self, matrix: &mut impl MatrixStamper) {
        self.instance_ic.stamp(self.dc_mode.get(), matrix);
    }
}

#[inline]
pub(crate) fn stamp(matrix: &mut impl MatrixStamper, row: NodeId, col: NodeId, value: Value) {
    if row != 0 && col != 0 && value != 0.0 {
        matrix.stamp(row, col, value);
    }
}

#[inline]
pub(crate) fn stamp_rhs(matrix: &mut impl MatrixStamper, node: NodeId, value: Value) {
    if node != 0 && value != 0.0 {
        matrix.stamp_rhs(node, value);
    }
}

#[inline]
pub(crate) fn stamp_conductance(matrix: &mut impl MatrixStamper, a: NodeId, b: NodeId, g: Value) {
    if g <= 0.0 || a == b {
        return;
    }
    stamp(matrix, a, a, g);
    stamp(matrix, a, b, -g);
    stamp(matrix, b, a, -g);
    stamp(matrix, b, b, g);
}

/// Smooth `dvt2`-type discontinuity guard (b3soiddld.c:1020-1031 pattern).
/// Returns `(T1, T2)` where `T1 = 1 + dvt2*Vb` (smoothed) and `T2 = dT1/dVb`.
#[inline]
pub(crate) fn smooth_dvt2(dvt2: Value, vb: Value) -> (Value, Value) {
    let t0 = dvt2 * vb;
    if t0 >= -0.5 {
        (1.0 + t0, dvt2)
    } else {
        let t4 = 1.0 / (3.0 + 8.0 * t0);
        ((1.0 + 3.0 * t0) * t4, dvt2 * t4 * t4)
    }
}

/// Smooth `etab` guard (b3soiddld.c:1063-1074). Returns `(T3, dT3/dVb)`.
#[inline]
pub(crate) fn smooth_etab(eta0: Value, etab: Value, vb: Value) -> (Value, Value) {
    let t3 = eta0 + etab * vb;
    if t3 < 1.0e-4 {
        let t9 = 1.0 / (3.0 - 2.0e4 * t3);
        ((2.0e-4 - t3) * t9, t9 * t9 * etab)
    } else {
        (t3, etab)
    }
}

/// DEXP: the BSIMSOI3 exponential with an upper linear extension and a
/// constant lower tail. Returns the value and its derivative factor.
#[inline]
pub(crate) fn dexp(arg: Value) -> (Value, Value) {
    if arg > EXPL_THRESHOLD {
        (MAX_EXPL * (1.0 + arg - EXPL_THRESHOLD), MAX_EXPL)
    } else if arg < -EXPL_THRESHOLD {
        (MIN_EXPL, 0.0)
    } else {
        let e = arg.exp();
        (e, e)
    }
}

/// `T3(v)` and `dT3/dVb` of the gate-sidewall junction charge, extended
/// linearly above `dio_max` (b3soipdld.c:3345-3370).
#[inline]
pub(crate) fn junction_t3(
    v: Value,
    dio_max: Value,
    phi_bswg: Value,
    mjswg: Value,
) -> (Value, Value) {
    let (mut t3, dt3_dvb) = bsim_junction_depletion(v.min(dio_max), phi_bswg, mjswg);
    if v > dio_max {
        t3 += dt3_dvb * (v - dio_max);
    }
    (t3, dt3_dvb)
}

#[cfg(test)]
mod tests {
    use super::junction_t3;

    /// Near zero bias the gate-sidewall junction charge per unit capacitance
    /// is `v*(1 + MJSWG*v/(2*PBSWG))` to second order, and it keeps that
    /// relative precision however small the bias: a companion divides the
    /// charge's absolute error by dt, so a charge rounded to a quantum of
    /// `PBSWG*EPSILON` left a 1e-19 s step unable to move it at all.
    #[test]
    fn gate_sidewall_junction_charge_keeps_its_relative_precision_near_zero_bias() {
        for (phi, grading) in [(0.7, 0.5), (0.3, 0.33), (0.9, 1.0), (9.99, 1.2861)] {
            for v in [1e-18, -1e-18, 3.4e-18, -3.4e-18, 1e-12, -1e-9] {
                let (t3, _) = junction_t3(v, 0.9 * phi, phi, grading);
                let expected = v * (1.0 + 0.5 * grading * v / phi);
                assert!(
                    (t3 - expected).abs() <= expected.abs() * 1e-12,
                    "T3({v:e}) = {t3:e}, expected {expected:e} (PBSWG={phi}, MJSWG={grading})"
                );
            }
        }
    }
}
