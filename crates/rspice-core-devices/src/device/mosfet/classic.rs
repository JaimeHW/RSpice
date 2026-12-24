//! MOSFET (Metal-Oxide-Semiconductor Field-Effect Transistor) device model
//!
//! Implements a Level 1 SPICE MOSFET model (Shichman-Hodges).
//! Supports NMOS and PMOS devices in cutoff, linear, and saturation regions.

use super::legacy_bsim::{LegacyBsimModel, LegacyBsimRegion, LegacyBsimSizedModel};
use super::smooth::{SMOOTH_VOLTAGE, smooth_max, smooth_min, smooth_positive, smooth_step};
use super::{dev_fetlim, dev_limvds, xyce_fetlim, xyce_pnjlim};
use crate::constants::VT_REFERENCE;
use crate::device::traits::{MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice};
use crate::solver::{CscIndex, CscPatternToken, StaticMatrix};
use crate::{NodeId, Value};

/// Separate smoothing width for Vds-dependent region transitions.
///
/// Keep this much smaller than threshold smoothing to avoid artificial channel
/// current at Vds≈0 while retaining C1 continuity for Newton.
mod capacitance;
mod checkpoint;
mod continuation;
#[doc(hidden)]
pub use checkpoint::AcceptedMosfetNonlinearCheckpoint;
mod construction;
mod current;
mod junctions;
mod meyer;
mod mos2;
use mos2::Level2BiasState;
mod mos3;
mod nonlinear;
mod operating_point;
mod periodic;
mod stamping;

const VDS_SMOOTHING: Value = SMOOTH_VOLTAGE * 1e-1;

/// Whether two biases are the same to the last bit.
///
/// One voltage at a time: an array of bits built only to be compared is
/// written in three parts and read back in larger ones, which makes the
/// processor wait for the writes.
#[inline]
fn same_bias(a: [Value; 3], b: [Value; 3]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
}

/// MOSFET type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosType {
    Nmos,
    Pmos,
}

/// MOSFET operating region
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MosRegion {
    Cutoff,
    Linear,
    Saturation,
}

/// Bulk-junction current law used by native classic MOSFET devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum MosBodyJunctionModel {
    /// ngspice's reverse-bias tails past -3 Vt: MOS1, MOS2 and MOS6 stamp
    /// only GMIN plus the saturation-current offset, and MOS3 and MOS9 run a
    /// cubic tail that meets the exponential at -3 Vt.
    NgspiceReverseClamp,
    /// Xyce classic MOS reverse-bias rule: for Vj <= 0 the junction is
    /// linearized from zero bias with slope IS / Vt + GMIN.
    XyceClassicLinearizedReverse,
    /// QSPICE's level 1, 2 and 3 law, which the default dialect runs. A
    /// reverse-biased bulk junction runs its exponential on, as in LTspice
    /// 26.1.1, where ngspice holds it at -IS past -3 Vt: two junctions with
    /// IS=1e-9 at -0.1 V draw 1.958126e-9 A in both, and 2.0e-9 A in ngspice.
    /// Each forward bulk junction runs on its tangent past the bias where its
    /// conductance reaches 1000·M S: a bare NMOS whose bulk sweeps to 6 V
    /// shows exactly 1000 S per forward junction at any GMIN and temperature,
    /// 10000 S at M=10, at every level, while AD/AS with JS move only the
    /// knee. LTspice 17.2.4 limits at M/GMIN; ngspice and Xyce run the
    /// forward exponential on.
    Qspice,
}

/// A channel's current out of the drain, its region, and the slopes `gm`,
/// `gds`, `gmb` and `gss`.
type ChannelPoint = (Value, MosRegion, Value, Value, Value, Value);

/// A [`ChannelPoint`] and the current its linearization leaves at no bias.
type LinearizedChannel = (Value, MosRegion, Value, Value, Value, Value, Value);

/// The onset and saturation voltages a channel was evaluated with, where its
/// law has them at hand.
type ChannelOnset = Option<(Value, Value)>;

/// Pre-computed stamp indices for O(1) matrix access (4-terminal device, but only D and S rows)
/// Note: Gate draws no DC current so has no G row stamps
#[derive(Debug, Clone, Default)]
pub(crate) struct MosfetIndices {
    // Drain row (4 columns)
    pub dd: Option<CscIndex>,
    pub dg: Option<CscIndex>,
    pub ds: Option<CscIndex>,
    pub db: Option<CscIndex>,
    // Source row (4 columns)
    pub sd: Option<CscIndex>,
    pub sg: Option<CscIndex>,
    pub ss: Option<CscIndex>,
    pub sb: Option<CscIndex>,
}

/// Bias-invariant constants used by the classic-MOS transient evaluation
/// kernel.  They live in the engine's compact topology cache rather than in
/// every [`Mosfet`], preserving the hot instance layout for DC/AC and for
/// model families that do not use this fast path.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct ClassicMosTransientConstants {
    sqrt_phi: Value,
    level1_sqrt_phi: Value,
    level1_beta: Value,
    source_body_isat: Value,
    drain_body_isat: Value,
    body_junction_nvt: Value,
    uses_linearized_reverse_body_junction: bool,
    clamps_reverse_body_junction: bool,
    cubic_reverse_body_junction: bool,
    body_junction_charge_mask: u8,
    source_body_vcrit: Value,
    drain_body_vcrit: Value,
    oxide_capacitance_total: Value,
    overlap_capacitances: (Value, Value, Value),
}

impl ClassicMosTransientConstants {
    #[inline]
    #[doc(hidden)]
    pub fn overlap_capacitances(&self) -> (Value, Value, Value) {
        self.overlap_capacitances
    }

    /// Whether the gate holds any charge: it has none without an oxide
    /// thickness and overlaps.
    #[inline]
    #[doc(hidden)]
    pub fn gate_stores_charge(&self) -> bool {
        let (source, drain, bulk) = self.overlap_capacitances;
        [self.oxide_capacitance_total, source, drain, bulk] != [0.0; 4]
    }

    /// [`Mosfet::body_junction_charge_mask`] of the transistor.
    #[inline]
    #[doc(hidden)]
    pub fn body_junction_charge_mask(&self) -> u8 {
        self.body_junction_charge_mask
    }
}

/// Compact Newton linearization consumed by the classic-MOS transient
/// assembler. Keeping these nine scalars contiguous avoids revisiting the
/// complete model-card-sized [`Mosfet`] object after its evaluation pass.
#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct ClassicMosCachedStaticTerms {
    gm: Value,
    gds: Value,
    gmb: Value,
    /// Source diagonal, retained before the inverse-mode derivative sum.
    gss: Value,
    id_eq: Value,
    gbs: Value,
    ieq_bs: Value,
    gbd: Value,
    ieq_bd: Value,
}

/// The static currents of a classic MOS transistor as its last update has
/// them, at its terminal voltages: the channel's from drain to source, the
/// body junctions' from anode to cathode. Where the update linearized away
/// from those voltages the currents follow its slopes to them.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct ClassicMosCurrents {
    pub channel: Value,
    pub body_source: Value,
    pub body_drain: Value,
    /// How the channel's current rises with the gate's, the drain's and the
    /// bulk's voltage and falls with the source's.
    pub gm: Value,
    pub gds: Value,
    pub gmb: Value,
    pub gss: Value,
    /// The conductances of the body junctions.
    pub gbs: Value,
    pub gbd: Value,
    /// `(vgs, vds, vbs)` between the terminals, and where the transistor was
    /// evaluated.
    pub terminal: (Value, Value, Value),
    pub evaluated: (Value, Value, Value),
    /// Whether limiting moved the evaluation by more than the rounding of its
    /// own arithmetic.
    pub limited: bool,
}

/// Immutable topology needed to accumulate one classic-MOS physical residual
/// row. Keeping this compact plan in the transient cache lets row-parallel
/// proofs share only plain values, never the interior-mutability caches carried
/// by the complete circuit and device objects.
#[cfg(feature = "parallel")]
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct ClassicMosResidualRowPlan {
    node_drain: NodeId,
    node_gate: NodeId,
    node_source: NodeId,
    node_bulk: NodeId,
    body_source_anode: NodeId,
    body_source_cathode: NodeId,
    body_drain_anode: NodeId,
    body_drain_cathode: NodeId,
}

#[derive(Debug, Clone, Copy)]
struct ClassicMosValueSlot(usize);

impl ClassicMosValueSlot {
    const ABSENT: usize = usize::MAX;

    #[inline]
    fn from_index(index: Option<CscIndex>) -> Self {
        Self(index.map_or(Self::ABSENT, CscIndex::offset))
    }

    #[inline]
    fn offset(self) -> Option<usize> {
        (self.0 != Self::ABSENT).then_some(self.0)
    }

    #[inline]
    fn checked_index(self, pattern: CscPatternToken) -> Option<CscIndex> {
        self.offset().map(|offset| pattern.bind_offset(offset))
    }
}

#[derive(Debug, Clone, Copy)]
struct ClassicMosValueIndices {
    dd: ClassicMosValueSlot,
    dg: ClassicMosValueSlot,
    ds: ClassicMosValueSlot,
    db: ClassicMosValueSlot,
    sd: ClassicMosValueSlot,
    sg: ClassicMosValueSlot,
    ss: ClassicMosValueSlot,
    sb: ClassicMosValueSlot,
}

impl From<&MosfetIndices> for ClassicMosValueIndices {
    fn from(indices: &MosfetIndices) -> Self {
        Self {
            dd: ClassicMosValueSlot::from_index(indices.dd),
            dg: ClassicMosValueSlot::from_index(indices.dg),
            ds: ClassicMosValueSlot::from_index(indices.ds),
            db: ClassicMosValueSlot::from_index(indices.db),
            sd: ClassicMosValueSlot::from_index(indices.sd),
            sg: ClassicMosValueSlot::from_index(indices.sg),
            ss: ClassicMosValueSlot::from_index(indices.ss),
            sb: ClassicMosValueSlot::from_index(indices.sb),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ClassicMosDiodeStampPlan {
    aa: ClassicMosValueSlot,
    ac: ClassicMosValueSlot,
    ca: ClassicMosValueSlot,
    cc: ClassicMosValueSlot,
}

/// Run-invariant direct-stamp locations for a classic MOS instance.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct ClassicMosStaticStampPlan {
    pattern: CscPatternToken,
    indices: ClassicMosValueIndices,
    node_drain: NodeId,
    node_gate: NodeId,
    node_source: NodeId,
    node_bulk: NodeId,
    body_anode_is_bulk: bool,
    body_source: ClassicMosDiodeStampPlan,
    body_drain: ClassicMosDiodeStampPlan,
}

impl ClassicMosStaticStampPlan {
    #[inline]
    fn body_diode_nodes(&self) -> ((NodeId, NodeId), (NodeId, NodeId)) {
        if self.body_anode_is_bulk {
            (
                (self.node_bulk, self.node_source),
                (self.node_bulk, self.node_drain),
            )
        } else {
            (
                (self.node_source, self.node_bulk),
                (self.node_drain, self.node_bulk),
            )
        }
    }
}

/// The `IC=VDS,VGS,VBS` vector a MOS instance authored.
///
/// ngspice keeps a separate `Given` flag per component (`mos1/mos1par.c`) and
/// `MOS1getic` fills whichever the deck omitted from the node solution, so a
/// vector naming only `VDS` leaves the other two at the circuit's own values.
#[derive(Debug, Clone, Default)]
pub(crate) struct MosfetInitialCondition {
    pub vds: Option<Value>,
    pub vgs: Option<Value>,
    pub vbs: Option<Value>,
}

/// MOSFET device supporting native Berkeley MOS levels and related model paths.
///
/// Terminal connections:
/// - Drain (D)
/// - Gate (G)
/// - Source (S)
/// - Bulk/Body (B)
#[derive(Debug, Clone)]
pub struct Mosfet {
    pub name: String,
    pub mos_type: MosType,

    // Node connections
    pub node_drain: NodeId,
    pub node_gate: NodeId,
    pub node_source: NodeId,
    pub node_bulk: NodeId,

    // Geometry
    /// Channel length (L) in meters
    pub l: Value,
    /// Channel width (W) in meters
    pub w: Value,
    /// Lateral diffusion/channel shortening per side (LD) in meters
    pub ld: Value,

    // Model parameters (Level 1)
    /// Threshold voltage (VTO)
    pub vto: Value,
    /// Transconductance parameter (KP) in A/V^2
    pub kp: Value,
    /// Body effect coefficient (GAMMA)
    pub gamma: Value,
    /// Surface potential (PHI)
    pub phi: Value,
    /// Channel-length modulation (LAMBDA)
    pub lambda: Value,
    /// Bulk junction saturation current (IS)
    pub is_bulk: Value,
    /// Bulk junction saturation current density (JS)
    pub js_bulk: Value,
    /// Oxide capacitance per unit area (COX)
    pub cox: Value,
    /// Zero-bias bulk junction bottom capacitance density (CJ)
    pub cj: Value,
    /// Zero-bias bulk junction sidewall capacitance density (CJSW)
    pub cjsw: Value,
    /// Bulk junction built-in potential (PB)
    pub pb: Value,
    /// Bottom-junction grading coefficient (MJ)
    pub mj: Value,
    /// Sidewall grading coefficient (MJSW)
    pub mjsw: Value,
    /// Forward-bias depletion-capacitance coefficient (FC)
    pub fc: Value,
    /// Explicit zero-bias bulk-drain capacitance override (CBD/CAPBD)
    pub drain_bulk_cap_zero_bias: Option<Value>,
    /// Explicit zero-bias bulk-source capacitance override (CBS/CAPBS)
    pub source_bulk_cap_zero_bias: Option<Value>,
    /// Drain diffusion area (AD)
    pub drain_area: Value,
    /// Source diffusion area (AS)
    pub source_area: Value,
    /// Drain perimeter (PD)
    pub drain_perimeter: Value,
    /// Source perimeter (PS)
    pub source_perimeter: Value,
    /// Device-local junction GMIN used by ngspice-style bulk diode loading.
    pub junction_gmin: Value,
    /// Thermal voltage kT/q at the device operating temperature.
    /// Set by `set_temperature`; defaults to the 27C reference value.
    pub vt: Value,

    // Shared MOS model parameters and level routing.
    /// SPICE MOS model level.
    pub level: i32,
    /// Compatibility policy for the native bulk-junction current law.
    pub(crate) body_junction_model: MosBodyJunctionModel,
    /// Legacy BSIM1/BSIM2 model card for SPICE levels 4 and 5.
    legacy_bsim_model: Option<Box<LegacyBsimModel>>,
    /// Geometry-sized legacy BSIM instance data derived from W/L.
    legacy_bsim_sized: Option<Box<LegacyBsimSizedModel>>,
    /// Mobility at low field (U0) in cm^2/V*s
    pub u0: Value,
    /// U0 exactly as given on the model card, never temperature-scaled.
    /// ngspice's MOS2 velocity-saturation path reads the model mobility
    /// directly (mos2load.c uses MOS2surfaceMobility, not tSurfMob).
    pub u0_card: Value,
    /// First-order mobility degradation (UA)
    pub ua: Value,
    /// Second-order mobility degradation (UB)
    pub ub: Value,
    /// Velocity saturation (VSAT) in m/s
    pub vsat: Value,
    /// DIBL coefficient 1 (ETA0)
    pub eta0: Value,
    /// DIBL coefficient 2 (ETAB)
    pub etab: Value,
    /// Subthreshold swing coefficient (NFACTOR)
    pub nfactor: Value,
    /// Drain saturation voltage coefficient (PCLM)
    pub pclm: Value,
    /// Source/drain resistance (RDSW) in ohm*um
    pub rdsw: Value,

    // Berkeley MOS2 parameters
    /// Substrate doping (NSUB) in cm^-3.
    pub mos2_substrate_doping: Value,
    /// Narrow-channel factor (DELTA).
    pub mos2_narrow_factor: Value,
    /// Critical field exponent (UEXP).
    pub mos2_crit_field_exp: Value,
    /// Critical field (UCRIT) in V/cm.
    pub mos2_crit_field: Value,
    /// Maximum carrier drift velocity (VMAX).
    pub mos2_max_drift_vel: Value,
    /// Junction depth (XJ) in meters.
    pub mos2_junction_depth: Value,
    /// Effective channel charge coefficient (NEFF).
    pub mos2_channel_charge: Value,
    /// Fast surface state density (NFS) in cm^-2.
    pub mos2_fast_surface_state_density: Value,

    // Berkeley MOS3 parameters
    /// Drain-induced barrier lowering coefficient (ETA).
    pub mos3_eta: Value,
    /// Mobility degradation coefficient (THETA).
    pub mos3_theta: Value,
    /// Saturation-field coefficient (KAPPA).
    pub mos3_kappa: Value,
    /// Narrow-channel threshold coefficient (DELTA).
    pub mos3_delta: Value,
    /// Fast surface state density (NFS) in cm^-2.
    pub mos3_fast_surface_state_density: Value,
    /// Maximum carrier drift velocity (VMAX).
    pub mos3_max_drift_velocity: Value,
    /// Junction depth (XJ) in meters.
    pub mos3_junction_depth: Value,
    /// Preprocessed narrow-channel factor from DELTA and oxide capacitance.
    pub mos3_narrow_factor: Value,
    /// Model length adjustment (XL) in meters.
    pub mos3_length_adjust: Value,
    /// Model width adjustment (XW) in meters.
    pub mos3_width_adjust: Value,
    /// Width narrowing term (WD) in meters.
    pub mos3_width_narrow: Value,

    // BSIM4-specific parameters for enhanced short-channel modeling
    /// Short-channel Vth roll-off coefficient 0 (DVT0)
    pub dvt0: Value,
    /// Short-channel Vth roll-off coefficient 1 (DVT1)
    pub dvt1: Value,
    /// Short-channel Vth roll-off body-bias coefficient (DVT2)
    pub dvt2: Value,
    /// First body effect coefficient (K1)
    pub k1: Value,
    /// Second body effect coefficient (K2)
    pub k2: Value,
    /// Gate-source overlap capacitance per width (CGSO) in F/m
    pub cgso: Value,
    /// Gate-drain overlap capacitance per width (CGDO) in F/m
    pub cgdo: Value,
    /// Gate-bulk overlap capacitance per length (CGBO) in F/m
    pub cgbo: Value,
    /// Source/drain sheet resistance (RSH) in ohm/square
    pub rsh: Value,
    /// Drain ohmic resistance (RD); takes precedence over RSH·NRD
    pub rd_model: Value,
    /// Source ohmic resistance (RS); takes precedence over RSH·NRS
    pub rs_model: Value,
    /// Drain diffusion squares (NRD instance parameter)
    pub nrd: Value,
    /// Source diffusion squares (NRS instance parameter)
    pub nrs: Value,
    /// Resolved thermal-noise temperature offset in kelvin for the channel
    /// and parasitic thermal sources. TEMP establishes an absolute source
    /// temperature; otherwise DTEMP offsets the analysis temperature.
    pub noise_temperature_offset: Value,
    /// Authored absolute instance TEMP retained without subtraction from the
    /// analysis temperature. `None` selects ambient plus the offset above.
    pub(crate) noise_absolute_temperature: Option<Value>,
    /// Flicker noise coefficient (KF)
    pub kf: Value,
    /// Flicker exponent: current for NLEV=0/1 and Xyce; frequency for NLEV=2/3.
    pub af: Value,
    /// Flicker frequency exponent for native NLEV=0/1 (EF).
    pub ef: Value,
    /// Channel thermal-noise coefficient (gamma)
    pub thermal_noise_gamma: Value,
    /// Noise model selector (NLEV); defaults to 2, with -1 retaining an invalid card.
    pub nlev: i32,
    /// NLEV=3 channel thermal-noise scale (GDSNOI)
    pub gdsnoi: Value,
    /// Number of parallel instances (M·NF). Geometry stays per instance;
    /// channel, junction, charge and noise contributions scale independently.
    pub multiplicity: Value,

    // Level 6 (double-exponent/simplified) MOSFET parameters
    /// Current gain coefficient (KC) - drain current multiplier
    pub kc: Value,
    /// Current gain exponent (NC) - affects Vgs dependence
    pub nc: Value,
    /// Voltage clipping coefficient (KV) - saturation factor
    pub kv: Value,
    /// Voltage clipping exponent (NV) - affects Vds dependence  
    pub nv: Value,
    /// Secondary back-gate effect coefficient (GAMMA1)
    pub gamma1: Value,
    /// Drain-induced threshold modulation coefficient (SIGMA)
    pub sigma: Value,
    /// First-order channel length modulation (LAMBDA0)
    pub lambda0: Value,
    /// Second-order channel length modulation (LAMBDA1)
    pub lambda1: Value,

    // Operating point values
    vgs: Value,
    vds: Value,
    vbs: Value,
    eval_vgs: Value,
    eval_vds: Value,
    eval_vbs: Value,
    id: Value,
    gm: Value,
    gds: Value,
    gmb: Value,
    /// Source diagonal, retained before the inverse-mode derivative sum.
    gss: Value,
    id_eq: Value,
    ibs: Value,
    gbs: Value,
    ibd: Value,
    gbd: Value,
    region: MosRegion,

    // Previous iteration values
    vgs_prev: Value,
    vds_prev: Value,
    vbs_prev: Value,
    eval_vgs_prev: Value,
    eval_vds_prev: Value,
    eval_vbs_prev: Value,
    id_prev: Value,
    gm_prev: Value,
    gout_prev: Value,
    gmb_prev: Value,
    ibs_prev: Value,
    gbs_prev: Value,
    ibd_prev: Value,
    gbd_prev: Value,
    has_branch_history: bool,
    /// Whether cached currents and conductances reflect the active device law.
    /// Runtime GMIN/temperature/model changes invalidate this independently
    /// from branch history, which remains necessary for Newton convergence.
    linearization_cache_valid: bool,
    /// Level-2 onset and saturation voltages at the last two biases an
    /// update evaluated, for the Meyer state and the limiting that follow.
    level2_bias_states: [Level2BiasState; 2],
    /// The deck marked this instance `OFF`.
    initial_off: bool,
    /// The instance `IC=` vector and the operating-point startup state, never
    /// on a hot path, so they stay indirect like every other cold payload on
    /// this instance.
    cold: Option<Box<MosfetCold>>,
    /// The startup state of the first operating-point load (an `OFF`
    /// instance's zero bias, or the MODEINITJCT seed) is still unspent.
    initial_off_seed_pending: bool,
    /// How many consecutive evaluations the pending startup state has served
    /// at an unchanged terminal bias.
    initial_off_seed_evaluations: u8,
    /// The last `update` began an iterate that no second `update` has seen
    /// yet (see `update_impl`).
    update_open: bool,
    /// The last `update` limited a bulk junction with pnjlim: Xyce's
    /// `limitedFlag`, set from pnjlim's `Check` (N_DEV_MOSFET1/2/3.C).
    junction_limited: bool,
    /// Report Xyce's transient device-convergence status (no junction
    /// limiting) instead of the SPICE current-prediction test.
    native_xyce_transient_convergence: bool,
    /// Follow ngspice's classic-MOS convergence test and step limiters where
    /// Xyce's differ (the ngspice and default dialects): its convTest on the
    /// drain and bulk currents alone, not Xyce's branch-voltage step test,
    /// and its DEVfetlim and DEVpnjlim, not Xyce's DeviceSupport ones.
    ngspice_dialect: bool,
    /// Boltzmann's constant and the electron charge of the simulator the
    /// dialect follows: the thermal voltage, the NSUB preprocessing and the
    /// fast-surface-state charge read them.
    physical_constants: crate::constants::PhysicalConstants,
    /// Derive a level-3 PHI from NSUB with an intrinsic density of
    /// 1.45e10 cm^-3 at any TNOM, as QSPICE does, not with ngspice's density
    /// moved to TNOM.
    fixed_intrinsic_density: bool,
    /// Cut a level-2 channel without fast surface states off at VBIN, as
    /// ngspice does (the ngspice dialect), not at VON as QSPICE, LTspice and
    /// Xyce do.
    level2_vbin_cutoff: bool,
    /// Hold an `OFF` instance through Xyce's initFixFlag (the Xyce dialect)
    /// instead of ngspice's MODEINITFIX.
    xyce_initial_fix: bool,
    /// Xyce's global `DEVICE VOLTLIM`: the first operating-point load takes
    /// the MODEINITJCT seed and every iterate runs fetlim, limvds and
    /// pnjlim. Cleared, each load reads the solution as it stands.
    voltage_limiting: bool,
    /// QSPICE's and LTspice's channel GMIN: the junction GMIN also shunts a
    /// level 1, 2 or 3 channel, drain to source.
    channel_gmin: bool,

    /// Pre-computed matrix indices for O(1) stamping
    pub(crate) indices: MosfetIndices,
}

/// Mutable Newton/limiting state for a classic MOS instance.
///
/// Circuit rollback must preserve these values, but cloning the complete
/// [`Mosfet`] also copies its name, model card, geometry, and linked matrix
/// indices. Keeping a compact state record makes transient checkpoints scale
/// with the actual mutable solver state instead of the full device model.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub struct MosfetNonlinearState {
    junction_gmin: Value,
    vt: Value,
    vgs: Value,
    vds: Value,
    vbs: Value,
    eval_vgs: Value,
    eval_vds: Value,
    eval_vbs: Value,
    id: Value,
    gm: Value,
    gds: Value,
    gmb: Value,
    /// Source diagonal, retained before the inverse-mode derivative sum.
    gss: Value,
    id_eq: Value,
    ibs: Value,
    gbs: Value,
    ibd: Value,
    gbd: Value,
    region: MosRegion,
    vgs_prev: Value,
    vds_prev: Value,
    vbs_prev: Value,
    eval_vgs_prev: Value,
    eval_vds_prev: Value,
    eval_vbs_prev: Value,
    id_prev: Value,
    gm_prev: Value,
    gout_prev: Value,
    gmb_prev: Value,
    ibs_prev: Value,
    gbs_prev: Value,
    ibd_prev: Value,
    gbd_prev: Value,
    has_branch_history: bool,
    linearization_cache_valid: bool,
    initial_off_seed_pending: bool,
    initial_off_seed_evaluations: u8,
    operating_point_startup: Option<InitialFixHold>,
    update_open: bool,
    junction_limited: bool,
}

/// Cold per-instance payloads of a classic MOSFET, allocated only while one is
/// present.
#[derive(Debug, Clone, Default)]
pub(crate) struct MosfetCold {
    /// Instance `IC=VDS,VGS,VBS`, read once at `UIC` transient startup.
    pub(crate) initial_condition: Option<MosfetInitialCondition>,
    /// Present while an operating-point solve has primed the instance and its
    /// startup state is pending: the MODEINITJCT seed applies, and an `OFF`
    /// instance holds its zero bias through MODEINITFIX.
    pub(crate) operating_point_startup: Option<OperatingPointStartup>,
}

/// The MODEINITFIX bookkeeping of a primed classic MOSFET. Convergence checks
/// only borrow the device, and parallel passes share it, so it sits behind a
/// lock.
#[derive(Debug, Default)]
pub(crate) struct OperatingPointStartup {
    hold: std::sync::Mutex<InitialFixHold>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct InitialFixHold {
    /// The held `OFF` bias and load count at the last convergence check.
    pub(crate) last_check: Option<([Value; 3], u8)>,
    /// A convergence check found the circuit settled around the held `OFF`
    /// instance; the next load releases it.
    pub(crate) release_requested: bool,
    /// Under Xyce's initFixFlag: the operating-point loads begun so far.
    pub(crate) xyce_loads: u8,
    /// Under Xyce's initFixFlag: this load evaluates the iterate, as no
    /// instance limited a junction on the load before it.
    pub(crate) xyce_released: bool,
}

impl OperatingPointStartup {
    fn with_hold(hold: InitialFixHold) -> Self {
        Self {
            hold: std::sync::Mutex::new(hold),
        }
    }

    pub(crate) fn hold(&self) -> InitialFixHold {
        *self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn set_hold(&self, hold: InitialFixHold) {
        *self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hold;
    }
}

impl Clone for OperatingPointStartup {
    fn clone(&self) -> Self {
        Self::with_hold(self.hold())
    }
}

impl Mosfet {
    #[doc(hidden)]
    pub fn nonlinear_state_snapshot(&self) -> MosfetNonlinearState {
        MosfetNonlinearState {
            junction_gmin: self.junction_gmin,
            vt: self.vt,
            vgs: self.vgs,
            vds: self.vds,
            vbs: self.vbs,
            eval_vgs: self.eval_vgs,
            eval_vds: self.eval_vds,
            eval_vbs: self.eval_vbs,
            id: self.id,
            gm: self.gm,
            gds: self.gds,
            gmb: self.gmb,
            gss: self.gss,
            id_eq: self.id_eq,
            ibs: self.ibs,
            gbs: self.gbs,
            ibd: self.ibd,
            gbd: self.gbd,
            region: self.region,
            vgs_prev: self.vgs_prev,
            vds_prev: self.vds_prev,
            vbs_prev: self.vbs_prev,
            eval_vgs_prev: self.eval_vgs_prev,
            eval_vds_prev: self.eval_vds_prev,
            eval_vbs_prev: self.eval_vbs_prev,
            id_prev: self.id_prev,
            gm_prev: self.gm_prev,
            gout_prev: self.gout_prev,
            gmb_prev: self.gmb_prev,
            ibs_prev: self.ibs_prev,
            gbs_prev: self.gbs_prev,
            ibd_prev: self.ibd_prev,
            gbd_prev: self.gbd_prev,
            has_branch_history: self.has_branch_history,
            linearization_cache_valid: self.linearization_cache_valid,
            initial_off_seed_pending: self.initial_off_seed_pending,
            initial_off_seed_evaluations: self.initial_off_seed_evaluations,
            operating_point_startup: self
                .operating_point_startup()
                .map(OperatingPointStartup::hold),
            update_open: self.update_open,
            junction_limited: self.junction_limited,
        }
    }

    #[doc(hidden)]
    pub fn restore_nonlinear_state(&mut self, state: MosfetNonlinearState) {
        self.forget_level2_bias_states();
        self.junction_gmin = state.junction_gmin;
        self.vt = state.vt;
        self.vgs = state.vgs;
        self.vds = state.vds;
        self.vbs = state.vbs;
        self.eval_vgs = state.eval_vgs;
        self.eval_vds = state.eval_vds;
        self.eval_vbs = state.eval_vbs;
        self.id = state.id;
        self.gm = state.gm;
        self.gds = state.gds;
        self.gmb = state.gmb;
        self.gss = state.gss;
        self.id_eq = state.id_eq;
        self.ibs = state.ibs;
        self.gbs = state.gbs;
        self.ibd = state.ibd;
        self.gbd = state.gbd;
        self.region = state.region;
        self.vgs_prev = state.vgs_prev;
        self.vds_prev = state.vds_prev;
        self.vbs_prev = state.vbs_prev;
        self.eval_vgs_prev = state.eval_vgs_prev;
        self.eval_vds_prev = state.eval_vds_prev;
        self.eval_vbs_prev = state.eval_vbs_prev;
        self.id_prev = state.id_prev;
        self.gm_prev = state.gm_prev;
        self.gout_prev = state.gout_prev;
        self.gmb_prev = state.gmb_prev;
        self.ibs_prev = state.ibs_prev;
        self.gbs_prev = state.gbs_prev;
        self.ibd_prev = state.ibd_prev;
        self.gbd_prev = state.gbd_prev;
        self.has_branch_history = state.has_branch_history;
        self.linearization_cache_valid = state.linearization_cache_valid;
        self.initial_off_seed_pending = state.initial_off_seed_pending;
        self.initial_off_seed_evaluations = state.initial_off_seed_evaluations;
        self.set_operating_point_startup(
            state
                .operating_point_startup
                .map(OperatingPointStartup::with_hold),
        );
        self.update_open = state.update_open;
        self.junction_limited = state.junction_limited;
    }

    /// Select Xyce's native transient device-convergence status for this
    /// run. The engine enables it only after the DC/startup solve, so the
    /// operating point keeps the strict SPICE test. Only Xyce's levels 1-3
    /// report `!limitedFlag` alone (N_DEV_MOSFET1.h:771-774); its level 6
    /// also waits for a second Newton iterate, so it keeps the strict test.
    #[doc(hidden)]
    pub fn set_native_xyce_transient_convergence(&mut self, enabled: bool) {
        self.native_xyce_transient_convergence =
            enabled && matches!(self.level, 1..=3) && !self.uses_legacy_bsim();
    }

    /// Select ngspice's classic-MOS convergence test and step limiters for
    /// this instance where Xyce's differ: convTest on the drain and bulk
    /// currents alone, as in every ngspice MOS1/2/3/6/9 and BSIM1 convTest
    /// (mos2conv.c:42-95, b1cvtest.c), where Xyce keeps its branch-voltage
    /// step test; and DEVfetlim and DEVpnjlim (devsup.c), where Xyce limits
    /// with the original SPICE pnjlim and a longer fetlim turn-on step. The
    /// engine clears it in the Xyce dialect.
    #[doc(hidden)]
    pub fn set_ngspice_dialect(&mut self, enabled: bool) {
        self.ngspice_dialect = enabled;
        self.forget_level2_bias_states();
    }

    /// Take the physical constants of the simulator the dialect follows.
    /// Set them before the model card, whose NSUB preprocessing reads them,
    /// and before the temperature.
    #[doc(hidden)]
    pub fn set_physical_constants(&mut self, constants: crate::constants::PhysicalConstants) {
        self.physical_constants = constants;
        self.linearization_cache_valid = false;
        self.forget_level2_bias_states();
    }

    /// Derive a level-3 PHI from NSUB with an intrinsic density of
    /// 1.45e10 cm^-3 at any TNOM, as MOS1 and MOS2 do, instead of ngspice's
    /// density moved to TNOM (`mos3temp.c:49-53`). QSPICE runs it: a level-3
    /// card with NSUB=1e16 and NFS=1e11 draws the same subthreshold current as
    /// one whose PHI is `2*k*TNOM/q*ln(1e16/1.45e10)`, at TNOM 27 C and 127 C
    /// alike, where the density at TNOM would move it by 3.5e-4 and 0.84.
    /// Set it before the model card. The engine sets it in the default dialect.
    #[doc(hidden)]
    pub fn set_fixed_intrinsic_density(&mut self, enabled: bool) {
        self.fixed_intrinsic_density = enabled;
    }

    /// Without fast surface states, cut a level-2 channel off at
    /// `vgs <= vbin`, as ngspice does (mos2load.c:676), instead of at
    /// `vgs <= von`. Between the two, ngspice runs the strong-inversion
    /// equations with a negative overdrive, and its drain current flows
    /// backwards; QSPICE, LTspice and Xyce (N_DEV_MOSFET2.C:2183-2190) carry
    /// no channel current there. The engine sets it in the ngspice dialect
    /// alone.
    #[doc(hidden)]
    pub fn set_level2_vbin_cutoff(&mut self, enabled: bool) {
        self.level2_vbin_cutoff = enabled;
        self.forget_level2_bias_states();
    }

    /// Hold an `OFF` instance through Xyce's initFixFlag instead of ngspice's
    /// MODEINITFIX (see [`Self::begin_operating_point_load`]). The engine sets
    /// it in the Xyce dialect.
    #[doc(hidden)]
    pub fn set_xyce_initial_fix(&mut self, enabled: bool) {
        self.xyce_initial_fix = enabled;
    }

    /// Apply Xyce's global `DEVICE VOLTLIM` policy. Xyce's `voltageLimiterFlag`
    /// gates both the initJct seed and the fetlim/limvds/pnjlim sequence
    /// (N_DEV_MOSFET1.C:2787, 2866, and the level 2/3/6 twins); an `OFF`
    /// instance opens at zero bias either way (:2823).
    #[doc(hidden)]
    pub fn set_voltage_limiting_enabled(&mut self, enabled: bool) {
        self.voltage_limiting = enabled;
    }

    /// Shunt the channel of a level 1, 2 or 3 instance with the junction
    /// GMIN, drain to source, as QSPICE and LTspice load those levels. Over
    /// its junction conductance an off NMOS shows `.options gmin` between
    /// drain and source in both: QSPICE 9.96e-16, 9.999e-13 and 1.000e-9 S,
    /// LTspice 9.96e-16, 1e-12 and 1e-9 S, at gmin 1e-15, 1e-12 and 1e-9.
    /// QSPICE has no level 6 or 9 and LTspice shunts neither. ngspice
    /// (mos1load.c) and Xyce load GMIN on the junctions alone.
    #[doc(hidden)]
    pub fn set_channel_gmin_enabled(&mut self, enabled: bool) {
        if enabled != self.channel_gmin {
            self.channel_gmin = enabled;
            self.linearization_cache_valid = false;
        }
    }

    /// Begin one operating-point load of a classic MOS population. Under
    /// Xyce's initFixFlag an `OFF` instance holds its zero bias at the first
    /// load (initJct) and at every later one that follows a load in which any
    /// instance limited a junction: initFixFlag is `!all_devices_converged`
    /// past the first Newton iterate (N_DEV_SolverState.C:416-422), a MOSFET
    /// converges as `!limitedFlag` (N_DEV_MOSFET3.h:650, set from pnjlim's
    /// `Check` at N_DEV_MOSFET3.C:1769), and the flag zeroes an `OFF`
    /// instance's bias (N_DEV_MOSFET3.C:1695-1700). Every other load evaluates
    /// the iterate. `last_iterate` keeps the iterate of the last load, so the
    /// second update of one iterate keeps its decision.
    #[doc(hidden)]
    pub fn begin_operating_point_load(
        devices: &[Mosfet],
        iterate: &[Value],
        last_iterate: &mut Vec<Value>,
    ) {
        if !devices.iter().any(Mosfet::follows_xyce_initial_fix) {
            last_iterate.clear();
            return;
        }
        if last_iterate.len() == iterate.len()
            && last_iterate
                .iter()
                .zip(iterate)
                .all(|(last, next)| last.to_bits() == next.to_bits())
        {
            return;
        }
        last_iterate.clear();
        last_iterate.extend_from_slice(iterate);
        let initial_fix = devices.iter().any(|mosfet| mosfet.junction_limited);
        for mosfet in devices
            .iter()
            .filter(|mosfet| mosfet.follows_xyce_initial_fix())
        {
            if let Some(startup) = mosfet.operating_point_startup() {
                let mut hold = startup.hold();
                hold.xyce_released = hold.xyce_loads > 0 && !initial_fix;
                hold.xyce_loads = hold.xyce_loads.saturating_add(1);
                startup.set_hold(hold);
            }
        }
    }

    /// An `OFF` instance an operating-point solve primed, held through Xyce's
    /// initFixFlag.
    fn follows_xyce_initial_fix(&self) -> bool {
        self.xyce_initial_fix
            && self.initial_off
            && self.initial_off_seed_pending
            && self.operating_point_startup().is_some()
    }

    /// The deck marked this instance `OFF`, so its first Newton evaluation
    /// starts from the zero-junction state of mos1load.c's MODEINITJCT arm.
    pub(crate) fn set_initially_off(&mut self, off: bool) {
        self.initial_off = off;
    }

    /// Enter an operating-point solve. A cold one starts with the
    /// MODEINITJCT load and arms a pending startup state; a spent one stays
    /// spent, so continuation retries and later sweep points cannot replay
    /// it. A solve warm-started from a solved bias skips the startup state, as
    /// ngspice's later sweep points do (MODEINITPRED).
    #[doc(hidden)]
    pub fn enter_operating_point(&mut self, warm_start: bool) {
        if warm_start {
            self.retire_startup_state();
        } else if self.initial_off_seed_pending && self.operating_point_startup().is_none() {
            self.set_operating_point_startup(Some(OperatingPointStartup::default()));
        }
    }

    pub(in crate::device::mosfet) fn operating_point_startup(
        &self,
    ) -> Option<&OperatingPointStartup> {
        self.cold.as_deref()?.operating_point_startup.as_ref()
    }

    /// Install or clear the startup state, dropping an emptied cold payload.
    pub(in crate::device::mosfet) fn set_operating_point_startup(
        &mut self,
        startup: Option<OperatingPointStartup>,
    ) {
        if startup.is_some() {
            self.cold
                .get_or_insert_with(Default::default)
                .operating_point_startup = startup;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.operating_point_startup = None;
            if cold.initial_condition.is_none() {
                self.cold = None;
            }
        }
    }

    /// The bias a pending startup state evaluates instead of the Newton
    /// iterate (mos1load.c:397-410, and its level 2/3/6/9 twins):
    /// `vbs = vgs = vds = 0` for an `OFF` instance, else, in the first
    /// operating-point load, `vgs = VTO, vds = 0, vbs = -1` in model space.
    pub(in crate::device::mosfet) fn pending_startup_bias(&self) -> Option<(Value, Value, Value)> {
        if !self.initial_off_seed_pending {
            return None;
        }
        if self.initial_off {
            let released = self.xyce_initial_fix
                && self
                    .operating_point_startup()
                    .is_some_and(|startup| startup.hold().xyce_released);
            return (!released).then_some((0.0, 0.0, 0.0));
        }
        // An instance `IC=` vector would be ngspice's seed instead; those
        // instances keep starting from the Newton iterate, as every instance
        // does without `DEVICE VOLTLIM`.
        let seeded = self.voltage_limiting
            && self.operating_point_startup().is_some()
            && matches!(self.level, 1 | 2 | 3 | 6 | 9)
            && !self.uses_legacy_bsim()
            && self
                .cold
                .as_deref()
                .is_none_or(|cold| cold.initial_condition.is_none());
        seeded.then(|| (self.vto, 0.0, -self.polarity()))
    }

    /// True when the deck marked this instance `OFF`.
    ///
    /// The seeding itself reads `initial_off` directly; this accessor is how
    /// the construction tests assert that the deck's `OFF` keyword landed.
    #[cfg(test)]
    pub(crate) fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// The instance `IC=VDS,VGS,VBS` components, as far as the deck gave them.
    ///
    /// `mos1load.c` reads them only through the `MODEINITJCT` chain that
    /// requires `MODEUIC` to keep a non-zero vector (`mos1load.c:398-408`), so
    /// an ordinary operating point must ignore them.
    #[doc(hidden)]
    pub fn transient_initial_condition(
        &self,
    ) -> Option<(Option<Value>, Option<Value>, Option<Value>)> {
        let ic = self.cold.as_deref()?.initial_condition.as_ref()?;
        Some((ic.vds, ic.vgs, ic.vbs))
    }

    /// The authored `IC=` vector, allocating the cold payload on first write.
    pub(crate) fn initial_condition_mut(&mut self) -> &mut MosfetInitialCondition {
        self.cold
            .get_or_insert_with(Default::default)
            .initial_condition
            .get_or_insert_with(Default::default)
    }

    /// True when this instance uses the Berkeley MOS3 equation core.
    pub(in crate::device::mosfet::classic) fn uses_mos3_core(&self) -> bool {
        matches!(self.level, 3 | 9)
    }

    /// Operating-point family label for classic MOSFET-backed devices.
    pub fn device_kind(&self) -> crate::op_label::OpLabel {
        if self.level == 9 {
            crate::op_label::OpLabel::MOS9
        } else {
            crate::op_label::OpLabel::MOSFET
        }
    }

    /// True when this instance runs the legacy BSIM1/BSIM2 equations rather
    /// than the classic level 1/2/3/6 models.
    #[doc(hidden)]
    pub fn uses_legacy_bsim(&self) -> bool {
        self.legacy_bsim_model.is_some()
    }

    /// The authored absolute instance TEMP its noise sources radiate at, or
    /// `None` for ambient plus the noise temperature offset.
    #[doc(hidden)]
    pub fn noise_absolute_temperature(&self) -> Option<Value> {
        self.noise_absolute_temperature
    }

    /// Record the authored absolute instance TEMP for the noise sources.
    #[doc(hidden)]
    pub fn set_noise_absolute_temperature(&mut self, temperature: Option<Value>) {
        self.noise_absolute_temperature = temperature;
    }
}
