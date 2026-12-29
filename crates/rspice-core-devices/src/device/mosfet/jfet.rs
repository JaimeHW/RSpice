//! JFET (Junction Field-Effect Transistor) Device Model
//!
//! Implements native JFET-family models for N-channel and P-channel devices,
//! including Shichman-Hodges level 1, Xyce Sydney level 1, ngspice
//! Parker-Skellern JFET2, Xyce modified-Shockley JFET2, and the
//! MESFET/HFET-compatible variants.
//!
//! # Model Equations
//!
//! For N-JFET (P-JFET uses opposite polarities):
//!
//! **Cutoff** (Vgs - Vto ≤ 0):
//! ```text
//! Ids = 0
//! ```
//!
//! **Linear** (Vds < Vgs - Vto):
//! ```text
//! Ids = Beta * (2*(Vgs-Vto)*Vds - Vds²) * (1 + Lambda*Vds)
//! ```
//!
//! **Saturation** (Vds ≥ Vgs - Vto):
//! ```text
//! Ids = Beta * (Vgs - Vto)² * (1 + Lambda*Vds)
//! ```
//!
//! where Beta is typically derived from IDSS: `Beta = IDSS / Vto²`
//!
//! # Example
//!
//! ```ignore
//! J1 drain gate source JMOD
//! .MODEL JMOD NJF(VTO=-2 BETA=1E-3 LAMBDA=0.01)
//! ```

use super::dev_fetlim;
use crate::NodeId;
use crate::Value;
use crate::device::traits::{MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice};
use crate::solver::{CscIndex, StaticMatrix};
use std::fmt;

use bias::HfetGateDiodePair;

mod bias;
mod capacitance;
mod construction;
mod jfet2;
mod load;
mod mesa;
mod params;
mod stamping;

#[doc(hidden)]
pub use load::{JfetCard, JfetStand};

//=============================================================================
// JFET Type
//=============================================================================

/// JFET channel type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JfetType {
    /// N-channel JFET (current flows drain to source)
    NJF,
    /// P-channel JFET (current flows source to drain)
    PJF,
}

impl JfetType {
    /// Get polarity multiplier (+1 for NJF, -1 for PJF)
    pub fn polarity(&self) -> Value {
        match self {
            JfetType::NJF => 1.0,
            JfetType::PJF => -1.0,
        }
    }
}

/// Channel current model selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JfetChannelModel {
    /// Classic Shichman-Hodges JFET equations.
    ShichmanHodges,
    /// Xyce level-1 Sydney University JFET equations.
    XyceSydney,
    /// ngspice JFET2 Parker-Skellern short-channel JFET/MESFET equations.
    ParkerSkellern,
    /// Xyce JFET level-2 modified-Shockley equations.
    XyceModifiedShockley,
    /// Berkeley SPICE level-1 MESFET equations (`mes` device).
    LegacyMesfet,
    /// HFET1-compatible MESFET channel equations (ngspice-derived).
    Hfet1,
}

/// Deterministic Parker-Skellern small-signal evaluation failure.
///
/// This stays inside the core device/engine boundary: the engine adds the
/// instance name and analysis frequency when widening it to a simulation
/// error.  Keeping failure distinct from a zero-valued term prevents invalid
/// model arithmetic from silently removing authored device physics.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub enum JfetAcError {
    InvalidValue {
        quantity: &'static str,
        value: Value,
    },
    NonFiniteValue {
        quantity: &'static str,
        value: Value,
    },
    DegenerateDenominator {
        quantity: &'static str,
        value: Value,
    },
}

impl fmt::Display for JfetAcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidValue { quantity, value } => {
                write!(formatter, "invalid {quantity} value {value}")
            }
            Self::NonFiniteValue { quantity, value } => {
                write!(
                    formatter,
                    "{quantity} evaluated to non-finite value {value}"
                )
            }
            Self::DegenerateDenominator { quantity, value } => {
                write!(formatter, "{quantity} is numerically singular ({value})")
            }
        }
    }
}

impl std::error::Error for JfetAcError {}

#[derive(Debug, Clone, Copy)]
struct MesaLevel2Linearization {
    ids: Value,
    gm: Value,
    gds: Value,
    vds: Value,
    delidgch0: Value,
    delidvds0: Value,
    delidvds1: Value,
    gm0: Value,
    gm1: Value,
    gm2: Value,
    gds0: Value,
}

impl MesaLevel2Linearization {
    fn zero() -> Self {
        Self {
            ids: 0.0,
            gm: 0.0,
            gds: 0.0,
            vds: 0.0,
            delidgch0: 0.0,
            delidvds0: 0.0,
            delidvds1: 0.0,
            gm0: 0.0,
            gm1: 0.0,
            gm2: 0.0,
            gds0: 0.0,
        }
    }

    fn dc_terms(self) -> (Value, Value, Value) {
        (self.ids, self.gm, self.gds)
    }

    fn ac_conductances(self, lambda: Value) -> (Value, Value) {
        let delidgch = self.delidgch0 * (1.0 + lambda * self.vds);
        let delidvds = self.delidvds0 * (1.0 + 2.0 * lambda * self.vds) - self.delidvds1;
        let gm = (delidgch * self.gm0 + self.gm1) * self.gm2;
        let gds = delidvds + self.gds0;
        (
            if gm.is_finite() { gm } else { 0.0 },
            if gds.is_finite() { gds } else { 0.0 },
        )
    }
}

#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct Jfet2ChargeState {
    pub qgs: Value,
    pub qgd: Value,
    pub cgs: Value,
    pub cgd: Value,
}

/// Per-instance temperature state used by Xyce's native LEVEL=1 JFET model.
///
/// These quantities mirror `N_DEV_JFET.C::Instance::updateTemperature()`.
/// Keeping them together prevents the DC, AC, transient, and voltage-limiting
/// paths from silently applying different temperature laws.
#[derive(Debug, Clone, Copy)]
struct XyceJfet1TemperatureTerms {
    thermal_voltage: Value,
    saturation_current: Value,
    junction_potential: Value,
    gate_source_capacitance: Value,
    gate_drain_capacitance: Value,
    depletion_transition_voltage: Value,
    depletion_charge_at_transition: Value,
    depletion_denominator: Value,
    depletion_linear_factor: Value,
    critical_voltage: Value,
}

//=============================================================================
// JFET Parameters
//=============================================================================

/// JFET model parameters (Shichman-Hodges level 1)
#[derive(Debug, Clone)]
pub struct JfetParams {
    /// Threshold voltage (V) - negative for N-JFET depletion mode
    pub vto: Value,
    /// Transconductance coefficient (A/V²)
    pub beta: Value,
    /// Channel-length modulation (1/V)
    pub lambda: Value,
    /// Gate junction saturation current (A)
    pub is: Value,
    /// Gate-source zero-bias capacitance (F)
    pub cgs: Value,
    /// Gate-drain zero-bias capacitance (F)
    pub cgd: Value,
    /// Gate junction potential (V)
    pub pb: Value,
    /// Capacitance grading coefficient
    pub m: Value,
    /// Drain ohmic resistance (Ω)
    pub rd: Value,
    /// Source ohmic resistance (Ω)
    pub rs: Value,
    /// Forward bias junction coefficient
    pub fc: Value,
    /// Gate junction emission coefficient
    pub n: Value,
    /// HFET-style DIBL/overdrive modulation coefficient
    pub eta: Value,
    /// HFET/MESFET low-field channel conductivity term
    pub sigma0: Value,
    /// Flicker noise coefficient (KF)
    pub kf: Value,
    /// Flicker noise current exponent (AF)
    pub af: Value,
    /// Flicker noise frequency exponent (EF)
    pub ef: Value,
    /// Nominal temperature (K)
    pub tnom: Value,
    /// ngspice level-1 Sydney doping-tail parameter `B`; 1 is the plain
    /// Shichman-Hodges channel.
    pub(crate) doping_tail: Value,
    /// ngspice level-1 threshold temperature coefficient `TCV` (V/K,
    /// subtracted), used when `VTOTC` is absent.
    pub(crate) tcv: Value,
    /// ngspice level-1 threshold temperature coefficient `VTOTC` (V/K, added).
    pub(crate) vtotc: Option<Value>,
    /// ngspice level-1 beta temperature exponent `BEX`, used when `BETATCE`
    /// is absent.
    pub(crate) bex: Value,
    /// ngspice level-1 beta temperature coefficient `BETATCE` (%/K).
    pub(crate) betatce: Option<Value>,
    /// ngspice level-1 gate saturation-current activation energy `EG` (eV).
    pub(crate) eg: Value,
    /// ngspice level-1 gate saturation-current temperature exponent `XTI`,
    /// which jfettemp.c applies only when authored.
    pub(crate) xti: Option<Value>,
    /// Channel model to evaluate.
    pub channel_model: JfetChannelModel,
    /// JFET2 drain-source zero-bias capacitance `CDS`.
    pub jfet2_capds: Value,
    /// JFET2 AC capacitance Vds modulation `ACGAM`.
    pub jfet2_acgam: Value,
    /// JFET2 thermal drain-current reduction coefficient `DELTA`.
    pub jfet2_delta: Value,
    /// Xyce JFET2 mobility-modulation coefficient `THETA`.
    pub jfet2_theta: Value,
    /// JFET2 high-frequency source feedback `HFETA`.
    pub jfet2_hfeta: Value,
    /// JFET2 source-feedback Vgd modulation `HFE1`.
    pub jfet2_hfe1: Value,
    /// JFET2 source-feedback Vgs modulation `HFE2`.
    pub jfet2_hfe2: Value,
    /// JFET2 high-frequency drain-feedback Vgs modulation `HFG1`.
    pub jfet2_hfg1: Value,
    /// JFET2 high-frequency drain-feedback Vgd modulation `HFG2`.
    pub jfet2_hfg2: Value,
    /// JFET2 subthreshold Vds modulation `MVST`.
    pub jfet2_mvst: Value,
    /// JFET2 saturation index Vgs modulation `MXI`.
    pub jfet2_mxi: Value,
    /// JFET2 reverse-breakdown saturation current `IBD`.
    pub jfet2_ibd: Value,
    /// JFET2 low-frequency drain feedback `LFGAM`.
    pub jfet2_lfgam: Value,
    /// JFET2 low-frequency drain-feedback Vgs modulation `LFG1`.
    pub jfet2_lfg1: Value,
    /// JFET2 low-frequency drain-feedback Vgd modulation `LFG2`.
    pub jfet2_lfg2: Value,
    /// JFET2 power law in controlled resistance `P`.
    pub jfet2_p: Value,
    /// JFET2 power law in saturated branch `Q`.
    pub jfet2_q: Value,
    /// JFET2 thermal relaxation time `TAUD`.
    pub jfet2_taud: Value,
    /// JFET2 drain-feedback relaxation time `TAUG`.
    pub jfet2_taug: Value,
    /// JFET2 reverse breakdown voltage `VBD`.
    pub jfet2_vbd: Value,
    /// JFET2 model version marker `VER`.
    pub jfet2_ver: Value,
    /// JFET2 subthreshold exponential coefficient `VST`.
    pub jfet2_vst: Value,
    /// JFET2 capacitance reduction at pinch-off `XC`.
    pub jfet2_xc: Value,
    /// JFET2 velocity saturation index `XI`.
    pub jfet2_xi: Value,
    /// JFET2 saturation knee curvature `Z`.
    pub jfet2_z: Value,
    /// JFET2 high-frequency drain feedback `HFGAM`; NaN means default to `LFGAM`.
    pub jfet2_hfgam: Value,
    /// MESFET/HFET level selector from model card.
    /// - `<=1`: HFET1-style Schottky leak model
    /// - `2..=4`: MESA-style gate branches
    /// - `>=5`: HFET2-style gate branches
    pub hfet_level: i32,
    /// HFET1 `GATEMOD` selector for the optional gate-current equations.
    pub hfet_gatemod: bool,
    /// HFET/MESFET knee-shape parameter `M`.
    pub hfet_m: Value,
    /// HFET/MESFET capacitance knee parameter `MC`.
    pub hfet_mc: Value,
    /// HFET/MESFET knee-shape exponent `GAMMA`.
    pub hfet_gamma: Value,
    /// HFET/MESFET sigma transition voltage `VSIGMAT`.
    pub hfet_vsigmat: Value,
    /// HFET/MESFET sigma slope voltage `VSIGMA`.
    pub hfet_vsigma: Value,
    /// HFET/MESFET channel mobility `MU`.
    pub hfet_mu: Value,
    /// HFET/MESFET channel depth `DI`.
    pub hfet_di: Value,
    /// HFET/MESFET smoothing parameter `DELTA`.
    pub hfet_delta: Value,
    /// HFET/MESFET saturation velocity `VS`.
    pub hfet_vs: Value,
    /// HFET/MESFET maximum carrier density `NMAX`.
    pub hfet_nmax: Value,
    /// HFET/MESFET depth correction `DELTAD`.
    pub hfet_deltad: Value,
    /// HFET/MESFET internal drain resistance `RDI`.
    pub hfet_rdi: Value,
    /// HFET/MESFET internal source resistance `RSI`.
    pub hfet_rsi: Value,
    /// HFET/MESFET dielectric constant `EPSI`.
    pub hfet_epsi: Value,
    /// HFET/MESFET Schottky source leakage coefficient `JS1S`.
    pub hfet_js1s: Value,
    /// HFET/MESFET Schottky source leakage coefficient `JS2S`.
    pub hfet_js2s: Value,
    /// HFET/MESFET Schottky drain leakage coefficient `JS1D`.
    pub hfet_js1d: Value,
    /// HFET/MESFET Schottky drain leakage coefficient `JS2D`.
    pub hfet_js2d: Value,
    /// HFET/MESFET leakage ideality coefficient `M1S`.
    pub hfet_m1s: Value,
    /// HFET/MESFET leakage ideality coefficient `M2S`.
    pub hfet_m2s: Value,
    /// HFET/MESFET leakage ideality coefficient `M1D`.
    pub hfet_m1d: Value,
    /// HFET/MESFET leakage ideality coefficient `M2D`.
    pub hfet_m2d: Value,
    /// MESA/HFET1 gate lead resistance `RG`.
    pub hfet_rg: Value,
    /// MESA/HFET1 gate-source charge resistance `RI`.
    pub hfet_ri: Value,
    /// MESA/HFET1 gate-drain charge resistance `RF`.
    pub hfet_rf: Value,
    /// HFET/MESFET source gate resistance `RGS`.
    pub hfet_rgs: Value,
    /// HFET/MESFET drain gate resistance `RGD`.
    pub hfet_rgd: Value,
    /// HFET/MESFET gate generation-recombination parameter `GGR`.
    pub hfet_ggr: Value,
    /// HFET2 gate saturation-current density `JS`.
    pub hfet_js: Value,
    /// HFET/MESFET gate leakage exponential coefficient `DEL`.
    pub hfet_del: Value,
    /// HFET2 temperature coefficient for channel-length modulation `KLAMBDA`.
    pub hfet_klambda: Value,
    /// HFET2 temperature coefficient for mobility `KMU`.
    pub hfet_kmu: Value,
    /// HFET2 temperature coefficient for maximum carrier density `KNMAX`.
    pub hfet_knmax: Value,
    /// HFET `KVTO` or MESA `TVTO` threshold coefficient (V/K).
    pub hfet_kvto: Value,
    /// HFET1 GATEMOD=1 knee-voltage slope `CK1`.
    pub hfet_ck1: Value,
    /// HFET1 GATEMOD=1 knee-voltage offset `CK2` (V).
    pub hfet_ck2: Value,
    /// HFET1 GATEMOD=1 critical-voltage slope `CM1`.
    pub hfet_cm1: Value,
    /// HFET1 GATEMOD=1 critical-voltage offset `CM2` (V).
    pub hfet_cm2: Value,
    /// HFET1 GATEMOD=1 correction critical-voltage slope `CM3`.
    pub hfet_cm3: Value,
    /// HFET1 GATEMOD=1 knee shape exponent `MT1`.
    pub hfet_mt1: Value,
    /// HFET1 GATEMOD=1 drain-voltage fold exponent `MT2`.
    pub hfet_mt2: Value,
    /// HFET1 GATEMOD=1 correction fold exponent `MV1`.
    pub hfet_mv1: Value,
    /// HFET1 GATEMOD=1 channel-heating coefficient `TALPHA` (K/V^2).
    pub hfet_talpha: Value,
    /// HFET1 GATEMOD=1 Schottky barrier height `PHIB` (J).
    pub hfet_phib: Value,
    /// HFET1 GATEMOD=1 drain-current correction gain `A1`.
    pub hfet_a1: Value,
    /// HFET1 GATEMOD=1 drain-current correction coefficient `A2` (1/V^2).
    pub hfet_a2: Value,
    /// HFET1 capacitance branch ideality parameter `ETA1`.
    pub hfet_eta1: Value,
    /// HFET1 capacitance depth parameter `D1`.
    pub hfet_d1: Value,
    /// HFET1 capacitance threshold-shift parameter `VT1`.
    pub hfet_vt1: Value,
    /// HFET2 second carrier-density branch ideality `ETA2`.
    /// NaN means the model card did not explicitly give `ETA2`.
    pub hfet_eta2: Value,
    /// HFET2 second carrier-density branch depth `D2`.
    /// NaN means the model card did not explicitly give `D2`.
    pub hfet_d2: Value,
    /// HFET2 second carrier-density branch threshold `VT2`.
    /// NaN means ngspice's default `VT2 = VTO` applies if the branch is enabled.
    pub hfet_vt2: Value,
    /// HFET1 capacitance partition parameter `P`.
    pub hfet_p: Value,
    /// HFET AC output-conductance shaping coefficient `KAPPA`.
    pub hfet_kappa: Value,
    /// HFET AC output-conductance transition width `DELF`.
    pub hfet_delf_freq: Value,
    /// HFET AC output-conductance corner frequency `FGDS`.
    pub hfet_fgds: Value,
    /// HFET AC temperature-shaping denominator `TF` (K).
    pub hfet_tf: Value,
    /// HFET drain-source capacitance `CDS`.
    pub hfet_cds: Value,
    /// HFET2 fringing capacitance `CF`.
    pub hfet_cf: Value,
    /// MESA/HFET emission constant `ASTAR`.
    pub mesa_astar: Value,
    /// MESA Schottky barrier height `PHIB` (J).
    pub mesa_phib: Value,
    /// MESA Schottky barrier temperature coefficient `PHIB1` (J/K).
    pub mesa_phib1: Value,
    /// MESA series resistance coefficients `RTC1` and `RTC2` (1/K and 1/K²).
    pub mesa_rtc: [Value; 2],
    /// MESA reference temperature for mobility `TMU` (K).
    pub mesa_tmu: Value,
    /// MESA mobility exponents `XTM0`, `XTM1` and `XTM2`.
    pub mesa_xtm: [Value; 3],
    /// MESA additional mobility terms `MU1` and `MU2`.
    pub mesa_mu_secondary: [Value; 2],
    /// MESA ideality coefficients `TETA0` and `TETA1` (K).
    pub mesa_teta: [Value; 2],
    /// MESA channel-length modulation temperature `TLAMBDA` (K).
    pub mesa_tlambda: Value,
    /// MESA/HFET G-R temperature coefficient `XCHI`.
    pub mesa_xchi: Value,
    /// MESA thickness parameter `DU`.
    pub mesa_du: Value,
    /// MESA channel doping `ND`.
    pub mesa_nd: Value,
    /// MESA upper-layer doping `NDU`.
    pub mesa_ndu: Value,
    /// MESA upper-layer thickness `TH`.
    pub mesa_th: Value,
    /// MESA transition doping `NDELTA`.
    pub mesa_ndelta: Value,
    /// MESA mobility-bias coefficient `THETA`.
    pub mesa_theta: Value,
    /// MESA velocity-modulation coefficient `ALPHA`.
    pub mesa_alpha: Value,
    /// Berkeley MESFET denominator coefficient `B`.
    pub mes_b: Value,
    /// MESA current softening coefficient `TC`.
    pub mesa_tc: Value,
    /// MESA transport factor `ZETA`.
    pub mesa_zeta: Value,
    /// MESA high-frequency channel-length modulation `LAMBDAHF`.
    pub mesa_lambdahf: Value,
    /// MESA AC temperature-shaping denominator `TF` (K).
    pub mesa_tf: Value,
    /// MESA AC channel-length corner frequency `FLO`.
    pub mesa_flo: Value,
    /// MESA AC channel-length transition width `DELFO`.
    pub mesa_delfo: Value,
    /// MESA level-4 accumulation capacitance scale `CAS`.
    pub mesa_cas: Value,
    /// MESA level-4 depletion capacitance scale `CBS`.
    pub mesa_cbs: Value,
}
//=============================================================================
// JFET Device
//=============================================================================

/// Pre-computed stamp indices for O(1) matrix access.
#[derive(Debug, Clone, Default)]
pub struct JfetIndices {
    // Drain row
    pub dd: Option<CscIndex>,
    pub dg: Option<CscIndex>,
    pub ds: Option<CscIndex>,
    // Gate row
    pub gd: Option<CscIndex>,
    pub gg: Option<CscIndex>,
    pub gs: Option<CscIndex>,
    // Source row
    pub sd: Option<CscIndex>,
    pub sg: Option<CscIndex>,
    pub ss: Option<CscIndex>,
}

/// Compact accepted nonlinear state; topology and resolved model parameters
/// remain owned by the freshly elaborated target.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct AcceptedJfetNonlinearCheckpoint {
    pub instance_name: String,
    pub runtime_tag: String,
    pub values: [Value; 24],
    pub flags: [bool; 4],
    /// The first eight bias/history lanes use NaN only as an uninitialized
    /// startup marker. Encode that state explicitly, with zero wire values.
    pub uninitialized_biases: u8,
}

#[doc(hidden)]
pub const JFET_CHECKPOINT_RUNTIME_TAGS: [&str; 6] = [
    "jfet-shichman-hodges-v1",
    "jfet-xyce-sydney-v1",
    "jfet-parker-skellern-v1",
    "jfet-xyce-modified-shockley-v1",
    "jfet-legacy-mesfet-v1",
    "jfet-hfet-v1",
];

impl AcceptedJfetNonlinearCheckpoint {
    #[doc(hidden)]
    pub fn validate_numeric_state(&self) -> Result<(), String> {
        let [.., junction_gmin, gate_generation_scale] = self.values;
        if self.values.iter().any(|value| !value.is_finite())
            || junction_gmin < 0.0
            || !(0.0..=1.0).contains(&gate_generation_scale)
            || (self.flags[0] && self.uninitialized_biases & 0xc3 != 0)
            || self.values[..8].iter().enumerate().any(|(index, value)| {
                self.uninitialized_biases & (1 << index) != 0 && value.to_bits() != 0
            })
        {
            return Err(format!(
                "JFET '{}' accepted nonlinear state has invalid numeric values",
                self.instance_name
            ));
        }
        Ok(())
    }
}

impl Jfet {
    /// The authored absolute instance TEMP its noise sources radiate at, or
    /// `None` for ambient plus `noise_dtemp`.
    #[doc(hidden)]
    pub fn noise_absolute_temperature(&self) -> Option<Value> {
        self.noise_absolute_temperature
    }

    /// Record the authored absolute instance TEMP for the noise sources.
    #[doc(hidden)]
    pub fn set_noise_absolute_temperature(&mut self, temperature: Option<Value>) {
        self.noise_absolute_temperature = temperature;
    }

    /// Move the model's drain resistance out of the device: the drain becomes
    /// the internal node the builder's series resistor ends on, the model RD
    /// is zeroed so the device does not stamp it twice, and the lead keeps
    /// its conductance for terminal-current reports.
    #[doc(hidden)]
    pub fn externalize_drain_resistance(&mut self, internal_drain: NodeId, rd: Value) {
        self.drain = internal_drain;
        self.params.rd = 0.0;
        self.external_lead_conductances[0] = 1.0 / rd;
    }

    /// Gate lead counterpart of [`externalize_drain_resistance`](Self::externalize_drain_resistance).
    #[doc(hidden)]
    pub fn externalize_gate_resistance(&mut self, internal_gate: NodeId, rg: Value) {
        self.gate = internal_gate;
        self.params.hfet_rg = 0.0;
        self.external_lead_conductances[1] = 1.0 / rg;
    }

    /// The source-side counterpart of
    /// [`externalize_drain_resistance`](Self::externalize_drain_resistance).
    #[doc(hidden)]
    pub fn externalize_source_resistance(&mut self, internal_source: NodeId, rs: Value) {
        self.source = internal_source;
        self.params.rs = 0.0;
        self.external_lead_conductances[2] = 1.0 / rs;
    }

    /// The source and drain ends of the gate capacitances. RI and RF
    /// affect these two charge branches only, leaving DC diode biases alone.
    #[doc(hidden)]
    pub fn gate_charge_nodes(&self) -> [NodeId; 2] {
        [
            self.charge_returns[0].unwrap_or(self.source),
            self.charge_returns[1].unwrap_or(self.drain),
        ]
    }

    #[doc(hidden)]
    pub fn set_gate_charge_nodes(&mut self, nodes: [Option<NodeId>; 2]) {
        self.charge_returns = nodes;
    }

    #[doc(hidden)]
    pub fn checkpoint_runtime_tag(&self) -> &'static str {
        match self.params.channel_model {
            JfetChannelModel::ShichmanHodges => JFET_CHECKPOINT_RUNTIME_TAGS[0],
            JfetChannelModel::XyceSydney => JFET_CHECKPOINT_RUNTIME_TAGS[1],
            JfetChannelModel::ParkerSkellern => JFET_CHECKPOINT_RUNTIME_TAGS[2],
            JfetChannelModel::XyceModifiedShockley => JFET_CHECKPOINT_RUNTIME_TAGS[3],
            JfetChannelModel::LegacyMesfet => JFET_CHECKPOINT_RUNTIME_TAGS[4],
            JfetChannelModel::Hfet1 => JFET_CHECKPOINT_RUNTIME_TAGS[5],
        }
    }

    #[doc(hidden)]
    pub fn accepted_nonlinear_checkpoint(&self) -> Result<AcceptedJfetNonlinearCheckpoint, String> {
        let mut checkpoint = AcceptedJfetNonlinearCheckpoint {
            instance_name: self.name.clone(),
            runtime_tag: self.checkpoint_runtime_tag().to_string(),
            values: [
                self.vgs,
                self.vds,
                self.vgs_prev,
                self.vds_prev,
                self.last_raw_vgs_prev,
                self.last_raw_vgd_prev,
                self.last_raw_vgs,
                self.last_raw_vgd,
                self.eval_ids,
                self.eval_gm,
                self.eval_gds,
                self.eval_igs,
                self.eval_igd,
                self.eval_ggs,
                self.eval_ggd,
                self.eval_gmg,
                self.eval_gmd,
                self.eval_vds_linear,
                self.lin_vgs,
                self.lin_vgd,
                self.lin_cg,
                self.lin_cd,
                self.junction_gmin,
                self.gate_generation_scale,
            ],
            flags: [
                self.eval_valid,
                self.limiter_applied,
                self.hfet_legacy_inverse_mode,
                self.hfet_legacy_inverse_active,
            ],
            uninitialized_biases: 0,
        };
        for (index, value) in checkpoint.values[..8].iter_mut().enumerate() {
            if value.is_nan() {
                checkpoint.uninitialized_biases |= 1 << index;
                *value = 0.0;
            }
        }
        self.validate_accepted_nonlinear_checkpoint(&checkpoint)?;
        Ok(checkpoint)
    }

    #[doc(hidden)]
    pub fn validate_accepted_nonlinear_checkpoint(
        &self,
        checkpoint: &AcceptedJfetNonlinearCheckpoint,
    ) -> Result<(), String> {
        if checkpoint.instance_name != self.name {
            return Err(format!(
                "JFET instance mismatch: captured '{}', circuit has '{}'",
                checkpoint.instance_name, self.name
            ));
        }
        if checkpoint.runtime_tag != self.checkpoint_runtime_tag() {
            return Err(format!(
                "JFET '{}' runtime mismatch: captured '{}', runtime requires '{}'",
                self.name,
                checkpoint.runtime_tag,
                self.checkpoint_runtime_tag()
            ));
        }
        checkpoint.validate_numeric_state()
    }

    #[doc(hidden)]
    pub fn restore_accepted_nonlinear_checkpoint(
        &mut self,
        checkpoint: &AcceptedJfetNonlinearCheckpoint,
    ) -> Result<(), String> {
        self.validate_accepted_nonlinear_checkpoint(checkpoint)?;
        let mut values = checkpoint.values;
        for (index, value) in values[..8].iter_mut().enumerate() {
            if checkpoint.uninitialized_biases & (1 << index) != 0 {
                *value = Value::NAN;
            }
        }
        [
            self.vgs,
            self.vds,
            self.vgs_prev,
            self.vds_prev,
            self.last_raw_vgs_prev,
            self.last_raw_vgd_prev,
            self.last_raw_vgs,
            self.last_raw_vgd,
            self.eval_ids,
            self.eval_gm,
            self.eval_gds,
            self.eval_igs,
            self.eval_igd,
            self.eval_ggs,
            self.eval_ggd,
            self.eval_gmg,
            self.eval_gmd,
            self.eval_vds_linear,
            self.lin_vgs,
            self.lin_vgd,
            self.lin_cg,
            self.lin_cd,
            self.junction_gmin,
            self.gate_generation_scale,
        ] = values;
        [
            self.eval_valid,
            self.limiter_applied,
            self.hfet_legacy_inverse_mode,
            self.hfet_legacy_inverse_active,
        ] = checkpoint.flags;
        self.update_open.set(false);
        Ok(())
    }
}

/// JFET device instance
#[derive(Debug, Clone)]
pub struct Jfet {
    /// Instance name
    pub name: String,
    /// JFET type (NJF or PJF)
    pub jfet_type: JfetType,
    /// Drain node index
    pub drain: NodeId,
    /// Gate node index
    pub gate: NodeId,
    /// Source node index
    pub source: NodeId,
    /// Original external drain node before model RD externalization.
    pub(crate) external_drain: NodeId,
    /// Original external gate node before model RG externalization.
    pub(crate) external_gate: NodeId,
    /// Original external source node before model RS externalization.
    pub(crate) external_source: NodeId,
    /// Builder-owned RD/RG/RS conductances, zero when the lead is intrinsic.
    /// Kept after the model resistance is externalized so reports use the
    /// actual solved lead current without searching resistor storage.
    pub(crate) external_lead_conductances: [Value; 3],
    // Direct DC excitations at this exact (D,G,S) solution only.
    held_bias: Option<([Value; 3], [Value; 2])>,
    charge_returns: [Option<NodeId>; 2],
    /// Model parameters
    pub params: JfetParams,
    /// Device multiplier
    pub m: Value,
    /// Area factor
    pub area: Value,
    /// Effective channel width (m) for HFET-compatible equations.
    pub width: Value,
    /// Effective channel length (m) for HFET-compatible equations.
    pub length: Value,
    /// Optional instance TEMP override.
    instance_temp: Option<Value>,
    /// Boltzmann's constant and the electron charge of the simulator the
    /// dialect follows, which the junction and channel temperature laws read.
    physical_constants: crate::constants::PhysicalConstants,
    /// Scale a level-1 gate's IS, VTO and BETA by QSPICE's temperature law
    /// (the default dialect), not ngspice's.
    qspice_temperature_law: bool,
    /// Load a level-1 gate's GMIN as QSPICE does (the default dialect): see
    /// [`Self::set_qspice_gate_gmin`].
    qspice_gate_gmin: bool,
    /// Retain ngspice's MESA/HFET linearization and inverse-mode conventions.
    ngspice_hfet: bool,
    /// Optional instance DTEMP offset added when TEMP is not given.
    instance_dtemp: Value,
    /// Circuit analysis temperature in Kelvin, before instance TEMP/DTEMP.
    analysis_temp: Value,
    /// Builder-resolved thermal-noise temperature offset in kelvin
    /// (jfetnoi.c `dtemp` semantics).
    pub noise_dtemp: Value,
    /// Authored absolute instance TEMP retained without subtraction from the
    /// analysis temperature. `None` selects ambient plus `noise_dtemp`.
    pub(crate) noise_absolute_temperature: Option<Value>,
    /// Optional instance source terminal temperature override.
    instance_ts: Option<Value>,
    /// Optional instance drain terminal temperature override.
    instance_td: Option<Value>,
    /// The deck marked this instance `OFF`, so the MODEINITJCT startup seed is
    /// the zero-junction state instead of the ordinary -1 V reverse bias.
    initial_off: bool,
    /// Xyce's global `DEVICE VOLTLIM`: the first operating-point load takes
    /// the initJct seed and every iterate runs the gate-junction limiters.
    /// Cleared, each load reads the solution as it stands.
    voltage_limiting: bool,
    /// Instance `IC=VDS,VGS` components, each given independently
    /// (`jfet/jfetpar.c` keeps `JFETicVDSGiven`/`JFETicVGSGiven` apart and
    /// `JFETgetic` fills whichever the deck omitted from the node solution).
    initial_condition_vds: Option<Value>,
    initial_condition_vgs: Option<Value>,
    /// Previous/current iteration state for convergence checks
    vgs: Value,
    vds: Value,
    vgs_prev: Value,
    vds_prev: Value,
    last_raw_vgs_prev: Value,
    last_raw_vgd_prev: Value,
    last_raw_vgs: Value,
    last_raw_vgd: Value,
    eval_valid: bool,
    limiter_applied: bool,
    /// No matrix load and no second `update` has seen the iterate the last
    /// `update` limited yet.
    update_open: std::cell::Cell<bool>,
    eval_ids: Value,
    eval_gm: Value,
    eval_gds: Value,
    eval_igs: Value,
    eval_igd: Value,
    eval_ggs: Value,
    eval_ggd: Value,
    /// GATEMOD=1 gate-drain current sensitivity to vgs (zero otherwise).
    eval_gmg: Value,
    /// GATEMOD=1 gate-drain current sensitivity to vds (zero otherwise).
    eval_gmd: Value,
    eval_vds_linear: Value,
    lin_vgs: Value,
    lin_vgd: Value,
    lin_cg: Value,
    lin_cd: Value,
    model_order: usize,
    hfet_legacy_inverse_mode: bool,
    hfet_legacy_inverse_active: bool,
    /// Device-local junction GMIN used by ngspice-style gate diode loading.
    junction_gmin: Value,
    /// Continuation scale for stiff gate generation-recombination branches.
    gate_generation_scale: Value,
    /// Pre-computed matrix indices for O(1) direct stamping
    pub indices: JfetIndices,
}
