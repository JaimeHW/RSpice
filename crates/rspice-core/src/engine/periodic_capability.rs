//! Native periodic-analysis device capability descriptors.
//!
//! Harmonic balance, PAC, periodic noise, PSS continuation, HB envelope
//! continuation and pole-zero descriptor extraction each need to know, before
//! any solver work, whether every device in the circuit can take part. That
//! question used to be answered by four hand-maintained family lists spread
//! across `engine::hb::drive`, `engine::hb::state` and `engine::pss`, one of
//! which carried a comment asking the next reader to keep it aligned by hand
//! with the transient residual and state-commit code. A family added to the
//! circuit store but forgotten in one of those lists silently acquired support
//! it did not have.
//!
//! This module replaces the lists with one declaration table. Every native
//! device/element family in [`CircuitData`] appears exactly once in
//! [`PeriodicDeviceFamily`], and [`periodic_capability_descriptor`] answers
//! for it with an exhaustive `match`, so a new family cannot compile without a
//! declaration. Each descriptor states, for the six contracts of
//! [`PeriodicCapability`], whether the family's contribution is complete,
//! restricted to instances satisfying a documented condition, absent, or
//! inapplicable because the family has nothing to contribute.
//!
//! The declarations record *today's implementation status*, not an aspiration.
//! A family whose exact periodic residual only covers LEVEL=1 instances says
//! so, and the corresponding gap query reports the missing capability by name
//! instead of naming the device family alone.

use crate::circuit::CircuitData;

/// The six native periodic-analysis device contracts.
///
/// Each is queried by the analyses that actually need it, and a family may
/// satisfy one and not another: a diode's exact periodic residual covers only
/// its LEVEL=1 form, while a lossless delay line has an exact periodic
/// descriptor but no finite explicit dynamic state for pole-zero extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PeriodicCapability {
    /// Exact periodic residual and analytic Jacobian for a nonlinear device
    /// family, evaluated over the harmonic state rather than a single bias.
    PeriodicResidualJacobian,
    /// Charge and dynamic-state contribution as an explicit finite state in a
    /// rational `G + sC` descriptor. Pole-zero extraction needs this; an
    /// irrational (delay) or hidden-state contribution cannot supply it.
    DynamicStateDescriptor,
    /// Small-signal/PAC descriptor contribution to the exact periodic MNA
    /// system: the branch equations the harmonic solver stamps directly.
    PeriodicSmallSignalDescriptor,
    /// Stationary and cyclostationary noise sources and correlations,
    /// including sideband folding of a periodically modulated source.
    NoiseSources,
    /// Capture and restore of the family's state across the PSS period map,
    /// so a converged shooting solution can be continued in the time domain.
    PssStateMap,
    /// Initialization and continuation of the family's state for HB envelope
    /// analysis.
    EnvelopeContinuation,
}

impl PeriodicCapability {
    /// Every contract, for the tests that must cover all six.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 6] = [
        Self::PeriodicResidualJacobian,
        Self::DynamicStateDescriptor,
        Self::PeriodicSmallSignalDescriptor,
        Self::NoiseSources,
        Self::PssStateMap,
        Self::EnvelopeContinuation,
    ];
}

/// Every native device/element family the circuit store can hold.
///
/// The list is exhaustive by construction: [`periodic_capability_descriptor`]
/// matches on it without a wildcard arm, so adding a variant fails to compile
/// until its six declarations exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PeriodicDeviceFamily {
    Resistor,
    ResistorBranch,
    Capacitor,
    Inductor,
    VoltageSource,
    CurrentSource,
    Vcvs,
    Vccs,
    Cccs,
    Ccvs,
    Diode,
    Bjt,
    Mosfet,
    Bsim3v3,
    Bsim4v8,
    B3SoiDd,
    B3SoiFd,
    B3SoiPd,
    Vdmos,
    Jfet,
    XyceMemristor,
    VoltageSwitch,
    CurrentSwitch,
    GenericSwitch,
    TransmissionLine,
    CoupledTransmissionLine,
    NPort,
    InductorCoupling,
    CoupledInductorPair,
    MultiWindingTransformer,
    JilesAthertonInductor,
    XyceCoreGroup,
    BehavioralSource,
    XspiceInstance,
    RuntimeVerilogA,
    GeneratedVerilogA,
    MixedSignalHost,
}

impl PeriodicDeviceFamily {
    pub(crate) const ALL: [Self; 37] = [
        Self::Resistor,
        Self::ResistorBranch,
        Self::Capacitor,
        Self::Inductor,
        Self::VoltageSource,
        Self::CurrentSource,
        Self::Vcvs,
        Self::Vccs,
        Self::Cccs,
        Self::Ccvs,
        Self::Diode,
        Self::Bjt,
        Self::Mosfet,
        Self::Bsim3v3,
        Self::Bsim4v8,
        Self::B3SoiDd,
        Self::B3SoiFd,
        Self::B3SoiPd,
        Self::Vdmos,
        Self::Jfet,
        Self::XyceMemristor,
        Self::VoltageSwitch,
        Self::CurrentSwitch,
        Self::GenericSwitch,
        Self::TransmissionLine,
        Self::CoupledTransmissionLine,
        Self::NPort,
        Self::InductorCoupling,
        Self::CoupledInductorPair,
        Self::MultiWindingTransformer,
        Self::JilesAthertonInductor,
        Self::XyceCoreGroup,
        Self::BehavioralSource,
        Self::XspiceInstance,
        Self::RuntimeVerilogA,
        Self::GeneratedVerilogA,
        Self::MixedSignalHost,
    ];

    /// Human-readable family name used in rejection messages.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Resistor => "resistors",
            Self::ResistorBranch => "zero-resistance MNA branches",
            Self::Capacitor => "capacitors",
            Self::Inductor => "inductors",
            Self::VoltageSource => "independent voltage sources",
            Self::CurrentSource => "independent current sources",
            Self::Vcvs => "voltage-controlled voltage sources",
            Self::Vccs => "voltage-controlled current sources",
            Self::Cccs => "current-controlled current sources",
            Self::Ccvs => "current-controlled voltage sources",
            Self::Diode => "diodes",
            Self::Bjt => "native BJT/VBIC devices",
            Self::Mosfet => "classic MOS devices",
            Self::Bsim3v3 => "native BSIM3v3 devices",
            Self::Bsim4v8 => "native BSIM4 devices",
            Self::B3SoiDd => "native B3SOI DD devices",
            Self::B3SoiFd => "native B3SOI FD devices",
            Self::B3SoiPd => "native B3SOI PD devices",
            Self::Vdmos => "native VDMOS devices",
            Self::Jfet => "JFET devices",
            Self::XyceMemristor => "native Xyce memristors",
            Self::VoltageSwitch => "voltage-controlled switches",
            Self::CurrentSwitch => "current-controlled switches",
            Self::GenericSwitch => "generic SWITCH CONTROL devices",
            Self::TransmissionLine => "scalar transmission lines",
            Self::CoupledTransmissionLine => "coupled transmission lines",
            Self::NPort => "N-port blocks",
            Self::InductorCoupling => "coupled inductors",
            Self::CoupledInductorPair => "coupled inductor pairs",
            Self::MultiWindingTransformer => "multi-winding transformers",
            Self::JilesAthertonInductor => "Jiles-Atherton magnetic cores",
            Self::XyceCoreGroup => "shared Xyce magnetic cores",
            Self::BehavioralSource => "behavioral sources",
            Self::XspiceInstance => "code models",
            Self::RuntimeVerilogA => "runtime Verilog-A devices",
            Self::GeneratedVerilogA => "generated Verilog-A devices",
            Self::MixedSignalHost => "mixed Verilog-AMS modules",
        }
    }

    /// Number of instances of this family in a circuit.
    ///
    /// Feature-gated families report zero when their feature is off, so the
    /// enum stays exhaustive in every build configuration.
    pub(crate) fn instance_count(self, circuit: &CircuitData) -> usize {
        match self {
            Self::Resistor => circuit.resistors.len(),
            Self::ResistorBranch => circuit.resistor_branches.len(),
            Self::Capacitor => circuit.capacitors.len(),
            Self::Inductor => circuit.inductors.len(),
            Self::VoltageSource => circuit.voltage_sources.len(),
            Self::CurrentSource => circuit.current_sources.len(),
            Self::Vcvs => circuit.vcvs.len(),
            Self::Vccs => circuit.vccs.len(),
            Self::Cccs => circuit.cccs.len(),
            Self::Ccvs => circuit.ccvs.len(),
            Self::Diode => circuit.diodes.len(),
            Self::Bjt => circuit.bjts.len(),
            Self::Mosfet => circuit.mosfets.len(),
            Self::Bsim3v3 => circuit.bsim3v3.len(),
            Self::Bsim4v8 => circuit.bsim4v8.len(),
            Self::B3SoiDd => circuit.b3soi.len(),
            Self::B3SoiFd => circuit.b3soi_fd.len(),
            Self::B3SoiPd => circuit.b3soi_pd.len(),
            Self::Vdmos => circuit.vdmoses.len(),
            Self::Jfet => circuit.jfets.len(),
            Self::XyceMemristor => circuit.xyce_memristors.len(),
            Self::VoltageSwitch => circuit.vswitches.len(),
            Self::CurrentSwitch => circuit.iswitches.len(),
            Self::GenericSwitch => circuit.generic_switches.len(),
            Self::TransmissionLine => circuit.tlines.len(),
            Self::CoupledTransmissionLine => circuit.coupled_tlines.len(),
            Self::NPort => circuit.nports.len(),
            Self::InductorCoupling => circuit.couplings.len(),
            Self::CoupledInductorPair => circuit.coupled_inductor_pairs.len(),
            Self::MultiWindingTransformer => circuit.multi_winding_transformers.len(),
            Self::JilesAthertonInductor => circuit.jiles_atherton_inductors.len(),
            Self::XyceCoreGroup => circuit.xyce_core_groups.len(),
            Self::BehavioralSource => circuit.behavioral_sources.len(),
            Self::XspiceInstance => circuit.xspice_instances.len(),
            Self::RuntimeVerilogA => {
                #[cfg(feature = "veriloga")]
                {
                    circuit.veriloga_devices().len()
                }
                #[cfg(not(feature = "veriloga"))]
                {
                    let _ = circuit;
                    0
                }
            }
            Self::GeneratedVerilogA => {
                #[cfg(feature = "veriloga-builtins-base")]
                {
                    circuit.generated_veriloga_devices.len()
                }
                #[cfg(not(feature = "veriloga-builtins-base"))]
                {
                    let _ = circuit;
                    0
                }
            }
            // A mixed host is not one of `veriloga_devices`: that list holds
            // the purely analog instances, and a mixed module's analog half is
            // reached through its host. Counting it separately is what makes
            // the family visible to the gap queries at all.
            Self::MixedSignalHost => {
                #[cfg(feature = "veriloga")]
                {
                    circuit.mixed_signal_hosts.len()
                }
                #[cfg(not(feature = "veriloga"))]
                {
                    let _ = circuit;
                    0
                }
            }
        }
    }
}

/// What a family declares about one contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CapabilitySupport {
    /// The family has nothing to contribute to this contract, so its absence
    /// can never block an analysis. A resistor has no charge state; a
    /// capacitor has no noise source.
    Inapplicable,
    /// Implemented exactly for every instance of the family.
    Complete,
    /// Implemented for instances satisfying the stated condition. Instances
    /// outside it are reported as gaps naming the missing capability.
    Restricted(&'static str),
    /// Not implemented. Every instance is a gap, reported with this text.
    Absent(&'static str),
}

impl CapabilitySupport {
    /// Whether every instance of this family is admitted unconditionally, so
    /// no per-instance condition needs evaluating.
    pub(crate) const fn admits_every_instance(self) -> bool {
        matches!(self, Self::Inapplicable | Self::Complete)
    }
}

/// One family's declarations for all six contracts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeriodicCapabilityDescriptor {
    residual_jacobian: CapabilitySupport,
    dynamic_state: CapabilitySupport,
    small_signal: CapabilitySupport,
    noise: CapabilitySupport,
    pss_state: CapabilitySupport,
    envelope: CapabilitySupport,
}

impl PeriodicCapabilityDescriptor {
    pub(crate) const fn support(&self, capability: PeriodicCapability) -> CapabilitySupport {
        match capability {
            PeriodicCapability::PeriodicResidualJacobian => self.residual_jacobian,
            PeriodicCapability::DynamicStateDescriptor => self.dynamic_state,
            PeriodicCapability::PeriodicSmallSignalDescriptor => self.small_signal,
            PeriodicCapability::NoiseSources => self.noise,
            PeriodicCapability::PssStateMap => self.pss_state,
            PeriodicCapability::EnvelopeContinuation => self.envelope,
        }
    }
}

use CapabilitySupport::{Absent, Complete, Inapplicable, Restricted};

/// Shared phrase for the envelope initializer's supported subset. The gap query
/// reports the offending family by name; this states why it is a gap.
const ENVELOPE_LINEAR_SUBSET: &str = "the envelope initializer supports R/L/C networks with expression \
     capacitance, fixed mutual inductance, diodes, classic JFETs, native GP/VBIC BJTs, classic MOS/BSIM3/BSIM4, lossless delay lines, and independent, controlled or behavioral sources";
/// The condition behind a VDMOS's periodic contracts: every charge it stores
/// a function of its branch voltages, which a Xyce LEVEL=18 card's Meyer
/// capacitances are not.
const VDMOS_CHARGES: &str = "VDMOS charges that are functions of the bias: every ngspice, LTspice and \
     QSPICE card; a Xyce LEVEL=18 card's Meyer capacitances are not charges";
const VDMOS_MEYER_GAP: &str = "Xyce LEVEL=18 VDMOS Meyer capacitances, which are not charges";
const CYCLOSTATIONARY_FLICKER: &str = "stationary thermal/shot noise is exact; a nonzero flicker coefficient needs cyclostationary \
     colored-noise folding rather than a DC-bias substitution";
const RESISTOR_CYCLOSTATIONARY_FLICKER: &str = "thermal noise and AF=2 signed-current flicker modulation are exact; other AF values \
     need qualified cyclostationary amplitude spectra";
/// A circular integral is checked after bias preparation. A sampled
/// filter or delay requires a separate, explicitly selected study.
const RUNTIME_VERILOGA_RATIONAL_DESCRIPTOR: &str = "ordinary pole-zero analysis requires an exact G + sC model. `idtmod` needs a stationary interior phase. Use the sampled study for `zi_*` or the Padé study for `absdelay`";
/// The condition behind a runtime Verilog-A module's harmonic-balance
/// residual: the static and companion stamps sample `F` and `Q` exactly once
/// every `ddt` that is not the derivative of a contributed charge, and every
/// other operator that keeps state, is carried as unknowns of its own.
const RUNTIME_VERILOGA_HB_RESIDUAL: &str = "an analog body of memoryless equations and `ddt` of the charges it contributes, \
     F(x) + dQ(x)/dt, with every other `ddt` and every `idt`, `laplace_*` and `absdelay` \
     carried as an unknown of its own, `$abstime` read periodically, no event operator and \
     no variable kept between time points";
/// The condition behind the state shooting's period map carries for a
/// runtime module, which the analysis capability gate decides per instance
/// from its operator inventory: the charges and fluxes it contributes and
/// nothing else.
const RUNTIME_VERILOGA_PSS_STATE: &str = "an analog body of memoryless equations and `ddt` of the charges and fluxes it \
     contributes, F(x) + dQ(x)/dt, with no voltage contribution that stores no flux, no \
     other operator with state, no event operator, no `$abstime` and no variable kept \
     between time points";
/// The condition behind a runtime module's periodic noise, which
/// [`cyclostationary_noise_gaps`] decides per instance from its artifact and
/// the folding decides per process from its evaluation.
const RUNTIME_VERILOGA_NOISE: &str = "every `white_noise` and `flicker_noise` process, sampled over the orbit at the \
     orbit's value of every `ddt`, `idt`, `idtmod`, `absdelay` and Laplace filter its power \
     and gain read, that reaches its node and branch rows, and the inputs of those \
     operators, in one proportion over the orbit, in a module with no `$abstime`; no noise \
     that moves an operator's delay, modulus or initial condition, no noise through another \
     operator with history, no power or gain that reads one, no noise table and, over two \
     tones, no noise inside a `ddt` that only contributes a charge";
/// The condition behind a generated model's periodic noise, decided as for a
/// runtime module.
const GENERATED_VERILOGA_NOISE: &str = "every `white_noise` and `flicker_noise` process of a model built with its noise \
     schedules, grouped into processes and sampled over the orbit at the orbit's value of \
     every operator harmonic balance carries as an unknown, that reaches its node and branch \
     rows through real, frequency-independent gains in one proportion over the orbit, in a \
     model whose carried operators' noise has been checked; no noise table";
/// The condition behind a generated compact model's harmonic-balance
/// residual, which its generator decides once per model.
const GENERATED_VERILOGA_HB_RESIDUAL: &str = "a model whose generator proved its residual memoryless equations and `ddt` of the \
     charges it contributes, F(x) + dQ(x)/dt, with every other `ddt` and every `idt` carried \
     as an unknown of its own, no event operator and no variable the next evaluation reads \
     back";
/// The condition behind the state shooting's period map carries for a
/// generated compact model: the charges of F(x) + dQ(x)/dt, each `idt` it
/// carries and each source branch's stored flux.
const GENERATED_VERILOGA_PSS_STATE: &str = "a model whose generator proved its residual memoryless equations and `ddt` of the \
     charges it contributes, F(x) + dQ(x)/dt, with each `idt` integrated from its initial \
     condition and each voltage contribution that stores flux from its branch current, not \
     both a `ddt` and an `idt` carried as unknowns of their own, no event operator and no \
     variable the next evaluation reads back";
/// The condition behind the state an HB envelope continuation starts a
/// generated compact model from at the carrier's phase zero.
const GENERATED_VERILOGA_ENVELOPE: &str = "a model harmonic balance admits, not both a `ddt` and an \
     `idt` carried as unknowns of their own: each `ddt` starts from its charge at the \
     carrier's phase zero, as an operating point starts it, and each carried `idt` from the \
     carrier's value of its output";
/// The condition behind an XSPICE instance's period-map state, which the
/// instance answers from its model's declaration and its ports.
const XSPICE_MEMORYLESS: &str = "a code model that declares itself memoryless, its outputs \
     and partials a function of its present analog inputs alone, on scalar analog terminals";
/// The condition behind an XSPICE instance's collocation samples: a
/// memoryless instance read through node voltages, whose outputs are
/// currents between nodes.
const XSPICE_SAMPLED: &str = "a code model that declares itself memoryless, its outputs and \
     partials a function of its present analog inputs alone, whose inputs are node voltages \
     and whose outputs are currents between nodes";
/// The condition behind an XSPICE instance's periodic noise: a sampled
/// instance whose port noise densities are white with a flicker corner.
const XSPICE_NOISE: &str = "a code model the collocation sampler reads whose port noise \
     densities are white with a flicker corner";
/// A live scheduler is carried by driven event shooting only. The native
/// shooting basis and its periodic small-signal derivatives have no HDL map.
const MIXED_SIGNAL_INTERLEAVE: &str = "periodic steady state with running discrete state: a mixed Verilog-AMS module's \
     event queue, process resumptions and drivers require the driven event-shooting map; \
     small-signal analyses linearize it around its held equilibrium instead";

/// What an N-port lacks in an envelope.
const NPORT_ENVELOPE: &str = "the block's rational model inside harmonic balance";

/// The declaration table.
///
/// Exhaustive on purpose: there is no default arm, so a new family in
/// [`CircuitData`] cannot reach an advanced analysis without someone stating
/// what it can and cannot do.
pub(crate) const fn periodic_capability_descriptor(
    family: PeriodicDeviceFamily,
) -> PeriodicCapabilityDescriptor {
    use PeriodicDeviceFamily as F;
    match family {
        F::Resistor => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Inapplicable,
            small_signal: Complete,
            noise: Restricted(RESISTOR_CYCLOSTATIONARY_FLICKER),
            pss_state: Restricted(
                "a resistor without an accepted thermal-state temperature; the Xyce LEVEL=2 \
                 thermal resistor state is not advanced by the shooting period map",
            ),
            envelope: Restricted("a resistor without an accepted thermal-state temperature"),
        },
        F::ResistorBranch => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Inapplicable,
            small_signal: Complete,
            noise: Restricted(RESISTOR_CYCLOSTATIONARY_FLICKER),
            pss_state: Complete,
            envelope: Complete,
        },
        F::Capacitor => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Restricted(
                "autonomous constitutive expressions with all private states exported in G+sC",
            ),
            small_signal: Restricted(
                "constant or expression capacitance with explicit integral coordinates; \
                 live-frequency response requires additional equations",
            ),
            noise: Inapplicable,
            pss_state: Complete,
            envelope: Complete,
        },
        F::Inductor => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Inapplicable,
            pss_state: Complete,
            envelope: Complete,
        },
        F::VoltageSource | F::CurrentSource => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Inapplicable,
            small_signal: Complete,
            noise: Inapplicable,
            pss_state: Complete,
            envelope: Complete,
        },
        F::Vcvs | F::Vccs | F::Cccs | F::Ccvs => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Inapplicable,
            small_signal: Complete,
            noise: Inapplicable,
            pss_state: Complete,
            envelope: Complete,
        },
        F::Diode => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(
                "LEVEL=1 junction equations with representable exact-HB parameters, without \
                 high-injection, recombination, sidewall, tunneling or overlap terms",
            ),
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Restricted(CYCLOSTATIONARY_FLICKER),
            pss_state: Complete,
            envelope: Complete,
        },
        F::Bjt => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(
                "native Gummel-Poon electrical states with the exact PTF transport delay, and \
                 complete VBIC physical states; the legacy GP thermal extension is not represented",
            ),
            dynamic_state: Restricted(
                "a negative PTF asks for a collector current before the voltage that causes it",
            ),
            small_signal: Complete,
            noise: Complete,
            pss_state: Restricted(
                "native BJT electrical storage and VBIC thermal/excess-phase states",
            ),
            envelope: Restricted(
                "native GP electrical and VBIC physical charge history; legacy GP thermal/excess-phase states are not represented",
            ),
        },
        F::Mosfet => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(
                "native classic levels 1/2/3/6/9 and legacy BSIM levels 4/5",
            ),
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Complete,
            pss_state: Complete,
            envelope: Complete,
        },
        F::Bsim3v3 => PeriodicCapabilityDescriptor {
            residual_jacobian: Complete,
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Complete,
            pss_state: Complete,
            envelope: Complete,
        },
        F::Bsim4v8 => PeriodicCapabilityDescriptor {
            residual_jacobian: Complete,
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Complete,
            pss_state: Complete,
            envelope: Complete,
        },
        F::B3SoiDd => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent("native B3SOI DD"),
            dynamic_state: Complete,
            small_signal: Inapplicable,
            noise: Absent("periodic BSIMSOI noise sources need the exact periodic SOI residual"),
            pss_state: Absent("BSIMSOI charge history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::B3SoiFd => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent("native B3SOI FD"),
            dynamic_state: Complete,
            small_signal: Inapplicable,
            noise: Absent("periodic BSIMSOI noise sources need the exact periodic SOI residual"),
            pss_state: Absent("BSIMSOI charge history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::B3SoiPd => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent("native B3SOI PD"),
            dynamic_state: Complete,
            small_signal: Inapplicable,
            noise: Absent("periodic BSIMSOI noise sources need the exact periodic SOI residual"),
            pss_state: Absent("BSIMSOI charge history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        // The harmonic solver samples a VDMOS's transient currents and
        // charges (`vdmos/device/periodic.rs`), and its noise sources at each
        // sample; shooting carries its seven branch charges.
        F::Vdmos => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(VDMOS_CHARGES),
            dynamic_state: Complete,
            small_signal: Restricted(VDMOS_CHARGES),
            noise: Complete,
            pss_state: Restricted(VDMOS_CHARGES),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::Jfet => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(
                "Shichman-Hodges channel equations at M=1, AREA=1, FC=0.5, N=1 and TEMP=TNOM \
                 with representable physical parameters",
            ),
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Restricted(CYCLOSTATIONARY_FLICKER),
            pss_state: Restricted("classic Shichman-Hodges gate-junction charge history"),
            envelope: Restricted("classic Shichman-Hodges gate-junction charge history"),
        },
        F::XyceMemristor => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent("native Xyce memristor"),
            dynamic_state: Absent(
                "the memristive state variable has no validated small-signal dynamic-state \
                 linearization",
            ),
            small_signal: Inapplicable,
            noise: Absent("periodic memristor noise sources need an exact periodic residual"),
            pss_state: Absent("native memristor resistance state"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::VoltageSwitch => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(
                "non-hysteretic switches (VH=0) with representable physical parameters and \
                 without Xyce ON/OFF curve semantics",
            ),
            dynamic_state: Inapplicable,
            small_signal: Complete,
            noise: Inapplicable,
            pss_state: Absent("switch hysteresis state"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::CurrentSwitch => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent(
                "current-controlled switches requiring exact control-branch current spectra",
            ),
            dynamic_state: Inapplicable,
            small_signal: Inapplicable,
            noise: Inapplicable,
            pss_state: Absent("switch hysteresis state"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::GenericSwitch => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent(
                "generic SWITCH CONTROL devices whose expression-controlled equations have no \
                 exact periodic residual",
            ),
            dynamic_state: Inapplicable,
            small_signal: Inapplicable,
            noise: Inapplicable,
            pss_state: Absent("switch hysteresis state"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::TransmissionLine => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Restricted(
                "a memoryless line contributes no dynamic state at all; every line with \
                 propagation delay has an irrational descriptor and no finite explicit state",
            ),
            small_signal: Restricted(
                "lines with exact frequency-domain data: memoryless RG and LEN=0 through \
                 connections, LTRA RLC/RC lines, and lossless delay lines",
            ),
            noise: Complete,
            pss_state: Restricted(
                "memoryless RG/LEN=0 lines and exact lossless scalar lines with a full sampled delay-state basis",
            ),
            envelope: Restricted(
                "memoryless RG/LEN=0 lines and exact lossless delay lines with retained pre-origin wave history",
            ),
        },
        F::CoupledTransmissionLine => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Complete,
            small_signal: Restricted("CPL lines that retain full physical lossless RLGC matrices"),
            noise: Inapplicable,
            pss_state: Absent("coupled transmission-line convolution history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        // A realised block's states are its realisation's capacitors and
        // delay lines, which those families carry.
        F::NPort => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Restricted("no finite set of poles describes a delay"),
            small_signal: Complete,
            noise: Complete,
            pss_state: Complete,
            envelope: Absent(NPORT_ENVELOPE),
        },
        F::InductorCoupling | F::CoupledInductorPair => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Inapplicable,
            pss_state: Restricted(
                "positive-definite mutual inductance; singular flux constraints do not yet \
                 have independent shooting coordinates",
            ),
            envelope: Complete,
        },
        F::MultiWindingTransformer => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Complete,
            small_signal: Complete,
            noise: Inapplicable,
            pss_state: Absent("multi-winding transformer history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::JilesAthertonInductor => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Complete,
            small_signal: Absent("nonlinear magnetic-core branch equations"),
            noise: Inapplicable,
            pss_state: Absent("Jiles-Atherton hysteretic magnetic history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::XyceCoreGroup => PeriodicCapabilityDescriptor {
            residual_jacobian: Inapplicable,
            dynamic_state: Complete,
            small_signal: Absent("nonlinear magnetic-core branch equations"),
            noise: Inapplicable,
            pss_state: Absent("shared Xyce Core hysteretic magnetic history"),
            envelope: Absent(ENVELOPE_LINEAR_SUBSET),
        },
        F::BehavioralSource => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(
                "behavioral equations and explicit integral states with certified periodic forcing",
            ),
            dynamic_state: Restricted(
                "autonomous constitutive expressions with all private states exported in G+sC",
            ),
            small_signal: Restricted(
                "behavioral equations and explicit integral states with certified periodic forcing",
            ),
            noise: Inapplicable,
            pss_state: Complete,
            envelope: Complete,
        },
        // Each instance answers from its model's periodic declaration and
        // its ports (`XspiceInstance::periodic_refusal`), so a model that
        // keeps accepted-step or event state refuses with its own reason.
        F::XspiceInstance => PeriodicCapabilityDescriptor {
            residual_jacobian: Restricted(XSPICE_SAMPLED),
            dynamic_state: Restricted(
                "model must declare complete dynamic-state descriptor equations",
            ),
            small_signal: Restricted(XSPICE_SAMPLED),
            noise: Restricted(XSPICE_NOISE),
            pss_state: Restricted(XSPICE_MEMORYLESS),
            envelope: Restricted(XSPICE_SAMPLED),
        },
        F::RuntimeVerilogA => PeriodicCapabilityDescriptor {
            // The analysis capability gate decides the condition per instance
            // from the module's operator inventory before the solver is built.
            residual_jacobian: Restricted(RUNTIME_VERILOGA_HB_RESIDUAL),
            dynamic_state: Restricted(RUNTIME_VERILOGA_RATIONAL_DESCRIPTOR),
            small_signal: Inapplicable,
            noise: Restricted(RUNTIME_VERILOGA_NOISE),
            pss_state: Restricted(RUNTIME_VERILOGA_PSS_STATE),
            envelope: Restricted(
                "memoryless equations, derivatives, integrals and one-pole filters restarted from the carrier's phase zero",
            ),
        },
        F::GeneratedVerilogA => PeriodicCapabilityDescriptor {
            // The analysis capability gate refuses every model whose
            // generator did not prove this, by the generator's reason.
            residual_jacobian: Restricted(GENERATED_VERILOGA_HB_RESIDUAL),
            dynamic_state: Complete,
            small_signal: Inapplicable,
            noise: Restricted(GENERATED_VERILOGA_NOISE),
            pss_state: Restricted(GENERATED_VERILOGA_PSS_STATE),
            envelope: Restricted(GENERATED_VERILOGA_ENVELOPE),
        },
        // This table describes the native smooth-state contracts. Driven
        // event shooting admits its own mixed participants after checking
        // their live HDL image and held DACs. Pole-zero linearizes only the
        // analog half at the held equilibrium.
        F::MixedSignalHost => PeriodicCapabilityDescriptor {
            residual_jacobian: Absent(MIXED_SIGNAL_INTERLEAVE),
            dynamic_state: Restricted(RUNTIME_VERILOGA_RATIONAL_DESCRIPTOR),
            small_signal: Absent(MIXED_SIGNAL_INTERLEAVE),
            noise: Absent(MIXED_SIGNAL_INTERLEAVE),
            pss_state: Absent(MIXED_SIGNAL_INTERLEAVE),
            envelope: Absent(MIXED_SIGNAL_INTERLEAVE),
        },
    }
}

// ---------------------------------------------------------------------------
// Instance-level conditions behind the `Restricted` declarations
// ---------------------------------------------------------------------------

/// Whether a diode's authored equations reduce exactly to the LEVEL=1 junction
/// form the exact periodic residual implements.
fn diode_has_exact_periodic_residual_form(diode: &crate::device::Diode) -> bool {
    diode.level == crate::device::DiodeLevel::Legacy
        && diode.forward_knee_current <= 0.0
        && diode.reverse_knee_current <= 0.0
        && diode.recombination_saturation_current == 0.0
        && diode.sidewall_saturation_current == 0.0
        && diode.sidewall_cj0 == 0.0
        && !diode.tunneling().bottom_given
        && !diode.tunneling().sidewall_given
        && diode.tunneling().bottom == 0.0
        && diode.tunneling().sidewall == 0.0
        && diode.overlap_capacitance == 0.0
}

/// Whether a LEVEL=1 diode's junction parameters are representable by the
/// exact periodic residual's closed-form charge and current expressions.
fn diode_has_representable_exact_periodic_parameters(diode: &crate::device::Diode) -> bool {
    diode.is.is_finite()
        && diode.is >= 0.0
        && diode.n.is_finite()
        && diode.n > 0.0
        && diode.vt.is_finite()
        && diode.vt > 0.0
        && (diode.n * diode.vt).is_finite()
        && diode.cj0.is_finite()
        && diode.cj0 >= 0.0
        && diode.vj.is_finite()
        && diode.vj > 0.0
        && diode.m.is_finite()
        && (0.0..=1.0).contains(&diode.bottom_grading_coefficient())
        && diode.fc.is_finite()
        && (0.0..1.0).contains(&diode.bottom_depletion_coefficient())
        && diode.tt.is_finite()
        && diode.tt >= 0.0
        && diode.exact_hb_breakdown_parameter_error().is_none()
}

/// Native periodic current, Meyer rate, and legacy charge equations.
fn mos_has_exact_periodic_residual_form(mos: &crate::device::Mosfet) -> bool {
    matches!(mos.level, 1..=6 | 9)
}

/// Whether a JFET reduces exactly to the unscaled Shichman-Hodges form.
fn jfet_has_exact_periodic_residual_form(jfet: &crate::device::Jfet) -> bool {
    jfet.params.channel_model == crate::device::JfetChannelModel::ShichmanHodges
        && jfet.params.doping_tail() == 1.0
        && jfet.m == 1.0
        && jfet.area == 1.0
        && jfet.params.fc == 0.5
        && jfet.params.n == 1.0
        && jfet.resolved_instance_temperature() == jfet.params.tnom
}

/// Whether a JFET's physical parameters are representable by the exact
/// periodic residual.
fn jfet_has_representable_exact_periodic_parameters(jfet: &crate::device::Jfet) -> bool {
    let params = &jfet.params;
    params.vto.is_finite()
        && params.beta.is_finite()
        && params.beta >= 0.0
        && params.lambda.is_finite()
        && params.lambda >= 0.0
        && params.is.is_finite()
        && params.is >= 0.0
        && params.cgs.is_finite()
        && params.cgs >= 0.0
        && params.cgd.is_finite()
        && params.cgd >= 0.0
        && params.pb.is_finite()
        && params.pb > 0.0
        && params.m.is_finite()
        && (0.0..=1.0).contains(&params.m)
}

/// Whether a scalar line carries exact frequency-domain data the periodic
/// descriptor can stamp, rather than a retained lossy approximation.
fn tline_has_exact_periodic_descriptor(line: &crate::device::TransmissionLine) -> bool {
    if line.has_txl_runtime() {
        return false;
    }
    if line.is_memoryless_two_port()
        || line.is_distortionless()
        || line.ltra_ac_total_rlc().is_some()
    {
        return true;
    }
    line.attenuation() == 1.0
        && line.loss_time_constant() == 0.0
        && line.dc_series_resistance() == 0.0
        && !line.has_distributed_rlgc()
}

fn tline_has_sampled_periodic_history(line: &crate::device::TransmissionLine) -> bool {
    line.is_memoryless_two_port()
        || (tline_has_exact_periodic_descriptor(line)
            && !line.has_distributed_rlgc()
            && line.impedance() >= 1e-12
            && line.delay().is_finite()
            && line.delay() > 0.0)
}

/// The MNA branch ordinals a scalar line owns in the exact periodic system.
fn tline_periodic_branch_ordinals(
    line: &crate::device::TransmissionLine,
) -> Option<(usize, usize)> {
    line.zero_length_branch_ordinals()
        .or_else(|| line.rg_branch_ordinals())
        .or_else(|| line.ltra_branch_ordinals())
        .or_else(|| line.txl_branch_ordinals())
}

/// One family's failure to satisfy one contract, with the instances involved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapabilityGap {
    pub(crate) family: PeriodicDeviceFamily,
    /// Prose naming the missing capability and, where the restriction is
    /// per-instance, how many instances fall outside it.
    pub(crate) detail: String,
}

impl CapabilityGap {
    fn new(family: PeriodicDeviceFamily, detail: impl Into<String>) -> Self {
        Self {
            family,
            detail: detail.into(),
        }
    }
}

/// A `$simprobe` returns the value of the point before, which no equation of
/// a periodic solution can hold.
fn simprobe_gap(circuit: &CircuitData) -> Option<CapabilityGap> {
    let probe = circuit.simprobes().first()?;
    Some(CapabilityGap::new(
        PeriodicDeviceFamily::RuntimeVerilogA,
        format!(
            "a module that reads another instance as the run goes on ({})",
            probe.call
        ),
    ))
}

fn count_noun(count: usize) -> &'static str {
    if count == 1 { "device" } else { "devices" }
}

/// One gap for each XSPICE instance `refusal` answers, naming the instance,
/// its model and the instance's own reason.
fn xspice_gaps(
    circuit: &CircuitData,
    refusal: impl Fn(&crate::xspice::XspiceInstance) -> Option<String>,
) -> Vec<CapabilityGap> {
    circuit
        .xspice_instances
        .iter()
        .filter_map(|instance| {
            refusal(instance).map(|reason| {
                CapabilityGap::new(
                    PeriodicDeviceFamily::XspiceInstance,
                    format!(
                        "code-model instance '{}' ({}): {reason}",
                        instance.name,
                        instance.model_name()
                    ),
                )
            })
        })
        .collect()
}

/// Join gap details into one summary clause, preserving query order.
pub(crate) fn summarize(gaps: &[CapabilityGap]) -> Option<String> {
    if gaps.is_empty() {
        return None;
    }
    Some(
        gaps.iter()
            .map(|gap| gap.detail.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// Sort by text and drop repeats, so a summary reads deterministically and
/// never names the same missing capability twice.
fn normalize(mut gaps: Vec<CapabilityGap>) -> Vec<CapabilityGap> {
    gaps.sort_by(|left, right| {
        left.detail
            .cmp(&right.detail)
            .then_with(|| left.family.cmp(&right.family))
    });
    gaps.dedup_by(|left, right| left.detail == right.detail);
    gaps
}

/// Effective declaration for a family and contract.
pub(crate) fn capability_support(
    family: PeriodicDeviceFamily,
    capability: PeriodicCapability,
) -> CapabilitySupport {
    periodic_capability_descriptor(family).support(capability)
}

/// The text a family's `Absent` declaration reports.
fn absent_detail(
    family: PeriodicDeviceFamily,
    capability: PeriodicCapability,
) -> Option<&'static str> {
    match capability_support(family, capability) {
        Absent(missing) => Some(missing),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

/// Whether the exact periodic residual has any nonlinear device to stamp.
///
/// The harmonic solver only builds its nonlinear Newton state when a family
/// with an implemented exact residual is present.
pub(in crate::engine) fn has_exact_periodic_nonlinear_devices(circuit: &CircuitData) -> bool {
    circuit.capacitors.has_solution_dependent_values()
        || PeriodicDeviceFamily::ALL.iter().any(|&family| {
            family.instance_count(circuit) > 0
                && matches!(
                    capability_support(family, PeriodicCapability::PeriodicResidualJacobian),
                    Complete | Restricted(_)
                )
        })
}

/// Gaps in the exact periodic residual/Jacobian contract.
///
/// This is the nonlinear-device half of the HB/PAC/PNoise admission gate.
pub(in crate::engine) fn periodic_residual_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    periodic_residual_gaps_in_context(circuit, false, SwitchStates::Memoryless)
}

/// Carrier expressions follow their large-signal dialect frequency context.
pub(in crate::engine) fn periodic_carrier_residual_gaps(
    circuit: &CircuitData,
) -> Vec<CapabilityGap> {
    periodic_residual_gaps_in_context(circuit, true, SwitchStates::Memoryless)
}

/// The carrier contract of a harmonic balance run, which gives each switch
/// with hysteresis or an Xyce ON/OFF curve the state its one-period
/// transient held and refuses one that changes state
/// (`engine/hb/switching.rs`), so such a switch is not a gap here.
pub(in crate::engine) fn hb_residual_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    periodic_residual_gaps_in_context(circuit, true, SwitchStates::Held)
}

/// Who gives a voltage switch whose law carries a state (hysteresis, an
/// Xyce ON/OFF curve) that state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchStates {
    /// Nobody: the contract evaluates each switch's law at each sample
    /// alone, so a law that carries a state is a gap.
    Memoryless,
    /// The analysis holds each such switch in the state it found.
    Held,
}

fn periodic_residual_gaps_in_context(
    circuit: &CircuitData,
    carrier: bool,
    switch_states: SwitchStates,
) -> Vec<CapabilityGap> {
    use PeriodicCapability::PeriodicResidualJacobian as Cap;
    use PeriodicDeviceFamily as F;
    let mut gaps = Vec::from_iter(simprobe_gap(circuit));
    append_behavioral_periodic_gaps(circuit, &mut gaps, carrier);

    let describe = |family: PeriodicDeviceFamily, count: usize, what: &str| {
        CapabilityGap::new(family, format!("{what} ({count} {})", count_noun(count)))
    };

    // Diodes: reduced equations first, then nonrepresentable parameters, so a
    // deck hitting both learns about the model reduction it authored.
    if F::Diode.instance_count(circuit) > 0
        && matches!(capability_support(F::Diode, Cap), Restricted(_))
    {
        // A split RSW sidewall is part of the diode that owns it.
        let reduced = circuit
            .diodes
            .devices
            .iter()
            .filter(|diode| {
                diode.split_sidewall_owner().is_none()
                    && !diode_has_exact_periodic_residual_form(diode)
            })
            .count();
        if reduced > 0 {
            gaps.push(describe(
                F::Diode,
                reduced,
                "diodes requiring high-injection, recombination, sidewall, tunneling, overlap, or non-LEVEL=1 equations not represented by exact HB",
            ));
        }
        let invalid = circuit
            .diodes
            .devices
            .iter()
            .filter(|diode| !diode_has_representable_exact_periodic_parameters(diode))
            .count();
        if invalid > 0 {
            gaps.push(describe(
                F::Diode,
                invalid,
                "LEVEL=1 diodes with invalid or nonrepresentable exact-HB junction parameters",
            ));
        }
    }

    // A PTF excess phase is an exact transport delay of the HB/QPSS system;
    // TD is VBIC's and does nothing in a Gummel-Poon card.
    for bjt in &circuit.bjts.devices {
        if bjt.uses_legacy_gummel_poon() && bjt.node_rth != 0 {
            gaps.push(CapabilityGap::new(
                F::Bjt,
                format!(
                    "BJT '{}' legacy Gummel-Poon thermal HB equations are not represented",
                    bjt.name
                ),
            ));
        } else if !bjt.mna_promoted() && bjt.has_intrinsic_state_unknowns() {
            gaps.push(CapabilityGap::new(
                F::Bjt,
                format!("BJT '{}' has unbound periodic internal states", bjt.name),
            ));
        }
    }

    if F::Mosfet.instance_count(circuit) > 0
        && matches!(capability_support(F::Mosfet, Cap), Restricted(_))
    {
        let invalid = circuit
            .mosfets
            .devices
            .iter()
            .filter(|mos| mos.level == 1 && mos.level1_physical_parameter_error().is_some())
            .count();
        if invalid > 0 {
            gaps.push(describe(
                F::Mosfet,
                invalid,
                "LEVEL=1 MOS devices with invalid or nonrepresentable physical parameters",
            ));
        }
        let reduced = circuit
            .mosfets
            .devices
            .iter()
            .filter(|mos| !mos_has_exact_periodic_residual_form(mos))
            .count();
        if reduced > 0 {
            gaps.push(describe(
                F::Mosfet,
                reduced,
                "classic MOS devices outside the native levels 1/2/3/4/5/6/9 periodic equations",
            ));
        }
    }

    if F::Jfet.instance_count(circuit) > 0
        && matches!(capability_support(F::Jfet, Cap), Restricted(_))
    {
        let reduced = circuit
            .jfets
            .iter()
            .filter(|jfet| !jfet_has_exact_periodic_residual_form(jfet))
            .count();
        if reduced > 0 {
            gaps.push(describe(
                F::Jfet,
                reduced,
                "JFET devices requiring non-Shichman-Hodges, geometry-scaled, temperature-scaled, or non-default junction equations not represented by exact HB",
            ));
        }
        let invalid = circuit
            .jfets
            .iter()
            .filter(|jfet| !jfet_has_representable_exact_periodic_parameters(jfet))
            .count();
        if invalid > 0 {
            gaps.push(describe(
                F::Jfet,
                invalid,
                "JFET devices with invalid physical parameters",
            ));
        }
    }

    if matches!(capability_support(F::Vdmos, Cap), Restricted(_)) {
        let meyer = circuit
            .vdmoses
            .devices
            .iter()
            .filter(|vdmos| !vdmos.stores_charges_as_functions_of_bias())
            .count();
        if meyer > 0 {
            gaps.push(describe(F::Vdmos, meyer, VDMOS_MEYER_GAP));
        }
    }

    if F::VoltageSwitch.instance_count(circuit) > 0
        && matches!(capability_support(F::VoltageSwitch, Cap), Restricted(_))
    {
        let invalid = circuit
            .vswitches
            .iter()
            .filter(|switch| switch.physical_parameter_error().is_some())
            .count();
        if invalid > 0 {
            gaps.push(describe(
                F::VoltageSwitch,
                invalid,
                "voltage-controlled switches with invalid or nonrepresentable physical parameters",
            ));
        }
        let unsupported = circuit
            .vswitches
            .iter()
            .filter(|switch| switch.has_stateful_control())
            .count();
        if unsupported > 0 && switch_states == SwitchStates::Memoryless {
            gaps.push(describe(
                F::VoltageSwitch,
                unsupported,
                "voltage-controlled switches requiring hysteresis or Xyce ON/OFF curve semantics not represented by exact HB",
            ));
        }
    }

    gaps.extend(xspice_gaps(circuit, |instance| {
        if switch_states == SwitchStates::Held
            && super::analysis_capability::mixed_instant_dac(circuit, instance)
        {
            return None;
        }
        instance.memoryless_sampling_refusal()
    }));

    // Families whose exact periodic residual is absent outright, reported in
    // declaration order so the summary is stable.
    for family in PeriodicDeviceFamily::ALL {
        if family == F::MixedSignalHost && switch_states == SwitchStates::Held {
            // The driven HB route alone checks and stamps a certified HDL
            // forcing schedule. The generic periodic sampler has no clock.
            continue;
        }
        let count = family.instance_count(circuit);
        if count == 0 {
            continue;
        }
        let Some(missing) = absent_detail(family, Cap) else {
            continue;
        };
        gaps.push(describe(family, count, missing));
    }

    gaps
}

/// Gaps in the exact periodic MNA / PAC descriptor contract.
pub(in crate::engine) fn periodic_descriptor_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    periodic_descriptor_gaps_in_context(circuit, false, false)
}

/// Exact carrier MNA still requires every device's physical descriptor.
pub(in crate::engine) fn periodic_carrier_descriptor_gaps(
    circuit: &CircuitData,
) -> Vec<CapabilityGap> {
    periodic_descriptor_gaps_in_context(circuit, true, false)
}

pub(in crate::engine) fn hb_descriptor_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    periodic_descriptor_gaps_in_context(circuit, true, true)
}

fn periodic_descriptor_gaps_in_context(
    circuit: &CircuitData,
    carrier: bool,
    driven_hb: bool,
) -> Vec<CapabilityGap> {
    use PeriodicCapability::PeriodicSmallSignalDescriptor as Cap;
    use PeriodicDeviceFamily as F;
    let mut gaps = Vec::new();
    append_behavioral_periodic_gaps(circuit, &mut gaps, carrier);

    for family in PeriodicDeviceFamily::ALL {
        if family == F::MixedSignalHost && driven_hb {
            continue;
        }
        if family.instance_count(circuit) == 0 {
            continue;
        }
        match capability_support(family, Cap) {
            Inapplicable | Complete => {}
            Absent(missing) => gaps.push(CapabilityGap::new(family, missing)),
            Restricted(_) => match family {
                F::Capacitor
                    if !carrier
                        && circuit
                            .capacitors
                            .value_expressions
                            .iter()
                            .flatten()
                            .any(|expression| !expression.has_periodic_response_context()) =>
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "live-frequency capacitor response equations",
                    ));
                }
                F::TransmissionLine => {
                    if circuit.tlines.iter().any(|line| line.has_txl_runtime()) {
                        gaps.push(CapabilityGap::new(
                            family,
                            "native TXL lines without retained exact physical frequency-domain RLGC data",
                        ));
                    }
                    if circuit
                        .tlines
                        .iter()
                        .any(|line| !tline_has_exact_periodic_descriptor(line))
                    {
                        gaps.push(CapabilityGap::new(
                            family,
                            "scalar delay lines with retained lossy approximation state",
                        ));
                    }
                }
                F::CoupledTransmissionLine
                    if circuit
                        .coupled_tlines
                        .iter()
                        .any(|line| line.lossless_frequency_data().is_none()) =>
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "lossy CPL lines without retained full physical RLGC matrices",
                    ));
                }
                F::XspiceInstance => gaps.extend(xspice_gaps(circuit, |instance| {
                    if driven_hb && super::analysis_capability::mixed_instant_dac(circuit, instance)
                    {
                        return None;
                    }
                    instance.memoryless_sampling_refusal()
                })),
                F::Vdmos
                    if circuit
                        .vdmoses
                        .devices
                        .iter()
                        .any(|vdmos| !vdmos.stores_charges_as_functions_of_bias()) =>
                {
                    gaps.push(CapabilityGap::new(family, VDMOS_MEYER_GAP));
                }
                _ => {}
            },
        }
    }

    if !every_branch_has_a_periodic_owner(circuit) {
        gaps.push(CapabilityGap::new(
            F::ResistorBranch,
            "unrepresented MNA branch families",
        ));
    }

    normalize(gaps)
}

fn append_behavioral_periodic_gaps(
    circuit: &CircuitData,
    gaps: &mut Vec<CapabilityGap>,
    carrier: bool,
) {
    for (name, supported) in circuit
        .behavioral_sources
        .voltage_sources
        .iter()
        .map(|source| {
            (
                &source.name,
                if carrier {
                    source.has_periodic_carrier_frequency_context()
                } else {
                    !source.is_frequency_dependent()
                },
            )
        })
        .chain(
            circuit
                .behavioral_sources
                .current_sources
                .iter()
                .map(|source| {
                    (
                        &source.name,
                        if carrier {
                            source.has_periodic_carrier_frequency_context()
                        } else {
                            !source.is_frequency_dependent()
                        },
                    )
                }),
        )
    {
        if !supported {
            gaps.push(CapabilityGap::new(PeriodicDeviceFamily::BehavioralSource,
                format!("behavioral source '{name}' requires frequency-dependent equations in the periodic solver")));
        }
    }
}

/// Whether every MNA branch ordinal has an exact periodic descriptor owner.
/// This also catches a branch family absent from the capability declarations.
fn every_branch_has_a_periodic_owner(circuit: &CircuitData) -> bool {
    let mut represented = vec![false; circuit.num_branches()];
    let mark = |ordinal: usize, represented: &mut Vec<bool>| {
        if let Some(slot) = ordinal
            .checked_sub(1)
            .and_then(|index| represented.get_mut(index))
        {
            *slot = true;
        }
    };

    for &ordinal in circuit
        .voltage_sources
        .branch_indices
        .iter()
        .chain(&circuit.inductors.branch_indices)
        .chain(&circuit.resistor_branches.branch_indices)
        .chain(&circuit.vcvs.branch_indices)
        .chain(&circuit.ccvs.branch_indices)
        .chain(circuit.capacitors.ic_branch_indices.iter().flatten())
        .chain(
            circuit
                .multi_winding_transformers
                .iter()
                .flat_map(|binding| binding.branch_ordinals.iter()),
        )
    {
        mark(ordinal, &mut represented);
    }
    for line in &circuit.tlines {
        if let Some((branch1, branch2)) = tline_periodic_branch_ordinals(line) {
            mark(branch1, &mut represented);
            mark(branch2, &mut represented);
        }
    }
    for source in &circuit.behavioral_sources.voltage_sources {
        mark(source.branch_ordinal, &mut represented);
    }
    for port in &circuit.nports {
        for &ordinal in &port.branches {
            mark(ordinal, &mut represented);
        }
    }
    for line in &circuit.coupled_tlines {
        if let Some(branches) = line.native_branch_ordinals() {
            for conductor in 0..line.conductors() {
                if let Some((near, far)) = branches.conductor(conductor) {
                    mark(near, &mut represented);
                    mark(far, &mut represented);
                }
            }
        }
    }

    for bjt in &circuit.bjts.devices {
        if let Some(node) = bjt.mna_rbi_branch_matrix_node(circuit.num_nodes()) {
            mark(node - circuit.num_nodes(), &mut represented);
        }
    }
    #[cfg(feature = "veriloga-builtins-base")]
    for device in circuit.generated_veriloga_devices().iter() {
        for &ordinal in &device.branches {
            mark(ordinal, &mut represented);
        }
    }

    represented.iter().all(|slot| *slot)
}

/// Gaps in the PSS period-map state contract.
pub(in crate::engine) fn pss_state_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    state_gaps(circuit, false)
}

/// [`pss_state_gaps`] for event shooting, which carries the state of every
/// code model that declares it ([`crate::xspice::CodeModel::event_state`]).
pub(in crate::engine) fn event_shooting_state_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    state_gaps(circuit, true)
}

fn state_gaps(circuit: &CircuitData, event_carried: bool) -> Vec<CapabilityGap> {
    use PeriodicCapability::PssStateMap as Cap;
    use PeriodicDeviceFamily as F;
    let mut gaps = Vec::from_iter(simprobe_gap(circuit));

    for family in PeriodicDeviceFamily::ALL {
        if family.instance_count(circuit) == 0 {
            continue;
        }
        match capability_support(family, Cap) {
            Inapplicable | Complete => {}
            Absent(missing) => gaps.push(CapabilityGap::new(family, missing)),
            Restricted(_) => match family {
                F::Jfet
                    if circuit.jfets.iter().any(|jfet| {
                        jfet.params.channel_model != crate::device::JfetChannelModel::ShichmanHodges
                    }) =>
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "non-classic JFET/MESFET charge and trap history",
                    ));
                }
                F::Bjt => {
                    if circuit
                        .bjts
                        .devices
                        .iter()
                        .any(|bjt| !bjt.mna_promoted() && bjt.has_intrinsic_state_unknowns())
                    {
                        gaps.push(CapabilityGap::new(
                            family,
                            "legacy Gummel-Poon BJT intrinsic charge-state constraints",
                        ));
                    }
                    if circuit
                        .bjts
                        .devices
                        .iter()
                        .any(|bjt| bjt.uses_legacy_gummel_poon() && bjt.node_rth != 0)
                    {
                        gaps.push(CapabilityGap::new(
                            family,
                            "legacy Gummel-Poon thermal model states",
                        ));
                    }
                    // A positive PTF is two states of a time-domain circuit.
                    for bjt in &circuit.bjts.devices {
                        if bjt.legacy_excess_phase_delay() != 0.0 {
                            gaps.push(CapabilityGap::new(
                                family,
                                format!(
                                    "BJT '{}', whose negative PTF asks for a collector current \
                                     before the voltage that causes it",
                                    bjt.name
                                ),
                            ));
                        }
                    }
                }
                F::CoupledInductorPair if !circuit.has_positive_definite_mutual_inductance() => {
                    gaps.push(CapabilityGap::new(
                        family,
                        "coupled-inductor flux constraints: the inductance matrix must be positive definite for the current shooting basis",
                    ));
                }
                F::Resistor if circuit.resistors.thermal.iter().any(Option::is_some) => {
                    gaps.push(CapabilityGap::new(
                        family,
                        "thermal resistor accepted temperature state",
                    ));
                }
                F::Vdmos
                    if circuit
                        .vdmoses
                        .devices
                        .iter()
                        .any(|vdmos| !vdmos.stores_charges_as_functions_of_bias()) =>
                {
                    gaps.push(CapabilityGap::new(family, VDMOS_MEYER_GAP));
                }
                #[cfg(feature = "veriloga-builtins-base")]
                F::GeneratedVerilogA
                    if circuit.generated_veriloga_devices.iter().any(|device| {
                        device.harmonic_balance_refusal().is_some()
                            || (device.periodic_integral_count() > 0
                                && device.periodic_integral_count()
                                    < device.harmonic_balance_periodic_sites().len())
                    }) =>
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "generated Verilog-A integration state outside F(x) + dQ(x)/dt",
                    ));
                }
                F::XspiceInstance => gaps.extend(xspice_gaps(circuit, |instance| {
                    if super::analysis_capability::mixed_instant_dac(circuit, instance)
                        || (event_carried && instance.event_state().is_some())
                    {
                        return None;
                    }
                    instance.periodic_refusal()
                })),
                F::TransmissionLine
                    if circuit
                        .tlines
                        .iter()
                        .any(|line| !tline_has_sampled_periodic_history(line)) =>
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "transmission-line convolution or lossy history without a shooting basis; scalar lossless history requires finite positive TD and Z0 >= 1e-12",
                    ));
                }
                _ => {}
            },
        }
    }

    normalize(gaps)
}

/// The delay lines in `circuit`: the waves still travelling along one are a
/// history no coordinate of event shooting carries from one period to the
/// next.
pub(in crate::engine) fn event_shooting_delay_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    // An N-port's delay lines are its own, and named as its delay.
    let own_lines = circuit.nports.iter().map(delay_lines_of).sum::<usize>();
    [
        (
            PeriodicDeviceFamily::TransmissionLine,
            circuit.tlines.len() - own_lines,
        ),
        (
            PeriodicDeviceFamily::CoupledTransmissionLine,
            circuit.coupled_tlines.len(),
        ),
    ]
    .into_iter()
    .filter(|&(_, count)| count > 0)
    .map(|(family, _)| CapabilityGap::new(family, "the waves still travelling along a line"))
    .chain(circuit.nports.iter().filter_map(|port| {
        port.longest_model_delay().map(|delay| {
            CapabilityGap::new(
                PeriodicDeviceFamily::NPort,
                format!(
                    "the waves still travelling through {}, whose model has a delay of {delay:.3e} s",
                    port.name
                ),
            )
        })
    }))
    .collect()
}

/// How many of the circuit's transmission lines are `port`'s own.
fn delay_lines_of(port: &crate::device::nport::NPort) -> usize {
    port.time_domain
        .as_ref()
        .map_or(0, crate::device::nport::TimeDomain::delay_lines)
}

/// Gaps in the envelope initialization/continuation contract.
///
/// Every family outside the initializer's supported subset is named, so a
/// rejection says which element of the deck is outside it.
pub(in crate::engine) fn envelope_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    use PeriodicCapability::EnvelopeContinuation as Cap;
    use PeriodicDeviceFamily as F;
    let mut gaps = Vec::from_iter(simprobe_gap(circuit));

    for family in PeriodicDeviceFamily::ALL {
        if family.instance_count(circuit) == 0 {
            continue;
        }
        match capability_support(family, Cap) {
            Inapplicable | Complete => {}
            Absent(_) => gaps.push(CapabilityGap::new(family, family.label())),
            Restricted(_) => {
                if family == F::XspiceInstance {
                    gaps.extend(xspice_gaps(
                        circuit,
                        crate::xspice::XspiceInstance::memoryless_sampling_refusal,
                    ));
                } else if family == F::Resistor
                    && circuit.resistors.thermal.iter().any(Option::is_some)
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "thermal resistor accepted temperature state",
                    ));
                } else if family == F::Jfet
                    && circuit.jfets.iter().any(|jfet| {
                        jfet.params.channel_model != crate::device::JfetChannelModel::ShichmanHodges
                    })
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "non-classic JFET accepted charge state",
                    ));
                } else if family == F::Bjt
                    && circuit.bjts.devices.iter().any(|bjt| {
                        bjt.uses_legacy_gummel_poon()
                            && (bjt.node_rth != 0 || bjt.legacy_excess_phase_delay() != 0.0)
                    })
                {
                    gaps.push(CapabilityGap::new(
                        family,
                        "legacy GP thermal or excess-phase accepted state",
                    ));
                } else if family == F::RuntimeVerilogA {
                    if let Some(reason) = super::analysis_capability::hb_veriloga_operator_refusal(
                        circuit,
                        super::CapabilityAnalysis::Envelope,
                    ) {
                        gaps.push(CapabilityGap::new(family, reason.detail));
                    }
                } else if family == F::GeneratedVerilogA {
                    // The hold that starts a carried `idt` from the carrier
                    // also holds a carried `ddt` at zero, so its charge would
                    // not be seeded; no shipped model carries both.
                    #[cfg(feature = "veriloga-builtins-base")]
                    if circuit.generated_veriloga_devices.iter().any(|device| {
                        device.harmonic_balance_refusal().is_some()
                            || (device.periodic_integral_count() > 0
                                && device.periodic_integral_count()
                                    < device.harmonic_balance_periodic_sites().len())
                    }) {
                        gaps.push(CapabilityGap::new(
                            family,
                            "generated Verilog-A state outside F(x) + dQ(x)/dt, or both a \
                             `ddt` and an `idt` carried as unknowns of their own",
                        ));
                    }
                }
            }
        }
    }

    // Every admitted branch must have a physical periodic owner whose exact
    // current can be projected into the continuation's full MNA solution.
    if !every_branch_has_a_periodic_owner(circuit) {
        gaps.push(CapabilityGap::new(
            F::ResistorBranch,
            "unrecognized MNA branch families",
        ));
    }

    normalize(gaps)
}

/// Gaps in the charge/dynamic-state descriptor contract.
///
/// Pole-zero extraction is the analysis that needs every dynamic state as an
/// explicit finite state in a rational `G + sC` descriptor, so it is this
/// contract's consumer.
pub(in crate::engine) fn dynamic_state_descriptor_gaps(
    circuit: &CircuitData,
    source: crate::engine::small_signal_bias::BiasSource,
) -> Vec<CapabilityGap> {
    #[cfg(not(feature = "veriloga"))]
    let _ = source;
    use PeriodicCapability::DynamicStateDescriptor as Cap;
    use PeriodicDeviceFamily as F;
    let mut gaps = Vec::new();

    for family in PeriodicDeviceFamily::ALL {
        if family.instance_count(circuit) == 0 {
            continue;
        }
        match capability_support(family, Cap) {
            Inapplicable | Complete => {}
            Absent(missing) => gaps.push(CapabilityGap::new(
                family,
                format!("{}: {missing}", family.label()),
            )),
            Restricted(condition) => {
                match family {
                    F::XspiceInstance => {
                        for instance in &circuit.xspice_instances {
                            let reason = match instance.small_signal_descriptor() {
                                Ok(crate::xspice::XspiceSmallSignalDescriptor::Unsupported(
                                    reason,
                                )) => Some(reason.to_string()),
                                Err(error) => Some(error.to_string()),
                                _ => None,
                            };
                            if let Some(reason) = reason {
                                gaps.push(CapabilityGap::new(
                                    family,
                                    format!(
                                        "code-model instance '{}' ({}): {reason}",
                                        instance.name,
                                        instance.model_name()
                                    ),
                                ));
                            }
                        }
                    }
                    F::BehavioralSource => {
                        for (name, gap) in circuit
                            .behavioral_sources
                            .voltage_sources
                            .iter()
                            .map(|source| (&source.name, source.dynamic_state_descriptor_gap()))
                            .chain(circuit.behavioral_sources.current_sources.iter().map(
                                |source| (&source.name, source.dynamic_state_descriptor_gap()),
                            ))
                        {
                            if let Some(reason) = gap {
                                gaps.push(CapabilityGap::new(
                                    family,
                                    format!("behavioral source '{name}': {reason}"),
                                ));
                            }
                        }
                    }
                    F::Capacitor => {
                        for expression in circuit.capacitors.value_expressions.iter().flatten() {
                            if let Some(reason) = expression.dynamic_state_descriptor_gap() {
                                gaps.push(CapabilityGap::new(
                                    family,
                                    format!("capacitor '{}': {reason}", expression.name),
                                ));
                            }
                        }
                    }
                    F::Bjt => {
                        for bjt in &circuit.bjts.devices {
                            if bjt.legacy_excess_phase_delay() != 0.0 {
                                gaps.push(CapabilityGap::new(
                                    family,
                                    format!("BJT '{}': {condition}", bjt.name),
                                ));
                            }
                        }
                    }
                    F::NPort => {
                        for port in &circuit.nports {
                            let Some(delay) = port.longest_model_delay() else {
                                continue;
                            };
                            let mut reason = format!(
                                "N-port '{}' runs a model with a delay of {delay:.3e} s, and \
                                 {condition}",
                                port.name
                            );
                            if matches!(port.network, crate::device::nport::Network::Data(_)) {
                                reason
                                    .push_str("; a larger relerr can fit its file without a delay");
                            }
                            gaps.push(CapabilityGap::new(family, reason));
                        }
                    }
                    F::TransmissionLine => {
                        for line in circuit.tlines.iter().filter(|line| {
                            // A line of an N-port's model is named as its delay.
                            !circuit.non_electrical_state_nodes.contains(&line.node1_pos)
                        }) {
                            // A sampled periodic history can represent a delay for
                            // shooting, but cannot make exp(-s*TD) rational for PZ.
                            if !line.is_memoryless_two_port() {
                                gaps.push(CapabilityGap::new(
                                    family,
                                    format!("transmission line '{}': {condition}", line.name),
                                ));
                            }
                        }
                    }
                    // Read off the compiled program's own operator vocabulary
                    // rather than a list kept here: the runtime decides which
                    // operators its descriptor evaluator realizes as explicit
                    // states (`ddt`, `idt`, `laplace_*`) and which have none.
                    F::RuntimeVerilogA | F::MixedSignalHost => {
                        #[cfg(feature = "veriloga")]
                        {
                            let devices: Vec<(&str, &crate::device::veriloga::VerilogADevice)> =
                                if family == F::RuntimeVerilogA {
                                    circuit
                                        .veriloga_devices()
                                        .iter()
                                        .map(|device| (device.name.as_str(), device))
                                        .collect()
                                } else {
                                    circuit
                                        .mixed_signal_hosts
                                        .iter()
                                        .map(|host| (host.instance_name(), host.analog_device()))
                                        .collect()
                                };
                            for (instance, device) in devices {
                                let mut operators = device.small_signal_descriptor_blockers();
                                operators.retain(|&op| op != "idtmod" && source != crate::engine::small_signal_bias::BiasSource::PzStudy(op));
                                if operators.is_empty() {
                                    continue;
                                }
                                gaps.push(CapabilityGap::new(
                                family,
                                format!(
                                    "Verilog-A instance '{instance}' (module '{}') uses {}: {condition}",
                                    device.model_name(),
                                    operators.join(", "),
                                ),
                            ));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    gaps
}

/// The quasi-periodic catalog does not fold stationary, multi-row line
/// sources. Reject those cases instead of silently discarding the loss.
pub(in crate::engine) fn line_noise_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    circuit
        .tlines
        .iter()
        .filter(|line| {
            !circuit.device_is_noiseless(&line.name)
                && crate::analysis::noise::LineNoise::new(line, [0, 1], true).is_some()
        })
        .map(|line| {
            CapabilityGap::new(
                PeriodicDeviceFamily::TransmissionLine,
                format!(
                    "line '{}': correlated thermal noise on its two port rows",
                    line.name
                ),
            )
        })
        .collect()
}

/// N-port blocks that add noise, for an analysis whose noise catalog does
/// not take a source correlated across several rows.
pub(in crate::engine) fn nport_noise_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    circuit
        .nports
        .iter()
        .filter(|port| !matches!(port.noise, crate::device::nport::NPortNoise::Off))
        .map(|port| {
            CapabilityGap::new(
                PeriodicDeviceFamily::NPort,
                format!(
                    "N-port '{}': its noise, correlated across its ports",
                    port.name
                ),
            )
        })
        .collect()
}

/// Code models that state port noise, for an analysis whose noise catalog
/// does not sample them.
pub(in crate::engine) fn code_model_port_noise_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    xspice_gaps(circuit, |instance| {
        instance
            .port_noise_currents()
            .iter()
            .any(|noise| {
                instance
                    .connection(noise.port)
                    .is_some_and(|port| !matches!(port, crate::xspice::PortConnection::Null))
            })
            .then(|| "port noise".to_string())
    })
}

/// Instances whose colored-noise control needs cyclostationary folding.
///
/// The low-level solver folds signed periodic amplitudes of stationary colored
/// sources. Device adapters must qualify those spectra; only AF=2 resistor
/// current spectra are currently available without nonlinear reconstruction.
pub(in crate::engine) fn cyclostationary_noise_gaps(circuit: &CircuitData) -> Vec<CapabilityGap> {
    use PeriodicCapability::NoiseSources as Cap;
    use PeriodicDeviceFamily as F;
    let mut gaps = Vec::new();

    // Carrier admission does not imply noise support. A newly integrated
    // nonlinear family must never disappear from the noise-source catalog.
    for family in PeriodicDeviceFamily::ALL {
        let count = family.instance_count(circuit);
        if count > 0
            && let Some(missing) = absent_detail(family, Cap)
        {
            gaps.push(CapabilityGap::new(
                family,
                format!("{missing} ({count} {})", count_noun(count)),
            ));
        }
    }

    if !capability_support(F::XspiceInstance, Cap).admits_every_instance() {
        gaps.extend(xspice_gaps(
            circuit,
            crate::xspice::XspiceInstance::periodic_noise_refusal,
        ));
    }

    if !capability_support(F::Resistor, Cap).admits_every_instance() {
        for (index, flicker) in circuit.resistors.flicker.iter().enumerate() {
            if !circuit.resistor_noise_enabled(index) {
                continue;
            }
            if let Some(crate::circuit::ResistorFlickerNoise {
                coefficient,
                binary_scale,
                af,
                ef,
            }) = flicker
                && *coefficient != 0.0
                && *af != 2.0
            {
                let name = circuit
                    .resistors
                    .names
                    .get(index)
                    .map(String::as_str)
                    .unwrap_or("<unnamed resistor>");
                gaps.push(CapabilityGap::new(
                    F::Resistor,
                    format!(
                        "resistor '{name}' flicker noise (coefficient={coefficient}*2^{binary_scale}, AF={af}, EF={ef})"
                    ),
                ));
            }
        }
    }
    if !capability_support(F::ResistorBranch, Cap).admits_every_instance() {
        for (index, flicker) in circuit.resistor_branches.flicker.iter().enumerate() {
            if !circuit.branch_resistor_noise_enabled(index) {
                continue;
            }
            if let Some(crate::circuit::ResistorFlickerNoise {
                coefficient,
                binary_scale,
                af,
                ef,
            }) = flicker
                && *coefficient != 0.0
                && *af != 2.0
            {
                let name = circuit
                    .resistor_branches
                    .names
                    .get(index)
                    .map(String::as_str)
                    .unwrap_or("<unnamed branch-form resistor>");
                gaps.push(CapabilityGap::new(
                    F::ResistorBranch,
                    format!(
                        "branch-form resistor '{name}' cyclostationary flicker noise (coefficient={coefficient}*2^{binary_scale}, AF={af}, EF={ef})"
                    ),
                ));
            }
        }
    }
    if !capability_support(F::Diode, Cap).admits_every_instance() {
        for diode in &circuit.diodes.devices {
            if !diode.is_noiseless()
                && !circuit.device_is_noiseless(&diode.name)
                && diode.kf != 0.0
                && diode.split_sidewall_owner().is_none()
            {
                gaps.push(CapabilityGap::new(
                    F::Diode,
                    format!(
                        "diode '{}' flicker noise (KF={}, AF={})",
                        diode.name, diode.kf, diode.af
                    ),
                ));
            }
        }
    }
    if !capability_support(F::Mosfet, Cap).admits_every_instance() {
        for mos in &circuit.mosfets.devices {
            if !circuit.device_is_noiseless(&mos.name) && mos.kf != 0.0 {
                gaps.push(CapabilityGap::new(
                    F::Mosfet,
                    format!(
                        "MOSFET '{}' flicker noise (KF={}, AF={}, EF={})",
                        mos.name, mos.kf, mos.af, mos.ef
                    ),
                ));
            }
        }
    }
    veriloga_noise_gaps(circuit, &mut gaps);
    if !capability_support(F::Jfet, Cap).admits_every_instance() {
        for jfet in &circuit.jfets {
            if !circuit.device_is_noiseless(&jfet.name) && jfet.params.kf != 0.0 {
                gaps.push(CapabilityGap::new(
                    F::Jfet,
                    format!(
                        "JFET '{}' flicker noise (KF={}, AF={}, EF={})",
                        jfet.name, jfet.params.kf, jfet.params.af, jfet.params.ef
                    ),
                ));
            }
        }
    }

    gaps
}

/// Generated compact models, named in any case as SPICE names are, with an
/// operator site harmonic balance carries as an unknown of its own, whose
/// periodic noise reads the orbit's value of every carried site and has been
/// checked on both carriers: in a pumped stage shooting's and harmonic
/// balance's agree, and driven gently both give the model's own `.noise`.
#[cfg(feature = "veriloga-builtins-base")]
const PNOISE_CHECKED_CARRIED_SITE_MODELS: &[&str] = &[
    "angelov_gan",
    "asmesd",
    "asmhemt",
    "asmesd_dio",
    "bjt504tva",
    "bjt504va",
    "bjt505_va",
    "bjt505t_va",
    "bjtd504tva",
    "bjtd504va",
    "bjtd505_va",
    "bjtd505t_va",
    "bsimcmg111",
    "bsimcmg_va",
    "bsimsoi__18c250bc",
    "ekv3_rf",
    "ekv_va",
    "hicumL2va",
    "hisimhv_n4_va",
    "hisimhv_n5_va",
    "hisimhv_va",
    "hisimsoi_va__242bc21d",
    "hisimsoi_va__38074d06",
    "hisimsoi_va__5be18005",
    "mvsg_cmc",
    "PSPNQS102BVA",
    "PSPNQS102EVA",
    "PSPNQS102VA",
    "PSPNQS103VA",
    "PSPNQS104VA",
];

/// Why periodic noise refuses a generated model with a carried operator
/// site, or `None` for one [`PNOISE_CHECKED_CARRIED_SITE_MODELS`] names: a
/// model the generator newly gives a carried site is refused until it is
/// checked.
#[cfg(feature = "veriloga-builtins-base")]
fn carried_site_noise_refusal(model: &str) -> Option<&'static str> {
    (!PNOISE_CHECKED_CARRIED_SITE_MODELS
        .iter()
        .any(|checked| checked.eq_ignore_ascii_case(model)))
    .then_some(
        "noise beside an operator harmonic balance carries as an unknown, which no reference \
         has checked for this model",
    )
}

/// Why the periodic folding cannot sample the noise of a runtime module for
/// the operators with state that noise depends on, or `None` when it can.
#[cfg(feature = "veriloga")]
fn runtime_noise_operator_refusal(
    device: &crate::device::veriloga::VerilogADevice,
) -> Option<std::borrow::Cow<'static, str>> {
    use rspice_veriloga::vm::PeriodicOperatorKind as Kind;
    let carried = device.periodic_operator_sites();
    device.noise_operators().iter().find_map(|operator| {
        let place = if operator.power { "power" } else { "gain" };
        let read = operator.power || operator.gain;
        match operator.periodic_site() {
            // The folding differentiates the input of a `ddt` itself, and noise
            // inside an operator the carrier solves drives that operator's own
            // equation. Any other output it needs from the carrier.
            Some(site) if site.kind == Kind::Derivative || carried.contains(&site) => None,
            _ if read => Some(format!("a noise {place} that reads `{}`", operator.operator).into()),
            _ => Some(format!("noise inside the input of `{}`", operator.operator).into()),
        }
    })
}

/// The Verilog-A instances whose noise the periodic folding cannot sample,
/// before it evaluates any: a runtime artifact compiled before noise calls
/// were grouped into processes, a generated catalog built without its noise
/// schedules or without processes, a runtime module's noise that reaches the
/// circuit through an operator no carrier solves, or whose power or gain reads
/// the output of one (its settled value would stand in for it), a noisy runtime
/// module
/// that reads `$abstime` (its noise evaluation does not set each sample's
/// instant), and a noisy generated model with a carried operator that no
/// reference has checked.
fn veriloga_noise_gaps(circuit: &CircuitData, gaps: &mut Vec<CapabilityGap>) {
    #[cfg(feature = "veriloga")]
    for device in circuit.veriloga_devices().iter() {
        let noisy = !device.grouped_noise_process_catalog().is_empty();
        let reason = if !device.uses_grouped_noise_processes() {
            Some("an artifact compiled before noise calls were grouped into processes".into())
        } else if let Some(reason) = runtime_noise_operator_refusal(device).filter(|_| noisy) {
            Some(reason)
        } else if noisy && device.analog_operator_inventory().contains(&"$abstime") {
            Some("noise in a module that reads `$abstime`".into())
        } else {
            None
        };
        if let Some(reason) = reason {
            gaps.push(CapabilityGap::new(
                PeriodicDeviceFamily::RuntimeVerilogA,
                format!(
                    "Verilog-A instance '{}' (module '{}'): {reason}",
                    device.name,
                    device.model_name()
                ),
            ));
        }
    }
    #[cfg(feature = "veriloga-builtins-base")]
    for device in circuit.generated_veriloga_devices().iter() {
        let reason = if cfg!(not(feature = "veriloga-builtins-noise")) {
            Some("a generated catalog built without its noise schedules")
        } else if !device.has_grouped_noise_processes() {
            (!device.noise_descriptors().is_empty())
                .then_some("noise sources not grouped into processes")
        } else if !device.harmonic_balance_periodic_sites().is_empty() {
            carried_site_noise_refusal(device.model_name)
        } else {
            None
        };
        if let Some(reason) = reason {
            gaps.push(CapabilityGap::new(
                PeriodicDeviceFamily::GeneratedVerilogA,
                format!(
                    "generated Verilog-A instance '{}' (model '{}'): {reason}",
                    device.instance_name, device.model_name
                ),
            ));
        }
    }
    let _ = (circuit, gaps);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn periodic_noise_refuses_a_carried_operator_no_reference_has_checked() {
        assert_eq!(carried_site_noise_refusal("PSPNQS102VA"), None);
        assert_eq!(carried_site_noise_refusal("pspnqs102va"), None);
        assert_eq!(carried_site_noise_refusal("HISIMHV_VA"), None);
        assert_eq!(carried_site_noise_refusal("BJTD504TVA"), None);
        assert_eq!(carried_site_noise_refusal("ASMHEMT"), None);
        assert!(
            carried_site_noise_refusal("a_model_newly_given_a_carried_site")
                .is_some_and(|reason| reason.ends_with("no reference has checked for this model"))
        );
    }

    #[test]
    fn bjt_shooting_admission_keeps_unqualified_state_families_gated() {
        for (model, supported) in [
            ("NPN LEVEL=4", true),
            ("PNP LEVEL=4", true),
            ("NPN", true),
            ("NPN RB=100 RBM=20 CJE=1n", true),
            ("PNP RB=100 RBM=20 CJE=1n", true),
            ("NPN TD=1n", true),
            ("NPN LEVEL=1 TD=1n", true),
            ("NPN LEVEL=1 TF=1n PTF=21", true),
            ("NPN LEVEL=1 TF=1n PTF=-21", false),
            ("NPN LEVEL=4 TD=1n", true),
            ("NPN LEVEL=4 SELFT=1 RTH=100 CTH=1n", true),
        ] {
            let netlist = crate::Netlist::parse(&format!("BJT periodic admission\nV1 c 0 1\nV2 b 0 0.7\nQ1 c b 0 vm\n.model vm {model}\n.end\n")).unwrap();
            let circuit = crate::engine::Engine::default()
                .build_time_domain_circuit_with_abort(&netlist, &crate::NoAbort)
                .unwrap();
            assert_eq!(pss_state_gaps(&circuit).is_empty(), supported, "{model}");
        }
    }

    /// PSS and PZ hold a PTF delay as two states of the circuit they build,
    /// which a negative one does not have. HB carries the delay itself on the
    /// ordinary circuit, and refuses a negative one when it runs.
    #[test]
    fn gp_ptf_is_two_states_of_a_time_domain_circuit_and_hb_keeps_the_delay() {
        for (parameters, supported, states) in [
            ("TF=1n PTF=0", true, 0),
            ("TF=0 PTF=21", true, 0),
            ("TF=1n PTF=21", true, 2),
            ("TF=1n PTF=-21", false, 0),
        ] {
            let deck = crate::Netlist::parse(&format!(
                "GP phase admission\nV1 c 0 2\nV2 b 0 .7\nQ1 c b 0 mm\n.model mm NPN(LEVEL=1 {parameters})\n.end"
            )).unwrap();
            let engine = crate::engine::Engine::default();
            let ordinary = engine.build_circuit(&deck).unwrap();
            let circuit = engine
                .build_time_domain_circuit_with_abort(&deck, &crate::NoAbort)
                .unwrap();
            for (name, gaps) in [
                (
                    "PZ",
                    dynamic_state_descriptor_gaps(
                        &circuit,
                        crate::engine::small_signal_bias::BiasSource::OperatingPoint,
                    ),
                ),
                ("PSS", pss_state_gaps(&circuit)),
            ] {
                assert_eq!(gaps.is_empty(), supported, "{name}: {parameters}");
            }
            let excess_phase_nodes = [&ordinary, &circuit].map(|circuit| {
                let transistor = &circuit.bjts.devices[0];
                usize::from(transistor.node_xf1 != 0) + usize::from(transistor.node_xf2 != 0)
            });
            assert_eq!(excess_phase_nodes, [0, states], "{parameters}");
            assert!(
                periodic_residual_gaps(&ordinary).is_empty(),
                "HB: {parameters}"
            );
        }
    }

    #[test]
    fn lossless_delay_is_periodic_but_has_no_finite_rational_descriptor() {
        let deck = crate::Netlist::parse(
            "delayed line\nV1 in 0 1\nT1 in 0 out 0 Z0=50 TD=1n\nR1 out 0 50\n.end\n",
        )
        .unwrap();
        let circuit = crate::engine::Engine::default()
            .build_circuit(&deck)
            .unwrap();
        assert!(periodic_descriptor_gaps(&circuit).is_empty());
        assert!(pss_state_gaps(&circuit).is_empty());
        let gaps = dynamic_state_descriptor_gaps(
            &circuit,
            crate::engine::small_signal_bias::BiasSource::OperatingPoint,
        );
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].family, PeriodicDeviceFamily::TransmissionLine);
    }

    #[test]
    fn coupled_current_admission_checks_the_entire_flux_matrix() {
        for (couplings, expected) in [
            ("K1 L1 L2 0", true),
            ("K1 L1 L2 0.6", true),
            ("K1 L1 L2 1", false),
            ("K1 L1 L2 0.6\nK2 L2 L3 0.6\nK3 L1 L3 0.6", true),
            // The builder rejects indefinite groups. Physically valid
            // singular groups still need an algebraic flux constraint.
            ("K1 L1 L2 1\nK2 L2 L3 -1\nK3 L1 L3 -1", false),
        ] {
            let netlist = crate::Netlist::parse(&format!(
                "mutual flux admission\nV1 in 0 SIN(0 1 1meg)\nR1 in a 50\nL1 a 0 100u\nL2 b 0 200u\nR2 b 0 100\nL3 c 0 400u\nR3 c 0 200\n{couplings}\n.end\n"
            )).unwrap();
            let circuit = crate::engine::Engine::default()
                .build_circuit(&netlist)
                .unwrap();
            let gaps = pss_state_gaps(&circuit);
            assert_eq!(gaps.is_empty(), expected, "{couplings}: {gaps:?}");
        }
    }

    /// HB and QPSS carry a GP card's PTF delay and ignore its TD, which is
    /// VBIC's. Netlist construction allocates no GP thermal node, so the
    /// guard that names thermal is reached here by setting one by hand.
    #[test]
    fn gp_residual_admits_ptf_and_td_and_guards_only_thermal() {
        let netlist = crate::Netlist::parse(
            "GP phase\nV1 b 0 SIN(0.7 0.01 1meg)\nVC c 0 5\nQ1 c b 0 qmod\n\
             .model qmod npn (level=1 is=1e-16 bf=100 tf=1n ptf=21 td=1n)\n.end\n",
        )
        .unwrap();
        let mut circuit = crate::engine::Engine::default()
            .build_circuit(&netlist)
            .unwrap();
        assert!(periodic_residual_gaps(&circuit).is_empty());
        assert!(!envelope_gaps(&circuit).is_empty());
        circuit.bjts.devices[0].node_rth = 1;
        let gaps = periodic_residual_gaps(&circuit);
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(
            gaps[0].detail,
            "BJT 'Q1' legacy Gummel-Poon thermal HB equations are not represented"
        );
    }

    #[test]
    fn every_family_declaration_is_explicit_and_gives_a_reason() {
        let mut labels = std::collections::BTreeSet::new();
        for family in PeriodicDeviceFamily::ALL {
            assert!(
                labels.insert(family.label()),
                "{family:?} shares its label with another family, so a rejection \
                 could not say which one it means"
            );
            let descriptor = periodic_capability_descriptor(family);
            for capability in PeriodicCapability::ALL {
                match descriptor.support(capability) {
                    Inapplicable | Complete => {}
                    Restricted(condition) => assert!(
                        !condition.trim().is_empty(),
                        "{family:?} restricts {capability:?} without saying to what"
                    ),
                    Absent(missing) => assert!(
                        !missing.trim().is_empty(),
                        "{family:?} refuses {capability:?} without naming what is missing"
                    ),
                }
            }
        }
        assert_eq!(
            labels.len(),
            PeriodicDeviceFamily::ALL.len(),
            "the family list and its labels must stay one-to-one"
        );
    }

    /// An empty circuit contains no family, so no contract can report a gap.
    /// This is the floor the whole table rests on: a gap always names an
    /// instance that is actually present.
    #[test]
    fn an_empty_circuit_has_no_capability_gap() {
        let circuit = CircuitData::new();
        assert!(periodic_residual_gaps(&circuit).is_empty());
        assert!(periodic_descriptor_gaps(&circuit).is_empty());
        assert!(pss_state_gaps(&circuit).is_empty());
        assert!(envelope_gaps(&circuit).is_empty());
        assert!(
            dynamic_state_descriptor_gaps(
                &circuit,
                crate::engine::small_signal_bias::BiasSource::OperatingPoint
            )
            .is_empty()
        );
        assert!(cyclostationary_noise_gaps(&circuit).is_empty());
        assert!(!has_exact_periodic_nonlinear_devices(&circuit));
    }

    /// A mixed Verilog-AMS module refuses every contract, and says the same
    /// thing about each.
    ///
    /// The declaration matters more than most because the family's absence
    /// from this table was not neutral: `instance_count` reads
    /// `mixed_signal_hosts`, which no other family reads, so before this entry
    /// existed a mixed host was invisible to all six gap queries — a circuit
    /// containing one looked, to every one of them, exactly like a circuit
    /// containing nothing.
    #[test]
    fn a_mixed_signal_host_refuses_every_periodic_contract_for_the_same_reason() {
        let descriptor = periodic_capability_descriptor(PeriodicDeviceFamily::MixedSignalHost);
        for capability in PeriodicCapability::ALL {
            // Pole-zero linearizes the held equilibrium: the analog half's
            // descriptor is restricted exactly as a runtime module's is.
            if capability == PeriodicCapability::DynamicStateDescriptor {
                assert_eq!(
                    descriptor.support(capability),
                    Restricted(RUNTIME_VERILOGA_RATIONAL_DESCRIPTOR)
                );
                continue;
            }
            let Absent(missing) = descriptor.support(capability) else {
                panic!(
                    "a mixed module may not declare {capability:?} anything but absent, got {:?}",
                    descriptor.support(capability)
                );
            };
            assert!(
                missing.contains("periodic steady state with running discrete state:"),
                "{capability:?} must name the capability a mixed module is still missing: \
                 {missing}"
            );
        }
    }

    /// A circuit holding one mixed host is a gap in every contract, by name.
    ///
    /// The analyses refuse a mixed module before they ask the table anything,
    /// so this is the second line rather than the first: it pins that a route
    /// which ever reaches a gap query with a mixed host present fails closed.
    #[cfg(feature = "veriloga")]
    #[test]
    fn a_circuit_holding_a_mixed_host_is_a_gap_in_every_contract() {
        use crate::xspice::event_scheduler::SchedulerLimits;
        use crate::xspice::verilog::MixedSignalHost;
        use std::sync::Arc;

        let engine = crate::engine::Engine::default();
        let netlist = crate::Netlist::parse("mixed capability gap\nRp p 0 1k\n.end\n").unwrap();
        let mut circuit = engine.build_circuit(&netlist).unwrap();
        let p = circuit.get_node_by_name("p").unwrap();
        let q = circuit.get_or_create_node("q");
        let compiled = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
            enable_ams: true,
            ..Default::default()
        })
        .compile_runtime(
            r#"
module toggler(p, qout);
 inout p; electrical p;
 output qout; reg qout;
 initial qout = 1'b0;
 always #5 qout = ~qout;
 analog I(p) <+ V(p) / 1000.0;
endmodule
"#,
            None,
        )
        .unwrap();
        let mut host = MixedSignalHost::from_compiled(
            "xmix",
            Arc::new(compiled.model),
            &compiled.canonical_ir,
            &[p],
            SchedulerLimits::default(),
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
        host.declare_event_port(
            "qout",
            Some(0),
            q,
            rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output,
        )
        .unwrap();
        circuit.add_mixed_signal_host(host).unwrap();
        assert_eq!(
            PeriodicDeviceFamily::MixedSignalHost.instance_count(&circuit),
            1,
            "the family must count the hosts the circuit actually holds"
        );

        // The four periodic contracts whose gap query is generic over the
        // table. The dynamic-state descriptor is pole-zero's, which
        // linearizes the held equilibrium, so a host whose analog half has
        // no non-rational operator is no gap in it. The sixth,
        // `cyclostationary_noise_gaps`, is hand-written over the
        // families that *restrict* colored noise per instance and asks the
        // table nothing about an absent one — so it reports no family that
        // declares `NoiseSources` absent, the mixed host included. That is the
        // shape it already had for runtime and generated Verilog-A, and pnoise
        // refuses all three through the residual and descriptor gaps above it.
        for (contract, gaps) in [
            ("residual", periodic_residual_gaps(&circuit)),
            ("descriptor", periodic_descriptor_gaps(&circuit)),
            ("pss state", pss_state_gaps(&circuit)),
            ("envelope", envelope_gaps(&circuit)),
        ] {
            assert!(
                gaps.iter()
                    .any(|gap| gap.family == PeriodicDeviceFamily::MixedSignalHost),
                "the {contract} contract must report the mixed host as its own family, got {gaps:?}"
            );
            assert!(
                summarize(&gaps).is_some(),
                "the {contract} contract must summarize a gap it found"
            );
        }
        assert!(
            dynamic_state_descriptor_gaps(
                &circuit,
                crate::engine::small_signal_bias::BiasSource::OperatingPoint
            )
            .is_empty(),
            "a held host with a rational analog half is no pole-zero gap"
        );
        assert!(
            !has_exact_periodic_nonlinear_devices(&circuit),
            "a mixed host must not be mistaken for a device with an exact periodic residual"
        );
    }
}
