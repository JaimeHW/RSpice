use super::*;
use crate::constants::PhysicalConstants;
use crate::device::mosfet::channel_load::is_foretold;

mod body_diode;
mod load;
mod periodic;

pub use load::{VdmosCard, VdmosStand};

//=============================================================================
// Stamp Indices for O(1) Matrix Access
//=============================================================================

/// Pre-computed stamp indices for O(1) matrix access
#[derive(Debug, Clone, Default)]
pub struct VdmosIndices {
    // Internal source node (after Rs)
    pub s_s: Option<CscIndex>,
    pub s_si: Option<CscIndex>,
    // MOS channel stamps (between di and si)
    pub di_di: Option<CscIndex>,
    pub di_si: Option<CscIndex>,
    pub si_di: Option<CscIndex>,
    pub si_si: Option<CscIndex>,
    // Resistance stamps
    pub si_s: Option<CscIndex>,
    // RHS indices
    pub rhs_di: Option<usize>,
    pub rhs_si: Option<usize>,
}

/// The quantities the VDMOS noise sources are evaluated from.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct VdmosNoiseOperatingPoint {
    /// `(pos, neg, R)` of the series drain resistor, when it is a branch: `RD`,
    /// or the quasi-saturation drift resistance at the bias.
    pub drain_resistor: Option<(NodeId, NodeId, Value)>,
    /// `(pos, neg, RS)` of the series source resistor, when it is a branch.
    pub source_resistor: Option<(NodeId, NodeId, Value)>,
    /// `(gate, internal gate, RG)` of the series gate resistor, when it is a
    /// branch.
    pub gate_resistor: Option<(NodeId, NodeId, Value)>,
    /// `(junction node, source, RB)` of the body diode's series resistor,
    /// when it is a branch.
    pub body_diode_resistor: Option<(NodeId, NodeId, Value)>,
    /// `(drain, junction node, current)` of the body diode, when the
    /// dialect loads its shot noise.
    pub body_diode_junction: Option<(NodeId, NodeId, Value)>,
    /// The channel's internal drain and source.
    pub channel: (NodeId, NodeId),
    /// Channel transconductance at the bias, the multiplicity included.
    pub transconductance: Value,
    /// Channel drain current at the bias, the multiplicity included.
    pub drain_current: Value,
    /// Independent channels sharing the drain current for flicker noise.
    pub flicker_multiplicity: Value,
}

/// A Xyce LEVEL=18 bulk junction as a branch: the bulk, the internal node
/// it meets, its current, its conductance and its voltage.
type XyceBulkBranch = (NodeId, NodeId, Value, Value, Value);

/// The GMIN conductances a `.model VDMOS` card loads beside its own law, by
/// the simulator its dialect follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VdmosGminLoading {
    /// Xyce's VDMOS card: none.
    None,
    /// Xyce LEVEL=18: GMIN across D1 (N_DEV_VDMOS.C adds `gmin*D1vd` to
    /// D1's current in every region), which its AC keeps. Its bulk
    /// junctions carry their own GMIN in their law.
    XyceLevel18,
    /// ngspice: GMIN across the body diode (vdmosload.c:834,
    /// `gd = gdb + CKTgmin`), whatever its saturation current.
    Ngspice,
    /// QSPICE: 2·GMIN from drain to source, GMIN across a body diode it
    /// builds (one with IS or CJO above zero), and GMIN/50 from the gate to
    /// the drain and to the source.
    Qspice,
}

impl VdmosGminLoading {
    /// Whether the card loads its GMIN conductances in a large-signal
    /// analysis (operating point, DC sweep, transient) when `large_signal`,
    /// else in a small-signal one (AC, noise). With `.options gmin=1e-9`,
    /// QSPICE draws 3.061e-8 A, 3.02 GMIN of it, out of a 10 V drain supply
    /// of an off device in its operating point and its transient, and
    /// 8e-11 A out of a 2 V gate. Its AC shows neither: the gate's real
    /// admittance reads 2.34366e-18 S, as in ngspice-46, and the drain's
    /// 4.0e-11 S at gmin=1e-9 and 1e-12 alike. ngspice keeps its body-diode
    /// GMIN in AC: `vdmosacld.c` stamps the conductance the load stored,
    /// `gd = gdb + CKTgmin` (1.000007e-9 S at the drain).
    fn loads_in(self, large_signal: bool) -> bool {
        match self {
            Self::None => false,
            Self::Ngspice | Self::XyceLevel18 => true,
            Self::Qspice => large_signal,
        }
    }
}

/// The voltages an iterate gives a transistor: of the internal gate and drain
/// and of the bulk over the internal source, and from the body diode's anode
/// to its cathode, which alone is polarity normalized.
#[derive(Debug, Clone, Copy)]
struct VdmosBias {
    vgs: Value,
    vds: Value,
    vbs: Value,
    junction: Value,
}

#[derive(Debug, Clone, Copy)]
struct VdmosLinearization {
    id: Value,
    region: VdmosRegion,
    gm: Value,
    gds: Value,
    gmb: Value,
}

//=============================================================================
// VDMOS Device
//=============================================================================

/// VDMOS Power MOSFET device
///
/// Terminal connections:
/// - Drain (D): External drain terminal
/// - Gate (G): Gate terminal
/// - Source (S): External source terminal
///
/// Internal nodes:
/// - Di: Internal drain (after Rd)
/// - Si: Internal source (after Rs)
/// - Gi: Internal gate (after Rg), which the channel and the gate
///   capacitances see
#[derive(Debug, Clone)]
pub struct Vdmos {
    /// Device instance name
    pub name: String,
    /// Device type (N or P channel)
    pub vdmos_type: VdmosType,

    // Terminal node IDs
    pub drain: NodeId,
    pub gate: NodeId,
    pub source: NodeId,
    pub bulk: NodeId,

    // Internal node IDs (assigned during circuit elaboration)
    pub drain_int: Option<NodeId>,
    pub drain_drift: Option<NodeId>,
    pub source_int: Option<NodeId>,
    pub gate_int: Option<NodeId>,
    pub d1_prime: Option<NodeId>,

    //=========================================================================
    // Model Parameters
    //=========================================================================
    /// Threshold voltage (V)
    pub vth: Value,
    /// Transconductance coefficient (A/V²)
    pub kp: Value,
    /// Drain resistance (Ω)
    pub rd: Value,
    /// Source resistance (Ω)
    pub rs: Value,
    /// Gate resistance (Ω)
    pub rg: Value,
    /// Flicker-noise coefficient `KF` (ngspice VDMOS default 0).
    pub flicker_kf: Value,
    /// Flicker-noise current exponent `AF` (ngspice VDMOS default 1).
    pub flicker_af: Value,
    /// Channel length modulation (V⁻¹)
    pub lambda: Value,
    /// ngspice VDMOS triode-region drain-voltage multiplier.
    pub mtriode: Value,
    /// ngspice VDMOS mobility-degradation coefficient.
    pub ngspice_theta: Value,
    /// ngspice VDMOS weak-inversion gate-axis shift (V).
    pub ngspice_subshift: Value,
    /// ngspice VDMOS weak-inversion softplus slope (V).
    pub ngspice_ksubthres: Value,
    /// Conductance of the `RDS` shunt between the external drain and source.
    drain_source_shunt: Value,
    /// Current through the `RDS` shunt at the last accepted update.
    shunt_current: Value,
    /// The junction GMIN, `.options gmin` as GMIN stepping leaves it.
    junction_gmin: Value,
    /// The GMIN conductances the card loads at `junction_gmin`.
    gmin_loading: VdmosGminLoading,
    /// The body diode's junction carries shot noise, as QSPICE gives it.
    body_diode_shot_noise: bool,
    /// Nominal-temperature threshold retained for repeatable temperature updates.
    nominal_vth: Value,
    /// Nominal-temperature transconductance retained for repeatable temperature updates.
    nominal_kp: Value,
    nominal_phi: Value,
    nominal_xyce_mobility: Value,
    xyce_thermal_gamma: Value,
    xyce_kvt: Option<Value>,
    xyce_signed_meyer: bool,
    /// Nominal-temperature drain resistance retained for repeatable temperature updates.
    nominal_rd: Value,
    /// Nominal-temperature source resistance retained for repeatable temperature updates.
    nominal_rs: Value,
    /// Nominal-temperature gate resistance retained for repeatable temperature updates.
    nominal_rg: Value,
    /// Nominal-temperature weak-inversion slope retained for repeatable updates.
    nominal_ngspice_ksubthres: Value,
    /// Nominal-temperature quasi-saturation resistance.
    nominal_rq: Value,
    /// Nominal-temperature body diode resistance.
    nominal_d1_rs: Value,
    /// ngspice gain temperature exponent (`MU`, alias `BEX`).
    ngspice_mu: Value,
    /// Linear threshold-temperature coefficient (`TCVTH`, alias `VTOTC`).
    ngspice_tcvth: Value,
    /// Whether the threshold also follows silicon's bandgap and the surface
    /// potential `PHI` with temperature, as QSPICE's does.
    silicon_threshold_drift: bool,
    /// ngspice drain-resistance temperature exponent (`TEXP0`).
    ngspice_texp0: Value,
    /// True when `TEXP0` was explicitly supplied; otherwise RD uses TRD1/TRD2.
    ngspice_texp0_given: bool,
    /// ngspice quasi-saturation resistance temperature exponent (`TEXP1`).
    ngspice_texp1: Value,
    /// True when both RQ and VQ select ngspice's quasi-saturation branch.
    ngspice_qs_given: bool,
    /// The Jacobian carries how the drift resistance changes with the drain
    /// voltage. ngspice's leaves it out, in AC and noise as well.
    differentiates_drift_resistance: bool,
    /// Linear and quadratic drain-resistance temperature coefficients.
    ngspice_trd1: Value,
    ngspice_trd2: Value,
    /// Linear and quadratic gate-resistance temperature coefficients.
    ngspice_trg1: Value,
    ngspice_trg2: Value,
    /// Linear and quadratic source-resistance temperature coefficients.
    ngspice_trs1: Value,
    ngspice_trs2: Value,
    /// Linear and quadratic weak-inversion-slope temperature coefficients.
    ngspice_tksubthres1: Value,
    ngspice_tksubthres2: Value,
    /// Quasi-saturation resistance (Ω)
    pub rq: Value,
    /// Quasi-saturation onset voltage (V)
    pub vq: Value,
    /// Use Xyce's VDMOS LEVEL=18 UCCM current equations.
    pub xyce_level18: bool,
    /// The card's RS and RD as Xyce's UCCM current law folds them into the
    /// channel: per device, where the RS and RD branches take M in parallel.
    xyce_uccm_rs: Value,
    xyce_uccm_rd: Value,
    /// Effective device width used by the Xyce/UCCM model (m), including instance M.
    pub xyce_width: Value,
    /// Effective channel length used by the Xyce/UCCM model (m).
    pub xyce_length: Value,
    /// Surface mobility at the active temperature (m^2/V/s).
    pub xyce_surface_mobility: Value,
    /// Gate oxide thickness (m).
    pub xyce_oxide_thickness: Value,
    /// Xyce/UCCM subthreshold ideality factor.
    pub xyce_eta: Value,
    /// Xyce/UCCM transition width parameter.
    pub xyce_delta: Value,
    /// Xyce/UCCM DIBL coefficient.
    pub xyce_sigma0: Value,
    /// Xyce/UCCM DIBL transition voltage.
    pub xyce_vsigmat: Value,
    /// Xyce/UCCM DIBL smoothing voltage.
    pub xyce_vsigma: Value,
    /// Xyce/UCCM mobility degradation coefficient.
    pub xyce_theta: Value,
    /// Xyce/UCCM maximum drift velocity (m/s).
    pub xyce_max_drift_velocity: Value,
    /// Xyce drain-drift resistance intercept (ohms).
    pub xyce_drift_param_a: Value,
    /// Xyce drain-drift resistance slope (ohms/volt).
    pub xyce_drift_param_b: Value,
    /// Xyce LEVEL=18's bulk-junction emission factor N2, which multiplies
    /// the junction voltage over Vt.
    xyce_bulk_n2: Value,
    /// LEVEL=18 bulk saturation current per unit diffusion area (A/m²).
    xyce_bulk_js: Value,
    /// Instance M. Xyce LEVEL=18 scales its bulk junctions and GMIN but not D1.
    parallel: Value,
    flicker_per_channel: bool,
    /// Surface potential `PHI`: Xyce LEVEL=18's body effect and QSPICE's
    /// threshold drift read it.
    pub phi: Value,
    /// Xyce body-effect square-root coefficient after geometry scaling.
    pub xyce_gammas: Value,
    /// Xyce body-effect linear coefficient after geometry scaling.
    pub xyce_gammal: Value,

    //=========================================================================
    // Nonlinear Capacitance Parameters
    // Uses junction capacitance model: C = C0 / (1 - V/Pb)^M
    //=========================================================================
    /// Zero-bias gate-source capacitance (F)
    pub cgs0: Value,
    /// Zero-bias gate-drain (Miller) capacitance (F)
    pub cgd0: Value,
    /// ngspice/LTspice VDMOS minimum gate-drain capacitance (F).
    pub ngspice_cgd_min: Value,
    /// ngspice/LTspice VDMOS maximum gate-drain capacitance parameter (F).
    pub ngspice_cgd_max: Value,
    /// ngspice/LTspice VDMOS gate-drain capacitance curvature (1/V).
    pub ngspice_cgd_a: Value,
    /// Select the standard VDMOS Cgd law and constant Cgs semantics.
    pub ngspice_capacitance_law: bool,
    /// Gate-source junction potential (V)
    pub cgs_pb: Value,
    /// Gate-drain junction potential (V)
    pub cgd_pb: Value,
    /// Gate-source grading coefficient
    pub cgs_m: Value,
    /// Gate-drain grading coefficient (typically 0.5 for abrupt, 0.33 for graded)
    pub cgd_m: Value,
    /// Forward bias coefficient (capacitance model limit)
    pub fc: Value,
    /// Drain-source capacitance (F) - typically fixed
    pub cds: Value,
    /// Zero-bias bulk-source p-n capacitance (F).
    pub cbs0: Value,
    /// Zero-bias bulk-drain p-n capacitance (F).
    pub cbd0: Value,
    /// True when CBS was explicitly provided on the model card.
    pub cbs_given: bool,
    /// True when CBD was explicitly provided on the model card.
    pub cbd_given: bool,
    /// Bulk bottom junction zero-bias capacitance density.
    pub body_cj: Value,
    /// Bulk sidewall junction zero-bias capacitance density.
    pub body_cjsw: Value,
    /// Effective drain diffusion area for geometry-derived CBD.
    pub drain_area: Value,
    /// Effective source diffusion area for geometry-derived CBS.
    pub source_area: Value,
    /// Effective drain diffusion perimeter for geometry-derived sidewall CBD.
    pub drain_perimeter: Value,
    /// Effective source diffusion perimeter for geometry-derived sidewall CBS.
    pub source_perimeter: Value,
    /// Bulk junction built-in potential (V).
    pub body_pb: Value,
    /// Bulk junction grading coefficient.
    pub body_m: Value,
    /// Bulk sidewall junction grading coefficient.
    pub body_mjsw: Value,
    /// Xyce/ngspice gate-source overlap capacitance after geometry scaling (F).
    pub cgs_overlap: Value,
    /// Xyce/ngspice gate-drain overlap capacitance after geometry scaling (F).
    pub cgd_overlap: Value,
    /// Xyce gate-bulk overlap capacitance after effective-length scaling (F).
    pub cgb_overlap: Value,
    /// D1 drain-source diode saturation current (A).
    pub d1_is: Value,
    /// D1 drain-source diode ohmic series resistance (ohms).
    pub d1_rs: Value,
    /// D1 drain-source diode emission coefficient.
    pub d1_n: Value,
    /// D1 drain-source diode recombination saturation current (A).
    pub d1_isr: Value,
    /// D1 drain-source diode recombination emission coefficient.
    pub d1_nr: Value,
    /// D1 drain-source diode high-injection knee current (A).
    pub d1_ikf: Value,
    /// D1 drain-source diode activation energy (eV).
    pub d1_eg: Value,
    /// D1 drain-source diode saturation-current temperature exponent.
    pub d1_xti: Value,
    /// Active D1 drain-source diode nominal temperature (K), sourced from TNOM.
    pub d1_tnom_kelvin: Value,
    /// Active D1 drain-source diode temperature (K).
    pub d1_temperature_kelvin: Value,
    /// Thermal noise follows the analysis temperature plus this DTEMP.
    /// None selects the absolute device temperature given by instance TEMP.
    pub noise_temperature_offset: Option<Value>,
    /// Boltzmann's constant and the electron charge of the simulator the
    /// card's dialect follows, which its junction laws read.
    physical_constants: PhysicalConstants,
    /// D1 drain-source diode reverse breakdown voltage (V).
    pub d1_bv: Value,
    /// D1 drain-source diode current at the specified breakdown voltage (A).
    pub d1_ibv: Value,
    /// Breakdown emission coefficient `NBV` of a VDMOS card's body diode. No
    /// simulator takes `N` for one that is not given.
    d1_nbv: Value,
    /// Whether the breakdown current is written from `IBV` at `BV`, as in
    /// QSPICE and LTspice, rather than from `IS` at a matched voltage. The two
    /// agree to `IS*BV/(Vt*IBV)`; `M` parallel devices carry `M*IBV` at `BV`
    /// in the first.
    d1_breakdown_from_ibv: bool,
    /// Temperature coefficients `TRB1` and `TRB2` of the body diode's `RB`.
    d1_trb: [Value; 2],
    /// True when D1BV was explicitly supplied on the model card.
    pub d1_bv_given: bool,
    /// D1 drain-source diode transit time (s).
    pub d1_tt: Value,
    /// D1 drain-source diode zero-bias junction capacitance (F).
    pub d1_cjo: Value,
    /// D1 drain-source diode junction potential (V).
    pub d1_vj: Value,
    /// D1 drain-source diode grading coefficient.
    pub d1_m: Value,
    /// D1 drain-source diode forward-bias depletion coefficient.
    pub d1_fc: Value,
    /// True when a D1 current or diffusion-charge parameter was provided.
    pub d1_current_enabled: bool,

    // Body diode parameters
    /// Saturation current (A)
    pub is: Value,
    /// Ideality factor
    pub n: Value,

    //=========================================================================
    // Operating State
    //=========================================================================
    /// Current operating region
    pub region: VdmosRegion,
    /// Drain current
    pub id: Value,
    /// Body diode current
    pub id_diode: Value,
    /// How that rises with the voltage it was taken at, `d1_vd`.
    body_slope: Value,
    /// Instantaneous power dissipation (W)
    pub power: Value,
    /// Previous voltages for convergence
    prev_vgs: Value,
    prev_vds: Value,
    prev_vbs: Value,
    vgs_prev: Value,
    vds_prev: Value,
    vbs_prev: Value,
    eval_vgs: Value,
    eval_vds: Value,
    eval_vbs: Value,
    eval_vgs_prev: Value,
    eval_vds_prev: Value,
    eval_vbs_prev: Value,
    id_prev: Value,
    gm: Value,
    gds: Value,
    gmb: Value,
    gm_prev: Value,
    gds_prev: Value,
    gmb_prev: Value,
    id_eq: Value,
    limiter_applied: bool,
    /// The last `update` began an iterate that no second `update` has seen
    /// yet (see `update`).
    update_open: bool,
    /// Body-diode junction voltage of the last `update`, before limiting.
    d1_vd_raw: Value,
    /// Body-diode junction voltage the last `update` evaluated D1 at.
    d1_vd: Value,
    /// Body-diode junction voltage of the previous iterate, which DEVpnjlim
    /// limits the next one against.
    d1_vd_prev: Value,
    has_branch_history: bool,
    /// The deck marked this instance `OFF`.
    initial_off: bool,
    /// The `OFF` startup state has not been superseded by a Newton step yet.
    initial_off_seed_pending: bool,
    /// How many evaluations the `OFF` startup state has already served.
    initial_off_seed_evaluations: u8,
    /// Xyce's global `DEVICE VOLTLIM`: every iterate runs fetlim and limvds
    /// on the channel and pnjlim on the body diode. Cleared, each load reads
    /// the solution as it stands.
    voltage_limiting: bool,

    /// Pre-computed stamp indices
    indices: VdmosIndices,
}

impl Vdmos {
    /// Create a new N-channel VDMOS
    pub fn new_nvdmos(name: String, drain: NodeId, gate: NodeId, source: NodeId) -> Self {
        Self::new(name, VdmosType::NVdmos, drain, gate, source)
    }

    /// Create a new P-channel VDMOS
    pub fn new_pvdmos(name: String, drain: NodeId, gate: NodeId, source: NodeId) -> Self {
        Self::new(name, VdmosType::PVdmos, drain, gate, source)
    }

    /// Create a new VDMOS with specified type
    pub fn new(
        name: String,
        vdmos_type: VdmosType,
        drain: NodeId,
        gate: NodeId,
        source: NodeId,
    ) -> Self {
        Self {
            name,
            vdmos_type,
            drain,
            gate,
            source,
            bulk: source,
            drain_int: None,
            drain_drift: None,
            source_int: None,
            gate_int: None,
            d1_prime: None,

            // Default power MOSFET parameters (typical values)
            vth: 2.0,
            kp: 2.0,
            rd: 0.1,
            rs: 0.01,
            rg: 1.0,
            flicker_kf: 0.0,
            flicker_af: 1.0,
            lambda: 0.01,
            mtriode: 1.0,
            ngspice_theta: 0.0,
            ngspice_subshift: 0.0,
            ngspice_ksubthres: 0.1,
            drain_source_shunt: 0.0,
            shunt_current: 0.0,
            junction_gmin: 0.0,
            gmin_loading: VdmosGminLoading::None,
            body_diode_shot_noise: false,
            nominal_vth: 2.0,
            nominal_kp: 2.0,
            nominal_phi: 0.6,
            nominal_xyce_mobility: 280.0e-4,
            xyce_thermal_gamma: 0.0,
            xyce_kvt: None,
            xyce_signed_meyer: false,
            nominal_rd: 0.1,
            nominal_rs: 0.01,
            nominal_rg: 1.0,
            nominal_ngspice_ksubthres: 0.1,
            nominal_rq: 0.0,
            nominal_d1_rs: 0.0,
            ngspice_mu: -1.5,
            ngspice_tcvth: 0.0,
            silicon_threshold_drift: false,
            ngspice_texp0: 1.5,
            ngspice_texp0_given: false,
            ngspice_texp1: 0.3,
            ngspice_qs_given: false,
            differentiates_drift_resistance: true,
            ngspice_trd1: 0.0,
            ngspice_trd2: 0.0,
            ngspice_trg1: 0.0,
            ngspice_trg2: 0.0,
            ngspice_trs1: 0.0,
            ngspice_trs2: 0.0,
            ngspice_tksubthres1: 0.0,
            ngspice_tksubthres2: 0.0,
            rq: 0.0,
            vq: 5.0,
            xyce_level18: false,
            xyce_uccm_rs: 0.0,
            xyce_uccm_rd: 0.0,
            xyce_width: 1.0,
            xyce_length: 1.0,
            xyce_surface_mobility: 280.0e-4,
            xyce_oxide_thickness: 1.0e-7,
            xyce_eta: 1.32,
            xyce_delta: 5.0,
            xyce_sigma0: 0.048,
            xyce_vsigmat: 1.7,
            xyce_vsigma: 0.2,
            xyce_theta: 0.0,
            xyce_max_drift_velocity: 4.0e4,
            xyce_drift_param_a: 0.08,
            xyce_drift_param_b: 0.013,
            xyce_bulk_n2: 1.0,
            xyce_bulk_js: 0.0,
            parallel: 1.0,
            flicker_per_channel: true,
            phi: 0.6,
            xyce_gammas: 0.5,
            xyce_gammal: 0.0,

            // Nonlinear capacitance defaults (typical power MOSFET)
            cgs0: 1e-9,    // 1nF zero-bias Cgs
            cgd0: 100e-12, // 100pF zero-bias Cgd (Miller)
            ngspice_cgd_min: 20e-12,
            ngspice_cgd_max: 2e-9,
            ngspice_cgd_a: 1.0,
            ngspice_capacitance_law: false,
            cgs_pb: 0.8, // Gate-source junction potential
            cgd_pb: 0.8, // Gate-drain junction potential
            cgs_m: 0.5,  // Grading coefficient
            cgd_m: 0.5,  // Grading coefficient
            fc: 0.5,     // Forward bias limit coefficient
            cds: 50e-12, // Drain-source capacitance (fixed)
            cbs0: 0.0,
            cbd0: 0.0,
            cbs_given: false,
            cbd_given: false,
            body_cj: 0.0,
            body_cjsw: 0.0,
            drain_area: 0.0,
            source_area: 0.0,
            drain_perimeter: 0.0,
            source_perimeter: 0.0,
            body_pb: 0.8,
            body_m: 0.5,
            body_mjsw: 0.5,
            cgs_overlap: 0.0,
            cgd_overlap: 0.0,
            cgb_overlap: 0.0,
            d1_is: 1.0e-14,
            d1_rs: 0.0,
            d1_n: 1.0,
            d1_isr: 0.0,
            d1_nr: 2.0,
            d1_ikf: 0.0,
            d1_eg: 1.11,
            d1_xti: 3.0,
            d1_tnom_kelvin: 300.15,
            d1_temperature_kelvin: 300.15,
            noise_temperature_offset: Some(0.0),
            physical_constants: PhysicalConstants::CODATA_2018,
            d1_bv: 1.0e99,
            d1_ibv: 1.0e-3,
            d1_nbv: 1.0,
            d1_breakdown_from_ibv: false,
            d1_trb: [0.0; 2],
            d1_bv_given: false,
            d1_tt: 0.0,
            d1_cjo: 0.0,
            d1_vj: 1.0,
            d1_m: 0.5,
            d1_fc: 0.5,
            d1_current_enabled: false,

            is: 1e-14,
            n: 1.5,

            region: VdmosRegion::Cutoff,
            id: 0.0,
            id_diode: 0.0,
            body_slope: Value::NAN,
            power: 0.0,
            prev_vgs: 0.0,
            prev_vds: 0.0,
            prev_vbs: 0.0,
            vgs_prev: Value::NAN,
            vds_prev: Value::NAN,
            vbs_prev: Value::NAN,
            eval_vgs: Value::NAN,
            eval_vds: Value::NAN,
            eval_vbs: Value::NAN,
            eval_vgs_prev: Value::NAN,
            eval_vds_prev: Value::NAN,
            eval_vbs_prev: Value::NAN,
            id_prev: Value::NAN,
            gm: Value::NAN,
            gds: Value::NAN,
            gmb: Value::NAN,
            gm_prev: Value::NAN,
            gds_prev: Value::NAN,
            gmb_prev: Value::NAN,
            id_eq: Value::NAN,
            limiter_applied: false,
            update_open: false,
            d1_vd_raw: Value::NAN,
            d1_vd: Value::NAN,
            d1_vd_prev: Value::NAN,
            has_branch_history: false,
            initial_off: false,
            initial_off_seed_pending: true,
            initial_off_seed_evaluations: 0,
            voltage_limiting: true,

            indices: VdmosIndices::default(),
        }
    }

    /// The deck marked this instance `OFF`, so its first Newton evaluation
    /// starts from the zero-junction state of vdmosload.c's MODEINITJCT arm.
    pub fn set_initially_off(&mut self, off: bool) {
        self.initial_off = off;
    }

    /// True when the deck marked this instance `OFF`.
    pub fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// Set the junction GMIN, `.options gmin` as GMIN stepping leaves it,
    /// that the card's GMIN conductances carry.
    #[doc(hidden)]
    pub fn set_junction_gmin(&mut self, gmin: Value) {
        self.junction_gmin = if gmin.is_finite() && gmin > 0.0 {
            gmin
        } else {
            0.0
        };
    }

    /// The conductance from the external drain to the external source: the
    /// `RDS` shunt and, in the QSPICE dialect, the leak QSPICE loads beside
    /// the series resistances. With the channel off and the source lifted to
    /// 5 V, QSPICE shows 1e-12 times the larger of 1/RD and 1/RS from drain to
    /// source at .options gmin 1e-12 and 1e-9 alike: 4.0e-11 S at RS=25m,
    /// 2.5e-11 S at RD=40m, 4.0e-11 S with both, 1.0e-10 S at RD=10m RS=25m
    /// and 2.0e-12 S at RD=1 RS=0.5. With neither resistance it shows 1e-12
    /// times GMIN: 1e-24 S at gmin 1e-12, 1e-21 S at gmin 1e-9. LTspice 26.1.1
    /// shows none.
    fn drain_source_conductance(&self) -> Value {
        if self.gmin_loading != VdmosGminLoading::Qspice {
            return self.drain_source_shunt;
        }
        let widest = [self.rd, self.rs]
            .into_iter()
            .filter(|ohms| *ohms > 1e-12)
            .fold(self.junction_gmin, |widest: Value, ohms| {
                widest.max(1.0 / ohms)
            });
        self.drain_source_shunt + 1e-12 * widest
    }

    /// The GMIN conductances the card loads: across the body diode, from
    /// drain to source, and from the gate to each of the drain and the
    /// source.
    fn gmin_conductances(&self) -> (Value, Value, Value) {
        let gmin = self.junction_gmin;
        match self.gmin_loading {
            VdmosGminLoading::None => (0.0, 0.0, 0.0),
            VdmosGminLoading::Ngspice | VdmosGminLoading::XyceLevel18 => (gmin, 0.0, 0.0),
            VdmosGminLoading::Qspice => {
                // QSPICE builds the body diode, and its GMIN, when IS or CJO
                // is above zero: IS=0 alone shows 2.02·GMIN out of the drain
                // supply, IS=0 with CJO=1f 3.02·GMIN.
                let diode_built = self.d1_current_enabled
                    && (self.d1_is > 0.0 || self.d1_isr > 0.0 || self.d1_cjo > 0.0);
                let diode = if diode_built { gmin } else { 0.0 };
                (diode, 2.0 * gmin, gmin / 50.0)
            }
        }
    }

    fn gmin_branches(&self) -> [(NodeId, NodeId, Value); 4] {
        let (diode, drain_source, gate) = self.gmin_conductances();
        let (d, s, g) = (self.drain, self.source, self.gate_prime());
        [
            (d, self.d1_prime_node(), diode),
            (d, s, drain_source),
            (g, d, gate),
            (g, s, gate),
        ]
    }

    /// Shunts in the operating-point Jacobian that AC omits.
    #[doc(hidden)]
    pub fn dc_only_gmin_branches(&self) -> Option<[(NodeId, NodeId, Value); 4]> {
        (self.gmin_loading.loads_in(true) && !self.gmin_loading.loads_in(false))
            .then(|| self.gmin_branches())
    }

    /// Apply Xyce's global `DEVICE VOLTLIM` policy: `voltageLimiterFlag` gates
    /// the VDMOS fetlim/limvds/pnjlim pinning (N_DEV_VDMOS.C:2836) and its
    /// initJct seed (:2765). An `OFF` instance opens at zero bias either way.
    #[doc(hidden)]
    pub fn set_voltage_limiting_enabled(&mut self, enabled: bool) {
        self.voltage_limiting = enabled;
    }

    /// Set model parameters from a parameter map. The dialect picks the
    /// defaults of everything a `.model VDMOS` card omits.
    pub fn with_params(
        mut self,
        params: &std::collections::HashMap<String, Value>,
        dialect: crate::config::SpiceDialect,
    ) -> Self {
        let is_xyce_level18 = params
            .get("LEVEL")
            .is_some_and(|level| level.is_finite() && (*level - 18.0).abs() <= 1.0e-9);
        // Keep the UCCM LEVEL=18 equations and their built-in constants together.
        self.physical_constants = if is_xyce_level18 {
            PhysicalConstants::XYCE_7_10
        } else {
            PhysicalConstants::CODATA_2018
        };
        // Only the declared LEVEL selects UCCM. A VDMOS card may also
        // carry unused process parameters from another simulator.
        self.xyce_level18 = is_xyce_level18;
        self.xyce_signed_meyer = dialect == crate::config::SpiceDialect::Xyce;
        self.flicker_per_channel =
            !is_xyce_level18 && dialect == crate::config::SpiceDialect::BestAvailable;
        if is_xyce_level18 {
            // Xyce LEVEL=18 defaults differ from RSpice's generic VDMOS
            // defaults; honor the UCCM model-card baseline before overrides.
            self.vth = self.normalized_threshold(0.0);
            self.lambda = 0.048;
            self.cgs0 = 0.0;
            self.cgd0 = 0.0;
            self.cds = 0.0;
            // Xyce's RG, RD and RS default to 0: no gate resistor and no
            // internal gate, drain or source. The constructor's 0.1 ohm RD
            // and 0.01 ohm RS stayed in before, and at VG=4.5 V, VD=10 V the
            // device drew 0.8437 A, 4.5% under Xyce's 0.8832 A.
            self.rg = 0.0;
            self.rd = 0.0;
            self.rs = 0.0;
            // Xyce builds D1 on every LEVEL=18 card, from its own defaults
            // (D1IS=1e-14, D1N=1, no breakdown), with GMIN across it. With
            // the bulk-drain junction beside it, an off device draws
            // 2.3876e-11 A out of a 10 V drain, and a drain at -0.8 V draws
            // 0.434 A.
            self.d1_current_enabled = true;
            self.gmin_loading = VdmosGminLoading::XyceLevel18;
            if let Some(&v) = params.get("N2") {
                self.xyce_bulk_n2 = v;
            }
            self.xyce_bulk_js = params.get("JS").copied().unwrap_or(0.0);
        } else {
            // A `.model ... VDMOS` card takes its dialect's documented defaults
            // for omitted parameters rather than the convenience values used
            // by `Vdmos::new`. These are ngspice's; QSPICE and LTspice change
            // the few they disagree on below.
            self.vth = 3.0;
            self.kp = match self.vdmos_type {
                VdmosType::NVdmos => 20.0,
                VdmosType::PVdmos => 10.0,
            };
            self.rd = 0.0;
            self.rs = 0.0;
            self.rg = 0.0;
            self.lambda = 0.0;
            self.mtriode = 1.0;
            self.ngspice_theta = 0.0;
            self.ngspice_subshift = 0.0;
            self.ngspice_ksubthres = 0.1;
            self.ngspice_mu = -1.5;
            self.ngspice_tcvth = 0.0;
            // TCVTH is ngspice's name, and there it is the whole drift.
            self.silicon_threshold_drift = dialect == crate::config::SpiceDialect::BestAvailable
                && !params.contains_key("TCVTH");
            self.ngspice_texp0 = 1.5;
            self.ngspice_texp0_given = false;
            self.ngspice_texp1 = 0.3;
            self.ngspice_qs_given = false;
            self.differentiates_drift_resistance = dialect != crate::config::SpiceDialect::Ngspice;
            self.ngspice_trd1 = 0.0;
            self.ngspice_trd2 = 0.0;
            self.ngspice_trg1 = 0.0;
            self.ngspice_trg2 = 0.0;
            self.ngspice_trs1 = 0.0;
            self.ngspice_trs2 = 0.0;
            self.ngspice_tksubthres1 = 0.0;
            self.ngspice_tksubthres2 = 0.0;

            self.cgs0 = 1.4e-9;
            self.ngspice_cgd_min = 20.0e-12;
            self.ngspice_cgd_max = 2.0e-9;
            self.ngspice_cgd_a = 1.0;
            self.ngspice_capacitance_law = true;
            self.cds = 0.0;

            self.d1_is = 1.0e-14;
            self.d1_rs = 0.0;
            self.d1_n = 1.0;
            self.d1_tt = 0.0;
            self.d1_bv = 1.0e99;
            self.d1_ibv = 1.0e-10;
            self.d1_nbv = 1.0;
            self.d1_breakdown_from_ibv = dialect == crate::config::SpiceDialect::BestAvailable;
            self.d1_trb = [0.0; 2];
            self.d1_bv_given = false;
            self.d1_cjo = 500.0e-12;
            self.d1_vj = 0.8;
            self.d1_m = 0.5;
            self.d1_fc = 0.5;
            self.d1_eg = 1.11;
            self.d1_xti = 3.0;
            self.d1_current_enabled = true;
            // A VDMOS with its channel off shows QSPICE 2.0·GMIN from drain
            // to source, 3.0·GMIN with its default body diode, and GMIN/50
            // from the gate to each of the drain and the source; ngspice-46
            // 1.0·GMIN from drain to source, diode or none; at .options gmin
            // 1e-12 and 1e-9 alike. LTspice 26.1.1 shows 2.0·GMIN from drain
            // to source and none at the gate.
            self.gmin_loading = match dialect {
                crate::config::SpiceDialect::BestAvailable => VdmosGminLoading::Qspice,
                crate::config::SpiceDialect::Ngspice => VdmosGminLoading::Ngspice,
                crate::config::SpiceDialect::Xyce => VdmosGminLoading::None,
            };
            // QSPICE's `.noise` lists the body diode's shot noise (the `id`
            // entry for M1's diode, 4.630005e-10 V/√Hz from 1 mA of forward
            // current); LTspice 26.1.1 and ngspice-46 have none.
            self.body_diode_shot_noise = dialect == crate::config::SpiceDialect::BestAvailable;

            if dialect == crate::config::SpiceDialect::BestAvailable {
                self.vth = 0.0;
                self.kp = 1.0;
                self.ngspice_ksubthres = 0.0;
                self.cgs0 = 0.0;
                self.ngspice_cgd_min = 0.0;
                self.ngspice_cgd_max = 0.0;
                self.d1_cjo = 0.0;
                self.d1_vj = 1.0;
            }

            self.is = self.d1_is;
            self.n = self.d1_n;
        }

        if let Some(&v) = params.get("VTH") {
            self.vth = self.normalized_threshold(v);
        }
        if let Some(&v) = params.get("VTO") {
            self.vth = self.normalized_threshold(v);
        } // Alias
        if let Some(&v) = params.get("KP") {
            self.kp = v;
        }
        if let Some(&v) = params.get("RD") {
            self.rd = v;
        }
        if let Some(&v) = params.get("RS") {
            self.rs = v;
        }
        if let Some(&v) = params.get("RG") {
            self.rg = v;
        }
        if let Some(&v) = params.get("KF") {
            self.flicker_kf = v;
        }
        if let Some(&v) = params.get("AF") {
            self.flicker_af = v;
        }
        if let Some(&v) = params.get("LAMBDA") {
            self.lambda = v;
        }
        if let Some(&v) = params.get("MTRIODE") {
            self.mtriode = v.max(1.0e-12);
        }
        if let Some(&v) = params.get("SUBSHIFT") {
            self.ngspice_subshift = v;
        }
        if let Some(&v) = params.get("RDS").filter(|ohms| **ohms > 0.0) {
            self.drain_source_shunt = 1.0 / v;
        }
        if let Some(&v) = params.get("KSUBTHRES").or_else(|| params.get("SUBTHRES")) {
            self.ngspice_ksubthres = v.max(1.0e-12);
        }
        if let Some(&v) = params.get("MU").or_else(|| params.get("BEX")) {
            self.ngspice_mu = v;
        }
        if let Some(&v) = params.get("TCVTH").or_else(|| params.get("VTOTC")) {
            self.ngspice_tcvth = v;
        }
        if let Some(&v) = params.get("TEXP0") {
            self.ngspice_texp0 = v;
            self.ngspice_texp0_given = true;
        }
        if let Some(&v) = params.get("TEXP1") {
            self.ngspice_texp1 = v;
        }
        if let Some(&v) = params.get("TRD1") {
            self.ngspice_trd1 = v;
        }
        if let Some(&v) = params.get("TRD2") {
            self.ngspice_trd2 = v;
        }
        if let Some(&v) = params.get("TRG1") {
            self.ngspice_trg1 = v;
        }
        if let Some(&v) = params.get("TRG2") {
            self.ngspice_trg2 = v;
        }
        if let Some(&v) = params.get("TRS1") {
            self.ngspice_trs1 = v;
        }
        if let Some(&v) = params.get("TRS2") {
            self.ngspice_trs2 = v;
        }
        if let Some(&v) = params.get("TKSUBTHRES1") {
            self.ngspice_tksubthres1 = v;
        }
        if let Some(&v) = params.get("TKSUBTHRES2") {
            self.ngspice_tksubthres2 = v;
        }
        if let Some(&v) = params.get("RQ") {
            self.rq = v;
        }
        if let Some(&v) = params.get("VQ") {
            self.vq = v;
        }
        if let Some(&v) = params.get("TOX")
            && v.is_finite()
            && v > 0.0
        {
            self.xyce_oxide_thickness = v;
        }
        if let Some(&v) = params.get("UO").or_else(|| params.get("U0"))
            && v.is_finite()
            && v > 0.0
        {
            self.xyce_surface_mobility = v * 1.0e-4;
        }
        if let Some(&v) = params.get("VMAX").or_else(|| params.get("VSAT"))
            && v.is_finite()
            && v > 0.0
        {
            self.xyce_max_drift_velocity = v;
        }
        if let Some(&v) = params.get("ETA")
            && v.is_finite()
            && v > 0.0
        {
            self.xyce_eta = v;
        }
        if let Some(&v) = params.get("DELTA")
            && v.is_finite()
            && v >= 0.0
        {
            self.xyce_delta = v;
        }
        if let Some(&v) = params.get("SIGMA0")
            && v.is_finite()
        {
            self.xyce_sigma0 = v;
        }
        if let Some(&v) = params.get("VSIGMAT")
            && v.is_finite()
        {
            self.xyce_vsigmat = v;
        }
        if let Some(&v) = params.get("VSIGMA")
            && v.is_finite()
            && v > 0.0
        {
            self.xyce_vsigma = v;
        }
        if let Some(&v) = params.get("THETA")
            && v.is_finite()
        {
            if is_xyce_level18 {
                self.xyce_theta = v;
            } else {
                self.ngspice_theta = v;
            }
        }
        if let Some(&v) = params.get("DRIFTPARAMA")
            && v.is_finite()
            && v >= 0.0
        {
            self.xyce_drift_param_a = v;
        }
        if let Some(&v) = params.get("DRIFTPARAMB")
            && v.is_finite()
            && v >= 0.0
        {
            self.xyce_drift_param_b = v;
        }
        if let Some(&v) = params.get("PHI")
            && v.is_finite()
            && v > 0.0
        {
            self.phi = v;
        }
        // Capacitance parameters - support both old and new names
        if let Some(&v) = params.get("CGS") {
            self.cgs0 = v;
        }
        if let Some(&v) = params.get("CGS0") {
            self.cgs0 = v;
        }
        if let Some(&v) = params.get("CGD") {
            self.cgd0 = v;
        }
        if let Some(&v) = params.get("CGD0") {
            self.cgd0 = v;
        }
        if let Some(&v) = params.get("CGDMIN") {
            self.ngspice_cgd_min = v.max(0.0);
            self.ngspice_capacitance_law = true;
            self.cds = 0.0;
        }
        if let Some(&v) = params.get("CGDMAX") {
            self.ngspice_cgd_max = v.max(0.0);
            self.ngspice_capacitance_law = true;
            self.cds = 0.0;
        }
        if let Some(&v) = params.get("A") {
            self.ngspice_cgd_a = v;
            self.ngspice_capacitance_law = true;
            self.cds = 0.0;
        }
        if let Some(&v) = params.get("CGSO") {
            self.cgs_overlap = v;
        }
        if let Some(&v) = params.get("CGDO") {
            self.cgd_overlap = v;
        }
        if let Some(&v) = params.get("CGBO") {
            self.cgb_overlap = v;
        }
        if let Some(&v) = params.get("PB") {
            self.cgs_pb = v;
            self.cgd_pb = v;
            self.body_pb = v;
        }
        if let Some(&v) = params.get("CGSPB") {
            self.cgs_pb = v;
        }
        if let Some(&v) = params.get("CGDPB") {
            self.cgd_pb = v;
        }
        if let Some(&v) = params.get("M")
            && !is_xyce_level18
        {
            self.cgs_m = v;
            self.cgd_m = v;
        }
        if let Some(&v) = params.get("CGSM") {
            self.cgs_m = v;
        }
        if let Some(&v) = params.get("CGDM") {
            self.cgd_m = v;
        }
        if let Some(&v) = params.get("FC") {
            self.fc = v;
            if !is_xyce_level18 && self.ngspice_capacitance_law {
                self.d1_fc = v.min(0.95);
            }
        }
        if let Some(&v) = params.get("CDS") {
            self.cds = v;
        }
        if let Some(&v) = params.get("CBS") {
            self.cbs0 = v;
            self.cbs_given = true;
        }
        if let Some(&v) = params.get("CBD") {
            self.cbd0 = v;
            self.cbd_given = true;
        }
        if let Some(&v) = params.get("CJ") {
            self.body_cj = v;
        }
        if let Some(&v) = params.get("CJSW") {
            self.body_cjsw = v;
        }
        if let Some(&v) = params.get("MJ") {
            self.body_m = v;
        }
        if let Some(&v) = params.get("MJSW") {
            self.body_mjsw = v;
        }
        if let Some(&v) = params.get("D1IS") {
            self.d1_is = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1RS") {
            self.d1_rs = v.max(0.0);
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1N") {
            self.d1_n = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1ISR") {
            self.d1_isr = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1NR") {
            self.d1_nr = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1IKF") {
            self.d1_ikf = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1EG") {
            self.d1_eg = v.max(0.1);
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1XTI") {
            self.d1_xti = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1BV") {
            self.d1_bv = v;
            self.d1_bv_given = true;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1IBV") {
            self.d1_ibv = v;
            self.d1_current_enabled = true;
        }
        if let Some(&v) = params.get("D1TT") {
            self.d1_tt = v;
            if v != 0.0 {
                self.d1_current_enabled = true;
            }
        }
        if let Some(&v) = params.get("D1CJO") {
            self.d1_cjo = v;
        }
        if let Some(&v) = params.get("D1VJ") {
            self.d1_vj = v;
        }
        if let Some(&v) = params.get("D1M") {
            self.d1_m = v.min(0.9);
        }
        if let Some(&v) = params.get("D1FC") {
            self.d1_fc = v.min(0.95);
        }
        if let Some(&v) = params.get("IS") {
            self.is = v;
            if !is_xyce_level18 {
                self.d1_is = v;
                self.d1_current_enabled = true;
            }
        }
        if let Some(&v) = params.get("N") {
            self.n = v;
            if !is_xyce_level18 {
                self.d1_n = v;
                self.d1_current_enabled = true;
            }
        }
        if !is_xyce_level18 && let Some(&v) = params.get("TT") {
            self.d1_tt = v;
            if v != 0.0 {
                self.d1_current_enabled = true;
            }
        }
        if !is_xyce_level18 && let Some(&v) = params.get("BV") {
            self.d1_bv = v;
            self.d1_bv_given = true;
            self.d1_current_enabled = true;
        }
        if !is_xyce_level18 && let Some(&v) = params.get("IBV") {
            self.d1_ibv = v;
            self.d1_current_enabled = true;
        }
        if !is_xyce_level18 && let Some(&v) = params.get("RB") {
            self.d1_rs = v.max(0.0);
            self.d1_current_enabled = true;
        }
        if !is_xyce_level18 {
            if let Some(&v) = params.get("NBV") {
                self.d1_nbv = v;
            }
            for (coefficient, name) in self.d1_trb.iter_mut().zip(["TRB1", "TRB2"]) {
                if let Some(&v) = params.get(name) {
                    *coefficient = v;
                }
            }
        }
        if !is_xyce_level18 && let Some(&v) = params.get("CJO") {
            self.d1_cjo = v.max(0.0);
        }
        if !is_xyce_level18 && let Some(&v) = params.get("VJ") {
            self.d1_vj = v.max(1.0e-12);
        }
        if !is_xyce_level18 && let Some(&v) = params.get("EG") {
            self.d1_eg = v.max(0.1);
        }
        if !is_xyce_level18 && let Some(&v) = params.get("XTI") {
            self.d1_xti = v;
        }
        if !is_xyce_level18 && self.ngspice_capacitance_law {
            if let Some(&v) = params.get("M") {
                self.d1_m = v.min(0.9);
            }
            if let Some(&v) = params.get("FC") {
                self.d1_fc = v.min(0.95);
            }
        }

        self.ngspice_qs_given = params.contains_key("RQ") && params.contains_key("VQ");
        if is_xyce_level18 {
            self.xyce_nominal_channel(params);
        }
        self.xyce_uccm_rs = self.rs;
        self.xyce_uccm_rd = self.rd;
        self.capture_nominal_temperature_values();
        self
    }

    /// Set instance-dependent sizing parameters.
    ///
    /// Xyce VDMOS Level 18 commonly specifies drive strength through
    /// `UO`, `TOX`, and the instance `W/L` ratio rather than an explicit
    /// SPICE `KP`. Translate that physical form to the native channel
    /// transconductance while still honoring an explicitly supplied `KP`.
    pub fn with_instance_params(
        mut self,
        model_params: &std::collections::HashMap<String, Value>,
        instance_params: &[(String, Value)],
    ) -> Self {
        fn instance_value(params: &[(String, Value)], name: &str) -> Option<Value> {
            rspice_core_base::instance_param_reads::note_instance_param_read(name);
            params.iter().find_map(|(candidate, value)| {
                candidate.eq_ignore_ascii_case(name).then_some(*value)
            })
        }

        // Xyce's L0 and W0 default to DeviceOptions::defl and defw.
        let default_size = if self.xyce_level18 { 1.0e-4 } else { 0.0 };
        let l0 = model_params.get("L0").copied().unwrap_or(default_size);
        let w0 = model_params.get("W0").copied().unwrap_or(default_size);
        let fallback = |size| {
            if self.xyce_level18 || size > 0.0 {
                size
            } else {
                1.0
            }
        };
        let width = instance_value(instance_params, "W")
            .or_else(|| instance_value(instance_params, "WIDTH"))
            .unwrap_or(fallback(w0));
        let length = instance_value(instance_params, "L")
            .or_else(|| instance_value(instance_params, "LENGTH"))
            .unwrap_or(fallback(l0));
        let multiplier = instance_value(instance_params, "M")
            .or_else(|| instance_value(instance_params, "MULT"))
            .or_else(|| instance_value(instance_params, "PARALLEL"))
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(1.0);
        let source_area = instance_value(instance_params, "AS")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0);
        let drain_area = instance_value(instance_params, "AD")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0);
        let source_perimeter = instance_value(instance_params, "PS")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0);
        let drain_perimeter = instance_value(instance_params, "PD")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0);
        self.set_initially_off(
            instance_value(instance_params, "OFF").is_some_and(|value| value != 0.0),
        );

        let lateral_diffusion = model_params.get("LD").copied().unwrap_or(0.0);
        let raw_length = length - 2.0 * lateral_diffusion;
        let effective_length = raw_length.max(1.0e-12);
        if self.xyce_level18 || (width.is_finite() && width > 0.0) {
            self.xyce_width = width * multiplier;
        }
        if self.xyce_level18 {
            // Expose the unclamped length for the builder's domain check.
            self.xyce_length = raw_length;
        } else if effective_length.is_finite() {
            self.xyce_length = effective_length;
        }
        let gammas0 = model_params
            .get("GAMMAS0")
            .copied()
            .or_else(|| {
                model_params.get("NSUB").copied().and_then(|nsub| {
                    Self::xyce_derived_gammas0_from_nsub(nsub, self.xyce_oxide_thickness)
                })
            })
            .unwrap_or(0.5);
        let gammal0 = model_params.get("GAMMAL0").copied().unwrap_or(0.0);
        let lgammas = model_params.get("LGAMMAS").copied().unwrap_or(0.0);
        let wgammas = model_params.get("WGAMMAS").copied().unwrap_or(0.0);
        let lgammal = model_params.get("LGAMMAL").copied().unwrap_or(0.0);
        let wgammal = model_params.get("WGAMMAL").copied().unwrap_or(0.0);
        // N_DEV_VDMOS.C uses drawn L and the full parallel width here.
        let (dl, dw) = if self.xyce_level18 {
            (1.0 - l0 / length, 1.0 - w0 / self.xyce_width)
        } else {
            (1.0 - l0 / effective_length, 1.0 - w0 / width.max(1.0e-12))
        };
        self.xyce_gammas = gammas0 + lgammas * dl + wgammas * dw;
        self.xyce_gammal = gammal0 + lgammal * dl + wgammal * dw;

        if self.xyce_level18 && !model_params.contains_key("KP") {
            let mobility_cm2 = model_params
                .get("UO")
                .or_else(|| model_params.get("U0"))
                .copied();
            let tox = model_params.get("TOX").copied();
            if let (Some(mobility_cm2), Some(tox)) = (mobility_cm2, tox)
                && mobility_cm2.is_finite()
                && mobility_cm2 > 0.0
                && tox.is_finite()
                && tox > 0.0
                && width.is_finite()
                && width > 0.0
                && length.is_finite()
                && length > 0.0
            {
                const EPS_OX: Value = 3.453_133e-11;
                let mobility_m2 = mobility_cm2 * 1.0e-4;
                self.kp = mobility_m2 * EPS_OX / tox * (width / effective_length);
            }
        }

        self.parallel = multiplier;
        if multiplier > 0.0 {
            self.kp *= multiplier;
            self.cgs0 *= multiplier;
            self.cgd0 *= multiplier;
            // ngspice scales the CGDMIN/CGDMAX law by M as well
            // (`vdmosload.c`: `cgdmin = VDMOSm * VDMOScgdmin`).
            self.ngspice_cgd_min *= multiplier;
            self.ngspice_cgd_max *= multiplier;
            self.cds *= multiplier;
            if !self.xyce_level18 {
                self.cbs0 *= multiplier;
                self.cbd0 *= multiplier;
                self.d1_is *= multiplier;
                if self.d1_breakdown_from_ibv {
                    self.d1_ibv *= multiplier;
                }
                self.d1_isr *= multiplier;
                self.d1_ikf *= multiplier;
                self.d1_cjo *= multiplier;
                // `M` parallel devices put their series resistances in
                // parallel too: ngspice divides RD, RQ, RS, RG and the body
                // diode's RB by M (`vdmostemp.c`, `vdmosset.c`).
                self.drain_source_shunt *= multiplier;
                self.rq /= multiplier;
                self.d1_rs /= multiplier;
            }
            // M parallel devices put RD, RS and RG in parallel in every
            // simulator: QSPICE and LTspice show RG/M at M=2, ngspice divides
            // all three by M, and Xyce LEVEL=18 too (`drainCond =
            // numberParallel/RD`, `sourceCond`, `gateCond` alike). Xyce
            // leaves its body diode, drift resistance and RDS shunt per
            // device.
            // N_DEV_VDMOS.C::processParams uses RSH only for the external
            // series branches. UCCM retains the model's own RD and RS.
            let series = |resistance: Value, squares: &str| {
                if self.xyce_level18
                    && resistance == 0.0
                    && let Some(&sheet) = model_params.get("RSH")
                {
                    let count = instance_value(instance_params, squares).unwrap_or(1.0);
                    rspice_veriloga_runtime::arithmetic::product_ratio(
                        sheet, count, multiplier, 1.0,
                    )
                } else {
                    resistance / multiplier
                }
            };
            self.rd = series(self.rd, "NRD");
            self.rs = series(self.rs, "NRS");
            self.rg /= multiplier;
            self.is *= multiplier;
            // Xyce scales W by M, but keeps the diffusion geometry and
            // the length-dependent gate-bulk overlap per device.
            let copies = if self.xyce_level18 { 1.0 } else { multiplier };
            self.source_area = source_area * copies;
            self.drain_area = drain_area * copies;
            self.source_perimeter = source_perimeter * copies;
            self.drain_perimeter = drain_perimeter * copies;
            self.cgs_overlap *= width.max(0.0) * multiplier;
            self.cgd_overlap *= width.max(0.0) * multiplier;
            self.cgb_overlap *= effective_length.max(0.0) * copies;
        }

        self.capture_nominal_temperature_values();
        self
    }

    /// Set internal node IDs (called during circuit elaboration)
    pub fn set_internal_nodes(&mut self, drain_int: NodeId, source_int: NodeId) {
        self.drain_int = Some(drain_int);
        self.source_int = Some(source_int);
    }

    pub fn set_drain_drift_node(&mut self, drain_drift: NodeId) {
        self.drain_drift = Some(drain_drift);
    }

    /// Set the internal gate node behind `RG` (called during elaboration
    /// when the card's RG is positive).
    pub fn set_gate_internal_node(&mut self, gate_int: NodeId) {
        self.gate_int = Some(gate_int);
    }

    /// The gate the channel and the gate capacitances see: the internal
    /// gate behind RG when the card has one, otherwise the terminal.
    #[inline]
    pub fn gate_prime(&self) -> NodeId {
        self.gate_int.unwrap_or(self.gate)
    }

    /// `RG` is a branch from the gate terminal to the internal gate. QSPICE,
    /// LTspice, ngspice and Xyce all route the gate through it.
    #[inline]
    fn gate_resistance_enabled(&self) -> bool {
        self.rg.is_finite() && self.rg > 1e-12 && self.gate_prime() != self.gate
    }

    pub fn set_d1_prime_node(&mut self, d1_prime: NodeId) {
        self.d1_prime = Some(d1_prime);
    }

    pub fn set_temperature(
        &mut self,
        temperature_kelvin: Value,
        nominal_temperature_kelvin: Value,
    ) {
        if temperature_kelvin.is_finite() && temperature_kelvin > 0.0 {
            self.d1_temperature_kelvin = temperature_kelvin;
        }
        if nominal_temperature_kelvin.is_finite() && nominal_temperature_kelvin > 0.0 {
            self.d1_tnom_kelvin = nominal_temperature_kelvin;
        }

        let temperature = self.d1_temperature_kelvin;
        let nominal_temperature = self.d1_tnom_kelvin;
        let delta_temperature = temperature - nominal_temperature;
        let temperature_ratio = temperature / nominal_temperature;

        if self.xyce_level18 {
            let (threshold, surface) = self.silicon_temperature_shifts();
            self.phi = (self.nominal_phi + surface).max(1.0e-12);
            self.vth = self.nominal_vth
                + if let Some(kvt) = self.xyce_kvt {
                    -self.polarity() * kvt * delta_temperature
                } else {
                    threshold
                        + self.xyce_thermal_gamma * (self.phi.sqrt() - self.nominal_phi.sqrt())
                };
            self.xyce_surface_mobility =
                self.nominal_xyce_mobility / (temperature_ratio * temperature_ratio.sqrt());
            return;
        }

        self.kp = self.nominal_kp * temperature_ratio.powf(self.ngspice_mu);
        self.vth = self.nominal_vth + self.polarity() * self.ngspice_tcvth * delta_temperature;
        if self.silicon_threshold_drift {
            self.vth += self.silicon_temperature_shifts().0;
        }
        self.ngspice_ksubthres = self.nominal_ngspice_ksubthres
            * (1.0
                + self.ngspice_tksubthres1 * delta_temperature
                + self.ngspice_tksubthres2 * delta_temperature * delta_temperature);
        self.rd = if self.ngspice_texp0_given {
            self.nominal_rd * temperature_ratio.powf(self.ngspice_texp0)
        } else {
            self.nominal_rd
                * (1.0
                    + self.ngspice_trd1 * delta_temperature
                    + self.ngspice_trd2 * delta_temperature * delta_temperature)
        };
        self.rg = self.nominal_rg
            * (1.0
                + self.ngspice_trg1 * delta_temperature
                + self.ngspice_trg2 * delta_temperature * delta_temperature);
        self.rs = self.nominal_rs
            * (1.0
                + self.ngspice_trs1 * delta_temperature
                + self.ngspice_trs2 * delta_temperature * delta_temperature);
        let [trb1, trb2] = self.d1_trb;
        self.d1_rs = self.nominal_d1_rs
            * (1.0 + trb1 * delta_temperature + trb2 * delta_temperature * delta_temperature);
        self.rq = if self.ngspice_qs_given {
            self.nominal_rq * temperature_ratio.powf(self.ngspice_texp1)
        } else {
            self.nominal_rq
        };
    }

    /// Xyce derives PHI, GAMMAS0 and VTO from substrate doping only where
    /// omitted. Temperature drift still uses the physical substrate gamma.
    fn xyce_nominal_channel(&mut self, params: &std::collections::HashMap<String, Value>) {
        self.xyce_kvt = params
            .get("MDTEMP")
            .filter(|&&mode| mode != 0.0)
            .map(|_| params.get("KVT").copied().unwrap_or(0.0));
        let Some(&nsub) = params.get("NSUB") else {
            return;
        };
        let Some(gamma) = Self::xyce_derived_gammas0_from_nsub(nsub, self.xyce_oxide_thickness)
        else {
            return;
        };
        self.xyce_thermal_gamma = gamma;
        let tnom = params
            .get("TNOM")
            .copied()
            .map(crate::constants::celsius_to_kelvin)
            .unwrap_or(self.d1_tnom_kelvin);
        if !params.contains_key("PHI") {
            let vt = self.physical_constants.thermal_voltage(tnom);
            self.phi = (2.0 * vt * (nsub / 1.45e10).ln()).max(0.1);
        }
        if !params.contains_key("VTO") && !params.contains_key("VTH") {
            let p = self.polarity();
            let vfb = params.get("VFB").copied().unwrap_or_else(|| {
                let half_gap = 0.5 * Self::silicon_bandgap(tnom);
                let gate = params.get("TPG").copied().unwrap_or(1.0);
                let work_function = if gate == 0.0 {
                    -0.05 - half_gap
                } else {
                    -p * gate * half_gap
                };
                let charge = params.get("NSS").copied().unwrap_or(0.0)
                    * 1.0e4
                    * self.physical_constants.electron_charge;
                let cox = 3.9 * 8.854214871e-12 / self.xyce_oxide_thickness;
                work_function - p * 0.5 * self.phi - charge / cox
            });
            self.vth = p * vfb + gamma * self.phi.sqrt() + self.phi;
        }
    }

    fn silicon_bandgap(kelvin: Value) -> Value {
        1.16 - 7.02e-4 * kelvin * kelvin / (kelvin + 1108.0)
    }

    /// How far the threshold, positive where the gate must turn the channel
    /// on, moves from TNOM to the device's temperature: the drift of a
    /// Berkeley MOS1 with no body effect. The gate's work function moves with
    /// half the bandgap, and the surface potential scales with temperature
    /// around the intrinsic density.
    fn silicon_temperature_shifts(&self) -> (Value, Value) {
        let (temperature, nominal) = (self.d1_temperature_kelvin, self.d1_tnom_kelvin);
        let ratio = temperature / nominal;
        let vt = self.physical_constants.thermal_voltage(temperature);
        let (gap, nominal_gap) = (
            Self::silicon_bandgap(temperature),
            Self::silicon_bandgap(nominal),
        );
        let surface_potential_shift =
            (ratio - 1.0) * self.nominal_phi - 3.0 * vt * ratio.ln() + gap - ratio * nominal_gap;
        (
            0.5 * (self.polarity() * (nominal_gap - gap) + surface_potential_shift),
            surface_potential_shift,
        )
    }

    fn capture_nominal_temperature_values(&mut self) {
        self.nominal_vth = self.vth;
        self.nominal_kp = self.kp;
        self.nominal_phi = self.phi;
        self.nominal_xyce_mobility = self.xyce_surface_mobility;
        self.nominal_rd = self.rd;
        self.nominal_rs = self.rs;
        self.nominal_rg = self.rg;
        self.nominal_ngspice_ksubthres = self.ngspice_ksubthres;
        self.nominal_rq = self.rq;
        self.nominal_d1_rs = self.d1_rs;
    }

    pub fn set_bulk_node(&mut self, bulk: NodeId) {
        self.bulk = bulk;
    }

    /// Get polarity multiplier (+1 for N-channel, -1 for P-channel)
    #[inline]
    pub fn polarity(&self) -> Value {
        match self.vdmos_type {
            VdmosType::NVdmos => 1.0,
            VdmosType::PVdmos => -1.0,
        }
    }

    /// The polarity-normalized threshold: a positive `VTO` on a P-channel model
    /// is a depletion device, the mirror of an N-channel model's negative one.
    #[inline]
    fn normalized_threshold(&self, value: Value) -> Value {
        self.polarity() * value
    }

    /// Operating-point quantities cached by the last accepted update.
    pub fn op_values(&self) -> (Value, Value, Value, Value, Value, crate::op_label::OpLabel) {
        (
            self.id + self.shunt_current,
            self.prev_vgs,
            self.prev_vds,
            self.id_diode,
            self.power,
            Self::region_name(self.region),
        )
    }

    fn region_name(region: VdmosRegion) -> crate::op_label::OpLabel {
        match region {
            VdmosRegion::Cutoff => crate::op_label::OpLabel::CUTOFF,
            VdmosRegion::Triode => crate::op_label::OpLabel::TRIODE,
            VdmosRegion::Saturation => crate::op_label::OpLabel::SATURATION,
            VdmosRegion::BodyDiode => crate::op_label::OpLabel::BODY_DIODE,
        }
    }

    #[inline]
    fn dev_pnjlim(vnew: Value, vold: Value, vt: Value, vcrit: Value) -> (Value, bool) {
        if vnew > vcrit && (vnew - vold).abs() > 2.0 * vt {
            let limited = if vold > 0.0 {
                let arg = (vnew - vold) / vt;
                if arg > 0.0 {
                    vold + vt * (2.0 + (arg - 2.0).ln())
                } else {
                    vold - vt * (2.0 + (2.0 - arg).ln())
                }
            } else {
                vt * (vnew / vt).max(1.0).ln()
            };
            (limited, true)
        } else if vnew < 0.0 {
            let arg = if vold > 0.0 {
                -vold - 1.0
            } else {
                2.0 * vold - 1.0
            };
            (vnew.max(arg), vnew < arg)
        } else {
            (vnew, false)
        }
    }

    #[inline]
    fn body_junction_thermal_voltage(&self) -> Value {
        self.physical_constants
            .thermal_voltage(self.d1_temperature_kelvin.max(1.0e-12))
    }

    #[inline]
    fn body_junction_vcrit(&self, isat: Value) -> Value {
        let vt = self.body_junction_thermal_voltage();
        if !isat.is_finite() || isat <= 0.0 {
            return vt * 40.0;
        }

        let arg = (vt / ((2.0_f64).sqrt() * isat)).max(1.0);
        vt * arg.ln()
    }

    /// Xyce uses JS only when *both* areas are given. IS already includes
    /// M, while D1 is independent of the bulk junctions.
    fn xyce_bulk_reference_current(&self, area: Value) -> Value {
        if self.xyce_bulk_js > 0.0 && self.source_area > 0.0 && self.drain_area > 0.0 {
            self.xyce_bulk_js * (area * self.parallel)
        } else {
            self.is
        }
    }

    /// Xyce LEVEL=18's bulk saturation current at the device temperature:
    /// `IS*exp(-Eg(T)/Vt + Eg(TNOM)/Vt(TNOM))` with the silicon gap
    /// `1.16 - 7.02e-4*T^2/(T+1108)` (N_DEV_VDMOS.C, `tSatCur`).
    fn xyce_level18_bulk_saturation_current(&self, area: Value) -> Value {
        let temperature = self.d1_temperature_kelvin.max(1.0e-12);
        let nominal = self.d1_tnom_kelvin.max(1.0e-12);
        let vt = self.physical_constants.thermal_voltage(temperature);
        let vt_nominal = self.physical_constants.thermal_voltage(nominal);
        self.xyce_bulk_reference_current(area)
            * (Self::silicon_bandgap(nominal) / vt_nominal
                - Self::silicon_bandgap(temperature) / vt)
                .exp()
    }

    /// Xyce LEVEL=18's bulk-source and bulk-drain junctions (N_DEV_VDMOS.C,
    /// `cbs`/`cbd`): linear at `M*(IS*N2/Vt + GMIN)` in reverse, and forward
    /// `M*IS*(exp(N2*V/Vt) - 1)` with GMIN in the conductance alone, the
    /// exponent held at 100. `v` is the polarity-normalized bulk voltage;
    /// the instance setup has already scaled IS by M.
    fn xyce_level18_bulk_junction(&self, v: Value, area: Value) -> (Value, Value) {
        let vt = self.body_junction_thermal_voltage();
        let isat = self.xyce_level18_bulk_saturation_current(area);
        let gmin = self.parallel * self.junction_gmin;
        let n2 = self.xyce_bulk_n2;
        if v <= 0.0 {
            let conductance = isat * n2 / vt + gmin;
            (conductance * v, conductance)
        } else {
            let exponential = (n2 * v / vt).min(100.0).exp();
            (
                isat * (exponential - 1.0),
                isat * n2 * exponential / vt + gmin,
            )
        }
    }

    /// Xyce LEVEL=18's bulk junctions as branches from the bulk: to the
    /// source prime at `eval_vbs` and to the drain prime at `eval_vbs -
    /// eval_vds`, each with its current and conductance. A junction whose
    /// two nodes are one carries nothing.
    fn xyce_level18_bulk_branches(
        &self,
        eval_vbs: Value,
        eval_vds: Value,
    ) -> [Option<XyceBulkBranch>; 2] {
        if !self.xyce_level18 {
            return [None, None];
        }
        let b = self.bulk;
        let p = self.polarity();
        let branch = |node: NodeId, v: Value, area: Value| {
            (node != b).then(|| {
                let (current, conductance) = self.xyce_level18_bulk_junction(p * v, area);
                (b, node, p * current, conductance, v)
            })
        };
        [
            branch(
                self.source_int.unwrap_or(self.source),
                eval_vbs,
                self.source_area,
            ),
            branch(
                self.drain_int.unwrap_or(self.drain),
                eval_vbs - eval_vds,
                self.drain_area,
            ),
        ]
    }

    /// Whether each junction carries the current its previous linearization
    /// predicted, as ngspice's DIOconvTest asks of a diode: the body diode D1,
    /// and the bulk junctions a LEVEL=18 card loads beside it.
    ///
    /// An iterate past breakdown, or past the bias where an exponent is held,
    /// creeps back one thermal voltage per step. Beside a breakdown voltage of
    /// tens of volts that step is within RELTOL, so the voltage test alone
    /// accepts it while its current is wrong by orders of magnitude.
    fn junctions_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        let agrees = |law: &dyn Fn(Value) -> (Value, Value), old: Value, new: Value| {
            Self::follows_tangent(criteria, (old, law(old)), (new, law(new).0))
        };
        let p = self.polarity();
        let bs = |v| self.xyce_level18_bulk_junction(v, self.source_area);
        let bd = |v| self.xyce_level18_bulk_junction(v, self.drain_area);
        let conduction = self.body_conduction();
        let d1 = |v| conduction.at(v);
        let vbd = |vbs: Value, vds: Value| p * (vbs - vds);
        (!self.d1_current_enabled || agrees(&d1, self.d1_vd_prev, self.d1_vd))
            && (!self.xyce_level18
                || agrees(&bs, p * self.eval_vbs_prev, p * self.eval_vbs)
                    && agrees(
                        &bd,
                        vbd(self.eval_vbs_prev, self.eval_vds_prev),
                        vbd(self.eval_vbs, self.eval_vds),
                    ))
    }

    #[inline]
    fn source_body_vcrit(&self) -> Value {
        self.body_junction_vcrit(self.xyce_bulk_reference_current(self.source_area) / self.parallel)
    }

    #[inline]
    fn drain_body_vcrit(&self) -> Value {
        self.body_junction_vcrit(self.xyce_bulk_reference_current(self.drain_area) / self.parallel)
    }

    #[inline]
    fn limited_branch_voltages_for_eval(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value, Value, bool) {
        // vdmosload.c:116 reaches `vgs = vds = delTemp = 0` on MODEINITJCT
        // whenever the instance carries the OFF keyword, in every compatibility
        // mode, and that state is an explicit device bias rather than a history
        // handed to fetlim/limvds. Hold it until Newton moves the terminals so
        // the first stamped linearization is the cut-off device the deck asked
        // for; that is the whole lever OFF has on which branch of a bistable
        // operating point the solve settles into. The limiter below never
        // selects the startup state, so this arm sits ahead of it.
        if self.initial_off && self.initial_off_seed_pending {
            return (0.0, 0.0, 0.0, false);
        }
        // Both dialects limit the channel as vdmosload.c:247-266 does:
        // DEVfetlim on vgs (vgd in reverse mode) and DEVlimvds on vds, against
        // the previous iterate. Only Xyce LEVEL=18 has a bulk junction here;
        // an ngspice card's body diode is D1, limited on its own.
        if !self.voltage_limiting
            || !self.has_branch_history
            || !self.eval_vgs_prev.is_finite()
            || !self.eval_vds_prev.is_finite()
            || !self.eval_vbs_prev.is_finite()
        {
            return (vgs, vds, vbs, false);
        }

        let p = self.polarity();
        let mut vgs_m = p * vgs;
        let mut vds_m = p * vds;
        let mut vbs_m = p * vbs;
        let old_vgs_m = p * self.eval_vgs_prev;
        let old_vds_m = p * self.eval_vds_prev;
        let old_vbs_m = p * self.eval_vbs_prev;
        let mut vbd_m = vbs_m - vds_m;
        let vgd_initial_m = vgs_m - vds_m;
        let old_vgd_m = old_vgs_m - old_vds_m;
        let von_m = if self.xyce_level18 {
            self.xyce_level18_von(old_vbs_m)
        } else {
            self.vth
        };

        if old_vds_m >= 0.0 {
            let limited = dev_fetlim(vgs_m, old_vgs_m, von_m);
            // `vgs - (vgs - vds)` is `vds` only to the rounding of `vgs`: a
            // gate at kilovolts would never count as unlimited.
            if limited != vgs_m {
                vgs_m = limited;
                vds_m = vgs_m - vgd_initial_m;
            }
            vds_m = dev_limvds(vds_m, old_vds_m);
        } else {
            let vgd_m = dev_fetlim(vgd_initial_m, old_vgd_m, von_m);
            if vgd_m != vgd_initial_m {
                vds_m = vgs_m - vgd_m;
            }
            let limited = -dev_limvds(-vds_m, -old_vds_m);
            if vgd_m != vgd_initial_m || limited != vds_m {
                vds_m = limited;
                vgs_m = vgd_m + vds_m;
            }
        }

        let vt = self.body_junction_thermal_voltage();
        let pnjlim_limited;
        if !self.xyce_level18 {
            pnjlim_limited = false;
        } else if vds_m >= 0.0 {
            let limited;
            (limited, pnjlim_limited) =
                Self::dev_pnjlim(vbs_m, old_vbs_m, vt, self.source_body_vcrit());
            vbs_m = limited;
        } else {
            let old_vbd_m = old_vbs_m - old_vds_m;
            let limited;
            (limited, pnjlim_limited) =
                Self::dev_pnjlim(vbd_m, old_vbd_m, vt, self.drain_body_vcrit());
            vbd_m = limited;
            vbs_m = vbd_m + vds_m;
        }

        let eval_vgs = p * vgs_m;
        let eval_vds = p * vds_m;
        let eval_vbs = p * vbs_m;
        let limited = pnjlim_limited
            || (eval_vgs - vgs).abs() > 1.0e-12
            || (eval_vds - vds).abs() > 1.0e-12
            || (eval_vbs - vbs).abs() > 1.0e-12;
        (eval_vgs, eval_vds, eval_vbs, limited)
    }

    fn xyce_derived_gammas0_from_nsub(nsub_cm3: Value, oxide_thickness: Value) -> Option<Value> {
        const CONST_Q: Value = PhysicalConstants::XYCE_7_10.electron_charge;
        const EPS0: Value = 8.854_214_871e-12;
        const EPS_SI_REL: Value = 11.70;
        const EPS_OX_REL: Value = 3.9;
        const MIN_NSUB_M3: Value = 1.45e16;

        if !nsub_cm3.is_finite() || !oxide_thickness.is_finite() || oxide_thickness <= 0.0 {
            return None;
        }
        let nsub_m3 = nsub_cm3 * 1.0e6;
        if nsub_m3 <= MIN_NSUB_M3 {
            return None;
        }

        let oxide_cap_factor = EPS_OX_REL * EPS0 / oxide_thickness;
        Some((2.0 * EPS_SI_REL * EPS0 * CONST_Q * nsub_m3).sqrt() / oxide_cap_factor)
    }

    #[inline]
    fn xyce_drift_enabled(&self) -> bool {
        self.xyce_level18 && (self.xyce_drift_param_a > 0.0 || self.xyce_drift_param_b > 0.0)
    }

    #[inline]
    fn drain_drift_node(&self) -> NodeId {
        if self.xyce_drift_enabled() {
            self.drain_drift
                .unwrap_or_else(|| self.drain_int.unwrap_or(self.drain))
        } else {
            self.drain
        }
    }

    #[inline]
    fn uses_topological_drift(&self) -> bool {
        self.xyce_drift_enabled() && self.drain_drift_node() != self.drain
    }

    #[inline]
    fn xyce_drift_current_and_conductance(&self, vdrop: Value) -> (Value, Value) {
        let resistance =
            (self.xyce_drift_param_a + self.xyce_drift_param_b * vdrop.abs()).max(1.0e-30);
        let conductance = 1.0 / resistance;
        let current = conductance * vdrop;
        let d_abs = if vdrop > 0.0 {
            1.0
        } else if vdrop < 0.0 {
            -1.0
        } else {
            0.0
        };
        let derivative =
            conductance - vdrop * conductance * conductance * self.xyce_drift_param_b * d_abs;
        (current, derivative.max(1.0e-12))
    }

    /// Whether the card selects ngspice's quasi-saturation model: an
    /// ngspice/LTspice `VDMOS` card naming both `RQ` and `VQ`
    /// (`vdmosset.c`, `VDMOSqsGiven`). ngspice ignores either one alone.
    #[inline]
    fn uses_ngspice_quasi_saturation(&self) -> bool {
        self.ngspice_qs_given && !self.xyce_level18
    }

    /// Conductance of the series drain resistor at `voltages`.
    ///
    /// Without quasi-saturation it is `1/RD`. With it, ngspice makes the
    /// drift resistance depend on the external drain-source voltage in
    /// forward mode (`vdmosload.c`, after D'Alessandro, Frisina and Rinaldi):
    /// `rd = RD + RQ·vds/(vds + |VQ|)`, with `1/RD` again in reverse mode or
    /// where that law leaves no positive resistance. The resistor's thermal
    /// noise uses its value at the solution.
    ///
    /// ngspice takes the mode from the channel, inside the series resistances.
    /// A gate that is discharged fast can hold the channel reversed while the
    /// external voltage is still positive, and the resistance would jump as
    /// the channel turns forward: a time step that ends inside the jump has no
    /// solution. The external voltage's own sign decides here, where the added
    /// part is zero. An operating point has both signs alike.
    /// ngspice also adds `GMIN` here; beside a conductance of at least
    /// `1/(RD + RQ)` that is a relative change below 1e-9 for any drain
    /// resistance under 1 kΩ, and it is left out.
    fn drain_conductance_at(&self, voltages: &[Value]) -> Value {
        let vds = self.polarity() * self.external_drain_source_voltage(voltages);
        if self.uses_ngspice_quasi_saturation() && vds > 0.0 {
            let rd = self.rd + self.rq * (vds / (vds + self.vq.abs()));
            if rd > 0.0 {
                return 1.0 / rd;
            }
        }
        1.0 / self.rd
    }

    /// How the current through the series drain resistor changes with the
    /// external drain-source voltage while its own drop, `drop`, stays: the
    /// part [`Self::drain_conductance_at`] adds under quasi-saturation, where
    /// the resistance itself grows with that voltage. ngspice re-evaluates the
    /// resistance at every load and stamps it as a plain conductance. The
    /// operating point it converges to is the same, but its small-signal
    /// output conductance is too high: at `RQ=2 VQ=1` it is 0.733 S where the
    /// slope of its own DC curve is 0.461 S.
    fn drift_resistance_transconductance(&self, voltages: &[Value], drop: Value) -> Value {
        let vds = self.polarity() * self.external_drain_source_voltage(voltages);
        if !(self.differentiates_drift_resistance
            && self.uses_ngspice_quasi_saturation()
            && vds > 0.0)
        {
            return 0.0;
        }
        let reach = vds + self.vq.abs();
        if self.rd + self.rq * (vds / reach) <= 0.0 {
            return 0.0;
        }
        let conductance = self.drain_conductance_at(voltages);
        -self.polarity() * drop * conductance * conductance * self.rq * self.vq.abs()
            / (reach * reach)
    }

    fn external_drain_source_voltage(&self, voltages: &[Value]) -> Value {
        let voltage = |node: NodeId| {
            if node == 0 {
                0.0
            } else {
                voltages.get(node - 1).copied().unwrap_or(Value::NAN)
            }
        };
        voltage(self.drain) - voltage(self.source)
    }

    /// What ngspice's VDMOS noise (`vdmos/vdmosnoi.c`) is evaluated from at
    /// `solution`: the series drain and source resistors where the builder
    /// put them on internal nodes, and the channel's internal terminal pair
    /// with the transconductance and drain current the small-signal stamp
    /// uses there.
    #[doc(hidden)]
    pub fn noise_operating_point(&self, solution: &[Value]) -> VdmosNoiseOperatingPoint {
        let voltage = |node: NodeId| {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(Value::NAN)
            }
        };
        let drain_prime = self.drain_int.unwrap_or(self.drain);
        let drain_drift = self.drain_drift_node();
        let source_prime = self.source_int.unwrap_or(self.source);
        let vsi = voltage(source_prime);
        let vds = voltage(drain_prime) - vsi;
        let (drain_current, _, transconductance, _, _, _) = self.linearized_operating_point(
            voltage(self.gate_prime()) - vsi,
            vds,
            voltage(self.bulk) - vsi,
        );
        // `vdmosnoi.c` takes RD's thermal noise from the drain conductance
        // the last load left, which under quasi-saturation is bias-dependent.
        let d1_node = self.d1_prime_node();
        VdmosNoiseOperatingPoint {
            drain_resistor: (self.rd > 1e-12 && drain_prime != drain_drift).then(|| {
                (
                    drain_drift,
                    drain_prime,
                    1.0 / self.drain_conductance_at(solution),
                )
            }),
            source_resistor: (self.rs > 1e-12 && source_prime != self.source).then_some((
                self.source,
                source_prime,
                self.rs,
            )),
            gate_resistor: self.gate_resistance_enabled().then_some((
                self.gate,
                self.gate_prime(),
                self.rg,
            )),
            body_diode_resistor: (self.d1_series_resistance_enabled() && d1_node != self.source)
                .then_some((d1_node, self.source, self.d1_rs)),
            body_diode_junction: (self.body_diode_shot_noise && self.d1_current_enabled).then(
                || {
                    let junction = self.d1_junction_voltage_at(solution);
                    let (current, _) = self.d1_current_and_conductance(junction);
                    (self.drain, d1_node, current)
                },
            ),
            channel: (drain_prime, source_prime),
            transconductance,
            drain_current,
            flicker_multiplicity: if self.flicker_per_channel {
                self.parallel
            } else {
                1.0
            },
        }
    }

    #[inline]
    fn linearized_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, VdmosRegion, Value, Value, Value, Value) {
        if let Some(linearization) = self.xyce_level18_linearization(vgs, vds, vbs) {
            let id_eq = linearization.id
                - linearization.gm * vgs
                - linearization.gds * vds
                - linearization.gmb * vbs;
            return (
                linearization.id,
                linearization.region,
                linearization.gm,
                linearization.gds,
                linearization.gmb,
                id_eq,
            );
        }

        let (id, region, [gm, gds, gmb]) = if self.xyce_level18 {
            let (id, region) = self.calculate_id_with_body(vgs, vds, vbs);
            (id, region, self.channel_slopes(vgs, vds, vbs))
        } else {
            let ([id, gm, gds], region) = self.channel(vgs, vds);
            (id, region, [gm, self.floored_drain_slope(gds), 0.0])
        };
        let id_eq = id - gm * vgs - gds * vds - gmb * vbs;
        (id, region, gm, gds, gmb, id_eq)
    }

    fn xyce_level18_linearization(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> Option<VdmosLinearization> {
        if !self.xyce_level18 {
            return None;
        }

        if self.xyce_drift_enabled() && !self.uses_topological_drift() {
            return None;
        }

        let p = self.polarity();
        let vgs_eff = p * vgs;
        let vds_eff = p * vds;
        let vbs_eff = p * vbs;

        if vds_eff >= 0.0 {
            let forward = self.xyce_level18_forward_linearization(vgs_eff, vds_eff, vbs_eff);
            Some(VdmosLinearization {
                id: p * forward.id,
                region: forward.region,
                gm: forward.gm,
                gds: forward.gds,
                gmb: forward.gmb,
            })
        } else {
            let forward = self.xyce_level18_forward_linearization(
                vgs_eff - vds_eff,
                -vds_eff,
                vbs_eff - vds_eff,
            );
            Some(VdmosLinearization {
                id: -p * forward.id,
                region: forward.region,
                gm: -forward.gm,
                gds: forward.gm + forward.gds + forward.gmb,
                gmb: -forward.gmb,
            })
        }
    }

    fn xyce_level18_forward_linearization(
        &self,
        xvgs: Value,
        xvdds: Value,
        xvbs: Value,
    ) -> VdmosLinearization {
        const CONST_Q: Value = PhysicalConstants::XYCE_7_10.electron_charge;
        const CONST_EPS_OX: Value = 3.453_133e-11;
        const EXP_LIMIT: Value = 150.0;

        let zero = VdmosLinearization {
            id: 0.0,
            region: VdmosRegion::Cutoff,
            gm: 0.0,
            gds: 0.0,
            gmb: 0.0,
        };

        let vt = self.body_junction_thermal_voltage();
        let eta = self.xyce_eta.max(1.0e-12);
        let etavt = eta * vt;
        let tox = self.xyce_oxide_thickness.max(1.0e-12);
        let length = self.xyce_length.max(1.0e-12);
        let width = self.xyce_width.max(0.0);
        let surface_mobility = self.xyce_surface_mobility.max(1.0e-12);
        let vsigma = self.xyce_vsigma.max(1.0e-12);
        if width <= 0.0 {
            return zero;
        }

        let (von, dvonvbs) = self.xyce_level18_von_and_derivative(xvbs);
        let vgt0 = xvgs - von;
        let raw_dibl_exp = (vgt0 - self.xyce_vsigmat) / vsigma;
        let dibl_exp = raw_dibl_exp.clamp(-EXP_LIMIT, EXP_LIMIT);
        let a = dibl_exp.exp();
        let da_dvgt0 = if raw_dibl_exp.abs() <= EXP_LIMIT {
            a / vsigma
        } else {
            0.0
        };
        let one_plus_a = 1.0 + a;
        let sigma = self.xyce_sigma0 / one_plus_a;
        let vgt = vgt0 + sigma * xvdds;
        let b = 0.5 * vgt / vt - 1.0;
        let q = (self.xyce_delta * self.xyce_delta + b * b).sqrt();
        let vgte = vt * (2.0 + b + q);
        let u_raw = 1.0 + self.xyce_theta * (vgte + 2.0 * von) / tox;
        let u = u_raw.max(1.0e-12);
        let mobility = surface_mobility / u;

        let x = vgt / etavt;
        let n0 = CONST_EPS_OX * eta * vt / (2.0 * CONST_Q * tox);
        let ns = if x > 50.0 {
            n0 * 2.0 * x
        } else if x < -30.0 {
            n0 * x.exp()
        } else {
            2.0 * n0 * (1.0 + 0.5 * x.exp()).ln()
        };

        if ns < 1.0e-38 {
            return zero;
        }

        let gchi0 = CONST_Q * width / length;
        let gchi = gchi0 * mobility * ns;
        let rt = (self.xyce_uccm_rs + self.xyce_uccm_rd).max(0.0);
        let gch_denom = 1.0 + gchi * rt;
        if gch_denom <= 0.0 {
            return zero;
        }
        let gch = gchi / gch_denom;
        if gch <= 1.0e-30 {
            return zero;
        }

        let vl = self.xyce_max_drift_velocity.max(1.0e-12) * length / surface_mobility;
        let vl2 = vl * vl;
        let source_resistance = self.xyce_uccm_rs.max(0.0);
        let d = (1.0 + 2.0 * gchi * source_resistance + vgte * vgte / vl2).sqrt();
        let h = 1.0 + gchi * source_resistance + d;
        let isat = gchi * vgte / h;
        let vsate = isat / gch;
        if isat <= 1.0e-30 || vsate <= 1.0e-30 {
            return zero;
        }

        let y = xvdds / vsate;
        let tanh_y = if y.abs() > EXP_LIMIT {
            y.signum()
        } else {
            y.tanh()
        };
        let z = if y.abs() > EXP_LIMIT {
            0.0
        } else {
            let cosh_y = y.cosh();
            1.0 / (cosh_y * cosh_y)
        };
        let lambda_factor = 1.0 + self.lambda * xvdds;
        let id = isat * lambda_factor * tanh_y;

        let dvgtedvgt = if q > 1.0e-30 {
            0.5 * (1.0 + b / q)
        } else {
            0.5
        };
        let dnsdvgt = if x > 50.0 {
            2.0 * n0 / etavt
        } else if x < -30.0 {
            n0 * x.exp() / etavt
        } else {
            n0 / (etavt * ((-x).exp() + 0.5))
        };
        let dmudvgte = if u_raw > 1.0e-12 {
            -surface_mobility * self.xyce_theta / (tox * u * u)
        } else {
            0.0
        };

        let d_sigma_dvgt0 = -self.xyce_sigma0 * da_dvgt0 / (one_plus_a * one_plus_a);
        let dvgtdvds = sigma;
        let dvgtdvgs = 1.0 + xvdds * d_sigma_dvgt0;
        let dvgtdvbs = -dvonvbs * dvgtdvgs;

        let dnsdvds = dnsdvgt * dvgtdvds;
        let dnsdvgs = dnsdvgt * dvgtdvgs;
        let dnsdvbs = dnsdvgt * dvgtdvbs;
        let dmudvds = dmudvgte * dvgtedvgt * dvgtdvds;
        let dmudvgs = dmudvgte * dvgtedvgt * dvgtdvgs;
        let dmudvbs = dmudvgte * dvgtedvgt * dvgtdvbs + 2.0 * dmudvgte * dvonvbs;

        let dgchidvds = gchi0 * (mobility * dnsdvds + ns * dmudvds);
        let dgchidvgs = gchi0 * (mobility * dnsdvgs + ns * dmudvgs);
        let dgchidvbs = gchi0 * (mobility * dnsdvbs + ns * dmudvbs);

        let disatvgte = gchi / h - gchi * vgte * vgte / vl2 / (d * h * h);
        let disatgchi = vgte / h - gchi * vgte * source_resistance * (1.0 + 1.0 / d) / (h * h);

        let disatdvds = disatvgte * dvgtedvgt * dvgtdvds + disatgchi * dgchidvds;
        let disatdvgs = disatvgte * dvgtedvgt * dvgtdvgs + disatgchi * dgchidvgs;
        let disatdvbs = disatvgte * dvgtedvgt * dvgtdvbs + disatgchi * dgchidvbs;

        let dichoodgch = lambda_factor * xvdds * z;
        let dichooisat = lambda_factor * (tanh_y - gch * xvdds * z / isat);
        let delgchgchi = 1.0 / (gch_denom * gch_denom);

        let gds = dichooisat * disatdvds
            + (dichoodgch * delgchgchi) * dgchidvds
            + isat * self.lambda * tanh_y
            + lambda_factor * gch * z;
        let gm = dichooisat * disatdvgs + (dichoodgch * delgchgchi) * dgchidvgs;
        let gmb = dichooisat * disatdvbs + (dichoodgch * delgchgchi) * dgchidvbs;

        let region = if vgt0 <= 0.0 {
            VdmosRegion::Cutoff
        } else if xvdds < vsate {
            VdmosRegion::Triode
        } else {
            VdmosRegion::Saturation
        };

        VdmosLinearization {
            id,
            region,
            gm,
            gds: gds.max(1.0e-12),
            gmb,
        }
    }

    fn xyce_level18_von(&self, vbs_eff: Value) -> Value {
        self.xyce_level18_von_and_derivative(vbs_eff).0
    }

    fn xyce_level18_von_and_derivative(&self, vbs_eff: Value) -> (Value, Value) {
        let phi = self.phi.max(1.0e-12);
        let phi_min_vbs = phi - vbs_eff;
        let (sarg, dsarg_dvbs) = if phi_min_vbs > 0.0 {
            let root = phi_min_vbs.sqrt();
            (root, -0.5 / root)
        } else {
            (0.0, 0.0)
        };
        let vtoo = self.vth + self.xyce_gammal * phi - self.xyce_gammas * phi.sqrt();
        // UCCMcvon holds the threshold beyond the body-effect limit.
        if self.xyce_gammal != 0.0 {
            let limit = (self.xyce_gammas / (2.0 * self.xyce_gammal)).powi(2);
            if vtoo - vbs_eff > limit {
                return (vtoo + self.xyce_gammal * limit, 0.0);
            }
        }
        (
            vtoo + self.xyce_gammas * sarg - self.xyce_gammal * phi_min_vbs,
            self.xyce_gammas * dsarg_dvbs + self.xyce_gammal,
        )
    }

    fn calculate_id_xyce_level18(
        &self,
        vgs_eff: Value,
        vds_eff: Value,
        vbs_eff: Value,
    ) -> (Value, VdmosRegion) {
        let (xvgs, xvdds, xvbs, mode) = if vds_eff >= 0.0 {
            (vgs_eff, vds_eff, vbs_eff, 1.0)
        } else {
            (vgs_eff - vds_eff, -vds_eff, vbs_eff - vds_eff, -1.0)
        };

        let (id, region) = if self.uses_topological_drift() {
            self.calculate_id_xyce_level18_forward(xvgs, xvdds, xvbs)
        } else {
            self.calculate_id_xyce_level18_with_drift(xvgs, xvdds, xvbs)
        };
        (mode * id, region)
    }

    fn calculate_id_xyce_level18_with_drift(
        &self,
        xvgs: Value,
        xvdds: Value,
        xvbs: Value,
    ) -> (Value, VdmosRegion) {
        let drift_a = self.xyce_drift_param_a.max(0.0);
        let drift_b = self.xyce_drift_param_b.max(0.0);
        if xvdds <= 0.0 || (drift_a == 0.0 && drift_b == 0.0) {
            return self.calculate_id_xyce_level18_forward(xvgs, xvdds, xvbs);
        }

        let (intrinsic_id, intrinsic_region) =
            self.calculate_id_xyce_level18_forward(xvgs, xvdds, xvbs);
        if intrinsic_id <= 0.0 {
            return (intrinsic_id, intrinsic_region);
        }

        let resistor_limited = xvdds / (drift_a + drift_b * xvdds).max(1.0e-30);
        let mut lo = 0.0;
        let mut hi = intrinsic_id.min(resistor_limited).max(0.0);
        if hi <= 0.0 {
            return (0.0, VdmosRegion::Cutoff);
        }

        let current_to_channel_vds = |current: Value| -> Value {
            let denominator = (1.0 - drift_b * current).max(1.0e-12);
            let drift_drop = current * drift_a / denominator;
            (xvdds - drift_drop).max(0.0)
        };

        for _ in 0..80 {
            let mid = 0.5 * (lo + hi);
            let channel_vds = current_to_channel_vds(mid);
            let (channel_id, _) = self.calculate_id_xyce_level18_forward(xvgs, channel_vds, xvbs);
            if mid <= channel_id {
                lo = mid;
            } else {
                hi = mid;
            }
        }

        let id = 0.5 * (lo + hi);
        let channel_vds = current_to_channel_vds(id);
        let (_, region) = self.calculate_id_xyce_level18_forward(xvgs, channel_vds, xvbs);
        (id, region)
    }

    fn calculate_id_xyce_level18_forward(
        &self,
        xvgs: Value,
        xvdds: Value,
        xvbs: Value,
    ) -> (Value, VdmosRegion) {
        const CONST_Q: Value = PhysicalConstants::XYCE_7_10.electron_charge;
        const CONST_EPS_OX: Value = 3.453_133e-11;
        const EXP_LIMIT: Value = 150.0;

        let vt = self.body_junction_thermal_voltage();
        let eta = self.xyce_eta.max(1.0e-12);
        let etavt = eta * vt;
        let tox = self.xyce_oxide_thickness.max(1.0e-12);
        let length = self.xyce_length.max(1.0e-12);
        let width = self.xyce_width.max(0.0);
        let surface_mobility = self.xyce_surface_mobility.max(1.0e-12);
        let vsigma = self.xyce_vsigma.max(1.0e-12);

        let von = self.xyce_level18_von(xvbs);
        let vgt0 = xvgs - von;
        let dibl_exp = ((vgt0 - self.xyce_vsigmat) / vsigma).clamp(-EXP_LIMIT, EXP_LIMIT);
        let sigma = self.xyce_sigma0 / (1.0 + dibl_exp.exp());
        let vgt = vgt0 + sigma * xvdds;
        let b = 0.5 * vgt / vt - 1.0;
        let q = (self.xyce_delta * self.xyce_delta + b * b).sqrt();
        let vgte = vt * (2.0 + b + q);
        let mobility_denom = (1.0 + self.xyce_theta * (vgte + 2.0 * von) / tox).max(1.0e-12);
        let mobility = surface_mobility / mobility_denom;

        let x = vgt / etavt;
        let n0 = CONST_EPS_OX * eta * vt / (2.0 * CONST_Q * tox);
        let ns = if x > 50.0 {
            n0 * 2.0 * x
        } else if x < -30.0 {
            n0 * x.exp()
        } else {
            2.0 * n0 * (1.0 + 0.5 * x.exp()).ln()
        };

        if ns < 1.0e-38 || width <= 0.0 {
            return (0.0, VdmosRegion::Cutoff);
        }

        let gchi0 = CONST_Q * width / length;
        let gchi = gchi0 * mobility * ns;
        let rt = (self.xyce_uccm_rs + self.xyce_uccm_rd).max(0.0);
        let gch_denom = 1.0 + gchi * rt;
        if gch_denom <= 0.0 {
            return (0.0, VdmosRegion::Cutoff);
        }
        let gch = gchi / gch_denom;
        if gch <= 1.0e-30 {
            return (0.0, VdmosRegion::Cutoff);
        }

        let vl = self.xyce_max_drift_velocity.max(1.0e-12) * length / surface_mobility;
        let vl2 = vl * vl;
        let source_resistance = self.xyce_uccm_rs.max(0.0);
        let d = (1.0 + 2.0 * gchi * source_resistance + vgte * vgte / vl2).sqrt();
        let h = 1.0 + gchi * source_resistance + d;
        let isat = gchi * vgte / h;
        let vsate = isat / gch;
        if vsate <= 1.0e-30 {
            return (0.0, VdmosRegion::Cutoff);
        }

        let y = xvdds / vsate;
        let tanh_y = if y.abs() > EXP_LIMIT {
            y.signum()
        } else {
            y.tanh()
        };
        let id = isat * (1.0 + self.lambda * xvdds) * tanh_y;

        let region = if vgt0 <= 0.0 {
            VdmosRegion::Cutoff
        } else if xvdds < vsate {
            VdmosRegion::Triode
        } else {
            VdmosRegion::Saturation
        };

        (id, region)
    }

    /// Calculate drain current and region for given terminal voltages
    pub fn calculate_id(&self, vgs: Value, vds: Value) -> (Value, VdmosRegion) {
        self.calculate_id_with_body(vgs, vds, 0.0)
    }

    /// The current of the channel in forward mode and its slopes against `vgs`
    /// and `vds`, all polarity normalized.
    #[inline]
    fn forward_channel(&self, vgs: Value, vds: Value) -> ([Value; 3], VdmosRegion) {
        let raw_overdrive = vgs - self.vth;
        let vdsat = raw_overdrive.max(0.0);
        let slope = self.ngspice_ksubthres.max(1.0e-12);
        let scaled_overdrive = (raw_overdrive - self.ngspice_subshift) / slope;
        // The overdrive, and how it rises with `vgs`.
        let (overdrive, rise) = if scaled_overdrive > 40.0 {
            (raw_overdrive - self.ngspice_subshift, 1.0)
        } else {
            let exponential = scaled_overdrive.exp();
            if scaled_overdrive < -40.0 {
                (slope * exponential, exponential)
            } else {
                (
                    slope * exponential.ln_1p(),
                    exponential / (1.0 + exponential),
                )
            }
        };
        let triode_factor = self.mtriode.max(1.0e-12);
        let scaled_vds = vds * triode_factor;
        let mobility_denominator = (1.0 + self.ngspice_theta * vdsat).max(1.0e-12);
        let beta = self.kp * (1.0 + self.lambda * vds) / mobility_denominator;
        let beta_by_vds = self.kp * self.lambda / mobility_denominator;
        let beta_by_vgs = if vdsat > 0.0 && mobility_denominator > 1.0e-12 {
            -beta * self.ngspice_theta / mobility_denominator
        } else {
            0.0
        };

        // Quasi-saturation does not reduce the channel current here: ngspice
        // models it as the bias-dependent drain resistance that
        // `drain_conductance_at` stamps.
        let (current, shape, [by_overdrive, by_vds], region) = if overdrive <= scaled_vds {
            (
                0.5 * beta * overdrive * overdrive,
                0.5 * overdrive * overdrive,
                [overdrive, 0.0],
                VdmosRegion::Saturation,
            )
        } else {
            let mean = overdrive - 0.5 * scaled_vds;
            (
                beta * scaled_vds * mean,
                scaled_vds * mean,
                [scaled_vds, triode_factor * (overdrive - scaled_vds)],
                VdmosRegion::Triode,
            )
        };
        (
            [
                current,
                beta * by_overdrive * rise + beta_by_vgs * shape,
                beta * by_vds + beta_by_vds * shape,
            ],
            if raw_overdrive <= 0.0 {
                VdmosRegion::Cutoff
            } else {
                region
            },
        )
    }

    /// The channel's current and its slopes against `vgs` and `vds`, on every
    /// card but Xyce's LEVEL=18. The bulk takes no part in it.
    fn channel(&self, vgs: Value, vds: Value) -> ([Value; 3], VdmosRegion) {
        let p = self.polarity();
        let vgs_eff = p * vgs;
        let vds_eff = p * vds;

        // Check for body diode conduction (reverse Vds)
        if vds_eff < -0.3 && !self.d1_current_enabled {
            // Body diode conducting
            let nvt = self.n * self.body_junction_thermal_voltage();
            let exponential = (-vds_eff / nvt).exp();
            return (
                [
                    p * (-(self.is * (exponential - 1.0))),
                    0.0,
                    self.is * exponential / nvt,
                ],
                VdmosRegion::BodyDiode,
            );
        }

        if vds_eff >= 0.0 {
            let ([current, by_vgs, by_vds], region) = self.forward_channel(vgs_eff, vds_eff);
            ([p * current, by_vgs, by_vds], region)
        } else {
            // ngspice evaluates reverse mode by exchanging drain and source;
            // VGD = VGS - VDS is then the controlling gate voltage.
            let ([current, by_vgd, by_vsd], region) =
                self.forward_channel(vgs_eff - vds_eff, -vds_eff);
            ([-p * current, -by_vgd, by_vgd + by_vsd], region)
        }
    }

    fn calculate_id_with_body(&self, vgs: Value, vds: Value, vbs: Value) -> (Value, VdmosRegion) {
        let p = self.polarity();
        let vgs_eff = p * vgs;
        let vds_eff = p * vds;
        let vbs_eff = p * vbs;

        if self.xyce_level18 {
            let (channel_id, region) = self.calculate_id_xyce_level18(vgs_eff, vds_eff, vbs_eff);
            return (p * channel_id, region);
        }
        let ([current, ..], region) = self.channel(vgs, vds);
        (current, region)
    }

    /// The channel's slopes against `vgs`, `vds` and `vbs`. An off channel
    /// reads its own in the ngspice and default dialects: neither ngspice-46
    /// nor QSPICE floors it. ngspice loads GMIN across the body diode instead,
    /// and QSPICE a leak from drain to source. A card that loads no GMIN, as in
    /// the Xyce dialect, keeps a 1e-12 S floor against `vds` so that an off
    /// channel cannot leave its drain floating.
    fn channel_slopes(&self, vgs: Value, vds: Value, vbs: Value) -> [Value; 3] {
        if let Some(linearization) = self.xyce_level18_linearization(vgs, vds, vbs) {
            return [linearization.gm, linearization.gds, linearization.gmb];
        }
        if !self.xyce_level18 {
            let ([_, gm, gds], _) = self.channel(vgs, vds);
            return [gm, self.floored_drain_slope(gds), 0.0];
        }

        // LEVEL=18 with its drift inside the channel's equation has no
        // derivative of its own.
        let delta = 1e-6;
        let slope = |step: [Value; 3]| {
            let current = |sign: Value| {
                let [vgs, vds, vbs] = [
                    vgs + sign * step[0],
                    vds + sign * step[1],
                    vbs + sign * step[2],
                ];
                self.calculate_id_with_body(vgs, vds, vbs).0
            };
            (current(1.0) - current(-1.0)) / (2.0 * delta)
        };
        [
            slope([delta, 0.0, 0.0]),
            self.floored_drain_slope(slope([0.0, delta, 0.0])),
            slope([0.0, 0.0, delta]),
        ]
    }

    #[inline]
    fn floored_drain_slope(&self, gds: Value) -> Value {
        if self.gmin_loading == VdmosGminLoading::None {
            gds.max(1e-12)
        } else {
            gds
        }
    }

    /// Calculate transconductance gm = dId/dVgs
    pub fn gm(&self, vgs: Value, vds: Value, vbs: Value) -> Value {
        self.channel_slopes(vgs, vds, vbs)[0]
    }

    /// Calculate output conductance gds = dId/dVds.
    pub fn gds(&self, vgs: Value, vds: Value, vbs: Value) -> Value {
        self.channel_slopes(vgs, vds, vbs)[1]
    }

    /// Calculate body transconductance gmb = dId/dVbs
    pub fn gmb(&self, vgs: Value, vds: Value, vbs: Value) -> Value {
        self.channel_slopes(vgs, vds, vbs)[2]
    }

    //=========================================================================
    // Voltage-Dependent Capacitance Calculations
    // Uses standard SPICE junction model: C = C0 / (1 - V/Pb)^M
    // With linear extrapolation for forward bias V > Fc*Pb
    //=========================================================================

    /// Calculate gate-source capacitance Cgs(Vgs)
    ///
    /// Uses junction capacitance model with forward bias extrapolation.
    /// For VDMOS, Cgs increases slightly with positive Vgs as the channel
    /// inverts and the effective oxide area increases.
    #[inline]
    pub fn cgs_effective(&self, vgs: Value) -> Value {
        if self.ngspice_capacitance_law {
            return self.cgs0.max(0.0);
        }
        self.junction_capacitance(self.cgs0, vgs, self.cgs_pb, self.cgs_m, self.fc)
    }

    /// Calculate gate-drain (Miller) capacitance Cgd(Vgd)
    ///
    /// This is the critical nonlinear capacitance in power MOSFETs.
    /// - When Vgd > 0 (drain below gate): Large capacitance (overlap + depletion)
    /// - When Vgd < 0 (drain above gate): Capacitance drops dramatically
    ///   as the depletion region extends into the lightly-doped drift region
    ///
    /// The "Miller plateau" during switching occurs when Cgd is charging/discharging.
    #[inline]
    pub fn cgd_effective(&self, vgd: Value) -> Value {
        if self.ngspice_capacitance_law {
            let cgd_min = self.ngspice_cgd_min.max(0.0);
            let cgd_max = self.ngspice_cgd_max.max(cgd_min);
            let slope = (cgd_max - cgd_min) / (1.0 + std::f64::consts::FRAC_PI_2);
            let intercept = cgd_max - slope;
            return if vgd > 0.0 {
                slope * (self.ngspice_cgd_a * vgd).tanh() + intercept
            } else {
                slope * (self.ngspice_cgd_a * vgd).atan() + intercept
            }
            .max(0.0);
        }
        self.junction_capacitance(self.cgd0, vgd, self.cgd_pb, self.cgd_m, self.fc)
    }

    /// The gate-drain charge at `vgd` under the Cgdmax/Cgdmin law: the
    /// integral from zero bias of [`Self::cgd_effective`] and the overlap,
    /// whose slope is the Cgd [`Self::capacitances`] returns.
    ///
    /// A transient that integrates this charge stores, over a step across
    /// the law's knee, exactly the charge the capacitance holds there.
    /// Capacitance at the step's end times the step stores more wherever
    /// Cgd rises: 0.3% to 0.4% too much of a power MOSFET's gate charge
    /// swept through the Miller plateau, against QSPICE and ngspice-46 at a
    /// tight RELTOL. `None` under the other laws, and for an `a` that is not
    /// positive, which keep the update by capacitance.
    pub fn gate_drain_charge_at(&self, vgd: Value) -> Option<Value> {
        self.gate_drain_charge_and_capacitance(vgd)
            .map(|(charge, _)| charge)
    }

    /// [`Self::gate_drain_charge_at`], and its slope.
    fn gate_drain_charge_and_capacitance(&self, vgd: Value) -> Option<(Value, Value)> {
        let a = self.ngspice_cgd_a;
        if self.xyce_level18 || !self.ngspice_capacitance_law || !(a.is_finite() && a > 0.0) {
            return None;
        }
        let cgd_min = self.ngspice_cgd_min.max(0.0);
        let cgd_max = self.ngspice_cgd_max.max(cgd_min);
        let slope = (cgd_max - cgd_min) / (1.0 + std::f64::consts::FRAC_PI_2);
        let intercept = cgd_max - slope;
        let overlap = self.cgd_overlap.max(0.0);
        let x = a * vgd;
        // a·∫tanh(a·v) dv = ln cosh x and a·∫atan(a·v) dv = x·atan x − ln(1 + x²)/2,
        // each zero at zero bias; ln cosh x is formed without overflow.
        let (shape, rise) = if vgd > 0.0 {
            let exponential = (-2.0 * x).exp();
            (
                x + exponential.ln_1p() - std::f64::consts::LN_2,
                (1.0 - exponential) / (1.0 + exponential),
            )
        } else {
            let angle = x.atan();
            (x * angle - 0.5 * (x * x).ln_1p(), angle)
        };
        Some((
            slope * shape / a + (intercept + overlap) * vgd,
            (slope * rise + intercept).max(0.0) + overlap,
        ))
    }

    /// Return (Cgs, Cgd, Cds) with source and bulk at the same potential.
    pub fn capacitances(&self, vgs: Value, vds: Value) -> (Value, Value, Value) {
        let (cgs, cgd, _, cds) = self.transient_capacitances(vgs, vgs - vds, 0.0, vds);
        (cgs, cgd, cds)
    }

    /// Instantaneous (Cgs, Cgd, Cgb, Cds) at the actual terminal biases.
    #[doc(hidden)]
    pub fn transient_capacitances(
        &self,
        vgs: Value,
        vgd: Value,
        vbs: Value,
        vds: Value,
    ) -> (Value, Value, Value, Value) {
        if self.xyce_level18 {
            let (gs, gd, gb) = if vds < 0.0 {
                let (gd, gs, gb) = self.xyce_level18_meyer_capacitances(vgd, vgs, vbs - vds);
                (gs, gd, gb)
            } else {
                self.xyce_level18_meyer_capacitances(vgs, vgd, vbs)
            };
            // Overlap capacitors stay on their physical terminals in reverse mode.
            return (
                gs + self.cgs_overlap.max(0.0),
                gd + self.cgd_overlap.max(0.0),
                gb + self.gate_bulk_capacitance(),
                0.0,
            );
        }
        let vgd = vgs - vds; // Gate-to-drain voltage

        let cgs = self.cgs_effective(vgs) + self.cgs_overlap.max(0.0);
        let cgd = self.cgd_effective(vgd) + self.cgd_overlap.max(0.0);
        let cds = self.cds; // Fixed for now, could be voltage-dependent

        (cgs, cgd, self.gate_bulk_capacitance(), cds)
    }

    /// Evaluate the canonical Xyce LEVEL=18 Meyer charge model.
    ///
    /// Return the full intrinsic values for operating-point initialization
    /// and averaging with the preceding transient point. The certified Level=18
    /// envelope uses CV=1/CVE=1; the alternate charge selectors remain
    /// outside the native oracle contract.
    fn xyce_level18_meyer_capacitances(
        &self,
        xvgs: Value,
        xvgd: Value,
        xvbs: Value,
    ) -> (Value, Value, Value) {
        let tox = self.xyce_oxide_thickness.max(1.0e-12);
        let length = self.xyce_length.max(1.0e-12);
        let width = self.xyce_width.max(0.0);
        let phi = self.phi.max(1.0e-12);
        if width <= 0.0 {
            return (0.0, 0.0, 0.0);
        }

        const EPS_OXIDE: Value = 3.453_133e-11;
        let cox = EPS_OXIDE / tox * length * width;
        // Xyce 7.10 passes signed Von and Vddsat to UCCMqmeyer despite
        // already polarity-normalized gate voltages. Keep PMOS symmetric
        // with NMOS outside that explicit compatibility mode.
        let sign = if self.xyce_signed_meyer {
            self.polarity()
        } else {
            1.0
        };
        let vgst = xvgs - sign * self.xyce_level18_von(xvbs);
        let (capgs, capgd, capgb) = if vgst <= -phi {
            (0.0, 0.0, cox / 2.0)
        } else if vgst <= -phi / 2.0 {
            (0.0, 0.0, -vgst * cox / (2.0 * phi))
        } else if vgst <= 0.0 {
            (
                vgst * cox / (1.5 * phi) + cox / 3.0,
                0.0,
                -vgst * cox / (2.0 * phi),
            )
        } else {
            let vds = xvgs - xvgd;
            let vdsat = sign * self.xyce_level18_vsate(xvgs, vds, xvbs);
            if vdsat <= vds {
                (cox / 3.0, 0.0, 0.0)
            } else {
                let vddif = 2.0 * vdsat - vds;
                let vddif_sq = vddif * vddif;
                if vddif_sq <= 1.0e-30 {
                    (cox / 3.0, 0.0, 0.0)
                } else {
                    (
                        cox * (1.0 - (vdsat - vds) * (vdsat - vds) / vddif_sq) / 3.0,
                        cox * (1.0 - vdsat * vdsat / vddif_sq) / 3.0,
                        0.0,
                    )
                }
            }
        };

        (
            2.0 * capgs.max(0.0),
            2.0 * capgd.max(0.0),
            2.0 * capgb.max(0.0),
        )
    }

    /// Return the Xyce UCCM effective saturation voltage used by both the
    /// Level=18 current and Meyer-capacitance equations.
    fn xyce_level18_vsate(&self, xvgs: Value, xvdds: Value, xvbs: Value) -> Value {
        const CONST_Q: Value = PhysicalConstants::XYCE_7_10.electron_charge;
        const CONST_EPS_OX: Value = 3.453_133e-11;
        const EXP_LIMIT: Value = 150.0;

        let vt = self.body_junction_thermal_voltage();
        let eta = self.xyce_eta.max(1.0e-12);
        let etavt = eta * vt;
        let tox = self.xyce_oxide_thickness.max(1.0e-12);
        let length = self.xyce_length.max(1.0e-12);
        let width = self.xyce_width.max(0.0);
        let surface_mobility = self.xyce_surface_mobility.max(1.0e-12);
        let vsigma = self.xyce_vsigma.max(1.0e-12);
        if width <= 0.0 {
            return 0.0;
        }

        let von = self.xyce_level18_von(xvbs);
        let vgt0 = xvgs - von;
        let dibl_exp = ((vgt0 - self.xyce_vsigmat) / vsigma).clamp(-EXP_LIMIT, EXP_LIMIT);
        let sigma = self.xyce_sigma0 / (1.0 + dibl_exp.exp());
        let vgt = vgt0 + sigma * xvdds;
        let b = 0.5 * vgt / vt - 1.0;
        let q = (self.xyce_delta * self.xyce_delta + b * b).sqrt();
        let vgte = vt * (2.0 + b + q);
        let mobility_denom = (1.0 + self.xyce_theta * (vgte + 2.0 * von) / tox).max(1.0e-12);
        let mobility = surface_mobility / mobility_denom;

        let x = vgt / etavt;
        let n0 = CONST_EPS_OX * eta * vt / (2.0 * CONST_Q * tox);
        let ns = if x > 50.0 {
            n0 * 2.0 * x
        } else if x < -30.0 {
            n0 * x.exp()
        } else {
            2.0 * n0 * (1.0 + 0.5 * x.exp()).ln()
        };
        if ns < 1.0e-38 {
            return 0.0;
        }

        let gchi0 = CONST_Q * width / length;
        let gchi = gchi0 * mobility * ns;
        let rt = (self.xyce_uccm_rs + self.xyce_uccm_rd).max(0.0);
        let gch = gchi / (1.0 + gchi * rt);
        if gch <= 1.0e-30 {
            return 0.0;
        }
        let vl = self.xyce_max_drift_velocity.max(1.0e-12) * length / surface_mobility;
        let source_resistance = self.xyce_uccm_rs.max(0.0);
        let d = (1.0 + 2.0 * gchi * source_resistance + vgte * vgte / (vl * vl)).sqrt();
        let isat = gchi * vgte / (1.0 + gchi * source_resistance + d);
        (isat / gch).max(0.0)
    }

    #[inline]
    pub fn gate_bulk_capacitance(&self) -> Value {
        self.cgb_overlap.max(0.0)
    }

    #[inline]
    pub fn body_source_charge_and_capacitance_at(&self, vbs: Value) -> (Value, Value) {
        let (bottom, sidewall) = self.body_source_zero_bias_caps();
        self.body_junction_charge_and_capacitance(bottom, sidewall, vbs)
    }

    #[inline]
    pub fn body_drain_charge_and_capacitance_at(&self, vbd: Value) -> (Value, Value) {
        let (bottom, sidewall) = self.body_drain_zero_bias_caps();
        self.body_junction_charge_and_capacitance(bottom, sidewall, vbd)
    }

    #[inline]
    fn body_source_zero_bias_caps(&self) -> (Value, Value) {
        let bottom = if self.cbs_given {
            self.cbs0
        } else {
            self.body_cj * self.source_area
        };
        let sidewall = self.body_cjsw * self.source_perimeter;
        (bottom, sidewall)
    }

    #[inline]
    fn body_drain_zero_bias_caps(&self) -> (Value, Value) {
        let bottom = if self.cbd_given {
            self.cbd0
        } else {
            self.body_cj * self.drain_area
        };
        let sidewall = self.body_cjsw * self.drain_perimeter;
        (bottom, sidewall)
    }

    #[inline]
    fn body_transient_charge_factor(&self) -> Value {
        // Xyce LEVEL=18 loads VDMOS body-junction derivatives through both
        // its legacy F-vector current state and DAE Q-vector charge state.
        if self.xyce_level18 { 2.0 } else { 1.0 }
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_source_transient_charge_and_capacitance_at(&self, vbs: Value) -> (Value, Value) {
        let (charge, capacitance) = self.body_source_charge_and_capacitance_at(vbs);
        let factor = self.body_transient_charge_factor();
        (factor * charge, factor * capacitance)
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_drain_transient_charge_and_capacitance_at(&self, vbd: Value) -> (Value, Value) {
        let (charge, capacitance) = self.body_drain_charge_and_capacitance_at(vbd);
        let factor = self.body_transient_charge_factor();
        (factor * charge, factor * capacitance)
    }

    #[inline]
    #[doc(hidden)]
    pub fn d1_charge_and_capacitance_at(&self, vds: Value) -> (Value, Value) {
        let (charge, capacitance) = self.d1_raw_charge_and_capacitance(-vds);
        (-charge, capacitance)
    }

    #[inline]
    #[doc(hidden)]
    pub fn d1_charge_nodes(&self) -> (NodeId, NodeId) {
        let d1p = self.d1_prime_node();
        match self.vdmos_type {
            VdmosType::NVdmos => (self.drain, d1p),
            VdmosType::PVdmos => (d1p, self.drain),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn d1_charge_branch_voltage_at(&self, voltages: &[Value]) -> Value {
        let vd = if self.drain > 0 {
            voltages[self.drain - 1]
        } else {
            0.0
        };
        let d1p = self.d1_prime_node();
        let vp = if d1p > 0 { voltages[d1p - 1] } else { 0.0 };
        self.polarity() * (vd - vp)
    }

    #[inline]
    fn d1_prime_node(&self) -> NodeId {
        self.d1_prime.unwrap_or(self.source)
    }

    #[inline]
    fn d1_series_resistance_enabled(&self) -> bool {
        self.d1_rs.is_finite() && self.d1_rs > 1.0e-12
    }

    #[inline]
    fn d1_current_branch_terms_at(
        &self,
        voltages: &[Value],
    ) -> Option<(NodeId, NodeId, Value, Value)> {
        if !self.d1_current_enabled {
            return None;
        }

        let p = self.polarity();
        let junction = self.d1_evaluation_voltage_at(voltages);
        let (diode_current, diode_conductance) = self.d1_current_and_conductance(junction);
        let current = p * (-diode_current);
        let conductance = diode_conductance.max(0.0);
        // The branch runs from the drain to the D1 node, against the junction.
        let vdiff = -p * junction;
        let ieq = current - conductance * vdiff;
        Some((self.drain, self.d1_prime_node(), conductance, ieq))
    }

    /// The body-diode junction voltage, from D1's source-side node (anode) to
    /// the external drain (cathode), polarity normalized.
    #[inline]
    fn d1_junction_voltage_at(&self, voltages: &[Value]) -> Value {
        let d = self.drain;
        let pnode = self.d1_prime_node();
        let vd = if d > 0 { voltages[d - 1] } else { 0.0 };
        let vp = if pnode > 0 { voltages[pnode - 1] } else { 0.0 };
        self.polarity() * (vp - vd)
    }

    /// The junction voltage D1 is linearized at: the one `update` limited when
    /// `voltages` is the iterate it saw, else `voltages` limited the same way.
    #[inline]
    fn d1_evaluation_voltage_at(&self, voltages: &[Value]) -> Value {
        let raw = self.d1_junction_voltage_at(voltages);
        if raw.to_bits() == self.d1_vd_raw.to_bits() {
            self.d1_vd
        } else {
            self.limited_d1_junction_voltage(raw).0
        }
    }

    /// The body diode's junction voltage as its limiter leaves it, and
    /// whether that changed it.
    fn limited_d1_junction_voltage(&self, vd: Value) -> (Value, bool) {
        if !vd.is_finite() {
            return (vd, false);
        }
        (self.body_limiter(&self.body_conduction()))
            .map_or((vd, false), |limiter| limiter.limited(vd, self.d1_vd_prev))
    }

    #[inline]
    #[doc(hidden)]
    pub fn gate_source_charge_nodes(&self) -> (NodeId, NodeId) {
        let gi = self.gate_prime();
        let si = self.source_int.unwrap_or(self.source);
        match self.vdmos_type {
            VdmosType::NVdmos => (gi, si),
            VdmosType::PVdmos => (si, gi),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn gate_drain_charge_nodes(&self) -> (NodeId, NodeId) {
        let gi = self.gate_prime();
        let di = self.drain_int.unwrap_or(self.drain);
        match self.vdmos_type {
            VdmosType::NVdmos => (gi, di),
            VdmosType::PVdmos => (di, gi),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn gate_bulk_charge_nodes(&self) -> (NodeId, NodeId) {
        let gi = self.gate_prime();
        match self.vdmos_type {
            VdmosType::NVdmos => (gi, self.bulk),
            VdmosType::PVdmos => (self.bulk, gi),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn drain_source_charge_nodes(&self) -> (NodeId, NodeId) {
        let di = self.drain_int.unwrap_or(self.drain);
        let si = self.source_int.unwrap_or(self.source);
        match self.vdmos_type {
            VdmosType::NVdmos => (di, si),
            VdmosType::PVdmos => (si, di),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_source_charge_nodes(&self) -> (NodeId, NodeId) {
        let si = self.source_int.unwrap_or(self.source);
        match self.vdmos_type {
            VdmosType::NVdmos => (self.bulk, si),
            VdmosType::PVdmos => (si, self.bulk),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_drain_charge_nodes(&self) -> (NodeId, NodeId) {
        let di = self.drain_int.unwrap_or(self.drain);
        match self.vdmos_type {
            VdmosType::NVdmos => (self.bulk, di),
            VdmosType::PVdmos => (di, self.bulk),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_charge_branch_voltages_at(&self, voltages: &[Value]) -> (Value, Value) {
        let di = self.drain_int.unwrap_or(self.drain);
        let si = self.source_int.unwrap_or(self.source);
        let b = self.bulk;

        let vd = if di > 0 { voltages[di - 1] } else { 0.0 };
        let vs = if si > 0 { voltages[si - 1] } else { 0.0 };
        let vb = if b > 0 { voltages[b - 1] } else { 0.0 };
        let p = self.polarity();
        (p * (vb - vs), p * (vb - vd))
    }

    #[doc(hidden)]
    pub fn transient_charge_branch_voltages_at(
        &self,
        voltages: &[Value],
    ) -> (Value, Value, Value, Value) {
        let g = self.gate_prime();
        let di = self.drain_int.unwrap_or(self.drain);
        let si = self.source_int.unwrap_or(self.source);
        let b = self.bulk;

        let vg = if g > 0 { voltages[g - 1] } else { 0.0 };
        let vd = if di > 0 { voltages[di - 1] } else { 0.0 };
        let vs = if si > 0 { voltages[si - 1] } else { 0.0 };
        let vb = if b > 0 { voltages[b - 1] } else { 0.0 };

        let p = self.polarity();
        let vgs = p * (vg - vs);
        let vgd = p * (vg - vd);
        let vgb = p * (vg - vb);
        let vds = p * (vd - vs);
        (vgs, vgd, vgb, vds)
    }

    /// Generic junction capacitance calculation
    ///
    /// Implements the standard SPICE model:
    /// - For V ≤ Fc*Pb: C = C0 / (1 - V/Pb)^M
    /// - For V > Fc*Pb: Linear extrapolation to avoid infinity
    ///
    /// # Arguments
    /// * `c0` - Zero-bias capacitance
    /// * `v` - Junction voltage (positive = forward bias)
    /// * `pb` - Junction built-in potential (typically 0.8V)
    /// * `m` - Grading coefficient (0.5 for abrupt, 0.33 for graded)
    /// * `fc` - Forward bias coefficient (typically 0.5)
    #[inline]
    fn junction_capacitance(&self, c0: Value, v: Value, pb: Value, m: Value, fc: Value) -> Value {
        if pb <= 0.0 {
            return c0; // Fallback for invalid parameters
        }

        let fc_pb = fc * pb;

        if v <= fc_pb {
            // Standard reverse/low-forward bias model
            let denominator = (1.0 - v / pb).max(1e-6);
            c0 / denominator.powf(m)
        } else {
            // Forward bias linear extrapolation (prevents blow-up)
            // C(Fc*Pb) = C0 / (1-Fc)^M
            // dC/dV at Fc*Pb = C0 * M / (Pb * (1-Fc)^(M+1))
            let one_minus_fc = 1.0 - fc;
            let c_fc = c0 / one_minus_fc.powf(m);
            let dc_dv = c0 * m / (pb * one_minus_fc.powf(m + 1.0));
            c_fc + dc_dv * (v - fc_pb)
        }
    }

    #[inline]
    fn junction_depletion_scaling(arg: Value, grading: Value) -> Value {
        if (grading - 0.5).abs() < 1e-12 {
            1.0 / arg.sqrt()
        } else {
            (-grading * arg.ln()).exp()
        }
    }

    /// `c0*potential*(1 - arg^(1-M))/(1-M)` from `log_arg = ln(arg)`; see
    /// `graded_depletion_charge` for why the charge is not formed from `arg`.
    #[inline]
    fn junction_depletion_charge_term(
        c0: Value,
        potential: Value,
        grading: Value,
        log_arg: Value,
    ) -> Value {
        c0 * crate::device::semiconductor::graded_depletion_charge(potential, grading, log_arg)
    }

    /// ln(arg) for `arg = (1 - v/potential).max(1e-18)`, without rounding
    /// 1 - v/potential to one near zero bias.
    #[inline]
    fn junction_depletion_log_arg(v: Value, potential: Value, arg: Value) -> Value {
        if arg > 1e-18 {
            (-v / potential).ln_1p()
        } else {
            arg.ln()
        }
    }

    #[inline]
    fn body_junction_component_charge_and_capacitance(
        &self,
        c0: Value,
        v: Value,
        grading: Value,
    ) -> (Value, Value) {
        let (potential, c0) =
            if self.xyce_level18 && c0 > 0.0 && self.d1_temperature_kelvin != self.d1_tnom_kelvin {
                self.temperature_adjusted_junction_terms(self.body_pb, c0, grading)
            } else {
                (self.body_pb, c0)
            };
        Self::junction_component_charge_and_capacitance(c0, potential, grading, self.fc, v)
    }

    #[inline]
    fn d1_raw_charge_and_capacitance(&self, vd: Value) -> (Value, Value) {
        let (current, conductance) = if self.d1_current_enabled {
            self.d1_current_and_conductance(vd)
        } else {
            (0.0, 0.0)
        };
        let (depletion_charge, depletion_capacitance) =
            self.d1_depletion_charge_and_capacitance(vd);
        let transit_time = self.d1_tt.max(0.0);
        (
            transit_time * current + depletion_charge,
            transit_time * conductance + depletion_capacitance,
        )
    }

    /// Whether a junction's `current` at `new` is what its tangent at `old`
    /// foretold.
    fn follows_tangent(
        criteria: NonlinearConvergenceCriteria,
        (old, (old_current, old_conductance)): (Value, (Value, Value)),
        (new, current): (Value, Value),
    ) -> bool {
        if !(old.is_finite() && new.is_finite()) {
            return false;
        }
        is_foretold(
            criteria,
            current,
            old_current + old_conductance * (new - old),
        )
    }

    #[inline]
    fn d1_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        self.body_conduction().at(vd)
    }

    #[inline]
    fn d1_thermal_voltage(&self) -> Value {
        self.physical_constants
            .thermal_voltage(self.d1_temperature_kelvin.max(1.0e-12))
    }

    #[inline]
    fn d1_temperature_adjusted_saturation_current(&self, thermal_voltage: Value) -> Value {
        let nominal_is = self.d1_is.max(0.0);
        if nominal_is == 0.0 {
            return 0.0;
        }

        let temp = self.d1_temperature_kelvin.max(1.0e-12);
        let nominal_temp = self.d1_tnom_kelvin.max(1.0e-12);
        let emission = self.d1_n.max(1.0e-12);
        let ratio = temp / nominal_temp;
        let exponent = ((ratio - 1.0) * self.d1_eg.max(0.1) / (emission * thermal_voltage))
            + (self.d1_xti / emission) * ratio.ln();
        nominal_is * exponent.clamp(-120.0, 120.0).exp()
    }

    #[inline]
    fn d1_temperature_adjusted_junction_terms(&self) -> (Value, Value) {
        self.temperature_adjusted_junction_terms(self.d1_vj, self.d1_cjo, self.d1_m)
    }

    fn temperature_adjusted_junction_terms(
        &self,
        potential: Value,
        capacitance: Value,
        grading: Value,
    ) -> (Value, Value) {
        const REFERENCE_TEMPERATURE: Value = 300.15;
        const SILICON_BANDGAP_300K: Value = 1.115_087_7;
        let PhysicalConstants {
            boltzmann,
            electron_charge,
            thermal_voltage_per_kelvin: k_over_q,
        } = self.physical_constants;

        let fallback_potential = potential.max(1.0e-12);
        let fallback_capacitance = capacitance.max(0.0);
        let temperature = self.d1_temperature_kelvin.max(1.0e-12);
        let nominal_temperature = self.d1_tnom_kelvin.max(1.0e-12);
        let temperature_ratio = temperature / REFERENCE_TEMPERATURE;
        let nominal_ratio = nominal_temperature / REFERENCE_TEMPERATURE;
        if !temperature_ratio.is_finite()
            || !nominal_ratio.is_finite()
            || temperature_ratio <= 0.0
            || nominal_ratio <= 0.0
        {
            return (fallback_potential, fallback_capacitance);
        }

        let bandgap = 1.16 - (7.02e-4 * temperature * temperature) / (temperature + 1108.0);
        let temperature_arg = -bandgap / (2.0 * boltzmann * temperature)
            + SILICON_BANDGAP_300K / (boltzmann * (REFERENCE_TEMPERATURE + REFERENCE_TEMPERATURE));
        let pbfact = -2.0
            * k_over_q
            * temperature
            * (1.5 * temperature_ratio.ln() + electron_charge * temperature_arg);

        let nominal_bandgap = 1.16
            - (7.02e-4 * nominal_temperature * nominal_temperature)
                / (nominal_temperature + 1108.0);
        let nominal_arg = -nominal_bandgap / (2.0 * boltzmann * nominal_temperature)
            + SILICON_BANDGAP_300K / (2.0 * boltzmann * REFERENCE_TEMPERATURE);
        let pbfact_nominal = -2.0
            * k_over_q
            * nominal_temperature
            * (1.5 * nominal_ratio.ln() + electron_charge * nominal_arg);
        let zero_temperature_potential = (potential - pbfact_nominal) / nominal_ratio;
        let adjusted = pbfact + temperature_ratio * zero_temperature_potential;
        if !zero_temperature_potential.is_finite()
            || zero_temperature_potential.abs() <= 1.0e-30
            || !adjusted.is_finite()
            || adjusted <= 0.0
        {
            return (fallback_potential, fallback_capacitance);
        }

        let old_gamma = (potential - zero_temperature_potential) / zero_temperature_potential;
        let cap_denominator =
            1.0 + grading * (400.0e-6 * (nominal_temperature - REFERENCE_TEMPERATURE) - old_gamma);
        let new_gamma = (adjusted - zero_temperature_potential) / zero_temperature_potential;
        let cap_factor =
            1.0 + grading * (400.0e-6 * (temperature - REFERENCE_TEMPERATURE) - new_gamma);
        let adjusted_capacitance = fallback_capacitance / cap_denominator * cap_factor;
        if adjusted_capacitance.is_finite()
            && cap_denominator.is_finite()
            && cap_denominator.abs() > 1.0e-30
            && cap_factor.is_finite()
            && adjusted_capacitance >= 0.0
        {
            (adjusted.max(1.0e-12), adjusted_capacitance)
        } else {
            (adjusted.max(1.0e-12), fallback_capacitance)
        }
    }

    #[inline]
    fn d1_temperature_adjusted_junction_potential(&self) -> Value {
        self.d1_temperature_adjusted_junction_terms().0
    }

    /// Depletion charge and capacitance of the body diode, with the junction
    /// voltage of the device's own temperature on both sides of `FC·VJ`, as
    /// LTspice and ngspice take it. With the nominal one below that voltage
    /// the charge steps there at every other temperature, and no time step
    /// can carry a finite current across a step of charge.
    #[inline]
    fn d1_depletion_charge_and_capacitance(&self, vd: Value) -> (Value, Value) {
        self.body_depletion().at(vd)
    }

    /// The voltage over which the breakdown current grows e-fold: `NBV*Vt`
    /// for a VDMOS card, and `D1N*Vt` in Xyce LEVEL=18, which has no `NBV`.
    #[inline]
    fn d1_breakdown_thermal_voltage(&self, thermal_voltage: Value) -> Value {
        let emission = if self.xyce_level18 {
            self.d1_n
        } else {
            self.d1_nbv
        };
        (emission.max(1.0e-12) * thermal_voltage).max(1.0e-12)
    }

    #[inline]
    fn d1_effective_breakdown_voltage(&self, isat: Value, thermal_voltage: Value) -> Option<Value> {
        if !self.d1_bv_given || isat <= 0.0 || thermal_voltage <= 0.0 {
            return None;
        }

        let specified_bv = self.d1_bv;
        if !specified_bv.is_finite() || specified_bv <= 0.0 {
            return None;
        }

        if self.d1_breakdown_from_ibv {
            return Some(specified_bv);
        }

        let breakdown_current = self.d1_ibv.max(0.0);
        let minimum_current = isat * specified_bv / thermal_voltage;
        if breakdown_current < minimum_current {
            return Some(specified_bv);
        }

        let current_ratio = breakdown_current / isat;
        let slope = if self.xyce_level18 {
            thermal_voltage
        } else {
            self.d1_breakdown_thermal_voltage(thermal_voltage)
        };
        let mut xbv = specified_bv - slope * (1.0 + current_ratio).ln();
        for _ in 0..25 {
            let log_arg = (current_ratio + 1.0 - xbv / thermal_voltage).max(1.0e-300);
            xbv = specified_bv - slope * log_arg.ln();
        }

        xbv.is_finite().then_some(xbv.max(0.0))
    }

    #[inline]
    fn junction_component_charge_and_capacitance(
        c0: Value,
        potential: Value,
        grading: Value,
        fc: Value,
        v: Value,
    ) -> (Value, Value) {
        let c0 = c0.max(0.0);
        if c0 == 0.0 {
            return (0.0, 0.0);
        }

        let potential = potential.max(1e-12);
        let fc = fc.clamp(0.0, 0.999_999_999_999);
        let depletion_corner = fc * potential;

        if v < depletion_corner {
            let arg = (1.0 - v / potential).max(1e-18);
            let scaling = Self::junction_depletion_scaling(arg, grading);
            let log_arg = Self::junction_depletion_log_arg(v, potential, arg);
            let charge = Self::junction_depletion_charge_term(c0, potential, grading, log_arg);
            return (charge, (c0 * scaling).max(0.0));
        }

        let arg = (1.0 - fc).max(1e-18);
        let scaling = Self::junction_depletion_scaling(arg, grading);
        let f2 = c0 * (1.0 - fc * (1.0 + grading)) * scaling / arg;
        let f3 = c0 * grading * scaling / arg / potential;
        let edge_charge =
            Self::junction_depletion_charge_term(c0, potential, grading, (-fc).ln_1p());
        let f4 =
            edge_charge - 0.5 * f3 * depletion_corner * depletion_corner - depletion_corner * f2;
        let charge = f4 + v * (f2 + 0.5 * v * f3);
        let capacitance = (f2 + v * f3).max(0.0);
        (charge, capacitance)
    }

    #[inline]
    fn body_junction_charge_and_capacitance(
        &self,
        bottom_c0: Value,
        sidewall_c0: Value,
        v: Value,
    ) -> (Value, Value) {
        let (bottom_charge, bottom_cap) =
            self.body_junction_component_charge_and_capacitance(bottom_c0, v, self.body_m);
        let (sidewall_charge, sidewall_cap) =
            self.body_junction_component_charge_and_capacitance(sidewall_c0, v, self.body_mjsw);
        (bottom_charge + sidewall_charge, bottom_cap + sidewall_cap)
    }

    /// Link to static matrix for O(1) stamping
    pub fn link(&mut self, matrix: &StaticMatrix) {
        let d = self.drain;
        let s = self.source;
        let di = self.drain_int.unwrap_or(d);
        let si = self.source_int.unwrap_or(s);

        // Drain resistance stamps
        if di != d {
            self.indices.di_di = matrix.get_index(di, di);
        }

        // Source resistance stamps
        if si != s {
            self.indices.s_s = matrix.get_index(s, s);
            self.indices.s_si = matrix.get_index(s, si);
            self.indices.si_s = matrix.get_index(si, s);
            self.indices.si_si = matrix.get_index(si, si);
        }

        // MOS channel stamps (between internal nodes)
        self.indices.di_di = matrix.get_index(di, di);
        self.indices.di_si = matrix.get_index(di, si);
        self.indices.si_di = matrix.get_index(si, di);
        self.indices.si_si = matrix.get_index(si, si);

        self.indices.rhs_di = Some(di);
        self.indices.rhs_si = Some(si);
    }

    #[inline]
    fn stamp_direct_conductance(
        matrix: &mut StaticMatrix,
        pos: NodeId,
        neg: NodeId,
        conductance: Value,
    ) {
        if conductance == 0.0 {
            return;
        }
        if pos > 0 {
            matrix.add(pos - 1, pos - 1, conductance);
        }
        if pos > 0 && neg > 0 {
            matrix.add(pos - 1, neg - 1, -conductance);
            matrix.add(neg - 1, pos - 1, -conductance);
        }
        if neg > 0 {
            matrix.add(neg - 1, neg - 1, conductance);
        }
    }

    #[inline]
    fn stamp_direct_rhs(rhs: &mut [Value], pos: NodeId, neg: NodeId, ieq: Value) {
        if pos > 0 {
            rhs[pos - 1] -= ieq;
        }
        if neg > 0 {
            rhs[neg - 1] += ieq;
        }
    }

    /// Stamp using direct indexing
    pub fn stamp_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value], voltages: &[Value]) {
        let d = self.drain;
        let s = self.source;
        let g = self.gate_prime();
        let b = self.bulk;
        let di = self.drain_int.unwrap_or(d);
        let dd = self.drain_drift_node();
        let si = self.source_int.unwrap_or(s);

        // Get voltages
        let vd = if d > 0 { voltages[d - 1] } else { 0.0 };
        let vg = if g > 0 { voltages[g - 1] } else { 0.0 };
        let vb = if b > 0 { voltages[b - 1] } else { 0.0 };
        let _vs = if s > 0 { voltages[s - 1] } else { 0.0 };
        let vdd = if dd > 0 { voltages[dd - 1] } else { 0.0 };
        let vdi = if di > 0 { voltages[di - 1] } else { 0.0 };
        let vsi = if si > 0 { voltages[si - 1] } else { 0.0 };

        let vgs = vg - vsi;
        let vds_int = vdi - vsi;
        let vbs = vb - vsi;

        // Calculate operating point
        let (id, _region) = self.calculate_id_with_body(vgs, vds_int, vbs);
        let gm = self.gm(vgs, vds_int, vbs);
        let gds = self.gds(vgs, vds_int, vbs);
        let gmb = self.gmb(vgs, vds_int, vbs);

        // Stamp nonlinear drain drift and optional explicit RD as separate
        // Xyce LEVEL=18 branches: drain -> drain_drift -> drain_prime.
        if self.xyce_drift_enabled() && dd != d {
            let vdrop = vd - vdd;
            let (current, conductance) = self.xyce_drift_current_and_conductance(vdrop);
            let ieq = current - conductance * vdrop;
            Self::stamp_direct_conductance(matrix, d, dd, conductance);
            Self::stamp_direct_rhs(rhs, d, dd, ieq);
        }
        if self.rd > 1e-12 && di != dd {
            let gd = self.drain_conductance_at(voltages);
            Self::stamp_direct_conductance(matrix, dd, di, gd);
        }
        Self::stamp_direct_conductance(matrix, d, s, self.drain_source_conductance());

        // Stamp source resistance (between s and si)
        if self.rs > 1e-12 && si != s {
            let gs = 1.0 / self.rs;
            if let Some(idx) = self.indices.s_s {
                matrix.stamp_direct(idx, gs);
            }
            if let Some(idx) = self.indices.s_si {
                matrix.stamp_direct(idx, -gs);
            }
            if let Some(idx) = self.indices.si_s {
                matrix.stamp_direct(idx, -gs);
            }
            if let Some(idx) = self.indices.si_si {
                matrix.stamp_direct(idx, gs);
            }
        }

        if self.gate_resistance_enabled() {
            Self::stamp_direct_conductance(matrix, self.gate, g, 1.0 / self.rg);
        }

        if self.d1_series_resistance_enabled() {
            let d1p = self.d1_prime_node();
            Self::stamp_direct_conductance(matrix, d1p, s, 1.0 / self.d1_rs);
        }

        if let Some((pos, neg, conductance, ieq)) = self.d1_current_branch_terms_at(voltages) {
            Self::stamp_direct_conductance(matrix, pos, neg, conductance);
            Self::stamp_direct_rhs(rhs, pos, neg, ieq);
        }

        // Stamp MOS channel (linearized: Id = Id0 + gm*(Vgs-Vgs0) + gds*(Vds-Vds0))
        // Companion model current: Ieq = Id - gm*Vgs - gds*Vds
        let ieq = id - gm * vgs - gds * vds_int - gmb * vbs;

        // Stamp conductances
        // gds stamps (di-si)
        if let Some(idx) = self.indices.di_di {
            matrix.stamp_direct(idx, gds);
        }
        if let Some(idx) = self.indices.di_si {
            matrix.stamp_direct(idx, -gds);
        }
        if let Some(idx) = self.indices.si_di {
            matrix.stamp_direct(idx, -gds);
        }
        if let Some(idx) = self.indices.si_si {
            matrix.stamp_direct(idx, gds);
        }

        // gm stamps (controlled by Vgs = Vg - Vsi)
        // Id increases when Vg increases (for NMOS), so positive gm to di from g
        // Current into di: +gm contribution
        // Using Norton equivalent: need to stamp gm between proper nodes
        // For MOSFET: Id = f(Vgs, Vds), gm = dId/dVgs
        // We stamp gm such that change in Vg causes current change at drain

        // RHS contributions
        if let Some(di_idx) = self.indices.rhs_di
            && di_idx > 0
        {
            rhs[di_idx - 1] -= ieq;
        }
        if let Some(si_idx) = self.indices.rhs_si
            && si_idx > 0
        {
            rhs[si_idx - 1] += ieq;
        }
    }
}

impl NonlinearDevice for Vdmos {
    fn reopen_operating_point(&mut self) {
        // vdmosload.c's MODEINITJCT load: the first iterate passes unlimited,
        // the body diode included, and an `OFF` instance opens at zero bias
        // again.
        self.region = VdmosRegion::Cutoff;
        self.id = 0.0;
        self.id_diode = 0.0;
        self.body_slope = Value::NAN;
        self.power = 0.0;
        self.prev_vgs = 0.0;
        self.prev_vds = 0.0;
        self.prev_vbs = 0.0;
        self.vgs_prev = Value::NAN;
        self.vds_prev = Value::NAN;
        self.vbs_prev = Value::NAN;
        self.eval_vgs = Value::NAN;
        self.eval_vds = Value::NAN;
        self.eval_vbs = Value::NAN;
        self.eval_vgs_prev = Value::NAN;
        self.eval_vds_prev = Value::NAN;
        self.eval_vbs_prev = Value::NAN;
        self.id_prev = Value::NAN;
        self.gm = Value::NAN;
        self.gds = Value::NAN;
        self.gmb = Value::NAN;
        self.gm_prev = Value::NAN;
        self.gds_prev = Value::NAN;
        self.gmb_prev = Value::NAN;
        self.id_eq = Value::NAN;
        self.limiter_applied = false;
        self.update_open = false;
        self.d1_vd_raw = Value::NAN;
        self.d1_vd = Value::NAN;
        self.d1_vd_prev = Value::NAN;
        self.has_branch_history = false;
        self.initial_off_seed_pending = true;
        self.initial_off_seed_evaluations = 0;
    }

    fn update(&mut self, voltages: &[Value]) {
        let g = self.gate_prime();
        let b = self.bulk;
        let di = self.drain_int.unwrap_or(self.drain);
        let si = self.source_int.unwrap_or(self.source);

        let vg = if g > 0 { voltages[g - 1] } else { 0.0 };
        let vb = if b > 0 { voltages[b - 1] } else { 0.0 };
        let vdi = if di > 0 { voltages[di - 1] } else { 0.0 };
        let vsi = if si > 0 { voltages[si - 1] } else { 0.0 };

        let vgs = vg - vsi;
        let vds = vdi - vsi;
        let vbs = vb - vsi;
        let d1_vd_raw = self.d1_junction_voltage_at(voltages);
        // One Newton iterate reaches `update` twice, after its solve and again
        // before its stamp. The device limits each load once against the
        // previous iterate, so the second pass of a limited iterate keeps the
        // history the first pass started from and limits against it again
        // instead of compounding DEVfetlim/DEVlimvds/DEVpnjlim on its own
        // output. A third update at the same raw voltages is the next
        // iteration, which a solve that repeats them still has to advance.
        let same_iterate = std::mem::take(&mut self.update_open)
            && self.limiter_applied
            && self.has_branch_history
            && !(self.initial_off && self.initial_off_seed_pending)
            && [vgs, vds, vbs, d1_vd_raw].map(Value::to_bits)
                == [self.prev_vgs, self.prev_vds, self.prev_vbs, self.d1_vd_raw]
                    .map(Value::to_bits);
        if same_iterate {
            self.update_open = false;
        } else {
            self.pass_iterate();
        }
        // The OFF startup state owns the device only until Newton produces a
        // new iterate, exactly as MODEINITJCT gives way to MODEINITFLOAT after
        // ngspice's first load. The operating-point seed here is primed and
        // then re-evaluated at the same solution before anything is stamped,
        // so a changed terminal bias retires the state; without that the
        // keyword would be spent before it reached the matrix. Terminals an
        // ideal source pins never change, so the evaluation count retires it
        // too — otherwise such an instance would report cut off forever.
        if self.initial_off && self.initial_off_seed_pending {
            let moved = self.has_branch_history
                && (vgs.to_bits() != self.prev_vgs.to_bits()
                    || vds.to_bits() != self.prev_vds.to_bits()
                    || vbs.to_bits() != self.prev_vbs.to_bits());
            if moved || self.initial_off_seed_evaluations >= 2 {
                self.initial_off_seed_pending = false;
            } else {
                self.initial_off_seed_evaluations += 1;
            }
        }
        let (eval_vgs, eval_vds, eval_vbs, limited) =
            self.limited_branch_voltages_for_eval(vgs, vds, vbs);
        let (d1_vd, d1_limited) = self.limited_d1_junction_voltage(d1_vd_raw);

        let channel = self.linearized_operating_point(eval_vgs, eval_vds, eval_vbs);
        let terminal = |node: NodeId| if node > 0 { voltages[node - 1] } else { 0.0 };
        let external_vds = terminal(self.drain) - terminal(self.source);
        self.stand_at(
            VdmosBias {
                vgs,
                vds,
                vbs,
                junction: d1_vd_raw,
            },
            VdmosBias {
                vgs: eval_vgs,
                vds: eval_vds,
                vbs: eval_vbs,
                junction: d1_vd,
            },
            limited || d1_limited,
            channel,
            (external_vds, self.drain_source_conductance() * external_vds),
        );

        if self.d1_current_enabled {
            self.stand_at_body(self.d1_current_and_conductance(d1_vd), external_vds);
        } else if eval_vds < 0.0 {
            let vt = self.body_junction_thermal_voltage();
            let vd = -eval_vds;
            self.id_diode = self.is * ((vd / (self.n * vt)).exp() - 1.0);
        } else {
            self.id_diode = 0.0;
        }
    }

    fn stamp_nonlinear(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        self.stamp_linearization(voltages, matrix, true);
    }

    fn is_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        self.voltages_converged(criteria) && self.junctions_converged(criteria)
    }
}

impl Vdmos {
    /// Make the last iterate the one before.
    #[inline]
    fn pass_iterate(&mut self) {
        self.d1_vd_prev = self.d1_vd;
        self.vgs_prev = self.prev_vgs;
        self.vds_prev = self.prev_vds;
        self.vbs_prev = self.prev_vbs;
        self.eval_vgs_prev = self.eval_vgs;
        self.eval_vds_prev = self.eval_vds;
        self.eval_vbs_prev = self.eval_vbs;
        self.id_prev = self.id;
        self.gm_prev = self.gm;
        self.gds_prev = self.gds;
        self.gmb_prev = self.gmb;
        self.update_open = true;
    }

    /// Have the transistor stand at the iterate `raw`, where its limiter put
    /// it `at` and its `channel` is what
    /// [`Self::linearized_operating_point`] has. The voltage from the external
    /// drain to the external source comes with the current that flows there
    /// beside the channel.
    #[inline]
    fn stand_at(
        &mut self,
        raw: VdmosBias,
        at: VdmosBias,
        limited: bool,
        channel: (Value, VdmosRegion, Value, Value, Value, Value),
        (external_vds, shunt_current): (Value, Value),
    ) {
        self.prev_vgs = raw.vgs;
        self.prev_vds = raw.vds;
        self.prev_vbs = raw.vbs;
        self.d1_vd_raw = raw.junction;
        self.eval_vgs = at.vgs;
        self.eval_vds = at.vds;
        self.eval_vbs = at.vbs;
        self.d1_vd = at.junction;
        self.limiter_applied = limited;
        (
            self.id,
            self.region,
            self.gm,
            self.gds,
            self.gmb,
            self.id_eq,
        ) = channel;
        self.shunt_current = shunt_current;
        self.power = self.id * at.vds + shunt_current * external_vds;
        self.has_branch_history = true;
    }

    /// Report the body diode's current, which came with its slope from the
    /// same branch voltage and temperature-scaled law the matrix stamp uses.
    /// Standard VDMOS cards may place RB between the source and the diode
    /// junction, so evaluating the legacy ideal diode at external VDS can
    /// over-report current by orders of magnitude.
    #[inline]
    fn stand_at_body(&mut self, (current, slope): (Value, Value), external_vds: Value) {
        self.id_diode = current;
        self.body_slope = slope;
        self.power += -(self.polarity() * external_vds) * current;
    }

    /// Whether the last iterate gave the channel no other voltages than the
    /// one before, and nothing was limited.
    fn voltages_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        if self.limiter_applied {
            return false;
        }

        if !self.prev_vgs.is_finite()
            || !self.prev_vds.is_finite()
            || !self.prev_vbs.is_finite()
            || !self.vgs_prev.is_finite()
            || !self.vds_prev.is_finite()
            || !self.vbs_prev.is_finite()
            || !self.eval_vgs.is_finite()
            || !self.eval_vds.is_finite()
            || !self.eval_vbs.is_finite()
            || !self.eval_vgs_prev.is_finite()
            || !self.eval_vds_prev.is_finite()
            || !self.eval_vbs_prev.is_finite()
            || !self.id.is_finite()
            || !self.id_prev.is_finite()
            || !self.gm_prev.is_finite()
            || !self.gds_prev.is_finite()
            || !self.gmb_prev.is_finite()
        {
            return false;
        }

        let reltol = criteria.relative_tolerance();
        let voltage_tol = criteria.voltage_tolerance();

        let vgs_diff = (self.prev_vgs - self.vgs_prev).abs();
        let vds_diff = (self.prev_vds - self.vds_prev).abs();
        let vbs_diff = (self.prev_vbs - self.vbs_prev).abs();
        let vgs_tol = reltol * self.prev_vgs.abs().max(self.vgs_prev.abs()) + voltage_tol;
        let vds_tol = reltol * self.prev_vds.abs().max(self.vds_prev.abs()) + voltage_tol;
        let vbs_tol = reltol * self.prev_vbs.abs().max(self.vbs_prev.abs()) + voltage_tol;
        vgs_diff < vgs_tol && vds_diff < vds_tol && vbs_diff < vbs_tol
    }

    /// Stamp the Jacobian at `voltages`. `large_signal` loads the GMIN
    /// conductances an operating point and a transient carry; a
    /// small-signal analysis loads only those its simulator keeps there.
    fn stamp_linearization(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        large_signal: bool,
    ) {
        let d = self.drain;
        let s = self.source;
        let g = self.gate_prime();
        let b = self.bulk;
        let di = self.drain_int.unwrap_or(d);
        let dd = self.drain_drift_node();
        let si = self.source_int.unwrap_or(s);

        let vd = if d > 0 { voltages[d - 1] } else { 0.0 };
        let vg = if g > 0 { voltages[g - 1] } else { 0.0 };
        let vb = if b > 0 { voltages[b - 1] } else { 0.0 };
        let vdd = if dd > 0 { voltages[dd - 1] } else { 0.0 };
        let vdi = if di > 0 { voltages[di - 1] } else { 0.0 };
        let vsi = if si > 0 { voltages[si - 1] } else { 0.0 };

        let vgs = vg - vsi;
        let vds_int = vdi - vsi;
        let vbs = vb - vsi;

        let (eval_vgs, eval_vds, eval_vbs, _) =
            if self.prev_vgs == vgs && self.prev_vds == vds_int && self.prev_vbs == vbs {
                (
                    self.eval_vgs,
                    self.eval_vds,
                    self.eval_vbs,
                    self.limiter_applied,
                )
            } else {
                self.limited_branch_voltages_for_eval(vgs, vds_int, vbs)
            };
        let (gm, gds, gmb, ieq) = if self.prev_vgs == vgs
            && self.prev_vds == vds_int
            && self.prev_vbs == vbs
            && self.eval_vgs == eval_vgs
            && self.eval_vds == eval_vds
            && self.eval_vbs == eval_vbs
            && self.gm.is_finite()
            && self.gds.is_finite()
            && self.gmb.is_finite()
            && self.id_eq.is_finite()
        {
            (self.gm, self.gds, self.gmb, self.id_eq)
        } else {
            let (_, _, gm, gds, gmb, id_eq) =
                self.linearized_operating_point(eval_vgs, eval_vds, eval_vbs);
            (gm, gds, gmb, id_eq)
        };

        // Stamp Xyce LEVEL=18 drain path. The nonlinear drift branch sits
        // between the external drain and DrainDrift; explicit RD sits between
        // DrainDrift and DrainPrime, which is the MOS channel drain.
        if self.xyce_drift_enabled() && dd != d {
            let vdrop = vd - vdd;
            let (current, conductance) = self.xyce_drift_current_and_conductance(vdrop);
            let ieq = current - conductance * vdrop;
            matrix.stamp(d, d, conductance);
            matrix.stamp(d, dd, -conductance);
            matrix.stamp(dd, d, -conductance);
            matrix.stamp(dd, dd, conductance);
            matrix.stamp_rhs(d, -ieq);
            matrix.stamp_rhs(dd, ieq);
        }
        if self.rd > 1e-12 && di != dd {
            let gd = self.drain_conductance_at(voltages);
            matrix.stamp(dd, dd, gd);
            matrix.stamp(dd, di, -gd);
            matrix.stamp(di, dd, -gd);
            matrix.stamp(di, di, gd);
            let slope = self.drift_resistance_transconductance(voltages, vdd - vdi);
            if slope != 0.0 {
                let ieq = -slope * self.external_drain_source_voltage(voltages);
                matrix.stamp(dd, d, slope);
                matrix.stamp(dd, s, -slope);
                matrix.stamp(di, d, -slope);
                matrix.stamp(di, s, slope);
                matrix.stamp_rhs(dd, -ieq);
                matrix.stamp_rhs(di, ieq);
            }
        }
        let shunt = self.drain_source_conductance();
        if shunt > 0.0 {
            matrix.stamp(d, d, shunt);
            matrix.stamp(d, s, -shunt);
            matrix.stamp(s, d, -shunt);
            matrix.stamp(s, s, shunt);
        }
        if self.gmin_loading.loads_in(large_signal) {
            for (pos, neg, conductance) in self.gmin_branches() {
                matrix.stamp(pos, pos, conductance);
                matrix.stamp(pos, neg, -conductance);
                matrix.stamp(neg, pos, -conductance);
                matrix.stamp(neg, neg, conductance);
            }
        }

        if self.rs > 1e-12 && si != s {
            let _vs = if s > 0 { voltages[s - 1] } else { 0.0 };
            let gs = 1.0 / self.rs;
            matrix.stamp(s, s, gs);
            matrix.stamp(s, si, -gs);
            matrix.stamp(si, s, -gs);
            matrix.stamp(si, si, gs);
        }

        if self.gate_resistance_enabled() {
            let gg = 1.0 / self.rg;
            matrix.stamp(self.gate, self.gate, gg);
            matrix.stamp(self.gate, g, -gg);
            matrix.stamp(g, self.gate, -gg);
            matrix.stamp(g, g, gg);
        }

        if self.d1_series_resistance_enabled() {
            let d1p = self.d1_prime_node();
            let gs = 1.0 / self.d1_rs;
            matrix.stamp(d1p, d1p, gs);
            matrix.stamp(d1p, s, -gs);
            matrix.stamp(s, d1p, -gs);
            matrix.stamp(s, s, gs);
        }

        if let Some((pos, neg, conductance, ieq)) = self.d1_current_branch_terms_at(voltages) {
            matrix.stamp(pos, pos, conductance);
            matrix.stamp(pos, neg, -conductance);
            matrix.stamp(neg, pos, -conductance);
            matrix.stamp(neg, neg, conductance);
            matrix.stamp_rhs(pos, -ieq);
            matrix.stamp_rhs(neg, ieq);
        }

        for (pos, neg, current, conductance, v) in self
            .xyce_level18_bulk_branches(eval_vbs, eval_vds)
            .into_iter()
            .flatten()
        {
            let ieq = current - conductance * v;
            matrix.stamp(pos, pos, conductance);
            matrix.stamp(pos, neg, -conductance);
            matrix.stamp(neg, pos, -conductance);
            matrix.stamp(neg, neg, conductance);
            matrix.stamp_rhs(pos, -ieq);
            matrix.stamp_rhs(neg, ieq);
        }

        // Stamp MOS channel

        // gds stamps
        matrix.stamp(di, di, gds);
        matrix.stamp(di, si, -gds);
        matrix.stamp(si, di, -gds);
        matrix.stamp(si, si, gds);

        // gm stamps (transconductance from gate)
        // For controlled source: Id has gm contribution from Vgs
        // Stamp as: +gm into di from g, -gm into di from si
        matrix.stamp(di, g, gm);
        matrix.stamp(di, si, -gm);
        matrix.stamp(si, g, -gm);
        matrix.stamp(si, si, gm);

        // Body transconductance.
        matrix.stamp(di, b, gmb);
        matrix.stamp(di, si, -gmb);
        matrix.stamp(si, b, -gmb);
        matrix.stamp(si, si, gmb);

        // RHS
        matrix.stamp_rhs(di, -ieq);
        matrix.stamp_rhs(si, ieq);
    }

    /// Stamp the small-signal conductances at the operating point
    /// `voltages`: the Newton Jacobian, with the GMIN conductances only as
    /// the dialect's simulator loads them in AC and noise.
    pub fn stamp_small_signal_ac(&self, voltages: &[Value], matrix: &mut impl MatrixStamper) {
        self.stamp_linearization(voltages, matrix, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpiceDialect;
    use std::collections::HashMap;

    fn xyce_level18_test_device(vdmos_type: VdmosType) -> Vdmos {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 18.0);
        params.insert("VTO".to_string(), 3.5);
        params.insert("RS".to_string(), 0.005);
        params.insert("RD".to_string(), 0.0);
        params.insert("LAMBDA".to_string(), 0.0);
        params.insert("SIGMA0".to_string(), 0.0);
        params.insert("UO".to_string(), 230.0);
        params.insert("VMAX".to_string(), 4.0e4);
        params.insert("DELTA".to_string(), 5.0);
        params.insert("TOX".to_string(), 50.0e-9);

        let instance_params = vec![
            ("W".to_string(), 0.386),
            ("L".to_string(), 2.5e-6),
            ("M".to_string(), 3.0),
        ];

        let mut vdmos = Vdmos::new("m1".to_string(), vdmos_type, 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice)
            .with_instance_params(&params, &instance_params);
        vdmos.set_drain_drift_node(4);
        vdmos
    }

    #[test]
    fn off_instance_holds_its_zero_bias_startup_state_until_newton_moves() {
        // vdmosload.c:116 loads a marked instance at `vgs = vds = 0` on
        // MODEINITJCT. The operating-point seed is primed and then re-evaluated
        // at the same solution before anything is stamped, so the state has to
        // survive that repeat or the keyword never reaches the matrix.
        // Node 1 drain, 2 gate, 3 source, 4 drain drift: vgs = vds = 12.
        let seed = [12.0, 12.0, 0.0, 12.0];
        let mut off = xyce_level18_test_device(VdmosType::NVdmos);
        off.set_initially_off(true);
        assert!(off.is_initially_off());

        for pass in 0..2 {
            off.update(&seed);
            assert_eq!(
                (off.eval_vgs, off.eval_vds, off.eval_vbs),
                (0.0, 0.0, 0.0),
                "pass {pass} must keep the OFF startup state"
            );
            assert_eq!(off.id, 0.0, "a cut-off device carries no drain current");
        }

        // A new iterate retires it, and the device tracks the bias again.
        off.update(&[12.0, 6.0, 0.0, 12.0]);
        assert_ne!(
            (off.eval_vgs, off.eval_vds),
            (0.0, 0.0),
            "OFF is a starting point, not a clamp"
        );

        // An instance whose terminals ideal sources pin never sees a changed
        // bias, so the evaluation count has to retire the state instead.
        let mut pinned = xyce_level18_test_device(VdmosType::NVdmos);
        pinned.set_initially_off(true);
        for _ in 0..8 {
            pinned.update(&seed);
        }
        assert!(
            pinned.id > 0.0,
            "a pinned OFF instance must stop reporting cut off: id={}",
            pinned.id
        );

        // Without the keyword the same seed evaluates at the raw bias.
        let mut active = xyce_level18_test_device(VdmosType::NVdmos);
        assert!(!active.is_initially_off());
        active.update(&seed);
        assert!(active.id > 0.0);
    }

    #[test]
    fn off_instance_keyword_reaches_the_device_through_instance_params() {
        let mut params = HashMap::new();
        params.insert("VTO".to_string(), 3.5);
        let marked = Vdmos::new("m1".to_string(), VdmosType::NVdmos, 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice)
            .with_instance_params(&params, &[("OFF".to_string(), 1.0)]);
        assert!(marked.is_initially_off());

        let plain = Vdmos::new("m2".to_string(), VdmosType::NVdmos, 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice)
            .with_instance_params(&params, &[]);
        assert!(!plain.is_initially_off());
    }

    fn assert_close_derivative(label: &str, actual: Value, expected: Value) {
        let tolerance = 2.0e-5 * expected.abs().max(actual.abs()).max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: analytic={actual:.12e} finite_difference={expected:.12e} diff={:.3e} tol={tolerance:.3e}",
            (actual - expected).abs()
        );
    }

    fn finite_derivatives(
        vdmos: &Vdmos,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value, Value) {
        let delta = 1.0e-6;
        let current = |vg: Value, vd: Value, vb: Value| vdmos.calculate_id_with_body(vg, vd, vb).0;
        (
            (current(vgs + delta, vds, vbs) - current(vgs - delta, vds, vbs)) / (2.0 * delta),
            (current(vgs, vds + delta, vbs) - current(vgs, vds - delta, vbs)) / (2.0 * delta),
            (current(vgs, vds, vbs + delta) - current(vgs, vds, vbs - delta)) / (2.0 * delta),
        )
    }

    #[test]
    fn xyce_level18_forward_linearization_matches_finite_difference() {
        let vdmos = xyce_level18_test_device(VdmosType::NVdmos);
        let linearization = vdmos
            .xyce_level18_linearization(10.0, 5.0, -0.1)
            .expect("topological Xyce LEVEL=18 linearization is available");
        let (gm, gds, gmb) = finite_derivatives(&vdmos, 10.0, 5.0, -0.1);

        assert_close_derivative("gm", linearization.gm, gm);
        assert_close_derivative("gds", linearization.gds, gds);
        assert_close_derivative("gmb", linearization.gmb, gmb);
    }

    #[test]
    fn xyce_level18_reverse_linearization_matches_finite_difference() {
        let vdmos = xyce_level18_test_device(VdmosType::NVdmos);
        let linearization = vdmos
            .xyce_level18_linearization(10.0, -2.0, 0.0)
            .expect("topological Xyce LEVEL=18 linearization is available");
        let (gm, gds, gmb) = finite_derivatives(&vdmos, 10.0, -2.0, 0.0);

        assert_close_derivative("reverse gm", linearization.gm, gm);
        assert_close_derivative("reverse gds", linearization.gds, gds);
        assert_close_derivative("reverse gmb", linearization.gmb, gmb);
    }

    #[test]
    fn xyce_level18_pmos_linearization_matches_finite_difference() {
        let vdmos = xyce_level18_test_device(VdmosType::PVdmos);
        let linearization = vdmos
            .xyce_level18_linearization(-10.0, -5.0, 0.1)
            .expect("topological Xyce LEVEL=18 linearization is available");
        let (gm, gds, gmb) = finite_derivatives(&vdmos, -10.0, -5.0, 0.1);

        assert_close_derivative("pmos gm", linearization.gm, gm);
        assert_close_derivative("pmos gds", linearization.gds, gds);
        assert_close_derivative("pmos gmb", linearization.gmb, gmb);
    }

    /// Near zero bias the body-diode and body-junction depletion charges are
    /// `c0*v*(1 + M*v/(2*VJ))` to second order, and they keep that relative
    /// precision however small the bias: a companion divides the charge's
    /// absolute error by dt, so a charge rounded to a quantum of
    /// `VJ*c0*EPSILON` left a 1e-19 s step unable to move it at all.
    #[test]
    fn junction_depletion_charges_keep_their_relative_precision_near_zero_bias() {
        let biases = [1e-18, -1e-18, 3.4e-18, -3.4e-18, 1e-12, -1e-9];
        let check = |charge: Value, expected: Value, label: &str| {
            assert!(
                (charge - expected).abs() <= expected.abs() * 1e-12,
                "{label}: Q = {charge:e}, expected {expected:e}"
            );
        };
        for (vj, grading) in [(1.11, 0.5), (0.3, 0.33), (0.8, 1.0), (9.99, 1.2861)] {
            let mut params = HashMap::new();
            params.insert("CJO".to_string(), 10.44e-12);
            params.insert("VJ".to_string(), vj);
            params.insert("M".to_string(), grading);
            params.insert("FC".to_string(), 0.5);
            let vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
                .with_params(&params, SpiceDialect::Ngspice);
            // The body diode caps its grading at 0.9.
            let (d1_vj, d1_m) = (vdmos.d1_vj, vdmos.d1_m);
            let c0 = vdmos.d1_depletion_charge_and_capacitance(0.0).1;
            assert!(c0 > 0.0);
            for v in biases {
                let (charge, _) = vdmos.d1_depletion_charge_and_capacitance(v);
                let expected = c0 * v * (1.0 + 0.5 * d1_m * v / d1_vj);
                check(charge, expected, &format!("D1 v={v:e} VJ={d1_vj} M={d1_m}"));
                let (charge, _) =
                    Vdmos::junction_component_charge_and_capacitance(5e-12, vj, grading, 0.5, v);
                let expected = 5e-12 * v * (1.0 + 0.5 * grading * v / vj);
                check(
                    charge,
                    expected,
                    &format!("body v={v:e} PB={vj} M={grading}"),
                );
            }
        }
    }

    #[test]
    fn ngspice_vdmos_capacitance_and_body_diode_parameters_map_without_dialect_duplication() {
        let mut params = HashMap::new();
        params.insert("CGS".to_string(), 27.5e-12);
        params.insert("CGDMIN".to_string(), 2.0e-12);
        params.insert("CGDMAX".to_string(), 24.6e-12);
        params.insert("A".to_string(), 0.58);
        params.insert("IS".to_string(), 1.8e-9);
        params.insert("N".to_string(), 1.5);
        params.insert("RB".to_string(), 0.4);
        params.insert("TT".to_string(), 100.0e-9);
        params.insert("CJO".to_string(), 10.44e-12);
        params.insert("VJ".to_string(), 1.11);
        params.insert("M".to_string(), 0.5);
        params.insert("FC".to_string(), 0.5);

        let vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        let slope = (24.6e-12 - 2.0e-12) / (1.0 + std::f64::consts::FRAC_PI_2);
        let intercept = 24.6e-12 - slope;
        let expected_cgd = slope * (-5.8_f64).atan() + intercept;

        assert!(vdmos.ngspice_capacitance_law);
        assert_eq!(vdmos.cds, 0.0);
        assert_eq!(vdmos.cgs_effective(0.0), 27.5e-12);
        assert!((vdmos.cgd_effective(-10.0) - expected_cgd).abs() < 1.0e-24);
        assert_eq!(vdmos.d1_is, 1.8e-9);
        assert_eq!(vdmos.d1_n, 1.5);
        assert_eq!(vdmos.d1_rs, 0.4);
        assert_eq!(vdmos.d1_tt, 100.0e-9);
        assert_eq!(vdmos.d1_cjo, 10.44e-12);
        assert_eq!(vdmos.d1_vj, 1.11);
        assert_eq!(vdmos.d1_m, 0.5);
        assert_eq!(vdmos.d1_fc, 0.5);
        assert!(vdmos.d1_current_enabled);
    }

    #[test]
    fn instance_multiplier_scales_the_ngspice_gate_capacitance_law() {
        let mut params = HashMap::new();
        params.insert("CGS".to_string(), 0.15e-12);
        params.insert("CGDMIN".to_string(), 0.05e-12);
        params.insert("CGDMAX".to_string(), 0.2e-12);
        params.insert("A".to_string(), 1.2);
        let single = Vdmos::new_pvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice)
            .with_instance_params(&params, &[]);
        let double = Vdmos::new_pvdmos("m2".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice)
            .with_instance_params(&params, &[("M".to_string(), 2.0)]);

        for vgd in [-5.0, -0.3, 0.0, 0.4, 5.0] {
            let (cgs1, cgd1, _) = single.capacitances(vgd, 0.0);
            let (cgs2, cgd2, _) = double.capacitances(vgd, 0.0);
            assert!((cgs2 - 2.0 * cgs1).abs() < 1.0e-27, "cgs at vgd={vgd}");
            assert!(
                (cgd2 - 2.0 * cgd1).abs() < 1.0e-27,
                "cgd at vgd={vgd}: {cgd2:e} vs 2 x {cgd1:e}"
            );
        }
    }

    #[test]
    fn gate_drain_charge_is_the_integral_of_the_cgdmax_cgdmin_law() {
        let mut params = HashMap::new();
        params.insert("CGDMIN".to_string(), 50.0e-12);
        params.insert("CGDMAX".to_string(), 1.1e-9);
        params.insert("A".to_string(), 0.7);
        let vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::BestAvailable);
        let charge = |vgd: f64| {
            vdmos
                .gate_drain_charge_at(vgd)
                .expect("the law has a charge")
        };
        assert_eq!(charge(0.0), 0.0);
        // Simpson's rule over 0..v on a fine grid, and the slope at v.
        for v in [-50.0, -6.0, -0.4, 1.0e-6, 0.3, 2.0, 40.0] {
            let n = 20_000;
            let h = v / n as f64;
            let simpson = (0..=n)
                .map(|k| {
                    let weight = if k == 0 || k == n {
                        1.0
                    } else if k % 2 == 1 {
                        4.0
                    } else {
                        2.0
                    };
                    weight * vdmos.capacitances(k as f64 * h, 0.0).1
                })
                .sum::<f64>()
                * h
                / 3.0;
            assert!(
                (charge(v) - simpson).abs() <= 1.0e-9 * simpson.abs() + 1.0e-24,
                "charge at {v}: {:e} vs {simpson:e}",
                charge(v)
            );
            let dv = 1.0e-6 * v.abs().max(1.0);
            let slope = (charge(v + dv) - charge(v - dv)) / (2.0 * dv);
            let cgd = vdmos.capacitances(v, 0.0).1;
            assert!(
                (slope - cgd).abs() <= 1.0e-6 * cgd,
                "slope at {v}: {slope:e} vs {cgd:e}"
            );
        }
    }

    #[test]
    fn ngspice_vdmos_mtriode_and_weak_inversion_follow_the_reference_equations() {
        let mut params = HashMap::new();
        params.insert("VTO".to_string(), 2.0);
        params.insert("KP".to_string(), 0.2);
        params.insert("LAMBDA".to_string(), 0.0);
        params.insert("MTRIODE".to_string(), 1.375);
        params.insert("KSUBTHRES".to_string(), 0.1);
        params.insert("SUBSHIFT".to_string(), 0.0);

        let vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        let (saturated, saturation_region) = vdmos.calculate_id(4.0, 10.0);
        let strong_overdrive = 0.1 * 20.0_f64.exp().ln_1p();
        let expected_saturated = 0.5 * 0.2 * strong_overdrive.powi(2);
        assert!((saturated - expected_saturated).abs() < 1.0e-12);
        assert_eq!(saturation_region, VdmosRegion::Saturation);

        let (linear, linear_region) = vdmos.calculate_id(4.0, 1.0e-3);
        let scaled_vds = 1.375e-3;
        let expected_linear = 0.2 * scaled_vds * (strong_overdrive - 0.5 * scaled_vds);
        assert!((linear - expected_linear).abs() < 1.0e-12);
        assert_eq!(linear_region, VdmosRegion::Triode);

        let (threshold_current, threshold_region) = vdmos.calculate_id(2.0, 10.0);
        let soft_overdrive = 0.1 * 2.0_f64.ln();
        let expected_threshold = 0.5 * 0.2 * soft_overdrive.powi(2);
        assert!((threshold_current - expected_threshold).abs() < 1.0e-12);
        assert_eq!(threshold_region, VdmosRegion::Cutoff);
    }

    #[test]
    fn the_channels_slopes_are_the_derivatives_of_its_current() {
        let (kp, slope) = (12.0, 0.15);
        let params = HashMap::from([
            ("VTO".to_string(), 2.5),
            ("KP".to_string(), kp),
            ("LAMBDA".to_string(), 0.02),
            ("MTRIODE".to_string(), 1.3),
            ("KSUBTHRES".to_string(), slope),
            ("SUBSHIFT".to_string(), 0.1),
            ("THETA".to_string(), 0.05),
        ]);
        let step = 1.0e-6;
        for vdmos in [
            Vdmos::new_nvdmos("n".to_string(), 1, 2, 3),
            Vdmos::new_pvdmos("p".to_string(), 1, 2, 3),
        ] {
            let p = vdmos.polarity();
            let vdmos = vdmos.with_params(
                &params
                    .iter()
                    .map(|(name, &value)| {
                        (name.clone(), if name == "VTO" { p * value } else { value })
                    })
                    .collect(),
                SpiceDialect::Ngspice,
            );
            for vgs in [-1.0, 1.7, 2.4, 2.7, 4.0, 11.0] {
                for vds in [-20.0, -1.1, -0.01, 0.01, 0.4, 3.0, 80.0] {
                    let (vgs, vds) = (p * vgs, p * vds);
                    let ([current, gm, gds], _) = vdmos.channel(vgs, vds);
                    let difference = |by_vgs: Value, by_vds: Value| {
                        let at = |sign: Value| {
                            vdmos
                                .calculate_id(vgs + sign * by_vgs, vds + sign * by_vds)
                                .0
                        };
                        (at(1.0) - at(-1.0)) / (2.0 * step)
                    };
                    // What a central difference loses to rounding, and to the
                    // third derivative.
                    let bound = 8.0 * Value::EPSILON * current.abs() / step
                        + step * step * kp * (1.0 + 0.02 * vds.abs()) / (slope * slope);
                    for (label, exact, difference) in [
                        ("gm", gm, difference(step, 0.0)),
                        ("gds", gds, difference(0.0, step)),
                    ] {
                        assert!(
                            (exact - difference).abs() <= bound,
                            "{label} at vgs={vgs} vds={vds}: {exact:e} vs {difference:e}"
                        );
                    }
                }
            }
        }
    }

    fn assert_temperature_value(label: &str, actual: Value, expected: Value) {
        let tolerance = 2.0e-14 * actual.abs().max(expected.abs()).max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: actual={actual:.16e} expected={expected:.16e} tolerance={tolerance:.3e}"
        );
    }

    #[test]
    fn xyce_vdmos_temperature_updates_start_from_the_nominal_channel() {
        let params = HashMap::from([("LEVEL".to_string(), 18.0), ("VTO".to_string(), 4.0)]);
        let mut mos =
            Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3).with_params(&params, SpiceDialect::Xyce);
        let values = |mos: &Vdmos| [mos.phi, mos.vth, mos.xyce_surface_mobility];
        let nominal = values(&mos);
        mos.set_temperature(400.0, 300.0);
        let hot = values(&mos);
        assert_ne!(hot, nominal);
        mos.set_temperature(300.0, 300.0);
        assert_eq!(values(&mos), nominal);
        mos.set_temperature(400.0, 300.0);
        assert_eq!(values(&mos), hot);
    }

    #[test]
    fn ngspice_vdmos_default_channel_temperature_scaling_is_repeatable() {
        let params = HashMap::from([
            ("VTO".to_string(), 2.0),
            ("KP".to_string(), 0.65),
            ("RD".to_string(), 0.2),
            ("RS".to_string(), 0.3),
            ("RG".to_string(), 0.4),
            ("KSUBTHRES".to_string(), 0.29),
        ]);
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);

        vdmos.set_temperature(400.0, 300.0);
        assert_temperature_value("default MU", vdmos.kp, 0.65 * (4.0_f64 / 3.0).powf(-1.5));
        assert_temperature_value("default TCVTH", vdmos.vth, 2.0);
        assert_temperature_value("default RD law", vdmos.rd, 0.2);
        assert_temperature_value("default RS law", vdmos.rs, 0.3);
        assert_temperature_value("default RG law", vdmos.rg, 0.4);
        assert_temperature_value("default KSUBTHRES law", vdmos.ngspice_ksubthres, 0.29);

        vdmos.set_temperature(300.0, 300.0);
        assert_temperature_value("restored KP", vdmos.kp, 0.65);
        assert_temperature_value("restored VTH", vdmos.vth, 2.0);
        assert_temperature_value("restored RD", vdmos.rd, 0.2);
        assert_temperature_value("restored RS", vdmos.rs, 0.3);
        assert_temperature_value("restored RG", vdmos.rg, 0.4);
        assert_temperature_value("restored KSUBTHRES", vdmos.ngspice_ksubthres, 0.29);

        vdmos.set_temperature(400.0, 300.0);
        assert_temperature_value(
            "repeat KP does not compound",
            vdmos.kp,
            0.65 * (4.0_f64 / 3.0).powf(-1.5),
        );
    }

    /// The drift resistance under quasi-saturation does not depend on which
    /// way the channel conducts, and grows from `RD` without a step.
    #[test]
    fn a_drift_resistance_does_not_jump_where_the_channel_reverses() {
        let params = HashMap::from([
            ("VTO".to_string(), 2.0),
            ("KP".to_string(), 0.3),
            ("RD".to_string(), 0.3),
            ("RS".to_string(), 0.3),
            ("RQ".to_string(), 5.0),
            ("VQ".to_string(), 1.0),
        ]);
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        vdmos.set_internal_nodes(4, 5);

        // The drain stands 50 mV above the source, the channel 1 nV to either
        // side of zero.
        let resistance = |vds: f64, channel: f64| {
            1.0 / vdmos.drain_conductance_at(&[vds, 8.0, 0.0, channel, 0.0])
        };
        let expected = 0.3 + 5.0 * 0.05 / 1.05;
        assert!((resistance(0.05, 1.0e-9) - expected).abs() < 1.0e-12);
        assert!((resistance(0.05, -1.0e-9) - expected).abs() < 1.0e-12);

        // From zero on it grows by RQ/VQ per volt; below zero it is RD.
        assert!((resistance(1.0e-9, 0.0) - 0.3).abs() < 1.0e-8);
        assert!((resistance(-0.05, 0.0) - 0.3).abs() < 1.0e-12);
    }

    /// LTspice and ngspice-46, `.ac` at 1 MHz of `VDMOS(CJO=1n VJ=1 M=0.5
    /// FC=0.5)` at 150 C: 0.4196 and 0.7423 nF at 5 and 1 V from drain to
    /// source, 1.3379 nF at -0.3 V, 1.5544 at -0.45 V and 1.8166 at -0.6 V.
    #[test]
    fn a_hot_body_diode_stores_its_charge_without_a_step() {
        let params = HashMap::from([
            ("CJO".to_string(), 1.0e-9),
            ("VJ".to_string(), 1.0),
            ("M".to_string(), 0.5),
            ("FC".to_string(), 0.5),
        ]);
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        vdmos.set_temperature(423.15, 300.15);

        for (vd, nanofarads) in [
            (-5.0, 0.4196),
            (-1.0, 0.7423),
            (0.3, 1.3379),
            (0.45, 1.5544),
            (0.6, 1.8166),
        ] {
            let (_, capacitance) = vdmos.d1_depletion_charge_and_capacitance(vd);
            assert!(
                (1.0e9 * capacitance - nanofarads).abs() < 1.0e-4,
                "C at {vd} V: {capacitance:e}"
            );
        }

        let knee = 0.5 * vdmos.d1_temperature_adjusted_junction_potential();
        let (below, _) = vdmos.d1_depletion_charge_and_capacitance(knee - 1.0e-9);
        let (above, capacitance) = vdmos.d1_depletion_charge_and_capacitance(knee + 1.0e-9);
        let expected = 2.0e-9 * capacitance;
        assert!(
            (above - below - expected).abs() < 1.0e-3 * expected,
            "charge moves by {:e} C over 2 nV at the knee, expected {expected:e}",
            above - below
        );
    }

    #[test]
    fn ngspice_vdmos_explicit_temperature_coefficients_follow_vdmostemp() {
        let params = HashMap::from([
            ("VTO".to_string(), 2.5),
            ("KP".to_string(), 0.8),
            ("RD".to_string(), 0.2),
            ("RS".to_string(), 0.3),
            ("RG".to_string(), 0.4),
            ("RQ".to_string(), 0.5),
            ("VQ".to_string(), 4.0),
            ("KSUBTHRES".to_string(), 0.25),
            ("MU".to_string(), -1.2),
            ("TCVTH".to_string(), -2.0e-3),
            ("TEXP0".to_string(), 1.7),
            ("TEXP1".to_string(), 0.3),
            ("TRD1".to_string(), 9.0e-3),
            ("TRD2".to_string(), 9.0e-5),
            ("TRS1".to_string(), 1.0e-3),
            ("TRS2".to_string(), 2.0e-5),
            ("TRG1".to_string(), 3.0e-3),
            ("TRG2".to_string(), 4.0e-5),
            ("TKSUBTHRES1".to_string(), 5.0e-4),
            ("TKSUBTHRES2".to_string(), 6.0e-6),
        ]);
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        let ratio = 350.0_f64 / 300.0;
        let delta = 50.0_f64;

        vdmos.set_temperature(350.0, 300.0);

        assert_temperature_value("explicit MU", vdmos.kp, 0.8 * ratio.powf(-1.2));
        assert_temperature_value("explicit TCVTH", vdmos.vth, 2.5 - 2.0e-3 * delta);
        assert_temperature_value("explicit TEXP0 wins", vdmos.rd, 0.2 * ratio.powf(1.7));
        assert_temperature_value(
            "explicit TRS polynomial",
            vdmos.rs,
            0.3 * (1.0 + 1.0e-3 * delta + 2.0e-5 * delta * delta),
        );
        assert_temperature_value(
            "explicit TRG polynomial",
            vdmos.rg,
            0.4 * (1.0 + 3.0e-3 * delta + 4.0e-5 * delta * delta),
        );
        assert_temperature_value("explicit TEXP1", vdmos.rq, 0.5 * ratio.powf(0.3));
        assert_temperature_value(
            "explicit TKSUBTHRES polynomial",
            vdmos.ngspice_ksubthres,
            0.25 * (1.0 + 5.0e-4 * delta + 6.0e-6 * delta * delta),
        );
    }

    #[test]
    fn ngspice_pvdmos_threshold_coefficient_is_polarity_normalized() {
        let params = HashMap::from([("VTO".to_string(), -3.0), ("TCVTH".to_string(), 2.0e-3)]);
        let mut vdmos = Vdmos::new_pvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);

        vdmos.set_temperature(350.0, 300.0);

        // ngspice stores -3 V + TCVTH*dT and multiplies by the PMOS type (-1)
        // in the load equation, yielding a positive effective threshold of 2.9 V.
        assert_temperature_value("PMOS effective threshold", vdmos.vth, 2.9);
    }

    #[test]
    fn d1_charge_branch_voltage_uses_external_nodes_not_channel_internal_nodes() {
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3);
        vdmos.set_bulk_node(4);
        vdmos.set_internal_nodes(5, 6);
        let voltages = [-0.5, 0.0, 0.0, 0.0, -0.25, 0.1];

        let d1_vds = vdmos.d1_charge_branch_voltage_at(&voltages);

        assert_eq!(d1_vds, -0.5);
    }

    #[test]
    fn pmos_d1_charge_branch_voltage_is_polarity_normalized() {
        let mut vdmos = Vdmos::new_pvdmos("m1".to_string(), 1, 2, 3);
        vdmos.set_bulk_node(4);
        vdmos.set_internal_nodes(5, 6);
        let voltages = [0.5, 0.0, 0.0, 0.0, 0.25, -0.1];

        let d1_vds = vdmos.d1_charge_branch_voltage_at(&voltages);

        assert_eq!(d1_vds, -0.5);
    }

    #[test]
    fn a_limited_iterate_updated_twice_is_limited_once() {
        let mut vdmos = xyce_level18_test_device(VdmosType::NVdmos);
        vdmos.update(&[0.0; 4]);

        // A 10 V gate step out of cutoff, which DEVfetlim holds at vto + 0.5.
        let iterate = [1.0, 10.0, 0.0, 1.0];
        let mut once = vdmos.clone();
        once.update(&iterate);
        assert!(once.limiter_applied);
        let once = (once.eval_vgs, once.eval_vds, once.eval_vbs);

        // The engine updates an iterate after its solve and again before it
        // stamps it; both passes see one limiting.
        vdmos.update(&iterate);
        vdmos.update(&iterate);
        assert_eq!((vdmos.eval_vgs, vdmos.eval_vds, vdmos.eval_vbs), once);

        // A third update at the same raw voltages is the next iteration,
        // which limits again from where this one stopped.
        vdmos.update(&iterate);
        assert!(
            vdmos.eval_vgs > once.0,
            "the next iteration advances: {}",
            vdmos.eval_vgs
        );
    }

    /// An amplifier can hold a gate at kilovolts. Such an iterate, repeated,
    /// is one no limiter touches, whichever way the channel points.
    #[test]
    fn a_settled_iterate_at_kilovolts_is_not_limited() {
        for drain in [0.3, -0.3] {
            let mut vdmos = xyce_level18_test_device(VdmosType::NVdmos);
            let iterate = [drain, -100_000.026_775_988, 0.0, drain];
            for _ in 0..40 {
                vdmos.update(&iterate);
            }
            assert!(!vdmos.limiter_applied, "drain at {drain} V");
            assert_eq!(vdmos.eval_vds, drain);
        }
    }

    /// `DEVICE VOLTLIM=0` (Xyce `voltageLimiterFlag`, N_DEV_VDMOS.C:2836)
    /// takes the gate step DEVfetlim holds at `vto + 0.5` and the body-diode
    /// step DEVpnjlim holds near vcrit.
    #[test]
    fn voltlim_off_takes_the_channel_and_body_diode_unlimited() {
        let params = HashMap::from([("VTO".to_string(), 3.0), ("IS".to_string(), 1.0e-14)]);
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        vdmos.set_voltage_limiting_enabled(false);
        vdmos.update(&[0.0; 3]);
        vdmos.update(&[1.0, 10.0, 0.0]);
        assert_eq!((vdmos.eval_vgs, vdmos.eval_vds), (10.0, 1.0));
        assert!(!vdmos.limiter_applied);
        vdmos.update(&[-2.0, 0.0, 0.0]);
        assert_eq!(vdmos.d1_vd, vdmos.d1_vd_raw);
    }

    /// QSPICE loads 2·GMIN from drain to source, GMIN across a body diode
    /// that conducts and GMIN/50 from the gate to the drain and to the
    /// source; ngspice GMIN across its body diode alone; the Xyce dialect
    /// none; and the Xyce LEVEL=18 card GMIN across D1, beside the GMIN its
    /// bulk-drain junction carries: with IS=D1IS=1e-20 an off device draws
    /// 2·GMIN out of a 10 V drain in Xyce 7.10.
    #[test]
    fn each_dialect_loads_its_simulators_gmin_conductances() {
        let conductances = |dialect, params: &[(&str, Value)]| {
            let params = params
                .iter()
                .map(|&(name, value)| (name.to_string(), value))
                .collect::<HashMap<_, _>>();
            let mut vdmos =
                Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3).with_params(&params, dialect);
            vdmos.set_junction_gmin(1.0e-9);
            vdmos.gmin_conductances()
        };
        let gate = 1.0e-9 / 50.0;
        assert_eq!(
            conductances(SpiceDialect::BestAvailable, &[]),
            (1.0e-9, 2.0e-9, gate)
        );
        assert_eq!(
            conductances(SpiceDialect::BestAvailable, &[("IS", 0.0)]),
            (0.0, 2.0e-9, gate)
        );
        assert_eq!(
            conductances(SpiceDialect::Ngspice, &[("IS", 0.0)]),
            (1.0e-9, 0.0, 0.0)
        );
        assert_eq!(conductances(SpiceDialect::Xyce, &[]), (0.0, 0.0, 0.0));
        assert_eq!(
            conductances(SpiceDialect::BestAvailable, &[("LEVEL", 18.0)]),
            (1.0e-9, 0.0, 0.0)
        );
    }

    #[test]
    fn an_ngspice_card_limits_its_channel_and_body_diode_once_per_iterate() {
        // vdmosload.c:247-266 limits the channel with DEVfetlim and DEVlimvds
        // and 786-800 the body diode with DEVpnjlim, each against the
        // previous iterate. Node 1 drain, 2 gate, 3 source.
        let params = HashMap::from([("VTO".to_string(), 3.0), ("IS".to_string(), 1.0e-14)]);
        let mut vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        assert!(!vdmos.xyce_level18 && vdmos.d1_current_enabled);
        vdmos.update(&[0.0; 3]);

        // A 10 V gate step out of cutoff, which DEVfetlim holds at vto + 0.5;
        // the drain it reverses DEVlimvds holds at -0.5 V.
        let gate_step = [1.0, 10.0, 0.0];
        let mut once = vdmos.clone();
        once.update(&gate_step);
        assert!(once.limiter_applied);
        assert!(
            (once.eval_vgs - 3.5).abs() < 1.0e-12,
            "vgs {}",
            once.eval_vgs
        );
        assert!(
            (once.eval_vds + 0.5).abs() < 1.0e-12,
            "vds {}",
            once.eval_vds
        );
        let once = (once.eval_vgs, once.eval_vds, once.eval_vbs);
        let mut twice = vdmos.clone();
        twice.update(&gate_step);
        twice.update(&gate_step);
        assert_eq!((twice.eval_vgs, twice.eval_vds, twice.eval_vbs), once);

        // A 5 V forward step across the body diode from zero, which DEVpnjlim
        // takes to vt ln(5 / vt) = 0.136 V.
        let diode_step = [-5.0, 0.0, 0.0];
        let mut once = vdmos.clone();
        once.update(&diode_step);
        assert!(once.limiter_applied);
        let vt = once.d1_thermal_voltage();
        let (current, conductance) = once.d1_current_and_conductance(vt * (5.0 / vt).ln());
        assert_eq!(once.id_diode, current);
        let mut twice = vdmos.clone();
        twice.update(&diode_step);
        twice.update(&diode_step);
        assert_eq!(twice.id_diode, current);

        // The stamp linearizes D1 at the limited junction voltage.
        let (_, _, stamped, _) = twice
            .d1_current_branch_terms_at(&diode_step)
            .expect("an ngspice card stamps its body diode");
        assert_eq!(stamped, conductance);

        // The next iteration limits from where this one stopped.
        twice.update(&diode_step);
        assert!(
            twice.id_diode > current && twice.id_diode < 1.0e-6,
            "diode current {}",
            twice.id_diode
        );

        // A fresh device's junction starts at vcrit, where MODEINITJCT seeds
        // it, so even its first iterate is limited.
        let mut fresh = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
            .with_params(&params, SpiceDialect::Ngspice);
        fresh.update(&diode_step);
        let isat = fresh.d1_temperature_adjusted_saturation_current(vt);
        let vcrit = vt * (vt / (std::f64::consts::SQRT_2 * isat)).ln();
        let first = vcrit + vt * (2.0 + ((5.0 - vcrit) / vt - 2.0).ln());
        assert_eq!(fresh.id_diode, fresh.d1_current_and_conductance(first).0);
    }

    /// The conductance entries one stamp leaves, summed per `(row, col)`.
    #[derive(Default)]
    struct EntryStamper(HashMap<(NodeId, NodeId), Value>);

    impl MatrixStamper for EntryStamper {
        fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
            *self.0.entry((row, col)).or_default() += value;
        }

        fn stamp_rhs(&mut self, _index: NodeId, _value: Value) {}
    }

    impl EntryStamper {
        fn at(&self, row: NodeId, col: NodeId) -> Value {
            self.0.get(&(row, col)).copied().unwrap_or(0.0)
        }
    }

    #[test]
    fn rg_puts_the_channel_and_the_gate_charges_behind_an_internal_gate() {
        // Node 1 drain, 2 gate terminal, 3 source, 4 the internal gate.
        for vdmos_type in [VdmosType::NVdmos, VdmosType::PVdmos] {
            let params = HashMap::from([
                ("RG".to_string(), 3.0),
                ("VTO".to_string(), 3.2),
                ("KP".to_string(), 8.0),
            ]);
            let mut vdmos = Vdmos::new("m1".to_string(), vdmos_type, 1, 2, 3)
                .with_params(&params, SpiceDialect::BestAvailable);
            vdmos.set_gate_internal_node(4);
            assert_eq!(vdmos.gate_prime(), 4);
            let p = vdmos.polarity();
            let gate_first = |pair: (NodeId, NodeId)| if p > 0.0 { pair } else { (pair.1, pair.0) };
            assert_eq!(gate_first(vdmos.gate_source_charge_nodes()), (4, 3));
            assert_eq!(gate_first(vdmos.gate_drain_charge_nodes()), (4, 1));
            assert_eq!(gate_first(vdmos.gate_bulk_charge_nodes()), (4, 3));

            // The terminal 0.5 V past the internal gate: the channel sees
            // the internal gate's 4.5 V.
            let voltages = [10.0 * p, 5.0 * p, 0.0, 4.5 * p];
            let (vgs, vgd, _, _) = vdmos.transient_charge_branch_voltages_at(&voltages);
            assert_eq!((vgs, vgd), (4.5, -5.5));
            vdmos.update(&voltages);
            let mut stamps = EntryStamper::default();
            vdmos.stamp_nonlinear(&voltages, &mut stamps, &mut []);
            let gg = 1.0 / 3.0;
            assert_eq!(stamps.at(2, 2), gg);
            assert_eq!(stamps.at(2, 4), -gg);
            assert_eq!(stamps.at(4, 2), -gg);
            assert_eq!(stamps.at(4, 4), gg);
            assert!(vdmos.gm != 0.0);
            assert_eq!(
                stamps.at(1, 4),
                vdmos.gm,
                "the channel takes vgs at the internal gate"
            );
            assert_eq!(
                stamps.at(1, 2),
                0.0,
                "the gate terminal drives the channel only through RG"
            );

            let noise = vdmos.noise_operating_point(&voltages);
            assert_eq!(noise.gate_resistor, Some((2, 4, 3.0)));
            let channel_gm = |vg: Value| vdmos.linearized_operating_point(vg, 10.0 * p, 0.0).2;
            assert_eq!(noise.transconductance, channel_gm(4.5 * p));
            assert_ne!(noise.transconductance, channel_gm(5.0 * p));
        }
    }

    #[test]
    fn without_rg_the_gate_terminal_is_the_gate() {
        for params in [
            HashMap::new(),
            HashMap::from([("RG".to_string(), 0.0)]),
            HashMap::from([("LEVEL".to_string(), 18.0)]),
        ] {
            let vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
                .with_params(&params, SpiceDialect::BestAvailable);
            assert_eq!(vdmos.rg, 0.0, "{params:?}: a card without RG has none");
            assert_eq!(vdmos.gate_prime(), 2);
            assert_eq!(vdmos.gate_source_charge_nodes(), (2, 3));
            let mut stamps = EntryStamper::default();
            vdmos.stamp_nonlinear(&[10.0, 5.0, 0.0], &mut stamps, &mut []);
            assert_eq!(stamps.at(2, 2), 0.0);
            assert!(
                vdmos
                    .noise_operating_point(&[10.0, 5.0, 0.0])
                    .gate_resistor
                    .is_none()
            );
        }
    }

    #[test]
    fn m_parallel_devices_divide_rd_rs_and_rg_on_every_card() {
        // QSPICE and LTspice show RG/2 at M=2 (3 Ω card: 1.510547 Ω real input
        // impedance at 1 MHz against 3.021094 Ω at M=1); ngspice and Xyce
        // divide RD, RS and RG by M.
        for level in [None, Some(18.0)] {
            let mut params = HashMap::from([
                ("RD".to_string(), 1.0),
                ("RS".to_string(), 0.5),
                ("RG".to_string(), 3.0),
            ]);
            if let Some(level) = level {
                params.insert("LEVEL".to_string(), level);
            }
            let vdmos = Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3)
                .with_params(&params, SpiceDialect::BestAvailable)
                .with_instance_params(&params, &[("M".to_string(), 2.0)]);
            assert_eq!(
                (vdmos.rd, vdmos.rs, vdmos.rg),
                (0.5, 0.25, 1.5),
                "LEVEL {level:?}"
            );
        }
    }
}
