//! Diode device model

mod event_regularity;
pub(crate) mod idealized;
mod prepared;

use crate::constants::PhysicalConstants;
use crate::device::traits::{MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice};
use crate::numerics::integration::{
    BranchChargeHistory, CompanionCoefficients, nonlinear_charge_companion_terms,
};
use crate::solver::{CscIndex, StaticMatrix};
use crate::{NodeId, Value};
use idealized::IdealizedDiode;
pub use prepared::PreparedDiode;

/// SPICE reference temperature, 27C in Kelvin (ngspice REFTEMP).
const REFTEMP: Value = 300.15;
const EPSMIN: Value = 1.0e-28;
const MAX_EXP_ARG: Value = 100.0;
// Xyce's diode model uses the same 100.0 exponent ceiling for reverse
// breakdown as for the forward junction.  A lower ceiling changes the
// breakdown I/V curve itself (the linear continuation becomes the model),
// which is observable in cold, low-Is Level=2 sweeps.
const BREAKDOWN_EXP_ARG_MAX: Value = 100.0;
/// QSPICE runs a diode's breakdown exponential on its tangent past an
/// argument of 500: BV=5, IBV=1e-10 draws IBV*exp(500)*(1+x-500) from
/// -17.93 V on, -1.136011e209 A at -20 V and -1.198926e210 A at -40 V.
const QSPICE_BREAKDOWN_EXP_ARG_MAX: Value = 500.0;
/// Below this the exponential is zero in a double: half the smallest one is
/// `exp(-745.13)`. A junction far from breakdown asks for `exp(-38600)`, on
/// which a mathematics library takes its slow path for an underflow.
const EXP_ARG_OF_ZERO: Value = -746.0;

/// Oxide permittivity used by the LEVEL=3 metal/poly overlap capacitances
/// (ngspice const.h `CONSTepsSiO2`).
const EPS_SIO2: Value = 3.4531479969e-11;

/// Which diode formulation a `.model` card selected.
///
/// ngspice implements LEVEL 1 and 3 in the same `dio` device and rejects
/// LEVEL 2; Xyce implements 1 and 2 and has no LEVEL 3. RSpice carries all
/// three because its conformance corpora include decks from both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiodeLevel {
    /// Legacy SPICE junction diode (no LEVEL, LEVEL=0, or LEVEL=1).
    Legacy,
    /// Xyce/PSpice LEVEL=2, which differs in its junction-temperature law.
    Pspice,
    /// ngspice LEVEL=3: the geometric foundry diode.
    ///
    /// Same evaluator as `Legacy` — the parameters that foundry cards lean on
    /// (JSW, CJP, JTUN, TLEV/TLEVC) are level-independent in ngspice. Only
    /// three behaviours actually branch on the level: W/L derives AREA and PJ,
    /// the breakdown knee current scales with area rather than multiplicity
    /// alone, and metal/poly overlap capacitances exist at all.
    Geometric,
}

impl DiodeLevel {
    /// Classify a numeric `LEVEL=` selector. Unknown levels are rejected
    /// earlier by `validate_diode_model_level`.
    fn from_selector(level: Value) -> Self {
        if !level.is_finite() {
            return Self::Legacy;
        }
        if (level - 2.0).abs() <= 1.0e-9 {
            Self::Pspice
        } else if (level - 3.0).abs() <= 1.0e-9 {
            Self::Geometric
        } else {
            Self::Legacy
        }
    }
}

/// SPICE temperature-equation coefficients (ngspice TLEV/TLEVC and Xyce TIKF).
///
/// `tlev` selects the saturation-current and breakdown-voltage laws; `tlevc`
/// selects the junction-potential and depletion-capacitance laws. The two are
/// independent, and foundry cards routinely set `TLEVC=1` to replace the
/// bandgap-derived capacitance shift with measured linear coefficients.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DiodeTemperatureModel {
    /// Saturation-current / breakdown temperature-equation selector.
    pub tlev: u8,
    /// Junction-capacitance / potential temperature-equation selector.
    pub tlevc: u8,
    /// First bandgap correction factor (TLEV=2 only).
    pub gap1: Value,
    /// Second bandgap correction factor (TLEV=2 only).
    pub gap2: Value,
    /// Breakdown-voltage temperature coefficient (ngspice TCV).
    pub tcv: Value,
    /// Whether TCV was authored, selecting the ngspice breakdown law.
    pub tcv_given: bool,
    /// Bottom junction-potential temperature coefficient (TLEVC=1).
    pub tpb: Value,
    /// Sidewall junction-potential temperature coefficient (TLEVC=1).
    pub tphp: Value,
    /// Bottom junction-capacitance temperature coefficient (TLEVC=1).
    pub cta: Value,
    /// Sidewall junction-capacitance temperature coefficient (TLEVC=1).
    pub ctp: Value,
    /// Series-resistance linear temperature coefficient (TRS/TRS1).
    pub trs1: Value,
    /// Series-resistance quadratic temperature coefficient (TRS2).
    pub trs2: Value,
    /// Grading-coefficient linear temperature coefficient (TM1).
    pub tm1: Value,
    /// Grading-coefficient quadratic temperature coefficient (TM2).
    pub tm2: Value,
    /// Transit-time linear temperature coefficient (TTT1).
    pub ttt1: Value,
    /// Transit-time quadratic temperature coefficient (TTT2).
    pub ttt2: Value,
    /// Forward high-injection knee linear temperature coefficient (TIKF).
    pub tikf: Value,
}

impl Default for DiodeTemperatureModel {
    fn default() -> Self {
        Self {
            tlev: 0,
            tlevc: 0,
            gap1: 7.02e-4,
            gap2: 1108.0,
            tcv: 0.0,
            tcv_given: false,
            tpb: 0.0,
            tphp: 0.0,
            cta: 0.0,
            ctp: 0.0,
            trs1: 0.0,
            trs2: 0.0,
            tm1: 0.0,
            tm2: 0.0,
            ttt1: 0.0,
            ttt2: 0.0,
            tikf: 0.0,
        }
    }
}

impl DiodeTemperatureModel {
    /// The `1 + c1·dt + c2·dt²` polynomial ngspice applies to RS, MJ and TT.
    fn quadratic_factor(first: Value, second: Value, delta_t: Value) -> Value {
        let factor = 1.0 + first * delta_t + second * delta_t * delta_t;
        if factor.is_finite() && factor > 0.0 {
            factor
        } else {
            1.0
        }
    }
}

/// Band-to-band tunneling branch (ngspice `dio` JTUN/JTUNSW family).
///
/// This is the reverse-bias mechanism foundry junction diodes are actually
/// characterised on. For the GF180MCU PDK it outranks avalanche breakdown by
/// an order of magnitude — at −12.13 V an `np_3p3` sources 1.61 A of tunneling
/// current against 0.19 A of breakdown current — so a diode that models
/// breakdown but not tunneling is not merely imprecise in reverse, it is
/// wrong by orders of magnitude.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct DiodeTunneling {
    /// Bottom tunneling saturation current, scaled by AREA (JTUN).
    pub bottom: Value,
    /// Sidewall tunneling saturation current, scaled by PJ (JTUNSW).
    pub sidewall: Value,
    /// Whether JTUN was authored; ngspice gates the branch on this.
    pub bottom_given: bool,
    /// Whether JTUNSW was authored.
    pub sidewall_given: bool,
    /// Tunneling emission coefficient (NTUN).
    pub emission: Value,
    /// Tunneling saturation-current temperature exponent (XTITUN).
    pub exponent: Value,
    /// Bandgap correction applied to the tunneling temperature law (KEG).
    pub bandgap_factor: Value,
}

impl Default for DiodeTunneling {
    fn default() -> Self {
        Self {
            bottom: 0.0,
            sidewall: 0.0,
            bottom_given: false,
            sidewall_given: false,
            emission: 30.0,
            exponent: 3.0,
            bandgap_factor: 1.0,
        }
    }
}

/// Pre-computed stamp indices for O(1) matrix access (2-terminal device)
#[derive(Debug, Clone, Default)]
pub struct DiodeIndices {
    /// Matrix stamps: (anode,anode), (anode,cathode), (cathode,anode), (cathode,cathode)
    pub aa: Option<CscIndex>,
    pub ac: Option<CscIndex>,
    pub ca: Option<CscIndex>,
    pub cc: Option<CscIndex>,
}

/// Immutable, temperature-resolved Level-1 bottom-junction characteristic.
///
/// This is the canonical static junction law shared by the native diode and
/// analyses such as harmonic balance that evaluate a device at many
/// collocation samples without using its Newton-history state.  The optional
/// breakdown voltage is the already temperature-adjusted, IBV-matched value,
/// not the raw value authored on the model card.
/// The conductance at which QSPICE runs a forward-biased diode onto its
/// tangent, per unit of AREA*M (S).
const QSPICE_DIODE_CONDUCTANCE_LIMIT: Value = 1.0e6;

#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct ResolvedDiodeJunction {
    saturation_current: Value,
    emission_voltage: Value,
    breakdown: Option<(Value, Value)>,
    idealized: Option<IdealizedDiode>,
    /// The default dialect's forward conductance limit, 1e6 S times AREA*M;
    /// infinite in the other dialects and for the native diode, which limits
    /// its whole law.
    conductance_limit: Value,
    /// LTspice's breakdown knee current (IBV scaled by AREA*M), which the
    /// default dialect follows; `None` is the ngspice and Xyce law.
    ltspice_breakdown_current: Option<Value>,
    /// The low-level breakdown current beside it: IBVL scaled by AREA*M, and
    /// its emission voltage NBVL*Vt. `None` without an IBVL.
    low_level_breakdown: Option<(Value, Value)>,
    /// The junction GMIN the diode stamps beside this law in every analysis
    /// ([`Diode::stamped_current_and_conductance`]); zero for the bare law.
    gmin: Value,
    series_noise_factor: Value,
}

impl ResolvedDiodeJunction {
    fn new(
        saturation_current: Value,
        emission_voltage: Value,
        breakdown_voltage: Option<Value>,
        breakdown_emission_voltage: Value,
    ) -> Self {
        Self {
            saturation_current,
            emission_voltage,
            breakdown: breakdown_voltage.map(|voltage| (voltage, breakdown_emission_voltage)),
            idealized: None,
            conductance_limit: Value::INFINITY,
            ltspice_breakdown_current: None,
            low_level_breakdown: None,
            gmin: 0.0,
            series_noise_factor: 1.0,
        }
    }

    #[doc(hidden)]
    pub fn series_noise_factor(self) -> Value {
        self.series_noise_factor
    }

    /// The current and conductance the diode stamps: the law of
    /// [`Self::current_and_conductance`] with the junction GMIN beside it, as
    /// DC and transient load it (Xyce's N_DEV_Diode.C adds `gmin*Vd` in every
    /// region; ngspice's dioload.c adds `CKTgmin*vd`).
    #[doc(hidden)]
    pub fn stamped_current_and_conductance(self, voltage: Value) -> (Value, Value) {
        let (current, conductance) = self.current_and_conductance(voltage);
        if self.gmin == 0.0 {
            (current, conductance)
        } else {
            (current + self.gmin * voltage, conductance + self.gmin)
        }
    }

    /// Physical current from anode to cathode and its exact voltage
    /// derivative.  The three regions are Xyce/ngspice's forward
    /// exponential, cubic reverse continuation, and avalanche breakdown. The
    /// default dialect sums LTspice's two exponentials at every bias instead
    /// and runs them, forward biased, on their tangent past 1e6 S times
    /// AREA*M, as QSPICE does.
    #[doc(hidden)]
    pub fn current_and_conductance(self, voltage: Value) -> (Value, Value) {
        if self.conductance_limit.is_finite() && voltage > 0.0 {
            return tangent_past_conductance_limit(
                |v| self.unlimited_current_and_conductance(v),
                voltage,
                self.conductance_limit,
            );
        }
        self.unlimited_current_and_conductance(voltage)
    }

    #[inline]
    fn unlimited_current_and_conductance(self, voltage: Value) -> (Value, Value) {
        if let Some(idealized) = self.idealized {
            return idealized.current_and_conductance(voltage, 0.0);
        }
        let isat = self.saturation_current;
        let nvt = self.emission_voltage;
        if !(isat.is_finite() && isat > 0.0 && nvt.is_finite() && nvt > 0.0) {
            return (0.0, 0.0);
        }
        if let Some(breakdown_current) = self.ltspice_breakdown_current {
            return self.ltspice_current_and_conductance(voltage, breakdown_current);
        }

        if voltage >= -3.0 * nvt {
            return Diode::exponential_current(isat, voltage, nvt);
        }

        if let Some((breakdown_voltage, breakdown_emission_voltage)) = self.breakdown
            && voltage < -breakdown_voltage
        {
            let argument = -(breakdown_voltage + voltage) / breakdown_emission_voltage;
            let (exponential, derivative) = Diode::limited_exp(argument, BREAKDOWN_EXP_ARG_MAX);
            return (
                -isat * exponential,
                (isat / breakdown_emission_voltage) * derivative,
            );
        }

        let mut argument = 3.0 * nvt / (voltage * std::f64::consts::E);
        argument = argument * argument * argument;
        (-isat * (1.0 + argument), isat * 3.0 * argument / voltage)
    }

    /// LTspice's and QSPICE's junction: `IS*(exp(V/(N*Vt))-1)` less
    /// `IBV*exp(-(V+BV)/(NBV*Vt))` at every bias, with neither SPICE2's cubic
    /// reverse continuation nor its IBV matching of the breakdown voltage.
    /// LTspice 17.2.4's bare-diode sweeps from -12 V to 1.2 V fit this sum to
    /// 5e-5 in forward, reverse and breakdown. An IBVL adds the same term
    /// again with NBVL, in both.
    ///
    /// Each breakdown term is less its own value at zero bias, so that a
    /// diode without a voltage carries no current: QSPICE 80 does this for
    /// both terms, LTspice 26.1.1 for the IBVL term alone. With BV=5, IBV=1u
    /// and NBV=50, LTspice's diode drives 2.1e-8 A at 0 V.
    #[inline]
    fn ltspice_current_and_conductance(
        self,
        voltage: Value,
        breakdown_current: Value,
    ) -> (Value, Value) {
        let (current, conductance) =
            Diode::exponential_current(self.saturation_current, voltage, self.emission_voltage);
        let Some((breakdown_voltage, breakdown_emission_voltage)) = self.breakdown else {
            return (current, conductance);
        };
        let term = |knee_current: Value, emission_voltage: Value| {
            let argument = -(breakdown_voltage + voltage) / emission_voltage;
            let zero_bias_argument = -breakdown_voltage / emission_voltage;
            if argument.max(zero_bias_argument) < EXP_ARG_OF_ZERO {
                return (0.0, 0.0);
            }
            let (exponential, derivative) =
                Diode::limited_exp(argument, QSPICE_BREAKDOWN_EXP_ARG_MAX);
            let at_zero_bias = zero_bias_argument.exp();
            let normalized = -voltage / emission_voltage;
            let rise = if normalized.abs() < 0.5 {
                at_zero_bias * normalized.exp_m1()
            } else {
                exponential - at_zero_bias
            };
            (
                knee_current * rise,
                (knee_current / emission_voltage) * derivative,
            )
        };
        let (knee, knee_conductance) = term(breakdown_current, breakdown_emission_voltage);
        let (low, low_conductance) = self
            .low_level_breakdown
            .map_or((0.0, 0.0), |(knee_current, emission_voltage)| {
                term(knee_current, emission_voltage)
            });
        (
            current - knee - low,
            conductance + knee_conductance + low_conductance,
        )
    }

    #[doc(hidden)]
    pub fn physical_parameter_error(self) -> Option<&'static str> {
        if self.idealized.is_some() {
            return None;
        }
        if !self.saturation_current.is_finite() || self.saturation_current < 0.0 {
            return Some("diode saturation current must be finite and nonnegative");
        }
        if !self.emission_voltage.is_finite() || self.emission_voltage <= 0.0 {
            return Some("diode emission voltage N*VT must be finite and positive");
        }
        if let Some((voltage, emission_voltage)) = self.breakdown {
            // IBV matching can legitimately move the effective knee below
            // zero, so only finiteness is required for the resolved voltage.
            if !voltage.is_finite() {
                return Some("diode matched breakdown voltage must be finite");
            }
            if !emission_voltage.is_finite() || emission_voltage <= 0.0 {
                return Some("diode breakdown emission voltage NBV*VT must be finite and positive");
            }
        }
        None
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn breakdown_voltage(self) -> Option<Value> {
        self.breakdown.map(|(voltage, _)| voltage)
    }
}

/// Run a junction law on its tangent past the bias where its conductance
/// reaches `limit`: the current there plus `limit` times the bias beyond it.
///
/// The knee lies between zero bias and `vd`, on whichever side `vd` is, and
/// is found on the logarithm of the conductance (Illinois false position):
/// that is linear in the bias for one exponential, so a plain junction's
/// knee comes out in a step, and convex for a sum of them. A law already at
/// the limit at zero bias keeps its own value, as does a bias whose law is
/// not finite.
pub(crate) fn tangent_past_conductance_limit(
    law: impl Fn(Value) -> (Value, Value),
    vd: Value,
    limit: Value,
) -> (Value, Value) {
    past_conductance_limit(&law, |v| law(v).1, vd, limit)
}

/// Run a junction law on a line of slope `limit` past the bias where
/// `knee_conductance` reaches `limit`, as [`tangent_past_conductance_limit`]
/// does with the law's own conductance. Below that knee the law is
/// untouched.
pub(crate) fn past_conductance_limit(
    law: impl Fn(Value) -> (Value, Value),
    knee_conductance: impl Fn(Value) -> Value,
    vd: Value,
    limit: Value,
) -> (Value, Value) {
    let at_knee_bias = knee_conductance(vd);
    if !(at_knee_bias > limit && vd.is_finite()) {
        return law(vd);
    }
    let log_limit = limit.ln();
    let excess = |v: Value| knee_conductance(v).ln() - log_limit;
    // `under` keeps the conductance below the limit and `over` above it.
    let (mut under, mut over) = (0.0, vd);
    let (mut h_under, mut h_over) = (excess(under), at_knee_bias.ln() - log_limit);
    if !(h_under < 0.0 && h_over > 0.0) {
        return law(vd);
    }
    let mut knee = under;
    let mut last_moved_over = None;
    for _ in 0..200 {
        let mut v = if h_under.is_finite() && h_over.is_finite() {
            over - h_over * (over - under) / (h_over - h_under)
        } else {
            0.5 * (under + over)
        };
        if !(v > under.min(over) && v < under.max(over)) {
            v = 0.5 * (under + over);
        }
        if v == under || v == over {
            break;
        }
        let h = excess(v);
        if h.is_nan() {
            return law(vd);
        }
        knee = v;
        if h.abs() <= 1e-13 {
            break;
        }
        // Illinois: halve the end that stays put twice running.
        if h > 0.0 {
            over = v;
            h_over = h;
            if last_moved_over == Some(true) {
                h_under *= 0.5;
            }
            last_moved_over = Some(true);
        } else {
            under = v;
            h_under = h;
            if last_moved_over == Some(false) {
                h_over *= 0.5;
            }
            last_moved_over = Some(false);
        }
    }
    let (current, _) = law(knee);
    (current + limit * (vd - knee), limit)
}

/// Which junctions an instance evaluates once ngspice's RSW splits the
/// sidewall onto its own node (`dio.c:58`, `diosetup.c:396-408`): the bottom
/// junction stays behind RS on the anode, and the sidewall junction sits
/// behind RSW on a private node, each with its own voltage, limiter and
/// charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DiodeSidewallRole {
    /// Bottom and sidewall share one junction voltage.
    #[default]
    Combined,
    /// The bottom junction of a split diode.
    Bottom,
    /// The sidewall junction of a split diode.
    Sidewall,
}

/// Semiconductor diode with Shockley equation model
#[derive(Debug, Clone)]
pub struct Diode {
    pub name: String,
    pub node_anode: NodeId,
    pub node_cathode: NodeId,
    /// Saturation current (Is)
    pub is: Value,
    /// Effective emission coefficient (model N times the series count).
    pub n: Value,
    /// Thermal voltage (Vt = kT/q, ~26mV at room temp)
    pub vt: Value,
    /// The actual dialect-specific k/q used to form the thermal voltage.
    thermal_voltage_per_kelvin: Value,
    /// Series resistance
    pub rs: Value,
    /// Reverse breakdown voltage. `None` disables the breakdown branch.
    pub bv: Option<Value>,
    /// Reverse current at breakdown knee: as given, or ngspice's and Xyce's
    /// 1 mA. The default dialect takes LTspice's 1e-10 A for an omitted IBV.
    pub ibv: Value,
    /// Whether IBV was given on the model card.
    pub ibv_given: bool,
    /// Forward high-injection knee current (IKF/IK).
    pub forward_knee_current: Value,
    /// Reverse high-injection knee current (IKR).
    pub reverse_knee_current: Value,
    /// Recombination saturation current (ISR).
    pub recombination_saturation_current: Value,
    /// Recombination-current emission coefficient (NR).
    pub recombination_emission_coefficient: Value,
    /// Sidewall perimeter instance parameter (PJ).
    pub sidewall_perimeter: Value,
    /// Sidewall saturation current density/current parameter (JSW).
    pub sidewall_saturation_current: Value,
    /// Whether JSW was explicitly given on the model card.
    pub sidewall_current_given: bool,
    /// Sidewall emission coefficient (NS).
    pub sidewall_emission_coefficient: Value,
    /// Whether NS was explicitly given on the model card.
    pub sidewall_emission_given: bool,

    // Junction capacitance parameters
    /// Zero-bias junction capacitance (CJ0)
    pub cj0: Value,
    /// Built-in potential (VJ)
    pub vj: Value,
    /// Grading coefficient (M)
    pub m: Value,
    /// Transit time for diffusion capacitance (TT)
    pub tt: Value,
    /// Forward-bias depletion capacitance coefficient (FC)
    pub fc: Value,
    /// Sidewall zero-bias junction capacitance (CJSW/CJP)
    pub sidewall_cj0: Value,
    /// Sidewall built-in potential (PHP/VJSW)
    pub sidewall_vj: Value,
    /// Sidewall grading coefficient (MJSW)
    pub sidewall_m: Value,
    /// Sidewall forward-bias depletion capacitance coefficient (FCS)
    pub sidewall_fc: Value,
    /// Reverse breakdown ideality factor (NBV).
    pub breakdown_emission_coefficient: Value,
    /// Whether NBV was explicitly given on the model card.
    pub breakdown_emission_given: bool,
    /// Low-level reverse breakdown knee current (IBVL); zero without one.
    /// The default dialect alone reads it: Xyce 7.10 takes the parameter and
    /// ignores it, and ngspice does not know it.
    low_level_breakdown_current: Value,
    /// Low-level reverse breakdown emission coefficient (NBVL).
    low_level_breakdown_emission_coefficient: Value,
    /// Sidewall high-injection knee current (IKP).
    pub sidewall_knee_current: Value,
    /// Band-to-band tunneling branch (JTUN/JTUNSW/NTUN/XTITUN/KEG).
    pub(crate) tunneling: DiodeTunneling,
    /// Bias-independent metal and poly overlap capacitance (LEVEL=3
    /// CMETAL + CPOLY), already scaled by the instance multiplicity.
    pub overlap_capacitance: Value,

    // Temperature parameters
    /// Saturation-current temperature exponent (XTI)
    pub xti: Value,
    /// Activation energy in eV (EG)
    pub eg: Value,
    /// Model nominal temperature override in Celsius (TNOM/TREF/T_MEASURED)
    pub tnom_c: Option<Value>,
    /// Which formulation the `.model` card's LEVEL selector chose.
    pub level: DiodeLevel,
    /// Temperature-equation coefficients, including TLEV/TLEVC and TIKF.
    pub(crate) temperature_model: DiodeTemperatureModel,
    /// Evaluate as Xyce's native diode rather than ngspice's.
    ///
    /// The two references genuinely disagree about this device, so the flag
    /// selects between them rather than tuning a tolerance:
    ///
    /// - **Iteration limiter.** Xyce keeps the original
    ///   `DeviceSupport::pnjlim`; ngspice uses the later negative-voltage-safe
    ///   `DEVpnjlim`.
    /// - **Sidewall without NS.** Xyce merges `JSW·PJ` into the bottom
    ///   saturation current (`Isat = Isat + IsatSW`), so it shares the
    ///   high-injection knee and the breakdown region. ngspice keeps it a
    ///   separate current that skips both.
    /// - **Breakdown matching.** Xyce solves the knee against the bottom
    ///   saturation current alone; ngspice solves it against `totalSatCur`.
    xyce_dialect: bool,
    /// Evaluate the diode's implementation-defined extensions exactly as
    /// ngspice rather than using the best-available reference equations.
    ///
    /// In particular, ngspice clamps the `ISR` contribution at `-3*N*Vt` in
    /// reverse bias, while Cadence's PSpice reference equation evaluates it at
    /// the actual junction voltage.
    ngspice_dialect: bool,
    /// Use Xyce's native transient device status semantics for this circuit.
    ///
    /// Xyce's classic diode reports only its limiter/origFlag status to the
    /// transient `ENFORCEDEVICECONV` test.  The transient engine enables this
    /// for an implicit Xyce run after the DC operating point is established;
    /// explicit strict overrides and all non-transient analyses leave it off.
    native_xyce_transient_convergence: bool,
    /// Linear temperature coefficient for the reverse breakdown voltage
    /// (Xyce TBV1, in 1/C).
    pub tbv1: Value,
    /// Whether TBV1 was authored. Outside the Xyce dialect an authored TBV1
    /// is ngspice's spelling of TCV (`dio.c:121`), so the law it selects
    /// depends on the dialect chosen after the card is parsed.
    tbv1_given: bool,
    /// Junctions this instance evaluates; see [`DiodeSidewallRole`].
    sidewall_role: DiodeSidewallRole,
    /// The region-wise linear law, when the model card selects it.
    idealized: Option<IdealizedDiode>,
    /// `NOISELESS` on the model card silences shot and flicker noise.
    noiseless: bool,
    /// The authored diode a split RSW sidewall belongs to. Reports and
    /// terminal currents present the two junctions as that one device.
    sidewall_owner: Option<String>,
    /// Quadratic temperature coefficient for the reverse breakdown voltage
    /// (Xyce TBV2, in 1/C^2).
    pub tbv2: Value,

    // Noise parameters
    /// Flicker noise coefficient (KF)
    pub kf: Value,
    /// Flicker noise current exponent (AF)
    pub af: Value,
    /// Instance multiplicity (M), kept apart from the folded junction
    /// scaling because dionoise.c rides flicker on `m·KF·|Id/m|^AF`.
    pub multiplicity: Value,
    /// Instance N is a series count, separate from the model's ideality factor.
    series_devices: Value,
    /// Instance AREA. The junction currents carry it in their saturation
    /// currents; the default dialect's conductance limit (1e6 S times
    /// AREA*M) needs it on its own.
    area: Value,
    /// Previous iteration voltage (for convergence check)
    prev_vd: Value,
    /// An independent source directly spans this junction. Active only
    /// for the named DC terminal values, outside the device history.
    held_voltage: Option<([Value; 2], Value)>,
    /// Previous voltage for convergence
    prev_vd_old: Value,
    /// Previous iteration current
    prev_id: Value,
    /// Conductance paired with `prev_id` at exactly `prev_vd`.
    prev_gd: Value,
    /// Whether the paired candidate evaluation has been populated by
    /// `NonlinearDevice::update`.  A separate validity bit prevents the
    /// all-zero construction state from masquerading as an evaluated diode.
    candidate_eval_valid: bool,
    /// Engine-supplied junction shunt conductance (ngspice `CKTgmin`): the
    /// deck's GMIN in every analysis, raised by gmin-stepping/rescue ladders
    /// so the continuation can deform the diode system like every other
    /// junction.
    junction_gmin: Value,
    /// The deck marked this instance `OFF`.
    initial_off: bool,
    /// Xyce's global `DEVICE VOLTLIM`: the first operating-point load opens
    /// at tVcrit and every iterate runs pnjlim. Cleared, each load reads the
    /// solution as it stands.
    voltage_limiting: bool,
    /// Instance `IC=` junction voltage.  The diode is the one family whose
    /// `IC` is a scalar in both references: `dio/dio.c:16` declares
    /// `IOPAU("ic", DIO_IC, IF_REAL, "Initial device voltage")` and
    /// `N_DEV_Diode.C:79` a plain `addPar("IC", 0.0, &Instance::InitCond)`.
    initial_condition: Option<Value>,
    /// No stamp has established a pnjlim history yet, so the next
    /// linearization is the operating point's MODEINITJCT evaluation.
    junction_history_valid: std::cell::Cell<bool>,
    /// Junction voltage the last stamp linearized at — the `vold` of the
    /// pnjlim iteration-limiting history.
    last_limited_vd: std::cell::Cell<Value>,
    /// The last stamp's pnjlim clamped the junction; a limited step forces
    /// another Newton iteration (ngspice `Check` semantics).
    limited: std::cell::Cell<bool>,
    /// The emission voltage and saturation current whose critical voltage was
    /// last asked for, and that voltage.
    critical_voltage: std::cell::Cell<[Value; 3]>,
    /// Junction voltage used by the last nonlinear stamp.
    last_stamp_vd: std::cell::Cell<Value>,
    /// Current used by the last nonlinear stamp, with junction gmin folded in.
    last_stamp_id: std::cell::Cell<Value>,
    /// Conductance used by the last nonlinear stamp, with junction gmin folded in.
    last_stamp_gd: std::cell::Cell<Value>,
    /// `T − TNOM` of the last temperature update, retained so a later public
    /// dialect switch can reshift BV (TBV1's law is dialect-specific) and
    /// rematch the knee with the dialect's omitted-NBV default without
    /// discarding the temperature law.
    breakdown_temperature_delta: Option<Value>,
    /// Temperature-adjusted matched breakdown voltage (Xyce/ngspice tBrkdwnV).
    temperature_breakdown_voltage: Option<Value>,
    /// Pre-computed matrix indices for O(1) stamping
    pub indices: DiodeIndices,
}

/// Mutable Newton and junction-limiter state for a diode rollback point.
/// Static model, topology, temperature, and linked-index fields remain on the
/// live device and are not recopied for every transient timestep.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub struct DiodeNonlinearState {
    pub prev_vd: Value,
    pub prev_vd_old: Value,
    pub prev_id: Value,
    pub prev_gd: Value,
    pub candidate_eval_valid: bool,
    pub junction_gmin: Value,
    pub junction_history_valid: bool,
    pub last_limited_vd: Value,
    pub limited: bool,
    pub last_stamp_vd: Value,
    pub last_stamp_id: Value,
    pub last_stamp_gd: Value,
}

#[doc(hidden)]
pub const DIODE_ACCEPTED_NONLINEAR_RUNTIME_TAG: &str = "native-diode-v1";

/// Accepted native-diode Newton/limiter state carried across a transient seam.
///
/// The instance name and runtime tag make ordinal checkpoint storage fail
/// closed if a future elaboration reorders devices or changes the runtime that
/// owns the state.  The numeric payload is exactly the same compact state used
/// by rejected-trial rollback; model parameters, topology and linked matrix
/// indices remain owned by the freshly elaborated live device.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct AcceptedDiodeNonlinearCheckpoint {
    pub instance_name: String,
    pub runtime_tag: String,
    pub state: DiodeNonlinearState,
}

impl Diode {
    /// The band-to-band tunneling branch as the model card resolved it.
    #[doc(hidden)]
    pub fn tunneling(&self) -> &DiodeTunneling {
        &self.tunneling
    }

    /// Install a solved periodic bias as the accepted Newton anchor. It is
    /// already a physical solution, so the next load must not use OFF/vcrit
    /// operating-point startup or a fabricated zero-voltage limiter history.
    #[doc(hidden)]
    pub fn seed_accepted_periodic_bias(&mut self, voltage: Value) {
        let (current, conductance) = self.current_and_conductance(voltage);
        self.prev_vd = voltage;
        self.prev_vd_old = voltage;
        self.prev_id = current;
        self.prev_gd = conductance;
        self.candidate_eval_valid = true;
        self.junction_history_valid.set(true);
        self.last_limited_vd.set(voltage);
        self.limited.set(false);
        self.last_stamp_vd.set(voltage);
        let (stamped_current, stamped_conductance) = self.stamped_current_and_conductance(voltage);
        self.last_stamp_id.set(stamped_current);
        self.last_stamp_gd.set(stamped_conductance);
    }

    #[doc(hidden)]
    pub fn nonlinear_state_snapshot(&self) -> DiodeNonlinearState {
        DiodeNonlinearState {
            prev_vd: self.prev_vd,
            prev_vd_old: self.prev_vd_old,
            prev_id: self.prev_id,
            prev_gd: self.prev_gd,
            candidate_eval_valid: self.candidate_eval_valid,
            junction_gmin: self.junction_gmin,
            junction_history_valid: self.junction_history_valid.get(),
            last_limited_vd: self.last_limited_vd.get(),
            limited: self.limited.get(),
            last_stamp_vd: self.last_stamp_vd.get(),
            last_stamp_id: self.last_stamp_id.get(),
            last_stamp_gd: self.last_stamp_gd.get(),
        }
    }

    #[doc(hidden)]
    pub fn restore_nonlinear_state(&mut self, state: DiodeNonlinearState) {
        self.prev_vd = state.prev_vd;
        self.prev_vd_old = state.prev_vd_old;
        self.prev_id = state.prev_id;
        self.prev_gd = state.prev_gd;
        self.candidate_eval_valid = state.candidate_eval_valid;
        self.junction_gmin = state.junction_gmin;
        self.junction_history_valid
            .set(state.junction_history_valid);
        self.last_limited_vd.set(state.last_limited_vd);
        self.limited.set(state.limited);
        self.last_stamp_vd.set(state.last_stamp_vd);
        self.last_stamp_id.set(state.last_stamp_id);
        self.last_stamp_gd.set(state.last_stamp_gd);
    }

    #[doc(hidden)]
    pub fn accepted_nonlinear_checkpoint(
        &self,
    ) -> Result<AcceptedDiodeNonlinearCheckpoint, String> {
        let checkpoint = AcceptedDiodeNonlinearCheckpoint {
            instance_name: self.name.clone(),
            runtime_tag: DIODE_ACCEPTED_NONLINEAR_RUNTIME_TAG.to_string(),
            state: self.nonlinear_state_snapshot(),
        };
        self.validate_accepted_nonlinear_checkpoint(&checkpoint)?;
        Ok(checkpoint)
    }

    #[doc(hidden)]
    pub fn validate_accepted_nonlinear_checkpoint(
        &self,
        checkpoint: &AcceptedDiodeNonlinearCheckpoint,
    ) -> Result<(), String> {
        if checkpoint.instance_name != self.name {
            return Err(format!(
                "diode instance name mismatch: captured '{}', circuit has '{}'",
                checkpoint.instance_name, self.name
            ));
        }
        if checkpoint.runtime_tag != DIODE_ACCEPTED_NONLINEAR_RUNTIME_TAG {
            return Err(format!(
                "diode '{}' runtime mismatch: captured '{}', runtime requires '{}'",
                self.reported_label(),
                checkpoint.runtime_tag,
                DIODE_ACCEPTED_NONLINEAR_RUNTIME_TAG
            ));
        }
        let state = checkpoint.state;
        let numeric = [
            state.prev_vd,
            state.prev_vd_old,
            state.prev_id,
            state.prev_gd,
            state.junction_gmin,
            state.last_limited_vd,
            state.last_stamp_vd,
            state.last_stamp_id,
            state.last_stamp_gd,
        ];
        if numeric.iter().any(|value| !value.is_finite()) {
            return Err(format!(
                "diode '{}' accepted nonlinear checkpoint contains a non-finite value",
                self.reported_label()
            ));
        }
        if state.junction_gmin < 0.0 {
            return Err(format!(
                "diode '{}' accepted nonlinear checkpoint has negative junction gmin",
                self.reported_label()
            ));
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn restore_accepted_nonlinear_checkpoint(
        &mut self,
        checkpoint: &AcceptedDiodeNonlinearCheckpoint,
    ) -> Result<(), String> {
        self.validate_accepted_nonlinear_checkpoint(checkpoint)?;
        self.restore_nonlinear_state(checkpoint.state);
        Ok(())
    }

    /// Create a new diode with default 1N4148 parameters
    pub fn new(name: String, node_anode: NodeId, node_cathode: NodeId) -> Self {
        Self {
            name,
            node_anode,
            node_cathode,
            is: 2.52e-9, // Saturation current
            n: 1.752,    // Emission coefficient
            // Thermal voltage at 27C (REFTEMP), in the best-available dialect.
            vt: PhysicalConstants::CODATA_2018.thermal_voltage(REFTEMP),
            thermal_voltage_per_kelvin: PhysicalConstants::CODATA_2018.thermal_voltage_per_kelvin,
            rs: 0.568, // Series resistance
            bv: None,
            ibv: 1e-6,
            ibv_given: true,
            forward_knee_current: 0.0,
            reverse_knee_current: 0.0,
            recombination_saturation_current: 0.0,
            recombination_emission_coefficient: 2.0,
            sidewall_perimeter: 0.0,
            sidewall_saturation_current: 0.0,
            sidewall_current_given: false,
            sidewall_emission_coefficient: 1.0,
            sidewall_emission_given: false,

            // Junction capacitance (1N4148-like)
            cj0: 4e-12, // Zero-bias junction capacitance (4pF)
            vj: 0.7,    // Built-in potential
            m: 0.5,     // Grading coefficient
            tt: 8e-9,   // Transit time (8ns)
            fc: 0.5,    // Forward-bias depletion coefficient (SPICE default)
            sidewall_cj0: 0.0,
            sidewall_vj: 1.0,
            sidewall_m: 0.33,
            sidewall_fc: 0.5,
            breakdown_emission_coefficient: 1.752,
            breakdown_emission_given: false,
            low_level_breakdown_current: 0.0,
            low_level_breakdown_emission_coefficient: 1.0,
            sidewall_knee_current: 0.0,
            tunneling: DiodeTunneling::default(),
            overlap_capacitance: 0.0,

            // SPICE temperature defaults
            xti: 3.0,
            eg: 1.11,
            tnom_c: None,
            level: DiodeLevel::Legacy,
            temperature_model: DiodeTemperatureModel::default(),
            xyce_dialect: false,
            ngspice_dialect: false,
            native_xyce_transient_convergence: false,
            tbv1: 0.0,
            tbv1_given: false,
            sidewall_role: DiodeSidewallRole::Combined,
            idealized: None,
            noiseless: false,
            sidewall_owner: None,
            tbv2: 0.0,

            // Flicker noise off by default (diosetup.c: fNcoef 0, fNexp 1).
            kf: 0.0,
            af: 1.0,
            multiplicity: 1.0,
            series_devices: 1.0,
            area: 1.0,

            prev_vd: 0.0,
            held_voltage: None,
            prev_vd_old: 0.0,
            prev_id: 0.0,
            prev_gd: 0.0,
            candidate_eval_valid: false,
            junction_gmin: 0.0,
            initial_off: false,
            voltage_limiting: true,
            initial_condition: None,
            junction_history_valid: std::cell::Cell::new(false),
            last_limited_vd: std::cell::Cell::new(0.0),
            limited: std::cell::Cell::new(false),
            critical_voltage: std::cell::Cell::new([Value::NAN; 3]),
            last_stamp_vd: std::cell::Cell::new(0.0),
            last_stamp_id: std::cell::Cell::new(0.0),
            last_stamp_gd: std::cell::Cell::new(0.0),
            breakdown_temperature_delta: None,
            temperature_breakdown_voltage: None,
            indices: DiodeIndices::default(),
        }
    }

    /// Split off ngspice's RSW sidewall junction: this instance keeps the
    /// bottom junction and the returned twin evaluates the sidewall on
    /// `sidewall_node`, behind the RSW resistor the caller places from the
    /// anode. Call after temperature processing, so both keep the breakdown
    /// voltage diotemp.c matches against the total saturation current. The
    /// twin carries no series resistance of its own.
    #[doc(hidden)]
    pub fn split_rsw_sidewall(&mut self, name: String, sidewall_node: NodeId) -> Diode {
        let mut sidewall = self.clone();
        sidewall.name = name;
        sidewall.node_anode = sidewall_node;
        sidewall.rs = 0.0;
        sidewall.sidewall_role = DiodeSidewallRole::Sidewall;
        sidewall.sidewall_owner = Some(self.name.clone());
        sidewall.candidate_eval_valid = false;
        self.sidewall_role = DiodeSidewallRole::Bottom;
        self.candidate_eval_valid = false;
        sidewall
    }

    /// The authored diode this instance is the split RSW sidewall of. Its
    /// currents, power and operating point belong to that device in every
    /// user-facing report.
    #[doc(hidden)]
    pub fn split_sidewall_owner(&self) -> Option<&str> {
        self.sidewall_owner.as_deref()
    }

    /// The device a user knows this instance as: the authored diode, and for
    /// a split RSW sidewall, its owner's sidewall (`D1 sidewall`). Messages
    /// name this rather than the builder's `D1.__sw` twin.
    #[doc(hidden)]
    pub fn reported_label(&self) -> std::borrow::Cow<'_, str> {
        match self.split_sidewall_owner() {
            Some(owner) => std::borrow::Cow::Owned(format!("{owner} sidewall")),
            None => std::borrow::Cow::Borrowed(&self.name),
        }
    }

    /// Operating RSW of a split sidewall: ngspice scales its conductance by
    /// PJ·M and divides by the RS temperature polynomial (diotemp.c:262-268).
    /// Call after temperature processing and perimeter scaling.
    #[doc(hidden)]
    pub fn rsw_resistance(&self, rsw: Value) -> Option<Value> {
        let factor = DiodeTemperatureModel::quadratic_factor(
            self.temperature_model.trs1,
            self.temperature_model.trs2,
            self.breakdown_temperature_delta.unwrap_or(0.0),
        );
        let resistance = rsw * factor / self.sidewall_perimeter * self.series_devices;
        (resistance.is_finite() && resistance > 0.0).then_some(resistance)
    }

    /// The deck marked this instance `OFF`, so its first stamped
    /// linearization is dioload.c's zero-bias MODEINITJCT state.
    pub fn set_initially_off(&mut self, off: bool) {
        self.initial_off = off;
    }

    /// True when the deck marked this instance `OFF`.
    pub fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// Apply Xyce's global `DEVICE VOLTLIM` policy: `voltageLimiterFlag` gates
    /// the initJct tVcrit seed and pnjlim (N_DEV_Diode.C:1149-1176, 1198).
    /// An `OFF` instance still opens at zero bias, as every other family's
    /// does; Xyce's diode would drop that too (:1154).
    #[doc(hidden)]
    pub fn set_voltage_limiting_enabled(&mut self, enabled: bool) {
        self.voltage_limiting = enabled;
    }

    /// The instance `IC=` junction voltage the deck authored.
    pub fn set_transient_initial_condition(&mut self, ic: Option<Value>) {
        self.initial_condition = ic.filter(|value| value.is_finite());
    }

    /// The instance `IC=` junction voltage, read only by the `UIC` transient
    /// startup: `dioload.c:153-157` requires
    /// `MODEINITJCT && MODETRANOP && MODEUIC`.
    #[doc(hidden)]
    pub fn transient_initial_condition(&self) -> Option<Value> {
        self.initial_condition
    }

    /// Engine hook: junction gmin for continuation ladders (mirrors the
    /// MOSFET/JFET/BJT `set_junction_gmin` convention).
    pub fn set_junction_gmin(&mut self, gmin: Value) {
        let gmin = if gmin.is_finite() { gmin.max(0.0) } else { 0.0 };
        // GMIN rides beside every junction law, so the candidate current
        // depends on it.
        if gmin.to_bits() != self.junction_gmin.to_bits() {
            self.candidate_eval_valid = false;
        }
        self.junction_gmin = gmin;
    }

    /// Limit the junction voltage against the previous iterate and
    /// linearize the stamped current there, including junction GMIN under
    /// the selected dialect's law. Xyce applies its forward injection knee
    /// after GMIN; other branches add GMIN linearly. Returns `(vd, id, gd)`.
    ///
    /// Breakdown diodes keep the raw voltage: ngspice limits those through
    /// a dedicated branch around `-BV`, and clamping them with the plain
    /// forward law would fight the breakdown exponential.
    /// The `(vte, Vcrit)` pair the junction limiter is written against. An
    /// RSW sidewall limits on `NS·vt` and its own `tVcritSW`, and the bottom
    /// junction it leaves behind on the bottom saturation current alone
    /// (diotemp.c:201-207, dioload.c:303-304).
    ///
    /// A saturation current past `vte/sqrt(2)` amperes puts the bias of
    /// largest curvature below zero. The limiters take the logarithm of any
    /// candidate above `Vcrit` coming from a bias at or below zero, so they
    /// answered an infinite voltage to a junction at rest. Such a junction is
    /// limited from zero bias up, as the BJT's is.
    #[inline]
    fn limiter_thermal_and_critical_voltages(&self) -> (Value, Value) {
        let (emission, saturation) = match self.sidewall_role {
            DiodeSidewallRole::Combined => (self.n, self.vcrit_saturation_current()),
            DiodeSidewallRole::Bottom => (self.n, self.is),
            DiodeSidewallRole::Sidewall => (
                self.sidewall_emission_coefficient,
                self.sidewall_saturation_current * self.sidewall_perimeter,
            ),
        };
        let vte = emission * self.vt;
        let [of_vte, of_saturation, vcrit] = self.critical_voltage.get();
        if of_vte == vte && of_saturation == saturation {
            return (vte, vcrit);
        }
        let vcrit = vte * (vte / (std::f64::consts::SQRT_2 * saturation.max(1e-300))).ln();
        let vcrit = vcrit.max(0.0);
        self.critical_voltage.set([vte, saturation, vcrit]);
        (vte, vcrit)
    }

    #[doc(hidden)]
    #[inline]
    pub fn limited_linearization(&self, vd_raw: Value) -> (Value, Value, Value) {
        // dioload.c's MODEINITJCT arms assign the junction voltage outright
        // rather than handing a reference to pnjlim: an instance the deck
        // marked `OFF` opens at exactly `vd = 0` (dioload.c:158-161) and an
        // unmarked one opens forward-biased at `vd = tVcrit`
        // (dioload.c:162-166). Neither arm is gated on a compatibility mode,
        // and Xyce takes the same two branches on its first Newton iterate of
        // an operating point — `N_DEV_Diode.C:1156-1159` for `off`,
        // `N_DEV_Diode.C:1176-1177` for the rest, both writing `Vd_old = Vd`
        // (line 1184) so the pnjlim that follows is a no-op on the value.
        // So this is not a dialect choice; it is what a SPICE junction's
        // first load is.
        //
        // Assigning is not the same thing as limiting toward the same value.
        // `tVcrit` is by construction the bias where `gd = 1/√2 S`, so the
        // first Jacobian carries a conducting junction and an equivalent
        // current source of order half an amp, and Newton descends onto the
        // forward root from above. Limiting a zero-referenced raw bias
        // instead starts the junction at cutoff, where `gd` is the saturation
        // current over `vte` — a dozen orders of magnitude smaller — and the
        // first step is decided by whatever else is in the row.
        //
        // A non-finite `tVcrit` is the one case the assignment cannot take:
        // an unlimited pnjlim reference degrades to no limiting, but an
        // unlimited *bias* is a NaN in the matrix. Such an instance keeps the
        // ordinary path.
        // A tied junction has an exact zero bias. Limiting or seeding it at
        // tVcrit would invent an unreachable voltage and prevent convergence.
        let (vd, limited) = match self.assigned_junction_voltage() {
            Some(vd) => (vd, false),
            None => self.limited_junction_voltage(vd_raw),
        };
        self.limited.set(limited);
        self.last_limited_vd.set(vd);
        self.junction_history_valid.set(true);

        let (stamped_id, stamped_gd) = self.candidate_stamped_current_and_conductance(vd);
        self.last_stamp_vd.set(vd);
        self.last_stamp_id.set(stamped_id);
        self.last_stamp_gd.set(stamped_gd);
        (vd, stamped_id, stamped_gd)
    }

    /// Xyce 7.10's historical `DeviceSupport::pnjlim` implementation.
    ///
    /// The diode model intentionally differs from `pnjlim_new`: the classic
    /// Xyce routine has no negative-voltage branch and uses
    /// `1 + (vnew-vold)/vt` in its forward-bias logarithm.  Keeping this
    /// equation local to the native diode avoids changing the Verilog-A
    /// generated limiter used by generated devices.
    #[inline]
    fn limit_xyce_pnjlim(
        candidate: Value,
        previous: Value,
        thermal_voltage: Value,
        critical_voltage: Value,
    ) -> (Value, bool) {
        let thermal_voltage = thermal_voltage.max(EPSMIN);
        if !candidate.is_finite() {
            return (previous, false);
        }
        if !previous.is_finite() {
            return (candidate, false);
        }
        if candidate <= critical_voltage
            || (candidate - previous).abs() <= thermal_voltage + thermal_voltage
        {
            return (candidate, false);
        }

        let limited = if previous > 0.0 {
            let arg = 1.0 + (candidate - previous) / thermal_voltage;
            if arg > 0.0 {
                previous + thermal_voltage * arg.ln()
            } else {
                critical_voltage
            }
        } else {
            thermal_voltage * (candidate / thermal_voltage).ln()
        };
        (limited, true)
    }

    /// Return the flicker-noise coefficients `(KF, AF)`, if enabled by the
    /// model card. dionoise.c rides the source on the junction current as
    /// `m·KF·max(|Id/m|, 1e-38)^AF / f`. The collector validates authored
    /// controls and applies multiplicity before evaluating the spectrum.
    pub fn flicker_noise_coefficients(&self) -> Option<(Value, Value)> {
        if self.kf != 0.0 {
            Some((self.kf, self.af))
        } else {
            None
        }
    }

    /// Create a diode carrying ngspice's model-card defaults.
    ///
    /// `.model` parsing must start from these (IS=1e-14, N=1, RS=0, CJO=0,
    /// VJ=1, M=0.5, TT=0, IBV=1mA) so a card that omits a parameter gets
    /// SPICE semantics; `new()` keeps its 1N4148-like values as a standalone
    /// convenience, but seeding model cards from it silently gave every bare
    /// card 4 pF of junction capacitance, 8 ns of transit time, and half an
    /// ohm of series resistance that ngspice does not have.
    pub fn spice_defaults(name: String, node_anode: usize, node_cathode: usize) -> Self {
        let mut diode = Self::new(name, node_anode, node_cathode);
        diode.is = 1e-14;
        diode.n = 1.0;
        diode.rs = 0.0;
        diode.ibv = 1e-3;
        diode.ibv_given = false;
        diode.cj0 = 0.0;
        diode.vj = 1.0;
        diode.m = 0.5;
        diode.tt = 0.0;
        diode.sidewall_saturation_current = 0.0;
        diode.sidewall_current_given = false;
        diode.sidewall_emission_coefficient = 1.0;
        diode.sidewall_emission_given = false;
        diode.sidewall_cj0 = 0.0;
        diode.sidewall_vj = 1.0;
        diode.sidewall_m = 0.33;
        diode.sidewall_fc = 0.5;
        diode.breakdown_emission_given = false;
        diode.apply_dialect_breakdown_emission_default();
        diode.recombination_saturation_current = 0.0;
        diode.recombination_emission_coefficient = 2.0;
        diode
    }

    /// Create diode with custom DC model parameters
    pub fn with_params(mut self, is: Value, n: Value, rs: Value) -> Self {
        self.is = is;
        self.n = n;
        self.rs = rs;
        self
    }

    /// Set model parameters from a HashMap (for .MODEL statement parsing)
    pub fn with_model_params(mut self, params: &std::collections::HashMap<String, Value>) -> Self {
        self.level = params
            .get("LEVEL")
            .copied()
            .map_or(DiodeLevel::Legacy, DiodeLevel::from_selector);
        if let Some(&v) = params.get("IS").or_else(|| params.get("JS")) {
            self.is = v;
        }
        if let Some(&v) = params.get("N") {
            self.n = v;
        }
        if let Some(&v) = params.get("RS") {
            self.rs = v;
        }
        if let Some(&v) = params.get("KF") {
            self.kf = v;
        }
        if let Some(&v) = params.get("AF") {
            self.af = v;
        }
        if let Some(&v) = params
            .get("BV")
            .or_else(|| params.get("VB"))
            .or_else(|| params.get("VRB"))
            .or_else(|| params.get("VAR"))
            && v.is_finite()
            && v >= 0.0
        {
            // Presence, not positivity. Both ngspice (`DIObreakdownVoltageGiven`)
            // and Xyce (`BVGiven`) gate the breakdown branch on whether the card
            // named BV at all, and `BV=0` is a real, distinct setting rather
            // than a way to disable breakdown: the matching loop then solves for
            // a *negative* effective breakdown voltage, which puts every reverse
            // bias inside the breakdown exponential. GF180MCU's `nwp_3p3` relies
            // on exactly this — at −12.13 V it draws 5.65 A with `bv=0` against
            // 81 µA with BV omitted.
            self.bv = Some(v);
        }
        if let Some(&v) = params.get("IBV").or_else(|| params.get("IB"))
            && v.is_finite()
            && v > 0.0
        {
            self.ibv = v;
            self.ibv_given = true;
        }
        if let Some(v) = params.get("IKF").or_else(|| params.get("IK")).copied() {
            self.forward_knee_current = if v.is_finite() && v > 0.0 { v } else { 0.0 };
        }
        if let Some(&v) = params.get("TIKF")
            && v.is_finite()
        {
            self.temperature_model.tikf = v;
        }
        if let Some(&v) = params.get("IKR") {
            self.reverse_knee_current = if v.is_finite() && v >= EPSMIN { v } else { 0.0 };
        }
        if let Some(&v) = params.get("ISR")
            && v.is_finite()
            && v >= 0.0
        {
            self.recombination_saturation_current = v;
        }
        if let Some(&v) = params.get("NR")
            && v.is_finite()
            && v > 0.0
        {
            self.recombination_emission_coefficient = v;
        }
        if let Some(&v) = params
            .get("CJO")
            .or_else(|| params.get("CJ0"))
            .or_else(|| params.get("CJ"))
        {
            self.cj0 = v;
        }
        if let Some(&v) = params.get("VJ").or_else(|| params.get("PB")) {
            self.vj = v;
        }
        if let Some(&v) = params.get("M").or_else(|| params.get("MJ")) {
            self.m = v;
        }
        if let Some(&v) = params.get("TT") {
            self.tt = v;
        }
        if let Some(&v) = params.get("FC")
            && v.is_finite()
            && v >= 0.0
        {
            self.fc = v;
        }
        if let Some(&v) = params.get("JSW").or_else(|| params.get("ISW"))
            && v.is_finite()
            && v >= 0.0
        {
            self.sidewall_saturation_current = v;
            self.sidewall_current_given = true;
        }
        if let Some(&v) = params.get("IKP") {
            self.sidewall_knee_current = if v.is_finite() && v >= EPSMIN { v } else { 0.0 };
        }
        if let Some(&v) = params.get("NS")
            && v.is_finite()
            && v > 0.0
        {
            self.sidewall_emission_coefficient = v;
            self.sidewall_emission_given = true;
        }
        if let Some(&v) = params.get("CJSW").or_else(|| params.get("CJP"))
            && v.is_finite()
            && v >= 0.0
        {
            self.sidewall_cj0 = v;
        }
        if let Some(&v) = params.get("PHP").or_else(|| params.get("VJSW"))
            && v.is_finite()
            && v > 0.0
        {
            self.sidewall_vj = v;
        }
        if let Some(&v) = params.get("MJSW")
            && v.is_finite()
        {
            self.sidewall_m = v;
        }
        if let Some(&v) = params.get("FCS")
            && v.is_finite()
            && v >= 0.0
        {
            self.sidewall_fc = v;
        }
        if let Some(&v) = params.get("NBV").or_else(|| params.get("NZ"))
            && v.is_finite()
            && v > 0.0
        {
            self.breakdown_emission_coefficient = v;
            self.breakdown_emission_given = true;
        }
        if let Some(&v) = params.get("IBVL")
            && v.is_finite()
            && v > 0.0
        {
            self.low_level_breakdown_current = v;
        }
        if let Some(&v) = params.get("NBVL")
            && v.is_finite()
            && v > 0.0
        {
            self.low_level_breakdown_emission_coefficient = v;
        }
        if let Some(&v) = params.get("XTI") {
            self.xti = v;
        }
        if let Some(&v) = params.get("EG") {
            self.eg = v;
        }
        if let Some(&v) = params
            .get("TNOM")
            .or_else(|| params.get("TREF"))
            .or_else(|| params.get("T_MEASURED"))
        {
            self.tnom_c = Some(v);
        }

        // Band-to-band tunneling (JTUN/JTUNSW/NTUN/XTITUN/KEG). ngspice gates
        // each branch on the density having been authored rather than on it
        // being non-zero, so an explicit `jtun=0` still selects the branch and
        // contributes nothing — which is the same answer, but keeps the
        // "given" flags meaning what the card said.
        if let Some(&v) = params.get("JTUN")
            && v.is_finite()
        {
            self.tunneling.bottom = v;
            self.tunneling.bottom_given = true;
        }
        if let Some(&v) = params.get("JTUNSW")
            && v.is_finite()
        {
            self.tunneling.sidewall = v;
            self.tunneling.sidewall_given = true;
        }
        if let Some(&v) = params.get("NTUN")
            && v.is_finite()
            && v > 0.0
        {
            self.tunneling.emission = v;
        }
        if let Some(&v) = params.get("XTITUN")
            && v.is_finite()
        {
            self.tunneling.exponent = v;
        }
        if let Some(&v) = params.get("KEG")
            && v.is_finite()
        {
            self.tunneling.bandgap_factor = v;
        }

        // TLEV/TLEVC temperature-equation family.
        if let Some(&v) = params.get("TLEV")
            && v.is_finite()
            && v >= 0.0
        {
            self.temperature_model.tlev = v.round() as u8;
        }
        if let Some(&v) = params.get("TLEVC")
            && v.is_finite()
            && v >= 0.0
        {
            self.temperature_model.tlevc = v.round() as u8;
        }
        if let Some(&v) = params.get("GAP1")
            && v.is_finite()
        {
            self.temperature_model.gap1 = v;
        }
        if let Some(&v) = params.get("GAP2")
            && v.is_finite()
        {
            self.temperature_model.gap2 = v;
        }
        // TCV selects ngspice's breakdown law; TBV1/TBV2 below select Xyce's
        // under the Xyce dialect. They are kept apart rather than aliased at
        // parse time: ngspice's `tbv1` is a synonym for TCV and enters as
        // `BV − TCV·dt`, while Xyce's TBV1 enters as `BV·(1 + TBV1·dt)`, and
        // the dialect that decides between them is selected after parsing.
        if let Some(&v) = params.get("TCV")
            && v.is_finite()
        {
            self.temperature_model.tcv = v;
            self.temperature_model.tcv_given = true;
        }
        if let Some(&v) = params.get("TPB").or_else(|| params.get("TVJ"))
            && v.is_finite()
        {
            self.temperature_model.tpb = v;
        }
        if let Some(&v) = params.get("TPHP")
            && v.is_finite()
        {
            self.temperature_model.tphp = v;
        }
        if let Some(&v) = params.get("CTA").or_else(|| params.get("CTC"))
            && v.is_finite()
        {
            self.temperature_model.cta = v;
        }
        if let Some(&v) = params.get("CTP")
            && v.is_finite()
        {
            self.temperature_model.ctp = v;
        }
        if let Some(&v) = params.get("TRS").or_else(|| params.get("TRS1"))
            && v.is_finite()
        {
            self.temperature_model.trs1 = v;
        }
        if let Some(&v) = params.get("TRS2")
            && v.is_finite()
        {
            self.temperature_model.trs2 = v;
        }
        if let Some(&v) = params.get("TM1")
            && v.is_finite()
        {
            self.temperature_model.tm1 = v;
        }
        if let Some(&v) = params.get("TM2")
            && v.is_finite()
        {
            self.temperature_model.tm2 = v;
        }
        if let Some(&v) = params.get("TTT1")
            && v.is_finite()
        {
            self.temperature_model.ttt1 = v;
        }
        if let Some(&v) = params.get("TTT2")
            && v.is_finite()
        {
            self.temperature_model.ttt2 = v;
        }

        if let Some(&v) = params.get("TBV1")
            && v.is_finite()
        {
            self.tbv1 = v;
            self.tbv1_given = true;
        }
        if let Some(&v) = params.get("TBV2")
            && v.is_finite()
        {
            self.tbv2 = v;
        }
        self.apply_dialect_breakdown_emission_default();
        // ngspice defaults the activation energy against TLEV, not against the
        // level: the TLEV=2 bandgap law is written around 1.16 eV while the
        // TLEV 0/1 laws are written around 1.11 eV.
        if !params.contains_key("EG") && self.temperature_model.tlev == 2 {
            self.eg = 1.16;
        }
        self.idealized = IdealizedDiode::from_model_params(params);
        if self.idealized.is_some() {
            self.rs = 0.0;
        }
        self.noiseless = params.get("NOISELESS").is_some_and(|flag| *flag != 0.0);
        self
    }

    /// Apply instance N after temperature processing, which uses the model
    /// emission factors of one junction. A stack carries I(V/N) and stores
    /// Q(V/N), so its voltage scales and resistances grow by N, and its
    /// differential capacitances shrink by N. TT multiplies current as usual.
    #[doc(hidden)]
    pub fn set_series_devices(&mut self, series: Value) {
        if !series.is_finite() || series <= 0.0 || series == self.series_devices {
            return;
        }
        let ratio = series / self.series_devices;
        self.series_devices = series;
        self.candidate_eval_valid = false;
        if let Some(idealized) = self.idealized.as_mut() {
            idealized.set_series(series);
        }
        self.rs *= ratio;
        self.n *= ratio;
        self.recombination_emission_coefficient *= ratio;
        self.sidewall_emission_coefficient *= ratio;
        self.tunneling.emission *= ratio;
        self.breakdown_emission_coefficient *= ratio;
        self.low_level_breakdown_emission_coefficient *= ratio;
        self.bv = self.bv.map(|v| v * ratio);
        self.temperature_breakdown_voltage = self.temperature_breakdown_voltage.map(|v| v * ratio);
        self.vj *= ratio;
        self.sidewall_vj *= ratio;
        self.cj0 /= ratio;
        self.sidewall_cj0 /= ratio;
        self.overlap_capacitance /= ratio;
    }

    /// N uncorrelated sources each contribute 1/N of their noise current
    /// at the port, giving a net spectral density of N*(1/N)^2.
    #[doc(hidden)]
    pub fn series_noise_factor(&self) -> Value {
        self.series_devices.recip()
    }

    /// Whether the card asks for LTspice's idealized diode, of straight lines
    /// between its knees, in place of a junction.
    #[doc(hidden)]
    pub fn is_idealized(&self) -> bool {
        self.idealized.is_some()
    }

    /// Whether the card's `NOISELESS` flag silences this diode's noise.
    #[doc(hidden)]
    pub fn is_noiseless(&self) -> bool {
        self.noiseless
    }

    /// Apply Xyce device-level minimum defaults to model parameters that were
    /// omitted from a legacy diode card.
    ///
    /// Xyce marks `RS` as `MIN_RES` and `CJO`/`CJSW` as `MIN_CAP` in its
    /// parameter metadata.  The global `MINRES`/`MINCAP` values therefore
    /// replace only the model-card defaults; an explicitly authored zero (or
    /// any other finite value) remains authoritative.
    pub fn apply_xyce_device_minimums(
        &mut self,
        min_resistance: Option<Value>,
        min_capacitance: Option<Value>,
        rs_given: bool,
        cj0_given: bool,
        sidewall_cj0_given: bool,
    ) {
        if !rs_given
            && let Some(value) = min_resistance.filter(|value| value.is_finite() && *value >= 0.0)
        {
            self.rs = value;
        }
        if let Some(value) = min_capacitance.filter(|value| value.is_finite() && *value >= 0.0) {
            if !cj0_given {
                self.cj0 = value;
            }
            if !sidewall_cj0_given {
                self.sidewall_cj0 = value;
            }
        }
    }

    /// Scale the junction to the operating temperature.
    ///
    /// Mirrors ngspice's diotemp.c and Xyce's `Instance::updateTemperature`
    /// at the SPICE3 default temperature level: IS/JSW follow the
    /// activation-energy / XTI law, VJ/CJ0 and PHP/CJSW follow the
    /// bandgap-shift mapping, and BV is converted to the matched
    /// breakdown voltage used by the reverse branch. An authored TIKF
    /// scales the forward injection knee relative to the same nominal temperature.
    ///
    /// Call once after model parameters and junction scaling are applied.
    pub fn set_temperature(&mut self, temp_kelvin: Value, default_tnom_kelvin: Value) {
        self.set_temperature_with_constants(
            temp_kelvin,
            default_tnom_kelvin,
            PhysicalConstants::CODATA_2018,
        );
    }

    /// Operating junction temperature used by the native diode equations.
    pub fn operating_temperature_kelvin(&self) -> Value {
        self.vt / self.thermal_voltage_per_kelvin
    }

    /// Select the native Xyce diode iteration limiter.
    ///
    /// Xyce 7.10's diode model calls the historical `DeviceSupport::pnjlim`
    /// routine.  Other dialects retain ngspice's `pnjlim_new` behavior.
    pub fn set_xyce_compatibility(&mut self, enabled: bool) {
        self.xyce_dialect = enabled;
        if enabled {
            self.ngspice_dialect = false;
        }
        self.apply_dialect_breakdown_emission_default();
        self.rematch_temperature_breakdown_voltage();
    }

    /// Select ngspice's native diode extension semantics.
    #[doc(hidden)]
    pub fn set_ngspice_compatibility(&mut self, enabled: bool) {
        self.ngspice_dialect = enabled;
        if enabled {
            self.xyce_dialect = false;
        }
        self.apply_dialect_breakdown_emission_default();
        self.rematch_temperature_breakdown_voltage();
    }

    /// An omitted NBV: N in ngspice and in Xyce 7.10, whose
    /// Model::processParams replaces the registry default with N
    /// (N_DEV_Diode.C:1628-1629), and 1 in LTspice 17.2.4, which the default
    /// dialect follows. Keep explicit NBV values when selecting the dialect
    /// before temperature and IBV/BV matching.
    fn apply_dialect_breakdown_emission_default(&mut self) {
        if !self.breakdown_emission_given {
            self.breakdown_emission_coefficient = if self.follows_ltspice_junction_law() {
                1.0
            } else {
                self.n
            };
        }
    }

    /// LTspice's junction law, which the default dialect follows for the
    /// diodes LTspice has: the IS exponential and the IBV and IBVL breakdown
    /// exponentials summed at every bias, with no IBV matching (see
    /// [`ResolvedDiodeJunction::current_and_conductance`]), NBV=1, the
    /// forward conductance limit, the IKF knee on forward current
    /// alone, an IKF however small, and TBV1 as a scale on BV.
    ///
    /// LTspice has no LEVEL=3 diode (26.1.1 rejects the card with "Invalid
    /// level parameter"): the geometric diode is ngspice's, so a LEVEL=3
    /// card keeps ngspice's law in the default dialect too. Foundry cards
    /// were extracted against that law. Under LTspice's, GF180MCU's dnwps
    /// diode (IBV=1e-3 A/m^2 on 100 um^2) drew 2.13e-7 A at -30.98 V and
    /// 125 C, where ngspice-46 draws 1.12e-4 A.
    fn follows_ltspice_junction_law(&self) -> bool {
        !self.ngspice_dialect && !self.xyce_dialect && self.level != DiodeLevel::Geometric
    }

    /// Whether the card is read as ngspice reads it: in the ngspice dialect,
    /// and for a LEVEL=3 card outside the Xyce dialect (see
    /// [`Self::follows_ltspice_junction_law`]). This decides the readings
    /// where the default dialect takes LTspice's instead: TBV1 as ngspice's
    /// TCV, and ngspice's floor on IKF.
    fn reads_card_as_ngspice(&self) -> bool {
        !self.xyce_dialect && !self.follows_ltspice_junction_law()
    }

    /// LTspice's breakdown knee current: IBV, 1e-10 A when omitted, scaled
    /// by AREA*M. LTspice 17.2.4 sweeps show the omitted default and the
    /// AREA=10 and M=10 scaling (ngspice's and Xyce's default is 1 mA,
    /// diosetup.c:56 and N_DEV_Diode.C:328).
    fn ltspice_breakdown_current(&self) -> Value {
        if self.ibv_given {
            self.ibv
        } else {
            1e-10 * self.area * self.multiplicity
        }
    }

    /// Select Xyce's native transient device-convergence status policy for
    /// this run.  This is deliberately separate from the dialect selector so
    /// DC startup and explicit `ENFORCEDEVICECONV=1` remain strict.
    #[doc(hidden)]
    pub fn set_native_xyce_transient_convergence(&mut self, enabled: bool) {
        self.native_xyce_transient_convergence = enabled;
    }

    /// The voltage a Newton load at `vd_raw` linearizes the junction at,
    /// before that load has moved the limiter's history.
    ///
    /// A transient load takes the charge there too, as SPICE's and Xyce's do.
    /// A charge of `TT*I` rises as steeply as the current does, so one left at
    /// an iterate past the junction's knee outweighs all else at its node, and
    /// Newton comes down from there by one thermal voltage an iteration.
    #[doc(hidden)]
    pub fn linearization_voltage(&self, vd_raw: Value) -> Value {
        if let Some(vd) = self.assigned_junction_voltage() {
            return vd;
        }
        self.limited_junction_voltage(vd_raw).0
    }

    /// The voltage the first load of an operating point assigns the junction,
    /// and every load a tied one.
    #[inline]
    fn assigned_junction_voltage(&self) -> Option<Value> {
        if self.node_anode == self.node_cathode {
            return Some(0.0);
        }
        if self.idealized.is_some() || self.junction_history_valid.get() {
            return None;
        }
        if self.initial_off {
            return Some(0.0);
        }
        let (_, vcrit) = self.limiter_thermal_and_critical_voltages();
        (self.voltage_limiting && vcrit.is_finite()).then_some(vcrit)
    }

    /// `vd_raw` limited against the last load's voltage, and whether that
    /// changed it.
    #[inline]
    fn limited_junction_voltage(&self, vd_raw: Value) -> (Value, bool) {
        if self.idealized.is_some() || !self.voltage_limiting {
            return (vd_raw, false);
        }
        let (vte, vcrit) = self.limiter_thermal_and_critical_voltages();
        let limit_junction =
            |candidate: Value, previous: Value, thermal: Value, critical: Value| {
                if self.xyce_dialect {
                    Self::limit_xyce_pnjlim(candidate, previous, thermal, critical)
                } else {
                    super::limiting::pnjlim_new(candidate, previous, thermal, critical)
                }
            };
        // Pivoted on the *matched* breakdown voltage, which is what both
        // ngspice (`here->DIOtBrkdwnV`) and the evaluator above use. Limiting
        // around the raw card value instead would fold the junction about a
        // different point than the branch it is protecting.
        if let Some(bv) = self.active_breakdown_voltage() {
            let vtebrk = self.breakdown_emission_coefficient.max(EPSMIN) * self.vt;
            if vd_raw < 0.0_f64.min(-bv + 10.0 * vtebrk) {
                let transformed = -(vd_raw + bv);
                let old_transformed = -(self.last_limited_vd.get() + bv);
                let (limited_transformed, limited) =
                    limit_junction(transformed, old_transformed, vtebrk, vcrit);
                return (-(limited_transformed + bv), limited);
            }
        }
        limit_junction(vd_raw, self.last_limited_vd.get(), vte, vcrit)
    }

    /// [`Self::set_temperature`] with the physical constants stated rather
    /// than taken from the dialect.
    #[doc(hidden)]
    pub fn set_temperature_with_constants(
        &mut self,
        temp_kelvin: Value,
        default_tnom_kelvin: Value,
        constants: PhysicalConstants,
    ) {
        let k_over_q = constants.thermal_voltage_per_kelvin;
        let tnom = self
            .tnom_c
            .map(|c| c + 273.15)
            .unwrap_or(default_tnom_kelvin);
        let temp = temp_kelvin;
        if !temp.is_finite() || temp <= 0.0 || !tnom.is_finite() || tnom <= 0.0 {
            return;
        }

        let vt = k_over_q * temp;
        self.thermal_voltage_per_kelvin = k_over_q;
        let vtnom = k_over_q * tnom;
        let delta_t = temp - tnom;
        let log_t_ratio = (temp / tnom).ln();
        let temperature = self.temperature_model;
        // Xyce Model::processParams limits EG before any temperature scaling,
        // including the bottom, sidewall and recombination current densities.
        let activation_energy = if self.xyce_dialect && self.eg < 0.1 {
            0.1
        } else {
            self.eg
        };
        self.candidate_eval_valid = false;

        // Xyce N_DEV_Diode.C: tIKF = IKF * (1 + TIKF * (Temp - TNOM)).
        // Its current law disables the knee when tIKF is nonpositive; the
        // positive-factor fallback used by RS/TT would incorrectly retain it.
        if temperature.tikf != 0.0 && self.forward_knee_current > 0.0 {
            self.forward_knee_current =
                (self.forward_knee_current * (1.0 + temperature.tikf * delta_t)).max(0.0);
        }

        // Silicon bandgap at both temperatures. TLEV 0 and 1 pin the classic
        // 1.16 eV / 7.02e-4 / 1108 silicon fit; TLEV 2 lets the card supply
        // its own activation energy and correction factors through EG, GAP1
        // and GAP2.
        let (egfet, egfet1) = if temperature.tlev == 2 {
            (
                activation_energy - (temperature.gap1 * temp * temp) / (temp + temperature.gap2),
                activation_energy - (temperature.gap1 * tnom * tnom) / (tnom + temperature.gap2),
            )
        } else {
            (
                1.16 - (7.02e-4 * temp * temp) / (temp + 1108.0),
                1.16 - (7.02e-4 * tnom * tnom) / (tnom + 1108.0),
            )
        };
        let fact1 = tnom / REFTEMP;
        let fact2 = temp / REFTEMP;
        // ngspice's CHARGE*arg terms, folded through k/q so everything
        // stays in volts.
        let arg = -egfet / (2.0 * vt) + 1.1150877 / (2.0 * k_over_q * REFTEMP);
        let arg1 = -egfet1 / (2.0 * vtnom) + 1.1150877 / (2.0 * k_over_q * REFTEMP);
        let pbfact = -2.0 * vt * (1.5 * fact2.ln() + arg);
        let pbfact1 = -2.0 * vtnom * (1.5 * fact1.ln() + arg1);

        // Saturation-current scaling, per emission coefficient.
        //
        // TLEV 0/1: IS(T) = IS·exp(((T/TNOM)−1)·EG/(N·vt) + (XTI/N)·ln(T/TNOM))
        // TLEV 2:   IS(T) = IS·exp(EG(TNOM)/(N·vtnom) − EG(T)/(N·vt)
        //                          + (XTI/N)·ln(T/TNOM))
        //
        // The two agree to first order but diverge across a wide temperature
        // span, which is exactly the span a foundry corner sweep covers.
        let saturation_factor = |emission: Value, exponent: Value| -> Value {
            let emission = emission.max(EPSMIN);
            let thermal = emission * vt;
            let factor = if temperature.tlev == 2 {
                (egfet1 / (emission * vtnom) - egfet / thermal
                    + (exponent / emission) * log_t_ratio)
                    .exp()
            } else {
                (((temp / tnom) - 1.0) * activation_energy / thermal
                    + (exponent / emission) * log_t_ratio)
                    .exp()
            };
            if factor.is_finite() && factor > 0.0 {
                factor
            } else {
                1.0
            }
        };

        self.is *= saturation_factor(self.n, self.xti);
        self.sidewall_saturation_current *=
            saturation_factor(self.sidewall_emission_coefficient, self.xti);
        self.recombination_saturation_current *=
            saturation_factor(self.recombination_emission_coefficient, self.xti);

        // Tunneling saturation currents ride the same law, but scaled by the
        // KEG bandgap correction and their own XTITUN exponent. GF180MCU's
        // cards carry XTITUN between −12 and −46, so this term moves the
        // reverse branch by orders of magnitude across a corner sweep — it is
        // not a second-order correction.
        let tunnel_factor = {
            let emission = self.tunneling.emission.max(EPSMIN);
            let thermal = emission * vt;
            let keg = self.tunneling.bandgap_factor;
            let factor = if temperature.tlev == 2 {
                (keg * egfet1 / (emission * vtnom) - keg * egfet / thermal
                    + (self.tunneling.exponent / emission) * log_t_ratio)
                    .exp()
            } else {
                (((temp / tnom) - 1.0) * keg * activation_energy / thermal
                    + (self.tunneling.exponent / emission) * log_t_ratio)
                    .exp()
            };
            if factor.is_finite() && factor > 0.0 {
                factor
            } else {
                1.0
            }
        };
        self.tunneling.bottom *= tunnel_factor;
        self.tunneling.sidewall *= tunnel_factor;

        // Grading coefficient, transit time and series resistance all take
        // the same `1 + c1·dt + c2·dt²` polynomial.
        self.m *=
            DiodeTemperatureModel::quadratic_factor(temperature.tm1, temperature.tm2, delta_t);
        let grading = self.bottom_grading_coefficient();
        self.tt *=
            DiodeTemperatureModel::quadratic_factor(temperature.ttt1, temperature.ttt2, delta_t);
        if self.rs > 0.0 {
            self.rs *= DiodeTemperatureModel::quadratic_factor(
                temperature.trs1,
                temperature.trs2,
                delta_t,
            );
        }

        // TLEVC=1 replaces the bandgap-derived junction shift with the
        // measured linear coefficients TPB/CTA (bottom) and TPHP/CTP
        // (sidewall), referred to the 27 C SPICE reference rather than to
        // TNOM. Foundry cards overwhelmingly use this form.
        if temperature.tlevc == 1 {
            if self.vj > 0.0 {
                let t_jct_pot = self.vj - temperature.tpb * (temp - REFTEMP);
                let cj = self.cj0 * (1.0 + temperature.cta * (temp - REFTEMP));
                if t_jct_pot.is_finite() && t_jct_pot > 0.0 && cj.is_finite() && cj >= 0.0 {
                    self.vj = t_jct_pot;
                    self.cj0 = cj;
                }
            }
            if self.sidewall_vj > 0.0 {
                let t_jct_pot = self.sidewall_vj - temperature.tphp * (temp - REFTEMP);
                let cj = self.sidewall_cj0 * (1.0 + temperature.ctp * (temp - REFTEMP));
                if t_jct_pot.is_finite() && t_jct_pot > 0.0 && cj.is_finite() && cj >= 0.0 {
                    self.sidewall_vj = t_jct_pot;
                    self.sidewall_cj0 = cj;
                }
            }
            self.vt = vt;
            self.update_temperature_breakdown_voltage(delta_t);
            return;
        }

        // VJ(T) and CJ0(T), TLEVC=0 bandgap mapping.
        if self.level == DiodeLevel::Pspice && self.vj > 0.0 {
            // Xyce's LEVEL=2 branch is the PSpice temperature law. Keep this
            // profile explicit: it differs materially from the SPICE3 law
            // when TNOM is not the 27 C reference temperature.
            let nominal_vj = self.vj;
            let t_jct_pot = (nominal_vj - egfet1) * fact2 - 3.0 * vt * fact2.ln() + egfet;
            let denominator =
                1.0 + grading * (400e-6 * (temp - tnom) + (1.0 - t_jct_pot / nominal_vj));
            if t_jct_pot.is_finite()
                && t_jct_pot > 0.0
                && denominator.is_finite()
                && denominator > 0.0
            {
                let cj = self.cj0 / denominator;
                if cj.is_finite() && cj >= 0.0 {
                    self.vj = t_jct_pot;
                    self.cj0 = cj;
                }
            }
        } else if self.vj > 0.0 {
            let pbo = (self.vj - pbfact1) / fact1;
            if pbo > 0.0 {
                let gmaold = (self.vj - pbo) / pbo;
                let denom = 1.0 + grading * (400e-6 * (tnom - REFTEMP) - gmaold);
                let t_jct_pot = pbfact + fact2 * pbo;
                if denom != 0.0 && t_jct_pot > 0.0 {
                    let mut cj = self.cj0 / denom;
                    let gmanew = (t_jct_pot - pbo) / pbo;
                    cj *= 1.0 + grading * (400e-6 * (temp - REFTEMP) - gmanew);
                    if cj.is_finite() && cj >= 0.0 {
                        self.vj = t_jct_pot;
                        self.cj0 = cj;
                    }
                }
            }
        }
        if self.sidewall_vj > 0.0 {
            let pbo = (self.sidewall_vj - pbfact1) / fact1;
            if pbo > 0.0 {
                let gmaold = (self.sidewall_vj - pbo) / pbo;
                let denom = 1.0 + self.sidewall_m * (400e-6 * (tnom - REFTEMP) - gmaold);
                let t_jct_pot = pbfact + fact2 * pbo;
                if denom != 0.0 && t_jct_pot > 0.0 {
                    let mut cj = self.sidewall_cj0 / denom;
                    let gmanew = (t_jct_pot - pbo) / pbo;
                    cj *= 1.0 + self.sidewall_m * (400e-6 * (temp - REFTEMP) - gmanew);
                    if cj.is_finite() && cj >= 0.0 {
                        self.sidewall_vj = t_jct_pot;
                        self.sidewall_cj0 = cj;
                    }
                }
            }
        }

        self.vt = vt;
        self.update_temperature_breakdown_voltage(delta_t);
    }

    fn update_temperature_breakdown_voltage(&mut self, delta_t: Value) {
        self.breakdown_temperature_delta = Some(delta_t);
        self.rematch_temperature_breakdown_voltage();
    }

    fn rematch_temperature_breakdown_voltage(&mut self) {
        self.candidate_eval_valid = false;
        self.temperature_breakdown_voltage = self
            .breakdown_temperature_delta
            .and_then(|delta_t| self.shifted_breakdown_voltage(delta_t))
            .and_then(|value| self.xbv_matched_breakdown_voltage(value));
    }

    /// Temperature-shifted breakdown voltage before the forward/reverse
    /// IBV/NBV matching loop.
    ///
    /// Two shift laws live here because the dialects spell the coefficient
    /// differently. ngspice's TCV subtracts (`BV − TCV·dt`) at TLEV=0 and
    /// scales (`BV·(1 − TCV·dt)`) otherwise; Xyce's TBV1/TBV2 scale with the
    /// opposite sign (`BV·(1 + TBV1·dt + TBV2·dt²)`, N_DEV_Diode.C:1521-1522),
    /// and so do LTspice's, which the default dialect follows: LTspice
    /// 17.2.4's breakdown with TBV1=1e-3 and TBV2=1e-5 sits at 4.88945 V at
    /// -40 C, 5.21945 V at 60 C and 5.63145 V at 100 C for BV=5, measured
    /// from the model's TNOM. A card that names TCV gets ngspice's, and so
    /// does TBV1 on a card read as ngspice's, where it is ngspice's alias of
    /// TCV (`dio.c:121`, law `diotemp.c:211-214`). Anything else gets the
    /// scaling law, which degenerates to no shift when TBV1 and TBV2 are
    /// absent.
    fn shifted_breakdown_voltage(&self, delta_t: Value) -> Option<Value> {
        let bv = self.bv?;
        let tcv = if self.temperature_model.tcv_given {
            Some(self.temperature_model.tcv)
        } else if self.tbv1_given && self.reads_card_as_ngspice() {
            Some(self.tbv1)
        } else {
            None
        };
        let shifted = if let Some(tcv) = tcv {
            if self.temperature_model.tlev == 0 {
                bv - tcv * delta_t
            } else {
                bv * (1.0 - tcv * delta_t)
            }
        } else {
            bv * (1.0 + delta_t * (self.tbv1 + self.tbv2 * delta_t))
        };
        shifted
            .is_finite()
            .then_some(shifted)
            .filter(|value| *value >= 0.0)
    }

    /// Operating-point values at the last accepted Newton solution:
    /// `(vd, id, gd, cd)` — junction voltage, stamped current, conductance,
    /// and differential charge capacitance, including junction GMIN.
    pub fn op_values(&self) -> (Value, Value, Value, Value) {
        let (id, gd) = self.stamped_current_and_conductance(self.prev_vd);
        let (_, cd) = self.junction_charge_and_capacitance(self.prev_vd);
        (self.prev_vd, id, gd, cd)
    }

    /// Stored charge at the last accepted Newton solution.
    #[doc(hidden)]
    pub fn op_charge(&self) -> Value {
        self.junction_charge_and_capacitance(self.prev_vd).0
    }

    /// Apply instance area and multiplicity under the selected dialect.
    /// Select the dialect before calling this method.
    ///
    /// Saturation current and depletion capacitance scale with area times
    /// multiplicity; series resistance scales inversely. Xyce's IKF scales
    /// with multiplicity alone, and its IBV/IS matching ratio is independent
    /// of area. ngspice uses area-scaled injection knees.
    ///
    /// In ngspice the breakdown knee scaling depends on LEVEL:
    /// `diotemp.c` scales IBV by multiplicity alone at LEVEL=1 and by area ×
    /// multiplicity at LEVEL=3. IBV feeds the forward/reverse matching loop
    /// that sets the effective breakdown voltage, so getting this wrong moves
    /// the knee rather than just its height.
    #[doc(hidden)]
    pub fn apply_instance_scaling(&mut self, area: Value, multiplicity: Value) {
        let scale = area * multiplicity;
        self.candidate_eval_valid = false;
        self.multiplicity *= multiplicity;
        self.area *= area;
        if let Some(idealized) = self.idealized.as_mut() {
            idealized.scale_parallel(scale);
        }
        self.is *= scale;
        self.ibv *= if self.xyce_dialect || self.follows_ltspice_junction_law() {
            scale
        } else {
            match self.level {
                DiodeLevel::Geometric => scale,
                DiodeLevel::Legacy | DiodeLevel::Pspice => multiplicity,
            }
        };
        self.low_level_breakdown_current *= scale;
        // ngspice disables an IKF below its EPSMIN ("IKF too small - model
        // effect disabled", diosetup.c:110-116). LTspice 17.2.4 limits by
        // it however small (IKF=1e-186 draws 5.2e-94 A at 0.8 V), and so
        // does Xyce while tIKF > 0 (N_DEV_Diode.C:1280).
        if self.reads_card_as_ngspice() && self.forward_knee_current < EPSMIN {
            self.forward_knee_current = 0.0;
        }
        self.forward_knee_current *= if self.xyce_dialect {
            multiplicity
        } else {
            scale
        };
        self.reverse_knee_current *= scale;
        self.recombination_saturation_current *= scale;
        self.tunneling.bottom *= scale;
        self.cj0 *= scale;
        if self.rs > 0.0 {
            self.rs /= scale;
        }
    }

    /// Set the sidewall perimeter scale (instance `PJ`, multiplied by `M`).
    pub fn set_sidewall_perimeter(&mut self, perimeter: Value) {
        self.sidewall_perimeter = if perimeter.is_finite() && perimeter > 0.0 {
            perimeter
        } else {
            0.0
        };
    }

    /// Whether this instance can store junction, diffusion, or overlap charge.
    #[doc(hidden)]
    #[inline]
    pub fn has_charge_storage(&self) -> bool {
        self.cj0 != 0.0
            || self.tt != 0.0
            || self.sidewall_cj0 != 0.0
            || self.overlap_capacitance != 0.0
    }

    // Xyce Model::processParams caps bottom M at .9. Preserve the authored
    // value for the other dialects and use this same coefficient for charge,
    // recombination, temperature mapping and physical-event regularity.
    #[doc(hidden)]
    pub fn bottom_grading_coefficient(&self) -> Value {
        if self.xyce_dialect && self.m > 0.9 {
            0.9
        } else {
            self.m
        }
    }

    /// Resolved bottom-junction continuation boundary, shared with periodic
    /// projection so every analysis uses the native diode's clipped law.
    #[doc(hidden)]
    pub fn bottom_depletion_coefficient(&self) -> Value {
        self.fc.clamp(0.0, 0.95)
    }

    /// Junction charge and capacitance at `vd` for transient integration
    /// (dioload.c): depletion charge with the F1/F2/F3 polynomial
    /// continuation above `FC·VJ`, plus diffusion charge `TT·id` riding the
    /// conduction current. Returns `(qd, capd)`.
    ///
    /// `vj`/`cj0` are already temperature-adjusted by `set_temperature`, so
    /// the F-coefficients computed here match ngspice's `DIOtF1`/`DIOf2`/
    /// `DIOf3` (diotemp.c evaluates them from the adjusted junction
    /// potential).
    pub fn junction_charge_and_capacitance(&self, vd: Value) -> (Value, Value) {
        self.charge_and_capacitance_beside(vd, || self.stamped_current_and_conductance(vd))
    }

    /// [`Self::junction_charge_and_capacitance`] at `vd`, where the junction
    /// law's current and conductance are what `conduction` gives.
    #[doc(hidden)]
    pub fn charge_and_capacitance_beside(
        &self,
        vd: Value,
        conduction: impl FnOnce() -> (Value, Value),
    ) -> (Value, Value) {
        let mut qd = 0.0;
        let mut capd = 0.0;
        // A split RSW sidewall stores only its own depletion charge; the
        // bottom junction keeps everything else (dioload.c:592-600).
        let bottom = self.sidewall_role != DiodeSidewallRole::Sidewall;
        if bottom {
            let (bottom_q, bottom_c) = Depletion::charge_and_capacitance(
                vd,
                self.cj0,
                self.vj,
                self.bottom_grading_coefficient(),
                self.bottom_depletion_coefficient(),
            );
            qd += bottom_q;
            capd += bottom_c;
        }

        if self.sidewall_role != DiodeSidewallRole::Bottom {
            let sidewall_cj0 = self.sidewall_cj0 * self.sidewall_perimeter;
            let (sidewall_q, sidewall_c) = Depletion::charge_and_capacitance(
                vd,
                sidewall_cj0,
                self.sidewall_vj,
                self.sidewall_m,
                self.sidewall_fc,
            );
            qd += sidewall_q;
            capd += sidewall_c;
        }
        if !bottom {
            return (qd, capd);
        }

        if self.tt > 0.0 {
            // Both reference implementations form diffusion charge from the
            // complete junction F/G contribution, including the active
            // continuation conductance. Excluding gmin here would stamp its
            // static current but omit d/dt(TT*gmin*vd) from the same physical
            // lead current.
            let (id, gd) = conduction();
            qd += self.tt * id;
            capd += self.tt * gd;
        }

        // LEVEL=3 metal and poly overlap capacitance: bias-independent, so it
        // contributes a linear charge and a constant capacitance.
        if self.overlap_capacitance > 0.0 {
            qd += self.overlap_capacitance * vd;
            capd += self.overlap_capacitance;
        }
        (qd, capd)
    }

    /// Resolve the LEVEL=3 geometric instance parameters into the AREA and PJ
    /// factors the rest of the model is written against.
    ///
    /// When the instance gives `W` and `L`, both come from the drawn rectangle
    /// of one device: `AREA = (W+XW)·(L+XW)·scale²` and
    /// `PJ = 2·((W+XW)+(L+XW))·scale`. They carry no `M`: the multiplicity is
    /// applied once, by `apply_instance_scaling` and `set_sidewall_perimeter`,
    /// exactly as for an explicit `AREA`/`PJ`, so `M=2` is two parallel
    /// copies. ngspice-47 folded `M` in here as well and so scaled a W/L diode
    /// by `M²`; ngspice fixed that in commit 8533ad9fb ("Diode model: soft
    /// reverse recovery scaling and general revision", `diosetup.c`). QSPICE
    /// also scales a W/L diode by `M²`, though it scales an explicit area by
    /// `M` once and documents `M` as identical parallel devices; that is the
    /// same defect, not a convention, so it is not reproduced in any dialect.
    ///
    /// Returns `(area, perimeter)` per device, un-multiplied by `M`.
    #[doc(hidden)]
    pub fn geometric_area_and_perimeter(
        width: Value,
        length: Value,
        mask_offset: Value,
        scale: Value,
    ) -> (Value, Value) {
        let w = width + mask_offset;
        let l = length + mask_offset;
        (w * l * scale * scale, 2.0 * (w + l) * scale)
    }

    /// Set the LEVEL=3 metal and poly overlap capacitances.
    ///
    /// `CMETAL = eps_SiO2/XOM · M · (WM·scale + XM) · (LM·scale + XM)` and the
    /// same shape for poly through `XOI`/`XP`. Both are plain parallel-plate
    /// overlaps between the diode's routing and the bulk, so they add a fixed
    /// capacitance rather than a junction one.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn set_overlap_capacitance(
        &mut self,
        multiplicity: Value,
        width_metal: Value,
        length_metal: Value,
        width_poly: Value,
        length_poly: Value,
        metal_oxide_thickness: Value,
        poly_oxide_thickness: Value,
        metal_mask_offset: Value,
        poly_mask_offset: Value,
        scale: Value,
    ) {
        let plate = |width: Value, length: Value, thickness: Value, offset: Value| -> Value {
            if !(thickness.is_finite() && thickness > 0.0) {
                return 0.0;
            }
            let value = EPS_SIO2 / thickness
                * multiplicity
                * (width * scale + offset)
                * (length * scale + offset);
            if value.is_finite() && value > 0.0 {
                value
            } else {
                0.0
            }
        };
        self.overlap_capacitance = plate(
            width_metal,
            length_metal,
            metal_oxide_thickness,
            metal_mask_offset,
        ) + plate(
            width_poly,
            length_poly,
            poly_oxide_thickness,
            poly_mask_offset,
        );
    }

    /// Calculate junction capacitance: Cj = CJ0 / (1 - Vd/VJ)^M
    /// Includes depletion (junction) and diffusion capacitance
    pub fn junction_capacitance(&self, vd: Value) -> Value {
        self.junction_charge_and_capacitance(vd).1
    }

    /// Link this device to a StaticMatrix for O(1) stamping
    pub fn link(&mut self, matrix: &StaticMatrix) {
        let a = self.node_anode;
        let c = self.node_cathode;
        self.indices = DiodeIndices::default();
        if a == c {
            return;
        }

        if a > 0 {
            self.indices.aa = matrix.get_index(a - 1, a - 1);
        }
        if a > 0 && c > 0 {
            self.indices.ac = matrix.get_index(a - 1, c - 1);
        }
        if c > 0 && a > 0 {
            self.indices.ca = matrix.get_index(c - 1, a - 1);
        }
        if c > 0 {
            self.indices.cc = matrix.get_index(c - 1, c - 1);
        }
    }

    /// Stamp using O(1) direct indexing (call after link)
    pub fn stamp_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value], voltages: &[Value]) {
        let vd_raw = self.terminal_voltage(voltages);
        // Iteration-limited linearization with junction gmin folded in.
        let (vd, id, gd) = self.limited_linearization(vd_raw);
        self.stamp_linearized_direct(matrix, rhs, vd, id, gd);
    }

    /// Discretized Q contribution shared by ordinary TRAN and shooting PSS.
    /// Accepted history is borrowed; Newton loads never commit it. Reuse the
    /// device's linked matrix indices instead of allocating a second stamp map.
    #[doc(hidden)]
    pub fn stamp_charge_companion(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        vd: Value,
        coeff: &CompanionCoefficients,
        dt: Value,
        history: BranchChargeHistory,
    ) {
        if !self.has_charge_storage() {
            return;
        }
        let (charge, slope) = self.junction_charge_and_capacitance(vd);
        let (conductance, _, _, current) =
            nonlinear_charge_companion_terms(coeff, dt, slope, vd, charge, history);
        self.stamp_linearized_direct(matrix, rhs, vd, current, conductance);
    }

    /// Stamp a static residual probe at the candidate voltage itself.
    ///
    /// Newton iteration uses `limited_linearization` to protect live steps.
    /// Residual validation must instead rebuild the companion at the actual
    /// candidate bias, otherwise a limiter companion can masquerade as a
    /// converged nonlinear solution.
    #[doc(hidden)]
    pub fn stamp_static_probe_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
    ) {
        let vd = self.terminal_voltage(voltages);
        let (stamped_id, stamped_gd) = self.candidate_stamped_current_and_conductance(vd);
        self.stamp_linearized_direct(matrix, rhs, vd, stamped_id, stamped_gd);
    }

    /// Supply an exact voltage not representable as the difference of
    /// the DC terminals. A displaced state must use its own coordinates.
    #[doc(hidden)]
    pub fn hold_terminal_voltage(&mut self, voltage: Option<([Value; 2], Value)>) {
        self.held_voltage = voltage;
    }

    #[doc(hidden)]
    #[inline]
    pub fn terminal_voltage(&self, voltages: &[Value]) -> Value {
        let va = if self.node_anode == 0 {
            0.0
        } else {
            voltages[self.node_anode - 1]
        };
        let vc = if self.node_cathode == 0 {
            0.0
        } else {
            voltages[self.node_cathode - 1]
        };
        self.voltage_at(va, vc)
    }

    /// Resolve a terminal pair supplied by a small-signal observer.
    #[doc(hidden)]
    #[inline]
    pub fn voltage_at(&self, va: Value, vc: Value) -> Value {
        if let Some((at, voltage)) = self.held_voltage
            && at == [va, vc]
        {
            return voltage;
        }
        va - vc
    }

    fn stamp_linearized_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        vd: Value,
        id: Value,
        gd: Value,
    ) {
        if self.node_anode == self.node_cathode {
            return;
        }
        // Equivalent current source: ieq = id - gd * vd
        let ieq = id - gd * vd;

        // Stamp conductance using direct indexing
        if let Some(idx) = self.indices.aa {
            matrix.stamp_direct(idx, gd);
        }
        if let Some(idx) = self.indices.ac {
            matrix.stamp_direct(idx, -gd);
        }
        if let Some(idx) = self.indices.ca {
            matrix.stamp_direct(idx, -gd);
        }
        if let Some(idx) = self.indices.cc {
            matrix.stamp_direct(idx, gd);
        }

        // Stamp RHS (still needs bounds check for ground nodes)
        if self.node_anode > 0 {
            rhs[self.node_anode - 1] -= ieq;
        }
        if self.node_cathode > 0 {
            rhs[self.node_cathode - 1] += ieq;
        }
    }

    /// Model conduction current, including the selected dialect's junction
    /// terms and injection knees, without the artificial GMIN contribution.
    /// Public for noise analysis (shot noise = 2qI).
    pub fn current(&self, vd: Value) -> Value {
        self.current_and_conductance(vd).0
    }

    /// Physical static current stamped from anode to cathode at `vd`.
    ///
    /// Junction continuation conductance is part of the device's nonlinear
    /// F contribution in both Xyce and ngspice. Transient lead-current
    /// publication must therefore retain it alongside the model conduction
    /// current before the integration-owned dQ/dt term is added.
    #[inline]
    #[doc(hidden)]
    pub fn stamped_conduction_current(&self, vd: Value) -> Value {
        self.stamped_current_and_conductance(vd).0
    }

    /// Physical F and dF/dV at an arbitrary bias, without Newton limiting.
    #[doc(hidden)]
    pub fn stamped_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        self.current_and_conductance_with_gmin(vd, self.stamped_junction_gmin())
    }

    /// Xyce multiplies the complete device equations by M, including GMIN.
    /// ngspice folds M into model parameters before adding its unscaled GMIN.
    #[inline]
    fn stamped_junction_gmin(&self) -> Value {
        if self.idealized.is_some() {
            return 0.0;
        }
        let gmin = if self.xyce_dialect {
            self.junction_gmin * self.multiplicity
        } else {
            self.junction_gmin
        };
        gmin / self.series_devices
    }

    /// Sufficient, bias-independent certificate for the C1 monotone law used
    /// by implicit algebraic PSS islands. Breakdown matching and recombination
    /// have dialect-specific joins; injection knees need a separate proof.
    /// This predicate does not alter the model law for any analysis.
    #[doc(hidden)]
    pub fn has_monotone_c1_conduction(&self) -> bool {
        let finite_nonnegative = |value: Value| value.is_finite() && value >= 0.0;
        self.idealized.is_none()
            && !self.has_charge_storage()
            && self.bv.is_none()
            && self.temperature_breakdown_voltage.is_none()
            && self.forward_knee_current == 0.0
            && self.reverse_knee_current == 0.0
            && self.sidewall_knee_current == 0.0
            && self.recombination_saturation_current == 0.0
            && finite_nonnegative(self.is)
            && finite_nonnegative(self.bottom_saturation_current())
            && finite_nonnegative(self.sidewall_saturation_current * self.sidewall_perimeter)
            && finite_nonnegative(self.stamped_junction_gmin())
            && self.n.is_finite()
            && self.n > 0.0
            && self.vt.is_finite()
            && self.vt > 0.0
            && (self.n * self.vt).is_finite()
            && self.n * self.vt > 0.0
            && (!self.sidewall_emission_given
                || (self.sidewall_emission_coefficient * self.vt).is_finite()
                    && self.sidewall_emission_coefficient * self.vt > 0.0)
            && (!self.tunneling.bottom_given || finite_nonnegative(self.tunnel_bottom()))
            && (!self.tunneling.sidewall_given || finite_nonnegative(self.tunnel_sidewall()))
            && (!(self.tunneling.bottom_given || self.tunneling.sidewall_given)
                || (self.tunneling.emission.max(EPSMIN) * self.vt).is_finite()
                    && self.tunneling.emission.max(EPSMIN) * self.vt > 0.0)
    }

    /// Junction current and conductance in one evaluation.
    ///
    /// Xyce treats JSW without NS as extra saturation current on the bottom
    /// diode, while JSW with NS is a distinct sidewall diode on the same
    /// junction voltage. That distinction matters for high-injection limiting
    /// and for the sidewall current shape.
    fn current_and_conductance(&self, vd: Value) -> (Value, Value) {
        self.current_and_conductance_with_gmin(vd, 0.0)
    }

    fn current_and_conductance_with_gmin(&self, vd: Value, gmin: Value) -> (Value, Value) {
        let limit = self.junction_conductance_limit();
        if limit.is_finite() && vd > 0.0 {
            // The knee's conductance and the law are two readings of the same
            // terms, and nearly every bias is below the knee.
            let terms = self.current_components_before_knees(vd, 0.0);
            let (current, conductance) = if self.qspice_knee_conductance_of(terms) > limit {
                past_conductance_limit(
                    |v| self.junction_law_with_gmin(v, 0.0),
                    |v| {
                        let terms = self.current_components_before_knees(v, 0.0);
                        self.qspice_knee_conductance_of(terms)
                    },
                    vd,
                    limit,
                )
            } else {
                self.junction_law_of(vd, terms, 0.0)
            };
            return if gmin == 0.0 {
                (current, conductance)
            } else {
                (current + gmin * vd, conductance + gmin)
            };
        }
        self.junction_law_with_gmin(vd, gmin)
    }

    /// QSPICE's limit on a forward-biased diode's conductance, which the
    /// default dialect follows: QSPICE runs the forward junction law (the IS
    /// exponential with its IKF knee plus the ISR recombination term) until
    /// its conductance reaches 1e6 S times AREA*M, and on its tangent from
    /// there, whatever GMIN, IS, N or the temperature. Bare-diode sweeps to
    /// 6 V rise at exactly 1e6 S, and at 1e7 S with AREA=10 or M=10. The
    /// breakdown exponential in reverse runs on unlimited. LTspice 17.2.4
    /// limits at AREA*M/GMIN in both directions instead; ngspice and Xyce
    /// run the exponential on, and so does a LEVEL=3 diode, which neither
    /// QSPICE nor LTspice has.
    fn junction_conductance_limit(&self) -> Value {
        if !self.follows_ltspice_junction_law() || self.idealized.is_some() {
            return Value::INFINITY;
        }
        let limit =
            QSPICE_DIODE_CONDUCTANCE_LIMIT * self.area * self.multiplicity / self.series_devices;
        if limit > 0.0 { limit } else { Value::INFINITY }
    }

    /// The conductance whose reaching the limit sets QSPICE's knee: the
    /// law's own, except that the IKF factor `sqrt(IKF/(IKF+I))` scales the
    /// IS exponential's conductance without its own derivative. Past that
    /// knee QSPICE's IS=1e-14, IKF=1e-3 diode rises at 1e6 S from 1.53807 V,
    /// where the law's conductance is half that, and draws 4.48780e6 A at
    /// 6 V, which the knee of the law's own conductance (1.574 V) puts 1e4 A
    /// lower. `terms` are [`Self::current_components_before_knees`].
    fn qspice_knee_conductance_of(&self, terms: [(Value, Value); 3]) -> Value {
        let [
            (bottom_i, bottom_g),
            (sidewall_i, sidewall_g),
            (_, recombination_g),
        ] = terms;
        let knee = self.forward_knee_current;
        let factor = if knee > 0.0 && bottom_i > 0.0 {
            if bottom_i > knee {
                let ratio = knee / bottom_i;
                (ratio / (1.0 + ratio)).sqrt()
            } else {
                (1.0 + bottom_i / knee).sqrt().recip()
            }
        } else {
            1.0
        };
        let (_, sidewall_g) = Self::apply_forward_knee(
            sidewall_i,
            sidewall_g,
            self.sidewall_knee_current * self.sidewall_perimeter,
        );
        bottom_g * factor + recombination_g + sidewall_g
    }

    fn junction_law_with_gmin(&self, vd: Value, gmin: Value) -> (Value, Value) {
        if let Some(idealized) = self.idealized {
            return idealized.current_and_conductance(vd, self.junction_gmin);
        }
        self.junction_law_of(vd, self.current_components_before_knees(vd, gmin), gmin)
    }

    /// The junction law at `vd`, whose [`Self::current_components_before_knees`]
    /// are `terms`.
    fn junction_law_of(
        &self,
        vd: Value,
        terms: [(Value, Value); 3],
        gmin: Value,
    ) -> (Value, Value) {
        let [
            (bottom_i, bottom_g),
            (sidewall_i, sidewall_g),
            (recombination_i, recombination_g),
        ] = terms;
        let (mut bottom_i, mut bottom_g) = self.apply_high_injection_knee(vd, bottom_i, bottom_g);
        if !self.ngspice_dialect {
            bottom_i += recombination_i;
            bottom_g += recombination_g;
        }
        let (sidewall_i, sidewall_g) = Self::apply_forward_knee(
            sidewall_i,
            sidewall_g,
            self.sidewall_knee_current * self.sidewall_perimeter,
        );
        let (current, conductance) = (bottom_i + sidewall_i, bottom_g + sidewall_g);
        if gmin == 0.0 || self.xyce_forward_injection(vd) {
            (current, conductance)
        } else {
            (current + gmin * vd, conductance + gmin)
        }
    }

    /// Bottom, sidewall and recombination terms before their injection knees.
    /// Event regularity checks use these same currents to locate the actual
    /// switching thresholds, including the dialect's recombination ordering
    /// and the GMIN contribution inside Xyce's forward injection knee.
    fn current_components_before_knees(&self, vd: Value, gmin: Value) -> [(Value, Value); 3] {
        let [bottom, sidewall, recombination] = self.combined_current_components(vd, gmin);
        match self.sidewall_role {
            DiodeSidewallRole::Combined => [bottom, sidewall, recombination],
            DiodeSidewallRole::Bottom => [bottom, (0.0, 0.0), recombination],
            DiodeSidewallRole::Sidewall => [(0.0, 0.0), sidewall, (0.0, 0.0)],
        }
    }

    fn combined_current_components(&self, vd: Value, gmin: Value) -> [(Value, Value); 3] {
        let (mut bottom_i, mut bottom_g) =
            self.exponential_current_and_conductance(vd, self.bottom_saturation_current(), self.n);
        let recombination = self.recombination_current_and_conductance(vd);
        if self.tunneling.bottom_given {
            let (tunnel_i, tunnel_g) =
                self.tunnel_current_and_conductance(vd, self.tunnel_bottom());
            bottom_i += tunnel_i;
            bottom_g += tunnel_g;
        }
        // ngspice limits the combined bottom current. PSpice/Xyce add
        // recombination after the knee, as retained by the caller above.
        if self.ngspice_dialect {
            bottom_i += recombination.0;
            bottom_g += recombination.1;
        }
        // Xyce's normal junction includes GMIN before Khi is applied. Its
        // recombination and independent sidewall terms remain outside Khi.
        if gmin != 0.0 && self.xyce_forward_injection(vd) {
            bottom_i += gmin * vd;
            bottom_g += gmin;
        }
        let (mut sidewall_i, mut sidewall_g) = self.sidewall_current_and_conductance(vd);
        if self.tunneling.sidewall_given {
            let (tunnel_i, tunnel_g) =
                self.tunnel_current_and_conductance(vd, self.tunnel_sidewall());
            sidewall_i += tunnel_i;
            sidewall_g += tunnel_g;
        }
        [
            (bottom_i, bottom_g),
            (sidewall_i, sidewall_g),
            recombination,
        ]
    }

    /// [`NonlinearDevice::update`] to a junction voltage of `vd`, by what was
    /// prepared of this diode if anything was.
    #[inline]
    fn update_to(&mut self, prepared: Option<&PreparedDiode>, vd: Value) {
        self.prev_vd_old = self.prev_vd;
        self.prev_vd = vd;
        (self.prev_id, self.prev_gd) = match prepared {
            Some(prepared) => prepared.current_and_conductance(self, vd),
            None => self.current_and_conductance(vd),
        };
        self.candidate_eval_valid = true;
    }

    /// Move the diode to a junction voltage of `vd`, take what it stamps there
    /// and judge that by `criteria`: [`NonlinearDevice::update`] and
    /// [`NonlinearDevice::is_converged`] with one look at everything.
    /// `prepared` is what was prepared of this diode, if anything was.
    #[doc(hidden)]
    #[inline]
    pub fn load(
        &mut self,
        prepared: Option<&PreparedDiode>,
        vd: Value,
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> DiodeLoad {
        self.update_to(prepared, vd);
        let (current, conductance) = self.candidate_stamped_current_and_conductance(vd);
        let foretold =
            criteria.is_some_and(|criteria| self.follows_linearization(current, criteria));
        DiodeLoad {
            current,
            conductance,
            foretold,
            converged: foretold && criteria.is_some_and(|criteria| self.rests(criteria)),
        }
    }

    /// Reuse the evaluation populated by `update` only at the exact same
    /// terminal bias.  This is a semantic candidate cache, independent of
    /// circuit identity, topology size, or analysis deck; every mismatch
    /// falls through to the canonical model law.
    #[inline]
    fn candidate_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        if self.candidate_eval_valid && vd.to_bits() == self.prev_vd.to_bits() {
            (self.prev_id, self.prev_gd)
        } else {
            self.current_and_conductance(vd)
        }
    }

    /// The candidate cache owns the model current at zero continuation
    /// conductance. A changed GMIN therefore cannot stale it. Xyce's active
    /// forward knee is the one non-affine GMIN path and must reevaluate F/G.
    #[doc(hidden)]
    #[inline]
    pub fn candidate_stamped_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        let gmin = self.stamped_junction_gmin();
        if gmin != 0.0 && self.xyce_forward_injection(vd) {
            self.stamped_current_and_conductance(vd)
        } else {
            let (current, conductance) = self.candidate_current_and_conductance(vd);
            (current + gmin * vd, conductance + gmin)
        }
    }

    #[inline]
    fn xyce_forward_injection(&self, vd: Value) -> bool {
        self.xyce_dialect && self.forward_knee_current > 0.0 && vd >= -3.0 * self.n * self.vt
    }

    /// Sidewall junction current, whether or not the card gave it its own
    /// emission coefficient.
    ///
    /// JSW alone puts the sidewall on the bottom junction's characteristic —
    /// same emission voltage, same region boundaries — but it stays a
    /// *separate* current, because ngspice applies the IKF/IKR knee to the
    /// bottom branch only. Folding JSW into IS instead would drag the
    /// sidewall through high-injection limiting that ngspice never applies to
    /// it. JSW with NS gives the sidewall its own characteristic outright.
    ///
    /// A shared-characteristic sidewall has no breakdown region. In
    /// `dioload.c` the breakdown arm evaluates it from `vdsw`, which is
    /// declared `vdsw = 0.0` and only ever assigned when the model gives a
    /// separate sidewall resistance RSW — so without RSW the sidewall
    /// breakdown term is `exp(-BV/vtebrk)`, which underflows to zero. The
    /// author's intent was plainly the common voltage `vd`; the slip is
    /// reproduced anyway, because foundry cards are *extracted against this
    /// implementation*. GF180MCU's JSW and BV were fitted to curves in which
    /// the sidewall does not break down, so evaluating the physically
    /// intended equation with those parameters would overstate the knee by
    /// exactly `(IS + JSW·PJ)/IS` — 3.6x on the corpus's high-perimeter
    /// geometries. Matching the equations the parameters were measured with
    /// is what makes the parameters mean anything.
    fn sidewall_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        if !self.sidewall_current_given {
            return (0.0, 0.0);
        }
        let isat = self.sidewall_saturation_current * self.sidewall_perimeter;
        if self.follows_ltspice_junction_law() {
            // The default dialect's breakdown is the bottom junction's IBV
            // term alone, so a sidewall runs its exponential at every bias.
            let emission = if self.sidewall_emission_given {
                self.sidewall_emission_coefficient
            } else {
                self.n
            };
            return Self::exponential_current(isat, vd, emission.max(EPSMIN) * self.vt);
        }
        if self.sidewall_emission_given {
            // A sidewall split onto its own RSW node has no breakdown arm
            // (dioload.c:360: "breakdown, but not for separate sidewall diode").
            let breakdown = self.sidewall_role != DiodeSidewallRole::Sidewall;
            return self.junction_branch(vd, isat, self.sidewall_emission_coefficient, breakdown);
        }
        if self.xyce_dialect {
            // Already merged into the bottom junction; see
            // `bottom_saturation_current`.
            return (0.0, 0.0);
        }
        self.junction_branch(vd, isat, self.n, false)
    }

    /// Saturation current driving the bottom junction's exponential.
    ///
    /// Xyce merges a characteristic-less sidewall in here so it shares the
    /// bottom's high-injection knee and breakdown region; ngspice keeps it
    /// separate.
    fn bottom_saturation_current(&self) -> Value {
        if self.xyce_dialect {
            self.is + self.merged_sidewall_saturation_current()
        } else {
            self.is
        }
    }

    /// The sidewall saturation current Xyce folds onto the bottom junction:
    /// non-zero only when JSW was given without its own NS.
    fn merged_sidewall_saturation_current(&self) -> Value {
        if self.sidewall_current_given && !self.sidewall_emission_given {
            self.sidewall_saturation_current * self.sidewall_perimeter
        } else {
            0.0
        }
    }

    /// Saturation current the junction limiter's `Vcrit` is written against.
    fn vcrit_saturation_current(&self) -> Value {
        if self.xyce_dialect {
            self.bottom_saturation_current()
        } else {
            self.total_saturation_current()
        }
    }

    /// Saturation current the breakdown-matching loop is written against.
    ///
    /// ngspice matches against `totalSatCur`; Xyce matches against the bottom
    /// `tSatCur` alone, even when it has merged the sidewall into the current
    /// it actually evaluates.
    fn matching_saturation_current(&self) -> Value {
        if self.xyce_dialect {
            self.is
        } else {
            self.total_saturation_current()
        }
    }

    /// Temperature-scaled bottom tunneling saturation current.
    fn tunnel_bottom(&self) -> Value {
        self.tunneling.bottom
    }

    /// Temperature-scaled sidewall tunneling saturation current, referred to
    /// the instance perimeter.
    fn tunnel_sidewall(&self) -> Value {
        self.tunneling.sidewall * self.sidewall_perimeter
    }

    /// Band-to-band tunneling: `−Jtun·(exp(−vd/(NTUN·vt)) − 1)`.
    ///
    /// Reverse-biased, so the exponent grows as `vd` falls. The conductance is
    /// the exact derivative, `+Jtun·exp(−vd/(NTUN·vt))/(NTUN·vt)`, which stays
    /// positive: tunneling makes the junction *more* conductive in reverse,
    /// which is the whole point of the mechanism.
    fn tunnel_current_and_conductance(&self, vd: Value, saturation: Value) -> (Value, Value) {
        if !(saturation.is_finite() && saturation != 0.0) {
            return (0.0, 0.0);
        }
        let thermal = self.tunneling.emission.max(EPSMIN) * self.vt;
        if !(thermal.is_finite() && thermal > 0.0) {
            return (0.0, 0.0);
        }
        let (current, conductance) = Self::exponential_current(saturation, -vd, thermal);
        (-current, conductance)
    }

    /// Total saturation current across both junctions.
    ///
    /// ngspice's `totalSatCur`: the quantity `Vcrit` and the breakdown-voltage
    /// matching loop are both written against, regardless of whether the
    /// sidewall carries its own emission coefficient.
    fn total_saturation_current(&self) -> Value {
        let sidewall = if self.sidewall_current_given {
            self.sidewall_saturation_current * self.sidewall_perimeter
        } else {
            0.0
        };
        self.is + sidewall
    }

    /// PSpice depletion-region recombination current.
    ///
    /// Cadence's PSpice reference law adds `Irec*Kgen` to the diode current at
    /// the actual junction voltage without a reverse-bias cutoff. ngspice
    /// instead freezes that contribution at `-3*N*Vt` in reverse, while Xyce
    /// 7.10 omits it there. Explicit dialect selection retains each published
    /// behavior; best-available mode follows the Cadence equation. The
    /// exponential uses `NR*Vt`, then the depletion generation factor shapes
    /// both the current and its analytic Jacobian.
    fn recombination_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        let isr = self.recombination_saturation_current;
        let nr = self.recombination_emission_coefficient;
        let forward_boundary = -3.0 * self.n.max(EPSMIN) * self.vt;
        if !(isr.is_finite()
            && isr > 0.0
            && nr.is_finite()
            && nr > 0.0
            && self.vt.is_finite()
            && self.vt > 0.0
            && self.vj.is_finite()
            && self.vj > 0.0
            && (!self.xyce_dialect || vd >= forward_boundary))
        {
            return (0.0, 0.0);
        }

        // ngspice freezes the recombination contribution at the ordinary
        // diode's -3*N*Vt boundary throughout reverse and breakdown. Cadence's
        // PSpice equation uses the actual junction voltage; Xyce was handled by
        // the early return above.
        let evaluation_vd = if self.ngspice_dialect && vd < forward_boundary {
            forward_boundary
        } else {
            vd
        };
        let nr_vt = nr * self.vt;
        let (base_current, base_conductance) = Self::exponential_current(isr, evaluation_vd, nr_vt);

        let normalized_depletion = 1.0 - evaluation_vd / self.vj;
        let generation_base = normalized_depletion * normalized_depletion + 0.005;
        let grading = self.bottom_grading_coefficient();
        let generation_exponent = 0.5 * grading;
        let generation_factor = generation_base.powf(generation_exponent);
        let generation_derivative = -grading * normalized_depletion / self.vj
            * generation_base.powf(generation_exponent - 1.0);
        if !(generation_factor.is_finite() && generation_derivative.is_finite()) {
            return (0.0, 0.0);
        }

        let current = base_current * generation_factor;
        let conductance = if self.ngspice_dialect && vd < forward_boundary {
            0.0
        } else {
            base_conductance * generation_factor + base_current * generation_derivative
        };
        (current, conductance)
    }

    fn exponential_current_and_conductance(
        &self,
        vd: Value,
        isat: Value,
        emission_coefficient: Value,
    ) -> (Value, Value) {
        self.junction_branch(vd, isat, emission_coefficient, true)
    }

    fn resolved_bottom_junction(
        &self,
        saturation_current: Value,
        emission_coefficient: Value,
    ) -> ResolvedDiodeJunction {
        let mut junction = ResolvedDiodeJunction::new(
            saturation_current,
            emission_coefficient.max(EPSMIN) * self.vt,
            self.active_breakdown_voltage(),
            self.breakdown_emission_coefficient.max(EPSMIN) * self.vt,
        );
        if self.follows_ltspice_junction_law() {
            junction.ltspice_breakdown_current = Some(self.ltspice_breakdown_current());
            junction.low_level_breakdown = (self.low_level_breakdown_current > 0.0).then(|| {
                (
                    self.low_level_breakdown_current,
                    self.low_level_breakdown_emission_coefficient.max(EPSMIN) * self.vt,
                )
            });
        }
        junction
    }

    /// Temperature-resolved bottom-junction law used by exact HB, carrying
    /// the junction GMIN the diode stamps beside it.
    ///
    /// High injection, recombination, sidewall, and tunneling mechanisms are
    /// deliberately outside this base characteristic and remain guarded by
    /// HB capability admission.  Breakdown belongs to the base Level-1
    /// junction and is therefore retained here.
    #[doc(hidden)]
    pub fn resolved_level_one_junction(&self) -> ResolvedDiodeJunction {
        let mut junction = self.resolved_bottom_junction(self.bottom_saturation_current(), self.n);
        junction.idealized = self
            .idealized
            .map(|idealized| idealized.resolved(self.junction_gmin));
        junction.conductance_limit = self.junction_conductance_limit();
        junction.gmin = self.stamped_junction_gmin();
        junction.series_noise_factor = self.series_noise_factor();
        junction
    }

    /// Validate the authored and resolved breakdown inputs before an exact-HB
    /// projection is admitted.  Model parsing normally guarantees these
    /// invariants, but the circuit/device APIs remain programmatically
    /// constructible and must fail closed rather than silently drop BV.
    #[doc(hidden)]
    pub fn exact_hb_breakdown_parameter_error(&self) -> Option<&'static str> {
        let bv = self.bv?;
        if !bv.is_finite() || bv < 0.0 {
            return Some("diode BV must be finite and nonnegative");
        }
        if !self.ibv.is_finite() || self.ibv <= 0.0 {
            return Some("diode IBV must be finite and positive");
        }
        if !self.breakdown_emission_coefficient.is_finite()
            || self.breakdown_emission_coefficient <= 0.0
        {
            return Some("diode NBV must be finite and positive");
        }
        self.resolved_level_one_junction()
            .physical_parameter_error()
    }

    /// Forward / reverse / breakdown junction branches for one exponential.
    ///
    /// `breakdown` selects whether this junction has a breakdown region at
    /// all. When it does not, biases past `-BV` produce nothing rather than
    /// continuing the reverse formula — see
    /// `sidewall_current_and_conductance` for why one junction ends up
    /// without one.
    fn junction_branch(
        &self,
        vd: Value,
        isat: Value,
        emission_coefficient: Value,
        breakdown: bool,
    ) -> (Value, Value) {
        if breakdown {
            return self
                .resolved_bottom_junction(isat, emission_coefficient)
                .current_and_conductance(vd);
        }
        if !(isat.is_finite() && isat > 0.0 && emission_coefficient.is_finite()) {
            return (0.0, 0.0);
        }

        let n_vt = emission_coefficient.max(EPSMIN) * self.vt;
        if vd >= -3.0 * n_vt {
            return Self::exponential_current(isat, vd, n_vt);
        }

        if let Some(brkdwn_v) = self.active_breakdown_voltage()
            && vd < -brkdwn_v
        {
            if !breakdown {
                return (0.0, 0.0);
            }
            let vtebrk = self.breakdown_emission_coefficient.max(EPSMIN) * self.vt;
            let (e, de_darg) = Self::limited_exp(-(brkdwn_v + vd) / vtebrk, BREAKDOWN_EXP_ARG_MAX);
            return (-isat * e, (isat / vtebrk) * de_darg);
        }

        let mut arg = 3.0 * n_vt / (vd * std::f64::consts::E);
        arg = arg * arg * arg;
        (-isat * (1.0 + arg), isat * 3.0 * arg / vd)
    }

    /// The breakdown voltage the reverse branch is actually written against.
    ///
    /// May be negative: the matching loop solves for the voltage at which the
    /// forward and reverse regions meet, and a card with a small BV and a
    /// comparatively large IBV drives that meeting point below zero. When it
    /// does, `vd < -brkdwn_v` is satisfied everywhere in reverse, which is the
    /// intended reading — the junction has no ordinary reverse region left.
    #[inline]
    fn active_breakdown_voltage(&self) -> Option<Value> {
        if let Some(brkdwn_v) = self.temperature_breakdown_voltage
            && brkdwn_v.is_finite()
        {
            return Some(brkdwn_v);
        }

        self.bv.and_then(|bv| {
            if bv.is_finite() && bv >= 0.0 {
                self.xbv_matched_breakdown_voltage(bv).or(Some(bv))
            } else {
                None
            }
        })
    }

    fn xbv_matched_breakdown_voltage(&self, bv: Value) -> Option<Value> {
        if self.follows_ltspice_junction_law() {
            return Some(bv);
        }
        let vt = self.vt;
        let isat = self.matching_saturation_current().max(1e-300);
        let cbv = self.ibv;
        let nbv = self.breakdown_emission_coefficient.max(EPSMIN);
        if !(bv.is_finite()
            && bv >= 0.0
            && vt.is_finite()
            && vt > 0.0
            && cbv.is_finite()
            && cbv > 0.0)
        {
            return None;
        }

        if cbv < isat * bv / vt {
            return Some(bv);
        }

        let reltol = 1.0e-3;
        let tol = reltol * cbv;
        let mut xbv = bv - nbv * vt * (1.0 + cbv / isat).ln();
        for _ in 0..25 {
            xbv = bv - nbv * vt * (cbv / isat + 1.0 - xbv / vt).ln();
            let xcbv = isat * (((bv - xbv) / (nbv * vt)).exp() - 1.0 + xbv / vt);
            if (xcbv - cbv).abs() <= tol {
                break;
            }
        }
        if xbv.is_finite() { Some(xbv) } else { Some(bv) }
    }

    /// Evaluate Is*(exp(V/VT)-1) without cancelling the current near zero
    /// or losing a representable result in the intermediate V/VT quotient.
    /// The exponential continuation and its tangent are unchanged.
    #[inline]
    fn exponential_current(saturation: Value, voltage: Value, thermal: Value) -> (Value, Value) {
        let argument = voltage / thermal;
        let (exponential, derivative) = Self::limited_exp(argument, MAX_EXP_ARG);
        let current = if argument == 0.0 && voltage != 0.0 {
            rspice_veriloga_runtime::arithmetic::product_div(saturation, voltage, thermal)
        } else {
            saturation
                * if argument.abs() < 0.5 {
                    argument.exp_m1()
                } else {
                    exponential - 1.0
                }
        };
        let ratio = saturation / thermal;
        let conductance = if ratio.is_normal() || saturation == 0.0 {
            ratio * derivative
        } else {
            rspice_veriloga_runtime::arithmetic::product_div(saturation, derivative, thermal)
        };
        (current, conductance)
    }

    #[inline]
    fn limited_exp(arg: Value, max_arg: Value) -> (Value, Value) {
        if arg < EXP_ARG_OF_ZERO {
            return (0.0, 0.0);
        }
        if arg <= max_arg {
            let exp_arg = arg.exp();
            return (exp_arg, exp_arg);
        }

        let exp_max = max_arg.exp();
        (exp_max * (1.0 + arg - max_arg), exp_max)
    }

    fn apply_high_injection_knee(
        &self,
        vd: Value,
        current: Value,
        conductance: Value,
    ) -> (Value, Value) {
        let n_vt = self.n * self.vt;
        if vd >= -3.0 * n_vt {
            return if self.xyce_dialect {
                Self::apply_xyce_forward_knee(current, conductance, self.forward_knee_current)
            } else if self.follows_ltspice_junction_law() {
                // LTspice 17.2.4: `cd*sqrt(IKF/(IKF+cd))` on forward current
                // alone, the law Xyce writes as `Inorm/sqrt(1+Inorm/IKF)`.
                // Its IS=1e-14, IKF=1e-3 diode draws 7.0467e-4 A at 0.655 V
                // where ngspice's `cd/(1+sqrt(cd/IKF))` gives 4.9829e-4, and
                // its reverse current passes unknee'd.
                if current > 0.0 {
                    Self::apply_xyce_forward_knee(current, conductance, self.forward_knee_current)
                } else {
                    (current, conductance)
                }
            } else {
                Self::apply_forward_knee(current, conductance, self.forward_knee_current)
            };
        }
        Self::apply_reverse_knee(current, conductance, self.reverse_knee_current)
    }

    /// Xyce 7.10: I = Inorm / sqrt(1 + Inorm/IKF). Unlike the ngspice
    /// knee, this law is smooth through zero and also applies to negative
    /// Inorm in the forward exponential region, provided IKF+Inorm > 0.
    fn apply_xyce_forward_knee(current: Value, conductance: Value, knee: Value) -> (Value, Value) {
        if knee <= 0.0 {
            return (current, conductance);
        }
        if current > knee {
            // Factor the dominant current before forming a ratio or sum.
            // This retains finite I/G when Inorm/IKF would overflow.
            let ratio = knee / current;
            let denominator = (1.0 + ratio).sqrt();
            let root_current = current.sqrt();
            let root_knee = knee.sqrt();
            let limited_current = root_current * root_knee / denominator;
            let limited_conductance = rspice_veriloga_runtime::arithmetic::product_div(
                conductance,
                root_knee,
                root_current,
            ) / denominator
                * (0.5 + 0.5 * ratio / (1.0 + ratio));
            (limited_current, limited_conductance)
        } else {
            let ratio = current / knee;
            let denominator = 1.0 + ratio;
            let factor = denominator.sqrt().recip();
            (
                current * factor,
                conductance * factor * (1.0 - 0.5 * ratio / denominator),
            )
        }
    }

    fn apply_forward_knee(
        current: Value,
        conductance: Value,
        knee_current: Value,
    ) -> (Value, Value) {
        if !(knee_current > 0.0 && current > 1.0e-18) {
            return (current, conductance);
        }
        let sqrt_knee = (current / knee_current).sqrt();
        let denominator = 1.0 + 2.0 * sqrt_knee + current / knee_current;
        let limited_conductance = ((1.0 + sqrt_knee) * conductance
            - current * conductance / (2.0 * sqrt_knee * knee_current))
            / denominator;
        (current / (1.0 + sqrt_knee), limited_conductance)
    }

    fn apply_reverse_knee(
        current: Value,
        conductance: Value,
        knee_current: Value,
    ) -> (Value, Value) {
        if !(knee_current > 0.0 && current < -1.0e-18) {
            return (current, conductance);
        }
        let sqrt_knee = (current / -knee_current).sqrt();
        let denominator = 1.0 + 2.0 * sqrt_knee - current / knee_current;
        let limited_conductance = ((1.0 + sqrt_knee) * conductance
            + current * conductance / (2.0 * sqrt_knee * knee_current))
            / denominator;
        (current / (1.0 + sqrt_knee), limited_conductance)
    }

    #[inline]
    fn has_native_xyce_convergence(&self) -> bool {
        self.xyce_dialect && self.native_xyce_transient_convergence
    }

    /// Whether the diode carries what its last linearization said it would:
    /// all of [`NonlinearDevice::is_converged`] but that its voltage has come
    /// to rest.
    /// It stamps `candidate_current` there.
    #[inline]
    fn follows_linearization(
        &self,
        candidate_current: Value,
        criteria: NonlinearConvergenceCriteria,
    ) -> bool {
        // A pnjlim-clamped step must iterate again regardless of the
        // voltage delta (ngspice `Check` semantics).
        !self.limited.get()
            && (self.has_native_xyce_convergence()
                || self.linearized_current_matches(candidate_current, criteria))
    }

    /// Whether the last step moved the junction by less than the tolerance.
    #[inline]
    fn rests(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        // VNTOL judges the step only above the rounding the solve leaves in
        // the junction voltage: VNTOL=1e-15 at 0.62 V is nine ulps, and
        // behind a 0.5 ohm RS the solve dithers the junction by 4e-14 V.
        let tolerance = criteria.voltage_tolerance() + criteria.voltage_resolution;
        self.has_native_xyce_convergence() || (self.prev_vd - self.prev_vd_old).abs() < tolerance
    }

    #[inline]
    fn linearized_current_matches(
        &self,
        candidate_current: Value,
        criteria: NonlinearConvergenceCriteria,
    ) -> bool {
        let predicted_current = self.last_stamp_id.get()
            + self.last_stamp_gd.get() * (self.prev_vd - self.last_stamp_vd.get());
        let tolerance = criteria.current_tolerance()
            + criteria.relative_tolerance() * candidate_current.abs().max(predicted_current.abs());
        (candidate_current - predicted_current).abs() <= tolerance
    }
}

/// What [`Diode::load`] finds.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct DiodeLoad {
    /// The current the diode stamps at its voltage, its limiter aside.
    pub current: Value,
    /// The conductance it stamps there.
    pub conductance: Value,
    /// Whether it carries what its last linearization said it would, where
    /// that was to be judged.
    pub foretold: bool,
    /// Whether it has converged as well.
    pub converged: bool,
}

/// The charge of a depletion region and its derivative, the capacitance.
#[derive(Debug, Clone, Copy)]
struct Depletion {
    cj0: Value,
    vj: Value,
    grading: Value,
    tangent: DepletionTangent,
}

/// The law from a bias of `knee` on, where the capacitance keeps its slope.
#[derive(Debug, Clone, Copy)]
struct DepletionTangent {
    knee: Value,
    charge_at_knee: Value,
    scale: Value,
    offset: Value,
    half_slope: Value,
    grading: Value,
    vj: Value,
}

impl Depletion {
    /// None for a region that holds no charge.
    fn new(cj0: Value, vj: Value, grading: Value, fc: Value) -> Option<Self> {
        (cj0 > 0.0 && vj > 0.0 && grading.is_finite()).then(|| {
            let fc = fc.clamp(0.0, 0.95);
            Self {
                cj0,
                vj,
                grading,
                tangent: DepletionTangent::new(cj0, vj, grading, fc),
            }
        })
    }

    #[inline]
    fn at(&self, vd: Value) -> (Value, Value) {
        if vd < self.tangent.knee {
            Self::before_knee(vd, self.cj0, self.vj, self.grading)
        } else {
            self.tangent.at(vd)
        }
    }

    /// [`Self::at`] of a region evaluated once, which takes no more of its
    /// law than the bias needs.
    fn charge_and_capacitance(
        vd: Value,
        cj0: Value,
        vj: Value,
        grading: Value,
        fc: Value,
    ) -> (Value, Value) {
        if !(cj0 > 0.0 && vj > 0.0 && grading.is_finite()) {
            return (0.0, 0.0);
        }
        let fc = fc.clamp(0.0, 0.95);
        if vd < fc * vj {
            Self::before_knee(vd, cj0, vj, grading)
        } else {
            DepletionTangent::new(cj0, vj, grading, fc).at(vd)
        }
    }

    #[inline]
    fn before_knee(vd: Value, cj0: Value, vj: Value, grading: Value) -> (Value, Value) {
        // The charge vj*cj0*(1 - (1 - vd/vj)^(1-m))/(1-m), formed as an
        // expm1 of ln1p(-vd/vj). Near zero bias 1 - vd/vj rounds to one,
        // so the `1 - arg*sarg` form quantized the charge at about
        // vj*cj0*EPSILON whatever the bias; a companion divides that
        // quantum by dt, and a sub-femtosecond step after an ideal edge
        // could not move the charge at all.
        let log_arg = (-vd / vj).ln_1p();
        let sarg_arg = (-grading * log_arg).min(MAX_EXP_ARG);
        let sarg = sarg_arg.exp();
        let charge = if (grading - 1.0).abs() < 1.0e-12 {
            -vj * cj0 * log_arg
        } else {
            // arg*sarg = exp(log_arg + sarg_arg), also when sarg's clamp
            // binds.
            let exponent = if sarg_arg < MAX_EXP_ARG {
                (1.0 - grading) * log_arg
            } else {
                log_arg + sarg_arg
            };
            -vj * cj0 * exponent.exp_m1() / (1.0 - grading)
        };
        (charge, cj0 * sarg)
    }
}

impl DepletionTangent {
    fn new(cj0: Value, vj: Value, grading: Value, fc: Value) -> Self {
        let f1 = if (grading - 1.0).abs() < 1.0e-12 {
            -vj * (1.0 - fc).ln()
        } else {
            vj * (1.0 - (1.0 - fc).powf(1.0 - grading)) / (1.0 - grading)
        };
        let f2 = (1.0 - fc).powf(1.0 + grading);
        Self {
            knee: fc * vj,
            charge_at_knee: cj0 * f1,
            scale: cj0 / f2,
            offset: 1.0 - fc * (1.0 + grading),
            half_slope: grading / (2.0 * vj),
            grading,
            vj,
        }
    }

    #[inline]
    fn at(&self, vd: Value) -> (Value, Value) {
        let charge = self.charge_at_knee
            + self.scale
                * (self.offset * (vd - self.knee)
                    + self.half_slope * (vd * vd - self.knee * self.knee));
        let capacitance = self.scale * (self.offset + self.grading * vd / self.vj);
        (charge, capacitance)
    }
}

impl NonlinearDevice for Diode {
    fn reopen_operating_point(&mut self) {
        // The next stamp is dioload.c's MODEINITJCT arm again: the junction
        // opens at tVcrit, or at zero bias for an `OFF` instance.
        self.restore_nonlinear_state(DiodeNonlinearState {
            prev_vd: 0.0,
            prev_vd_old: 0.0,
            prev_id: 0.0,
            prev_gd: 0.0,
            candidate_eval_valid: false,
            junction_gmin: self.junction_gmin,
            junction_history_valid: false,
            last_limited_vd: 0.0,
            limited: false,
            last_stamp_vd: 0.0,
            last_stamp_id: 0.0,
            last_stamp_gd: 0.0,
        });
    }

    fn update(&mut self, voltages: &[Value]) {
        self.update_to(None, self.terminal_voltage(voltages));
    }

    fn stamp_nonlinear(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        // Iteration-limited linearization with junction gmin folded in.
        let (vd, id, gd) = self.limited_linearization(self.terminal_voltage(voltages));
        if self.node_anode == self.node_cathode {
            return;
        }

        // Equivalent current source: ieq = id - gd * vd
        let ieq = id - gd * vd;

        // Stamp conductance
        matrix.stamp(self.node_anode, self.node_anode, gd);
        matrix.stamp(self.node_anode, self.node_cathode, -gd);
        matrix.stamp(self.node_cathode, self.node_anode, -gd);
        matrix.stamp(self.node_cathode, self.node_cathode, gd);

        // Stamp equivalent current source
        matrix.stamp_rhs(self.node_anode, -ieq);
        matrix.stamp_rhs(self.node_cathode, ieq);
    }

    fn is_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        self.rests(criteria) && {
            let (current, _) = self.candidate_stamped_current_and_conductance(self.prev_vd);
            self.follows_linearization(current, criteria)
        }
    }
}

#[cfg(test)]
mod tests {

    /// Leaving out the exponentials that are zero changes no bit of a law,
    /// at either side of the bias where a breakdown term begins to count.
    #[test]
    fn a_vanished_exponential_is_zero_to_the_last_bit() {
        assert_eq!(EXP_ARG_OF_ZERO.exp().to_bits(), 0);
        let (saturation, emission) = (76.9e-12, 1.45 * 0.02585);
        let (knee, breakdown, breakdown_emission) = (5.0e-6, 100.0, 0.02585);
        let mut junction =
            ResolvedDiodeJunction::new(saturation, emission, Some(breakdown), breakdown_emission);
        junction.ltspice_breakdown_current = Some(knee);
        for step in -4040..40 {
            let voltage = 0.025 * Value::from(step);
            let argument = voltage / emission;
            let forward = if argument.abs() < 0.5 {
                argument.exp_m1()
            } else {
                argument.exp() - 1.0
            };
            let reverse = (-(breakdown + voltage) / breakdown_emission).exp();
            let current = saturation * forward - knee * reverse;
            let conductance =
                saturation / emission * argument.exp() + knee / breakdown_emission * reverse;
            let found = junction.current_and_conductance(voltage);
            assert_eq!(found.0.to_bits(), current.to_bits(), "{voltage} V");
            assert_eq!(found.1.to_bits(), conductance.to_bits(), "{voltage} V");
        }
    }

    #[test]
    fn exponential_current_retains_small_signal_and_range() {
        for (isat, voltage, thermal, expected, slope) in [
            (1.0, 1e-20, 1.0, 1e-20, 1.0),
            (1.0, -1e-20, 1.0, -1e-20, 1.0),
            (1e300, 1e-200, 1e300, 1e-200, 1.0),
            (1e300, -1e-200, 1e300, -1e-200, 1.0),
            (
                1e307,
                -0.03,
                0.01,
                1e307 * (-3.0_f64).exp_m1(),
                1e307 * (-3.0_f64).exp() / 0.01,
            ),
            (
                1e-300,
                1e32,
                1e30,
                1e-300 * 100.0_f64.exp_m1(),
                1e-300 * 100.0_f64.exp() / 1e30,
            ),
            (1e300, -1.0, 1e-300, -1e300, 0.0),
        ] {
            let (current, conductance) = Diode::exponential_current(isat, voltage, thermal);
            assert!(
                (current - expected).abs() <= 2e-14 * expected.abs(),
                "I({isat:e},{voltage:e},{thermal:e})={current:e} vs {expected:e}"
            );
            assert!(
                (conductance - slope).abs() <= 2e-14 * slope.abs(),
                "G({isat:e},{voltage:e},{thermal:e})={conductance:e} vs {slope:e}"
            );
        }
        let mut diode = Diode::spice_defaults("D1".into(), 1, 0);
        diode.is = 0.01;
        diode.n = 1.0;
        diode.vt = 0.025;
        diode.sidewall_current_given = true;
        diode.sidewall_saturation_current = 0.02;
        diode.sidewall_perimeter = 1.0;
        diode.recombination_saturation_current = 0.03;
        for voltage in [-1e-22, 1e-22] {
            let (junction, gj) = diode
                .resolved_level_one_junction()
                .current_and_conductance(voltage);
            let (sidewall, gs) = diode.sidewall_current_and_conductance(voltage);
            let (tunnel, gt) = diode.tunnel_current_and_conductance(voltage, 0.04);
            let (recombination, gr) = diode.recombination_current_and_conductance(voltage);
            for (current, slope) in [
                (junction, gj),
                (sidewall, gs),
                (tunnel, gt),
                (recombination, gr),
            ] {
                assert!(
                    (current / (slope * voltage) - 1.0).abs() < 2e-15,
                    "{current:e}, {slope:e}, {voltage:e}"
                );
            }
        }
    }
    use super::*;

    /// The resolved law harmonic balance samples stamps the junction GMIN
    /// the diode loads in DC and transient: forward, reverse, past the
    /// default dialect's conductance limit and into breakdown, in each
    /// dialect, its stamped current and conductance are the diode's own.
    #[test]
    fn the_resolved_junction_stamps_the_gmin_the_diode_loads() {
        let params: std::collections::HashMap<String, Value> =
            [("IS", 1e-14), ("N", 1.2), ("BV", 6.0), ("IBV", 1e-6)]
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect();
        for dialect in ["default", "ngspice", "xyce"] {
            let mut diode = Diode::spice_defaults("d1".into(), 1, 0).with_model_params(&params);
            diode.set_ngspice_compatibility(dialect == "ngspice");
            diode.set_xyce_compatibility(dialect == "xyce");
            diode.set_temperature(REFTEMP, REFTEMP);
            diode.set_junction_gmin(1e-9);
            let junction = diode.resolved_level_one_junction();
            for voltage in [-8.0, -6.5, -1.0, -0.01, 0.0, 0.3, 0.7, 1.5, 3.0] {
                let (current, conductance) = junction.stamped_current_and_conductance(voltage);
                let (expected, slope) = diode.stamped_current_and_conductance(voltage);
                assert!(
                    (current - expected).abs() <= 1e-12 * expected.abs() + 1e-24,
                    "{dialect} I({voltage}) = {current:e}, the diode stamps {expected:e}"
                );
                assert!(
                    (conductance - slope).abs() <= 1e-12 * slope.abs(),
                    "{dialect} G({voltage}) = {conductance:e}, the diode stamps {slope:e}"
                );
            }
            // In deep reverse, below breakdown's reach, GMIN is the junction.
            let (_, conductance) = junction.stamped_current_and_conductance(-1.0);
            assert!(
                (conductance - 1e-9).abs() < 1e-12,
                "{dialect}: {conductance:e}"
            );
        }
    }

    #[test]
    fn a_law_past_its_conductance_limit_runs_on_its_tangent_at_the_knee() {
        let vt = 0.025;
        let one = |v: Value| (1e-14 * (v / vt).exp_m1(), 1e-14 / vt * (v / vt).exp());
        let two = |v: Value| {
            let (a, ga) = one(v);
            let r = 1e-10 * (v / (2.0 * vt)).exp_m1();
            (a + r, ga + (r + 1e-10) / (2.0 * vt))
        };
        let limit = 1e12;
        // A single exponential's knee is vt*ln(limit*vt/IS).
        let knee = vt * (limit * vt / 1e-14).ln();
        let (current, conductance) = tangent_past_conductance_limit(one, 6.0, limit);
        assert_eq!(conductance, limit);
        let expected = one(knee).0 + limit * (6.0 - knee);
        assert!(
            (current - expected).abs() <= 1e-14 * expected,
            "{current:e} vs {expected:e}"
        );
        // Under the limit, and in reverse, the law is untouched.
        assert_eq!(tangent_past_conductance_limit(one, 1.0, limit), one(1.0));
        assert_eq!(tangent_past_conductance_limit(one, -6.0, limit), one(-6.0));
        // A sum of exponentials meets its tangent where its own conductance
        // reaches the limit, so the current is continuous there.
        let (at_6, g_6) = tangent_past_conductance_limit(two, 6.0, limit);
        assert_eq!(g_6, limit);
        let (mut under, mut over) = (0.0, 6.0);
        for _ in 0..200 {
            let mid = 0.5 * (under + over);
            if two(mid).1 < limit {
                under = mid;
            } else {
                over = mid;
            }
        }
        let tangent_at_knee = at_6 - limit * (6.0 - under);
        let law_at_knee = two(under).0;
        assert!(
            (tangent_at_knee - law_at_knee).abs() <= 1e-12 * law_at_knee,
            "{tangent_at_knee:e} vs {law_at_knee:e}"
        );
    }

    #[test]
    fn relinking_a_grounded_diode_clears_the_old_terminal_slots() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 1.0), (0, 1, 0.25), (1, 0, -0.5), (1, 1, 2.0)],
        )
        .unwrap();
        let mut diode = test_diode();
        diode.link(&matrix);
        assert!(diode.indices.ac.is_some());
        diode.node_cathode = 0;
        diode.link(&matrix);
        assert!(diode.indices.aa.is_some());
        assert!(
            [diode.indices.ac, diode.indices.ca, diode.indices.cc]
                .iter()
                .all(Option::is_none)
        );
        diode.node_anode = 0;
        diode.link(&matrix);
        assert!(diode.indices.aa.is_none());
        let original = matrix.values_mut().to_vec();
        let mut rhs = [3.0, -4.0];
        diode.stamp_linearized_direct(&mut matrix, &mut rhs, 1.0, 1e100, 1e100);
        assert_eq!(matrix.values_mut(), original);
        assert_eq!(rhs, [3.0, -4.0]);
    }

    #[test]
    fn tied_junction_has_zero_bias_without_limiter_iteration() {
        let mut diode = test_diode();
        diode.node_cathode = diode.node_anode;
        diode.is = 1e20;
        for _ in 0..3 {
            diode.update(&[1.0]);
            let (voltage, current, conductance) = diode.limited_linearization(0.0);
            assert_eq!(voltage, 0.0);
            assert_eq!(current, 0.0);
            assert!(conductance > 1e20);
            assert!(diode.is_converged(NonlinearConvergenceCriteria::default()));
        }
    }

    fn test_diode() -> Diode {
        let mut d = Diode::new("d1".to_string(), 1, 2);
        d.is = 1e-14;
        d.n = 1.0;
        d.vj = 0.8;
        d.cj0 = 2e-12;
        d.m = 0.4;
        d
    }

    fn matched_breakdown_oracle(
        bv: Value,
        ibv: Value,
        isat: Value,
        nbv: Value,
        vt: Value,
    ) -> Value {
        if ibv < isat * bv / vt {
            return bv;
        }
        let mut matched = bv - nbv * vt * (1.0 + ibv / isat).ln();
        for _ in 0..25 {
            matched = bv - nbv * vt * (ibv / isat + 1.0 - matched / vt).ln();
            let current = isat * (((bv - matched) / (nbv * vt)).exp() - 1.0 + matched / vt);
            if (current - ibv).abs() <= 1.0e-3 * ibv {
                break;
            }
        }
        matched
    }

    #[test]
    fn off_instance_starts_its_first_linearization_at_zero_bias() {
        // dioload.c evaluates an OFF instance at exactly `vd = 0` on
        // MODEINITJCT. A junction whose saturation current is large enough for
        // pnjlim's zero reference to still conduct is where that differs from
        // merely limiting the raw bias, so use one: the active instance below
        // stamps milliamps on its first load, the OFF instance stamps nothing.
        let forward_bias = 5.0;

        let mut active = test_diode();
        active.is = 1.0e-3;
        let (vd, id, _) = active.limited_linearization(forward_bias);
        assert!(
            vd > 0.0 && id > 1.0e-3,
            "an active diode opens forward-biased: vd={vd} id={id}"
        );

        let mut off = test_diode();
        off.is = 1.0e-3;
        off.set_initially_off(true);
        assert!(off.is_initially_off());
        let (vd, id, _) = off.limited_linearization(forward_bias);
        assert_eq!(vd, 0.0, "OFF must load the junction at zero bias");
        assert_eq!(id, 0.0, "a zero-bias junction carries no current");

        // OFF owns the first load only: the pnjlim history it leaves behind is
        // zero, and the next iterate limits away from it like any other.
        let (next_vd, _, _) = off.limited_linearization(forward_bias);
        assert!(
            next_vd > 0.0,
            "the second iterate must track the bias again: vd={next_vd}"
        );
    }

    #[test]
    fn unmarked_instance_starts_its_first_linearization_at_tvcrit() {
        // dioload.c:162-166 opens an unmarked junction at `vd = tVcrit`
        // whatever the terminals say, and `tVcrit = vte·ln(vte/(√2·Isat))` is
        // by construction the bias where `gd = Isat·exp(vd/vte)/vte` is
        // exactly `1/√2 S` — independent of Isat, temperature or area. That
        // identity is the whole check: it pins both the voltage and the
        // conductance the first Jacobian carries.
        let sqrt2_conductance = 1.0 / std::f64::consts::SQRT_2;

        for (label, is, n) in [
            ("small-signal", 1.0e-14, 1.0),
            ("power rectifier", 1.0e-9, 1.8),
            ("high injection", 1.0e-3, 1.0),
        ] {
            for raw in [-40.0_f64, 0.0, 5.0] {
                let mut diode = test_diode();
                diode.is = is;
                diode.n = n;
                let vte = diode.n * diode.vt;
                let expected = vte
                    * (vte / (std::f64::consts::SQRT_2 * diode.total_saturation_current())).ln();

                let (vd, _id, gd) = diode.limited_linearization(raw);
                assert!(
                    (vd - expected).abs() <= 1.0e-12,
                    "{label} at raw={raw} must open at tVcrit={expected}, found {vd}"
                );
                assert!(
                    (gd - sqrt2_conductance).abs() <= 1.0e-9,
                    "{label} at raw={raw} must open with gd=1/√2 S, found {gd}"
                );
            }
        }

        // The startup arm owns the first load only. It leaves tVcrit behind as
        // the pnjlim history, so the second iterate limits against it: a raw
        // bias far past tVcrit is clamped short of itself rather than taken.
        let diode = test_diode();
        let vte = diode.n * diode.vt;
        let vcrit =
            vte * (vte / (std::f64::consts::SQRT_2 * diode.total_saturation_current())).ln();
        diode.limited_linearization(5.0);
        let (second, _, _) = diode.limited_linearization(5.0);
        assert!(
            second > vcrit && second < 5.0,
            "the second iterate must limit away from tVcrit={vcrit}, found {second}"
        );
    }

    /// Past `vte/sqrt(2)` amperes of saturation current `tVcrit` is negative,
    /// and a junction at rest came back from the limiter at minus infinity.
    #[test]
    fn a_junction_that_conducts_siemens_at_rest_is_limited_from_zero_bias() {
        for xyce in [false, true] {
            for is in [1.0, 1.0e10, 1.0e30] {
                let mut diode = test_diode();
                diode.set_xyce_compatibility(xyce);
                diode.is = is;
                diode.n = 0.1;
                let label = format!("IS={is:e}, Xyce {xyce}");
                let (opening, _, _) = diode.limited_linearization(-0.5);
                assert_eq!(opening, 0.0, "{label} opens at zero bias");
                for raw in [0.0, -1.0e-3, -5.0, 0.0, 1.0e-17, 0.4, 5.0, 0.0] {
                    let (vd, id, gd) = diode.limited_linearization(raw);
                    assert!(
                        vd.is_finite() && id.is_finite() && gd.is_finite(),
                        "{label} at {raw} V: vd={vd}, id={id}, gd={gd}"
                    );
                }
            }
        }
    }

    #[test]
    fn xyce_transient_status_policy_is_explicit_and_limiter_owned() {
        let mut diode = test_diode();
        diode.set_xyce_compatibility(true);
        diode.prev_vd = 0.8;
        diode.prev_vd_old = 0.0;
        diode.limited.set(false);

        let criteria = NonlinearConvergenceCriteria::default();
        assert!(!diode.is_converged(criteria));

        diode.set_native_xyce_transient_convergence(true);
        assert!(diode.is_converged(criteria));

        diode.limited.set(true);
        assert!(!diode.is_converged(criteria));
    }

    #[test]
    fn candidate_evaluation_cache_is_exact_bias_keyed_and_rollback_safe() {
        let assert_pair_bits = |actual: (Value, Value), expected: (Value, Value)| {
            assert_eq!(actual.0.to_bits(), expected.0.to_bits());
            assert_eq!(actual.1.to_bits(), expected.1.to_bits());
        };
        let mut diode = test_diode();
        let candidate = 0.413_25;
        let expected = diode.current_and_conductance(candidate);
        diode.update(&[candidate, 0.0]);
        assert_pair_bits(diode.candidate_current_and_conductance(candidate), expected);

        let mismatch = candidate + 1.0e-6;
        let mismatch_expected = diode.current_and_conductance(mismatch);
        assert_pair_bits(
            diode.candidate_current_and_conductance(mismatch),
            mismatch_expected,
        );

        let snapshot = diode.nonlinear_state_snapshot();
        diode.update(&[0.62, 0.0]);
        diode.restore_nonlinear_state(snapshot);
        assert_pair_bits(diode.candidate_current_and_conductance(candidate), expected);
    }

    /// GF180MCU's `np_3p3`, the card that drove the LEVEL=3 work.
    ///
    /// Values are the `typical` corner of `sm141064.ngspice` with the corner
    /// multipliers folded in, so the numbers here are the ones ngspice-46
    /// evaluates for the vendored `np_3p3_typical_*` cases.
    fn gf180_np_3p3() -> std::collections::HashMap<String, Value> {
        [
            ("LEVEL", 3.0),
            ("TREF", 25.0),
            ("IS", 2.2959e-7),
            ("JSW", 2.1207e-13),
            ("IK", 300000.0),
            ("BV", 11.0),
            ("IBV", 0.001),
            ("N", 1.01),
            ("RS", 2e-10),
            ("JTUN", 1.1223e-5),
            ("JTUNSW", 6.4125e-12),
            ("NTUN", 10.0),
            ("CJ", 0.00096797),
            ("CJP", 1.5663e-10),
            ("PB", 0.70172),
            ("PHP", 0.8062),
            ("MJ", 0.32071),
            ("MJSW", 0.1),
            ("TLEV", 1.0),
            ("TLEVC", 1.0),
            ("TRS", 4.5778e-5),
            ("XTI", 3.0),
            ("XTITUN", -25.0),
            ("CTA", 0.0009438),
            ("CTP", 0.00060474),
            ("EG", 1.17),
            ("TPB", 0.0018129),
            ("TPHP", 5e-5),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
    }

    /// A GF180MCU diode as the builder assembles it: model card, then the
    /// instance's `AREA=100p PJ=40u`, then temperature.
    fn gf180_instance(params: &std::collections::HashMap<String, Value>) -> Diode {
        let mut d = Diode::spice_defaults("dn1".to_string(), 1, 0).with_model_params(params);
        d.set_ngspice_compatibility(true);
        d.apply_instance_scaling(100e-12, 1.0);
        d.set_sidewall_perimeter(40e-6);
        d.set_temperature(REFTEMP, REFTEMP);
        d
    }

    #[test]
    fn level_three_selects_the_geometric_model() {
        let d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&gf180_np_3p3());
        assert_eq!(d.level, DiodeLevel::Geometric);
    }

    /// The parameter aliases foundry cards actually use. Each of these
    /// silently defaulted before LEVEL=3 support, which is worse than
    /// rejecting the card: `PB` and `MJ` alone would leave every junction at
    /// `VJ=1.0, M=0.5`.
    #[test]
    fn foundry_parameter_aliases_reach_their_canonical_fields() {
        let params: std::collections::HashMap<String, Value> = [
            ("PB", 0.70172),
            ("MJ", 0.32071),
            ("TREF", 25.0),
            ("ISW", 3.5e-13),
            ("IB", 2e-3),
            ("NZ", 1.4),
            ("VRB", 7.5),
            ("CTC", 1.5e-3),
            ("TVJ", 2.5e-3),
            ("TRS1", 4e-5),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        let d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);

        assert_eq!(d.vj, 0.70172);
        assert_eq!(d.m, 0.32071);
        assert_eq!(d.tnom_c, Some(25.0));
        assert_eq!(d.sidewall_saturation_current, 3.5e-13);
        assert!(d.sidewall_current_given);
        assert_eq!(d.ibv, 2e-3);
        assert_eq!(d.breakdown_emission_coefficient, 1.4);
        assert!(d.breakdown_emission_given);
        assert_eq!(d.bv, Some(7.5));
        assert_eq!(d.temperature_model.cta, 1.5e-3);
        assert_eq!(d.temperature_model.tpb, 2.5e-3);
        assert_eq!(d.temperature_model.trs1, 4e-5);
    }

    #[test]
    fn xyce_grading_selection_preserves_authored_non_xyce_equations() {
        let params = [("M", 1.2), ("ISR", 1e-12), ("CJO", 1e-9)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let mut diode = Diode::spice_defaults("d".into(), 1, 0).with_model_params(&params);
        diode.update(&[0.4]);
        let current = diode.candidate_current_and_conductance(0.4);
        let charge = diode.junction_charge_and_capacitance(0.4);
        diode.set_xyce_compatibility(true);
        assert_eq!(diode.m, 1.2);
        assert_ne!(diode.candidate_current_and_conductance(0.4), current);
        assert_ne!(diode.junction_charge_and_capacitance(0.4), charge);
        assert!(diode.physical_event_locally_c2(0.4));
        diode.set_xyce_compatibility(false);
        assert_eq!(diode.candidate_current_and_conductance(0.4), current);
        assert_eq!(diode.junction_charge_and_capacitance(0.4), charge);
    }

    #[test]
    fn omitted_breakdown_emission_defaults_to_n_in_ngspice_and_xyce_and_to_one_by_default() {
        let params: std::collections::HashMap<String, Value> =
            [("N", 1.48), ("BV", 600.0), ("IBV", 1.0e-4)]
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect();
        let mut diode = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);

        // LTspice, which the default dialect follows, takes NBV=1.
        assert_eq!(diode.breakdown_emission_coefficient, 1.0);
        assert!(!diode.breakdown_emission_given);

        diode.set_xyce_compatibility(true);
        assert_eq!(diode.breakdown_emission_coefficient, 1.48);

        diode.set_xyce_compatibility(false);
        assert_eq!(diode.breakdown_emission_coefficient, 1.0);

        diode.set_ngspice_compatibility(true);
        assert_eq!(diode.breakdown_emission_coefficient, 1.48);

        let mut explicit_params = params;
        explicit_params.insert("NBV".to_string(), 1.2);
        let mut explicit =
            Diode::spice_defaults("d2".to_string(), 1, 0).with_model_params(&explicit_params);
        explicit.set_xyce_compatibility(true);
        assert_eq!(explicit.breakdown_emission_coefficient, 1.2);
        assert!(explicit.breakdown_emission_given);
    }

    #[test]
    fn dialect_switch_after_temperature_processing_rematches_shifted_breakdown_knee() {
        let params: std::collections::HashMap<String, Value> = [
            ("IS", 1.0e-14),
            ("JSW", 1.0e-12),
            ("N", 1.48),
            ("BV", 5.0),
            ("IBV", 1.0e-3),
            ("TBV1", 1.0e-3),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        let mut diode = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
        diode.set_ngspice_compatibility(true);
        diode.sidewall_perimeter = 1.0;
        let temp = REFTEMP + 10.0;
        diode.set_temperature(temp, REFTEMP);

        // In the ngspice dialect TBV1 is ngspice's TCV: `BV − TCV·dt`.
        let ngspice_shifted_bv = 5.0 - 1.0e-3 * 10.0;
        let ngspice_default = matched_breakdown_oracle(
            ngspice_shifted_bv,
            diode.ibv,
            diode.total_saturation_current(),
            1.48,
            diode.vt,
        );
        let before = diode.active_breakdown_voltage().unwrap();
        assert!((before - ngspice_default).abs() <= 16.0 * Value::EPSILON * ngspice_shifted_bv);

        diode.update(&[-5.1]);
        let cached = diode.candidate_current_and_conductance(-5.1);
        diode.set_xyce_compatibility(true);
        // Under Xyce the same TBV1 scales: `BV·(1 + TBV1·dt)`.
        let shifted_bv = 5.0 * (1.0 + 1.0e-3 * 10.0);
        let xyce_default =
            matched_breakdown_oracle(shifted_bv, diode.ibv, diode.is, 1.48, diode.vt);
        let after = diode.active_breakdown_voltage().unwrap();
        assert!((after - xyce_default).abs() <= 16.0 * Value::EPSILON * shifted_bv);
        assert!(
            (after - before).abs() > 0.1,
            "changing the breakdown matching density must rematch the knee: {before} -> {after}"
        );
        assert!(!diode.candidate_eval_valid);
        assert_ne!(diode.candidate_current_and_conductance(-5.1), cached);
        assert_eq!(
            diode.candidate_current_and_conductance(-5.1),
            diode.current_and_conductance(-5.1)
        );
    }

    #[test]
    fn tiny_positive_emission_coefficients_use_one_consistent_epsmin_law() {
        let tiny_n = 0.5 * EPSMIN;
        let tiny_nbv = 0.25 * EPSMIN;
        let params: std::collections::HashMap<String, Value> = [
            ("IS", 1.0e-14),
            ("N", tiny_n),
            ("BV", 0.0),
            ("IBV", 1.0e-3),
            ("NBV", tiny_nbv),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        let mut diode = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
        diode.set_ngspice_compatibility(true);
        diode.set_temperature(REFTEMP, REFTEMP);

        let thermal = EPSMIN * diode.vt;
        let expected_breakdown =
            matched_breakdown_oracle(0.0, diode.ibv, diode.is, EPSMIN, diode.vt);
        let actual_breakdown = diode.active_breakdown_voltage().unwrap();
        assert!(
            (actual_breakdown - expected_breakdown).abs()
                <= 16.0 * Value::EPSILON * expected_breakdown.abs().max(thermal)
        );

        let junction = diode.resolved_level_one_junction();
        let forward_voltage = 2.0 * thermal;
        let forward_exponential = 2.0_f64.exp();
        let expected_forward_current = diode.is * (forward_exponential - 1.0);
        let expected_forward_conductance = diode.is * forward_exponential / thermal;
        let (forward_current, forward_conductance) =
            junction.current_and_conductance(forward_voltage);
        assert!(
            (forward_current - expected_forward_current).abs()
                <= 32.0 * Value::EPSILON * expected_forward_current.abs()
        );
        assert!(
            (forward_conductance - expected_forward_conductance).abs()
                <= 32.0 * Value::EPSILON * expected_forward_conductance.abs()
        );

        let voltage = -4.0 * thermal;
        let argument = -(expected_breakdown + voltage) / thermal;
        let exponential = argument.exp();
        let expected_current = -diode.is * exponential;
        let expected_conductance = diode.is * exponential / thermal;
        let (current, conductance) = junction.current_and_conductance(voltage);
        assert!(current.is_finite() && conductance.is_finite());
        assert!(
            (current - expected_current).abs() <= 32.0 * Value::EPSILON * expected_current.abs()
        );
        assert!(
            (conductance - expected_conductance).abs()
                <= 32.0 * Value::EPSILON * expected_conductance.abs()
        );
    }

    #[test]
    fn vishay_t_measured_alias_sets_the_model_nominal_temperature() {
        let params: std::collections::HashMap<String, Value> = [("T_MEASURED", 27.0)]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        let d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);

        assert_eq!(d.tnom_c, Some(27.0));
    }

    #[test]
    fn pspice_recombination_extends_through_reverse_bias_but_xyce_retains_its_cutoff() {
        let mut diode = test_diode();
        diode.n = 1.0136;
        diode.vj = 1.0542;
        diode.m = 0.55916;
        diode.recombination_saturation_current = 564.09e-9;
        diode.recombination_emission_coefficient = 4.995;

        let vd = -10.0;
        let nr_vt = diode.recombination_emission_coefficient * diode.vt;
        let exponential = (vd / nr_vt).exp();
        let base_current = diode.recombination_saturation_current * (exponential - 1.0);
        let base_conductance = diode.recombination_saturation_current * exponential / nr_vt;
        let normalized_depletion = 1.0 - vd / diode.vj;
        let generation_base = normalized_depletion * normalized_depletion + 0.005;
        let generation_exponent = 0.5 * diode.m;
        let generation_factor = generation_base.powf(generation_exponent);
        let generation_derivative = -diode.m * normalized_depletion / diode.vj
            * generation_base.powf(generation_exponent - 1.0);
        let expected_current = base_current * generation_factor;
        let expected_conductance =
            base_conductance * generation_factor + base_current * generation_derivative;

        let (native_current, native_conductance) = diode.recombination_current_and_conductance(vd);
        assert!((native_current - expected_current).abs() <= expected_current.abs() * 1.0e-12);
        assert!(
            (native_conductance - expected_conductance).abs()
                <= expected_conductance.abs() * 1.0e-12
        );

        diode.set_ngspice_compatibility(true);
        let boundary = -3.0 * diode.n * diode.vt;
        let boundary_exponential = (boundary / nr_vt).exp();
        let boundary_base_current =
            diode.recombination_saturation_current * (boundary_exponential - 1.0);
        let boundary_normalized = 1.0 - boundary / diode.vj;
        let boundary_generation =
            (boundary_normalized * boundary_normalized + 0.005).powf(generation_exponent);
        let (ngspice_current, ngspice_conductance) =
            diode.recombination_current_and_conductance(vd);
        let ngspice_expected = boundary_base_current * boundary_generation;
        assert!((ngspice_current - ngspice_expected).abs() <= ngspice_expected.abs() * 1.0e-12);
        assert_eq!(ngspice_conductance, 0.0);

        diode.set_xyce_compatibility(true);
        assert_eq!(diode.recombination_current_and_conductance(vd), (0.0, 0.0));
    }

    #[test]
    fn pspice_high_injection_limits_normal_current_before_adding_recombination() {
        let mut diode = test_diode();
        diode.is = 1.0e-6;
        diode.n = 1.0;
        diode.forward_knee_current = 1.0e-4;
        diode.recombination_saturation_current = 1.0e-6;
        diode.recombination_emission_coefficient = 2.0;
        let vd = 0.2;

        let normal = diode.exponential_current_and_conductance(vd, diode.is, diode.n);
        let recombination = diode.recombination_current_and_conductance(vd);
        let limited_normal = diode.apply_high_injection_knee(vd, normal.0, normal.1);
        let expected_pspice = (
            limited_normal.0 + recombination.0,
            limited_normal.1 + recombination.1,
        );
        let actual_pspice = diode.current_and_conductance(vd);
        assert_eq!(actual_pspice.0.to_bits(), expected_pspice.0.to_bits());
        assert_eq!(actual_pspice.1.to_bits(), expected_pspice.1.to_bits());

        diode.set_ngspice_compatibility(true);
        let combined = (normal.0 + recombination.0, normal.1 + recombination.1);
        let expected_ngspice = diode.apply_high_injection_knee(vd, combined.0, combined.1);
        let actual_ngspice = diode.current_and_conductance(vd);
        assert_eq!(actual_ngspice.0.to_bits(), expected_ngspice.0.to_bits());
        assert_eq!(actual_ngspice.1.to_bits(), expected_ngspice.1.to_bits());
    }

    /// Tunneling is the dominant reverse mechanism in a foundry junction
    /// diode, not a correction to it.
    ///
    /// Measured against ngspice-46 on this exact card: at −12.13 V an
    /// `np_3p3` sources 1.61 A with JTUN present and 0.19 A with it removed.
    /// The junction voltage here is well short of that, because the deck's
    /// 2 Ω series resistance absorbs most of the applied bias — so the test
    /// pins the ratio rather than an absolute current.
    #[test]
    fn tunneling_dominates_the_reverse_branch() {
        let with_tunneling = gf180_instance(&gf180_np_3p3());
        let mut without = gf180_np_3p3();
        without.remove("JTUN");
        without.remove("JTUNSW");
        let without_tunneling = gf180_instance(&without);

        let vd = -8.0;
        let tunneling = with_tunneling.current(vd).abs();
        let plain = without_tunneling.current(vd).abs();

        assert!(
            tunneling > plain * 1e3,
            "tunneling must dominate: {tunneling:e} vs {plain:e}"
        );
    }

    /// `BV=0` is a setting, not an absence.
    ///
    /// ngspice and Xyce both gate breakdown on whether the card named BV. With
    /// `BV=0` the matching loop solves for a negative effective breakdown
    /// voltage, so `vd < -tBrkdwnV` holds everywhere in reverse and the whole
    /// region becomes the breakdown exponential. GF180MCU's `nwp_3p3` depends
    /// on it: ngspice-46 gives 5.65 A at −12.13 V with `bv=0` against 81 µA
    /// with BV omitted.
    #[test]
    fn zero_breakdown_voltage_is_given_rather_than_absent() {
        let mut params = gf180_np_3p3();
        params.insert("BV".to_string(), 0.0);
        let zero_bv = gf180_instance(&params);

        params.remove("BV");
        let no_bv = gf180_instance(&params);

        assert_eq!(zero_bv.bv, Some(0.0));
        assert_eq!(no_bv.bv, None);
        let matched = zero_bv
            .active_breakdown_voltage()
            .expect("BV=0 still yields a matched breakdown voltage");
        assert!(
            matched < 0.0,
            "matching a zero breakdown voltage lands below zero, got {matched}"
        );
        assert!(
            zero_bv.current(-2.0).abs() > no_bv.current(-2.0).abs() * 1e3,
            "BV=0 must open the breakdown branch across the whole reverse region"
        );
    }

    /// ngspice evaluates a characteristic-less sidewall from `vdsw`, which it
    /// only assigns when RSW is given — so the sidewall contributes nothing in
    /// breakdown. Reproduced deliberately; see
    /// `sidewall_current_and_conductance`.
    #[test]
    fn ngspice_sidewall_without_ns_has_no_breakdown_region() {
        let d = gf180_instance(&gf180_np_3p3());
        let brkdwn = d
            .active_breakdown_voltage()
            .expect("card gives BV, so a matched voltage exists");
        let deep = -(brkdwn + 1.0);

        let (sidewall_i, sidewall_g) = d.sidewall_current_and_conductance(deep);
        assert_eq!((sidewall_i, sidewall_g), (0.0, 0.0));

        // Still present either side of the breakdown knee.
        assert!(d.sidewall_current_and_conductance(0.4).0 > 0.0);
        assert!(d.sidewall_current_and_conductance(-1.0).0 < 0.0);
    }

    /// Xyce takes the opposite route on the same card: `Isat = Isat + IsatSW`
    /// merges the sidewall into the bottom junction, so it shares the knee and
    /// the breakdown region rather than skipping both.
    #[test]
    fn xyce_merges_a_characteristic_less_sidewall_into_the_bottom_junction() {
        let mut d = gf180_instance(&gf180_np_3p3());
        d.set_xyce_compatibility(true);

        assert_eq!(d.sidewall_current_and_conductance(0.4), (0.0, 0.0));
        assert!(
            d.bottom_saturation_current() > d.is,
            "Xyce folds JSW·PJ into the bottom saturation current"
        );
        // ngspice keeps them apart, so the same card splits differently.
        d.set_xyce_compatibility(false);
        assert_eq!(d.bottom_saturation_current(), d.is);
        assert!(d.sidewall_current_and_conductance(0.4).0 > 0.0);
    }

    /// TLEVC=1 replaces the bandgap-derived junction shift with measured
    /// linear coefficients, referred to 27 C rather than to TNOM.
    #[test]
    fn tlevc_one_uses_the_measured_linear_capacitance_law() {
        let params = gf180_np_3p3();
        let mut d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
        let (cj0, vj, sidewall_cj0, sidewall_vj) = (d.cj0, d.vj, d.sidewall_cj0, d.sidewall_vj);
        let temp = 273.15 + 125.0;
        d.set_temperature(temp, REFTEMP);

        let dt = temp - REFTEMP;
        assert!((d.cj0 - cj0 * (1.0 + 0.0009438 * dt)).abs() <= cj0 * 1e-12);
        assert!((d.vj - (vj - 0.0018129 * dt)).abs() <= vj * 1e-12);
        assert!((d.sidewall_cj0 - sidewall_cj0 * (1.0 + 0.00060474 * dt)).abs() <= 1e-24);
        assert!((d.sidewall_vj - (sidewall_vj - 5e-5 * dt)).abs() <= sidewall_vj * 1e-12);
    }

    /// TRS moves the series resistance, and the GF180MCU decks are sensitive
    /// to it: the reverse branch runs at amps through a 2 Ω series path, so a
    /// 0.3% shift in RS moves the junction bias enough to matter.
    #[test]
    fn trs_scales_series_resistance_against_tnom() {
        let mut params = gf180_np_3p3();
        params.insert("RS".to_string(), 4.0);
        let mut d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
        let temp = 273.15 - 40.0;
        d.set_temperature(temp, 273.15 + 25.0);

        let dt = temp - (273.15 + 25.0);
        assert!((d.rs - 4.0 * (1.0 + 4.5778e-5 * dt)).abs() <= 1e-12);
        assert!(d.rs < 4.0, "a cold junction lowers RS on a positive TRS");
    }

    #[test]
    fn tikf_temperature_changes_invalidate_current_cache_and_disable_nonpositive_knees() {
        for (coefficient, expected) in [(0.01, 2e-3), (-0.005, 5e-4), (-0.01, 0.0), (-0.02, 0.0)] {
            let params = [
                ("IS", 1e-14),
                ("IKF", 1e-3),
                ("TIKF", coefficient),
                ("TNOM", 27.0),
                ("EG", 0.0),
                ("XTI", 0.0),
                ("CJO", 0.0),
                ("TT", 0.0),
            ]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
            let mut diode = Diode::spice_defaults("d".into(), 1, 0).with_model_params(&params);
            diode.set_xyce_compatibility(true);
            diode.update(&[0.7]);
            let before = diode.candidate_current_and_conductance(0.7);
            diode.set_temperature(400.15, 310.15);
            assert!((diode.forward_knee_current - expected).abs() < 1e-17);
            assert!(!diode.candidate_eval_valid);
            assert_ne!(diode.candidate_current_and_conductance(0.7), before);
            assert_eq!(
                diode.candidate_current_and_conductance(0.7),
                diode.current_and_conductance(0.7)
            );
            if expected == 0.0 {
                assert!(diode.has_monotone_c1_conduction());
            }
        }
    }

    /// The tunneling saturation current rides its own XTITUN exponent and KEG
    /// bandgap correction, not the junction's XTI.
    #[test]
    fn tunneling_temperature_law_uses_xtitun_and_keg() {
        let params = gf180_np_3p3();
        let mut d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
        let (jtun, tnom) = (d.tunneling.bottom, 273.15 + 25.0);
        let temp = 273.15 + 125.0;
        d.set_temperature(temp, tnom);

        // A LEVEL=3 card reads ngspice's pair in the default dialect.
        let vtt = 10.0 * PhysicalConstants::CODATA_2018.thermal_voltage(temp);
        let expected =
            jtun * (((temp / tnom) - 1.0) * 1.17 / vtt + (-25.0 / 10.0) * (temp / tnom).ln()).exp();
        assert!(
            (d.tunneling.bottom - expected).abs() <= expected * 1e-12,
            "{} vs {expected}",
            d.tunneling.bottom
        );
    }

    /// LEVEL=1 scales the breakdown knee current by multiplicity alone;
    /// LEVEL=3 scales it by area as well. IBV feeds the matching loop, so this
    /// moves the knee rather than just its height.
    #[test]
    fn breakdown_knee_current_scales_by_area_only_at_level_three() {
        let scale_ibv = |level: Value| {
            let params: std::collections::HashMap<String, Value> =
                [("LEVEL", level), ("IBV", 1e-3), ("BV", 10.0)]
                    .into_iter()
                    .map(|(name, value)| (name.to_string(), value))
                    .collect();
            let mut d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
            d.set_ngspice_compatibility(true);
            d.apply_instance_scaling(4.0, 3.0);
            d.ibv
        };

        assert!((scale_ibv(1.0) - 1e-3 * 3.0).abs() <= 1e-18);
        assert!((scale_ibv(3.0) - 1e-3 * 12.0).abs() <= 1e-18);
    }

    /// LTspice, which the default dialect follows, scales IBV by AREA*M, and
    /// an omitted IBV is its 1e-10 A: an AREA=10 or M=10 sweep through
    /// breakdown matches only with the knee current scaled tenfold.
    #[test]
    fn default_breakdown_knee_current_scales_by_area_and_multiplicity() {
        let ltspice_ibv = |ibv: Option<Value>| {
            let params: std::collections::HashMap<String, Value> = [("BV", 10.0)]
                .into_iter()
                .chain(ibv.map(|ibv| ("IBV", ibv)))
                .map(|(name, value)| (name.to_string(), value))
                .collect();
            let mut d = Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
            d.apply_instance_scaling(4.0, 3.0);
            d.ltspice_breakdown_current()
        };

        assert!((ltspice_ibv(Some(1e-3)) - 1e-3 * 12.0).abs() <= 1e-18);
        assert!((ltspice_ibv(None) - 1e-10 * 12.0).abs() <= 1e-25);
    }

    /// LEVEL=3 derives AREA and PJ from the drawn rectangle of one device;
    /// the multiplicity is left to the instance scaling, which applies it once.
    #[test]
    fn geometric_area_and_perimeter_come_from_the_drawn_rectangle() {
        let (area, perimeter) = Diode::geometric_area_and_perimeter(2e-6, 5e-6, 1e-7, 1.0);
        let (w, l) = (2e-6 + 1e-7, 5e-6 + 1e-7);
        assert!((area - w * l).abs() <= area * 1e-12);
        assert!((perimeter - 2.0 * (w + l)).abs() <= perimeter * 1e-12);

        // `.options scale` multiplies each dimension, so it enters area squared.
        let (scaled_area, scaled_perimeter) =
            Diode::geometric_area_and_perimeter(2e-6, 5e-6, 1e-7, 2.0);
        assert!((scaled_area - area * 4.0).abs() <= scaled_area * 1e-12);
        assert!((scaled_perimeter - perimeter * 2.0).abs() <= scaled_perimeter * 1e-12);
    }

    /// The LEVEL=3 metal and poly overlaps are plain parallel plates, so they
    /// add a bias-independent capacitance on top of the junction's.
    #[test]
    fn overlap_capacitance_is_bias_independent() {
        let mut d = test_diode();
        d.set_temperature(REFTEMP, REFTEMP);
        let (bare_near, bare_far) = (d.junction_capacitance(-1.0), d.junction_capacitance(-3.0));

        // XOM is divided in raw, as ngspice does; a thin oxide keeps the
        // overlap comparable to the junction capacitance so the difference
        // below is well conditioned in f64.
        d.set_overlap_capacitance(1.0, 3e-6, 4e-6, 0.0, 0.0, 1e-4, 1e-4, 0.0, 0.0, 1.0);
        let expected = EPS_SIO2 / 1e-4 * 3e-6 * 4e-6;
        assert!((d.overlap_capacitance - expected).abs() <= expected * 1e-12);

        // The same increment at both biases: the overlap does not deplete.
        let tolerance = bare_near * 1e-12;
        assert!((d.junction_capacitance(-1.0) - bare_near - expected).abs() <= tolerance);
        assert!((d.junction_capacitance(-3.0) - bare_far - expected).abs() <= tolerance);
    }

    /// Near zero bias the depletion charge is `cj0*vd*(1 + m*vd/(2*vj))` to
    /// second order, and it keeps that relative precision however small the
    /// bias: a companion divides the charge's absolute error by dt, so a
    /// charge rounded to a quantum of `vj*cj0*EPSILON` left a 1e-19 s step
    /// unable to move it at all.
    #[test]
    fn depletion_charge_keeps_its_relative_precision_near_zero_bias() {
        let (cj0, fc) = (5e-12, 0.5);
        for (vj, grading) in [(1.0, 0.5), (0.3, 0.33), (0.8, 1.0), (9.99, 1.2861)] {
            for vd in [3.4e-18, -3.4e-18, 1e-12, -1e-9] {
                let (charge, _) = Depletion::charge_and_capacitance(vd, cj0, vj, grading, fc);
                let expected = cj0 * vd * (1.0 + 0.5 * grading * vd / vj);
                assert!(
                    (charge - expected).abs() <= expected.abs() * 1e-12,
                    "Q({vd:e}) = {charge:e}, expected {expected:e} (VJ={vj}, M={grading})"
                );
            }
        }
    }

    /// SPICE diode cards are not restricted to the textbook `M < 1` range.
    /// In reverse bias the depletion law remains well defined for `M > 1`;
    /// several production cards rely on it. The former guard silently
    /// discarded the entire junction charge and capacitance for those cards.
    #[test]
    fn depletion_capacitance_supports_grading_above_one() {
        let (cj0, vj, grading, fc) = (463.53e-12, 9.99, 1.2861, 0.5);

        for vd in [0.0, -4.0, -20.0] {
            let (charge, capacitance) = Depletion::charge_and_capacitance(vd, cj0, vj, grading, fc);
            let arg = 1.0 - vd / vj;
            let expected_capacitance = cj0 * arg.powf(-grading);
            let expected_charge = vj * cj0 * (1.0 - arg.powf(1.0 - grading)) / (1.0 - grading);

            assert!((capacitance - expected_capacitance).abs() <= cj0 * 1.0e-12);
            assert!((charge - expected_charge).abs() <= (cj0 * vj) * 1.0e-12);

            let step = 1.0e-5;
            let q_lo = Depletion::charge_and_capacitance(vd - step, cj0, vj, grading, fc).0;
            let q_hi = Depletion::charge_and_capacitance(vd + step, cj0, vj, grading, fc).0;
            let numerical_capacitance = (q_hi - q_lo) / (2.0 * step);
            assert!(
                (numerical_capacitance - capacitance).abs() <= capacitance * 1.0e-8,
                "dQ/dV={numerical_capacitance:e}, C={capacitance:e} at Vd={vd}"
            );
        }
    }

    /// `M=1` is the logarithmic limit of the depletion-charge integral. It
    /// needs an explicit expression to avoid the removable `0/0` singularity
    /// in both the depletion region and its forward-bias continuation.
    #[test]
    fn unit_grading_uses_the_logarithmic_charge_limit() {
        let (cj0, vj, grading, fc) = (20e-12, 0.8, 1.0, 0.5);
        let vd = -2.0;
        let arg = 1.0 - vd / vj;
        let (charge, capacitance) = Depletion::charge_and_capacitance(vd, cj0, vj, grading, fc);

        let expected_charge = -vj * cj0 * arg.ln();
        let expected_capacitance = cj0 / arg;
        assert!((charge - expected_charge).abs() <= (cj0 * vj) * 1.0e-12);
        assert!((capacitance - expected_capacitance).abs() <= cj0 * 1.0e-12);

        for forward_bias in [fc * vj, 0.7] {
            let (forward_charge, forward_capacitance) =
                Depletion::charge_and_capacitance(forward_bias, cj0, vj, grading, fc);
            assert!(forward_charge.is_finite());
            assert!(forward_capacitance.is_finite() && forward_capacitance > 0.0);
        }
    }

    #[test]
    fn temperature_scaling_is_identity_at_tnom() {
        let mut d = test_diode();
        let (is0, vj0, cj0) = (d.is, d.vj, d.cj0);
        d.set_temperature(REFTEMP, REFTEMP);
        assert_eq!(
            d.vt,
            PhysicalConstants::CODATA_2018.thermal_voltage(REFTEMP)
        );
        assert!((d.is - is0).abs() <= is0 * 1e-12);
        assert!((d.vj - vj0).abs() <= vj0 * 1e-12, "vj={} vs {}", d.vj, vj0);
        assert!((d.cj0 - cj0).abs() <= cj0 * 1e-12);
    }

    #[test]
    fn xyce_diode_limiter_matches_legacy_devicesupport_pnjlim() {
        let vt = PhysicalConstants::XYCE_7_10.thermal_voltage(REFTEMP);
        let previous = 0.7;
        let candidate = 5.0;
        let expected = previous + vt * (1.0 + (candidate - previous) / vt).ln();
        let (actual, limited) = Diode::limit_xyce_pnjlim(candidate, previous, vt, 1.0);

        assert!(limited);
        assert!((actual - expected).abs() <= 4.0 * f64::EPSILON * expected.abs().max(1.0));
    }

    #[test]
    fn xyce_diode_limiter_leaves_negative_candidates_unclamped() {
        let vt = PhysicalConstants::XYCE_7_10.thermal_voltage(REFTEMP);
        let (actual, limited) = Diode::limit_xyce_pnjlim(-2.0, 0.0, vt, 1.0);

        assert_eq!(actual, -2.0);
        assert!(!limited);
    }

    #[test]
    fn changing_card_conventions_preserves_the_junction_thermal_voltage() {
        for temp in [233.15, REFTEMP, 400.0] {
            let expected = PhysicalConstants::CODATA_2018.thermal_voltage(temp);
            let mut d = test_diode();
            d.set_temperature(temp, REFTEMP);
            assert_eq!(d.vt, expected);
            d.set_ngspice_compatibility(true);
            d.set_temperature(temp, REFTEMP);
            assert_eq!(d.vt, expected);
            d.set_xyce_compatibility(true);
            d.set_temperature(temp, REFTEMP);
            assert_eq!(d.vt, expected);
        }
    }

    #[test]
    fn saturation_current_follows_ngspice_diotemp_law() {
        // IS(T) = IS * exp(((T/TNOM)-1)*EG/(N*vt) + (XTI/N)*ln(T/TNOM))
        let mut d = test_diode();
        let temp = 273.15 + 85.0;
        let tnom = REFTEMP;
        d.set_temperature(temp, tnom);

        let vt = PhysicalConstants::CODATA_2018.thermal_voltage(temp);
        let expected = 1e-14 * (((temp / tnom) - 1.0) * 1.11 / vt + 3.0 * (temp / tnom).ln()).exp();
        assert!(
            (d.is - expected).abs() <= expected * 1e-12,
            "is={:e} expected={:e}",
            d.is,
            expected
        );
        assert_eq!(d.vt, vt);
    }

    #[test]
    fn junction_potential_drops_with_temperature() {
        // The bandgap mapping lowers VJ and raises CJ0 as silicon heats up.
        let mut d = test_diode();
        d.set_temperature(273.15 + 85.0, REFTEMP);
        assert!(d.vj < 0.8, "vj={} should drop at 85C", d.vj);
        assert!(d.cj0 > 2e-12, "cj0={} should rise at 85C", d.cj0);
    }

    #[test]
    fn xyce_level2_breakdown_voltage_applies_tbv1_and_tbv2_before_matching() {
        let mut params = std::collections::HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);
        params.insert("BV".to_string(), 7.255);
        params.insert("IBV".to_string(), 1.0e-20);
        params.insert("TBV1".to_string(), 1.3e-4);
        params.insert("TBV2".to_string(), -5.0e-8);

        let mut diode = Diode::spice_defaults("d1".to_string(), 1, 2).with_model_params(&params);
        diode.set_xyce_compatibility(true);
        let tnom = REFTEMP;
        let temp = 273.15 - 55.0;
        diode.set_temperature(temp, tnom);

        let delta_t = temp - tnom;
        let expected = 7.255 * (1.0 + delta_t * (1.3e-4 - 5.0e-8 * delta_t));
        let actual = diode
            .active_breakdown_voltage()
            .expect("TBV-adjusted breakdown voltage is active");
        assert!((actual - expected).abs() <= expected * 1.0e-12);
    }

    #[test]
    fn xyce_breakdown_exponential_retains_the_full_model_exponent_range() {
        let mut params = std::collections::HashMap::new();
        params.insert("BV".to_string(), 7.255);
        params.insert("IBV".to_string(), 1.0e-3);

        let mut diode = Diode::spice_defaults("d1".to_string(), 1, 2).with_model_params(&params);
        diode.set_xyce_compatibility(true);
        diode.set_temperature(273.15 - 55.0, REFTEMP);
        let breakdown = diode
            .active_breakdown_voltage()
            .expect("matched breakdown voltage is active");
        let argument = 50.0;
        let vd = -(breakdown + argument * diode.vt);
        let expected = -diode.is * argument.exp();
        let actual = diode.current(vd);

        assert!(
            (actual - expected).abs() <= expected.abs() * 1.0e-12,
            "reverse breakdown current {actual:e} does not match Xyce exponential {expected:e}"
        );
    }

    #[test]
    fn xyce_device_minimum_defaults_only_fill_omitted_model_parameters() {
        let mut diode = Diode::spice_defaults("d1".to_string(), 1, 2);
        diode.apply_xyce_device_minimums(Some(1.0), Some(1.0e-9), false, false, false);
        assert_eq!(diode.rs, 1.0);
        assert_eq!(diode.cj0, 1.0e-9);
        assert_eq!(diode.sidewall_cj0, 1.0e-9);

        let mut explicit = Diode::spice_defaults("d2".to_string(), 1, 2);
        explicit.rs = 5.0;
        explicit.cj0 = 2.0e-12;
        explicit.sidewall_cj0 = 3.0e-12;
        explicit.apply_xyce_device_minimums(Some(1.0), Some(1.0e-9), true, true, true);
        assert_eq!(explicit.rs, 5.0);
        assert_eq!(explicit.cj0, 2.0e-12);
        assert_eq!(explicit.sidewall_cj0, 3.0e-12);
    }

    #[test]
    fn junction_gmin_contributes_to_stamped_current_and_tt_diffusion_charge() {
        let mut diode = test_diode();
        diode.cj0 = 0.0;
        diode.sidewall_cj0 = 0.0;
        diode.overlap_capacitance = 0.0;
        diode.tt = 4.0e-6;
        diode.set_junction_gmin(2.5e-3);

        let vd = 0.2;
        let (model_current, model_conductance) = diode.current_and_conductance(vd);
        let expected_stamped_current = model_current + diode.junction_gmin * vd;
        let expected_diffusion_charge = diode.tt * expected_stamped_current;
        let expected_diffusion_capacitance = diode.tt * (model_conductance + diode.junction_gmin);
        let (charge, capacitance) = diode.junction_charge_and_capacitance(vd);

        let current_tolerance = 16.0 * Value::EPSILON * expected_stamped_current.abs();
        let charge_tolerance = 16.0 * Value::EPSILON * expected_diffusion_charge.abs();
        let capacitance_tolerance = 16.0 * Value::EPSILON * expected_diffusion_capacitance.abs();
        assert!(
            (diode.stamped_conduction_current(vd) - expected_stamped_current).abs()
                <= current_tolerance,
            "stamped current omitted the junction-gmin branch"
        );
        assert!(
            (charge - expected_diffusion_charge).abs() <= charge_tolerance,
            "TT diffusion charge {charge:.17e} did not equal TT times stamped current {expected_diffusion_charge:.17e}"
        );
        assert!(
            (capacitance - expected_diffusion_capacitance).abs() <= capacitance_tolerance,
            "TT diffusion capacitance {capacitance:.17e} did not include TT*gmin {expected_diffusion_capacitance:.17e}"
        );
    }

    #[test]
    fn accepted_nonlinear_checkpoint_round_trips_without_replacing_the_device() {
        let mut source = test_diode();
        source.set_junction_gmin(3.0e-12);
        source.update(&[0.71, 0.02]);
        source.limited_linearization(0.69);
        let checkpoint = source
            .accepted_nonlinear_checkpoint()
            .expect("finite accepted diode state captures");

        let mut restored = test_diode();
        restored.update(&[-0.4, 0.3]);
        restored.node_anode = 7;
        restored
            .restore_accepted_nonlinear_checkpoint(&checkpoint)
            .expect("accepted diode state restores");

        assert_eq!(
            restored
                .accepted_nonlinear_checkpoint()
                .expect("restored state captures"),
            checkpoint
        );
        assert_eq!(
            restored.node_anode, 7,
            "restore must preserve live topology"
        );
    }
}
