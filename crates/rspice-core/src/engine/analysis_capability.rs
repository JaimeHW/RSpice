//! The analysis capability matrix: circuit family × analysis.
//!
//! One table answers "may this analysis run on a circuit that contains this
//! family of instances", and it is the only place that answer is written. Every
//! analysis entry point asks it through [`Engine::ensure_analysis_capability`]
//! before solver work, and [`capability_cell`] reads the same table, so any
//! report of what a build admits is derived from the code that enforces it
//! rather than restated beside it.
//!
//! A cell is one of three answers:
//!
//! * [`CellSupport::Supported`]: every instance of the family takes part, and
//!   the cell names the tests that demonstrate it.
//! * [`CellSupport::Restricted`]: instances take part when an instance-level
//!   condition holds. The cell names the gate that decides it; the gate
//!   either runs here or defers to the analysis's own device-contract queries
//!   (`periodic_capability`, the native charge checks, the transient-noise
//!   render plan), which keep their own refusal tokens.
//! * [`CellSupport::Refused`]: no instance of the family takes part. The gate
//!   refuses on the family's first instance, in deck order, with the cell's
//!   token, and names the analysis, the instance, its module and the reason.
//!
//! The device-contract table beneath this one (`periodic_capability`) stays a
//! separate key space: it describes what a device family contributes to a
//! periodic or descriptor formulation, and a `Restricted` cell with the
//! [`InstanceGate::PeriodicContracts`] gate is answered by it.

use super::{Engine, SimulationError, UnsupportedCapabilityError};
use crate::CircuitData;
use crate::identity::AnalysisKind;

/// A family of instances a circuit can hold, in the order the gate checks
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CapabilityFamily {
    /// Native SPICE devices. Always present.
    SpiceNative,
    /// XSPICE code models whose every port is analog.
    XspiceAnalog,
    /// Every other XSPICE code model, including the converters the builder
    /// inserts at a mixed boundary.
    XspiceEvent,
    /// Runtime-compiled analog Verilog-A instances.
    VerilogARuntime,
    /// Build-time generated Verilog-A compact models.
    VerilogAGenerated,
    /// Verilog-AMS modules with a discrete half, authored connect modules and
    /// pure-digital Verilog modules.
    VerilogAmsMixed,
    /// Real-valued event nets (wreal and real-valued XSPICE).
    RealNumber,
}

impl CapabilityFamily {
    pub const ALL: [Self; 7] = [
        Self::SpiceNative,
        Self::XspiceAnalog,
        Self::XspiceEvent,
        Self::VerilogARuntime,
        Self::VerilogAGenerated,
        Self::VerilogAmsMixed,
        Self::RealNumber,
    ];

    /// Stable identifier for exported tables.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::SpiceNative => "spice-native",
            Self::XspiceAnalog => "xspice-analog",
            Self::XspiceEvent => "xspice-event",
            Self::VerilogARuntime => "veriloga-runtime",
            Self::VerilogAGenerated => "veriloga-generated",
            Self::VerilogAmsMixed => "verilog-ams-mixed",
            Self::RealNumber => "real-number",
        }
    }

    /// How a refusal names an instance of the family.
    pub const fn label(self) -> &'static str {
        match self {
            Self::SpiceNative => "SPICE device",
            Self::XspiceAnalog => "analog code model",
            Self::XspiceEvent => "event-driven code model",
            Self::VerilogARuntime => "Verilog-A instance",
            Self::VerilogAGenerated => "generated Verilog-A instance",
            Self::VerilogAmsMixed => "mixed Verilog-AMS instance",
            Self::RealNumber => "real-valued event net",
        }
    }
}

/// An analysis the matrix has a column for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CapabilityAnalysis {
    Op,
    Dc,
    Ac,
    Noise,
    Tf,
    Sp,
    Stb,
    Pz,
    Sens,
    Disto,
    Tran,
    /// A transient run with `NOISEFMAX=` device noise.
    TranNoise,
    Fourier,
    Fft,
    /// Monte Carlo and `.step` repetition of another analysis.
    Sweep,
    Pss,
    Hb,
    Pac,
    Pnoise,
    Pxf,
    Pstb,
    Envelope,
    QuasiPeriodic,
}

impl CapabilityAnalysis {
    pub const ALL: [Self; 23] = [
        Self::Op,
        Self::Dc,
        Self::Ac,
        Self::Noise,
        Self::Tf,
        Self::Sp,
        Self::Stb,
        Self::Pz,
        Self::Sens,
        Self::Disto,
        Self::Tran,
        Self::TranNoise,
        Self::Fourier,
        Self::Fft,
        Self::Sweep,
        Self::Pss,
        Self::Hb,
        Self::Pac,
        Self::Pnoise,
        Self::Pxf,
        Self::Pstb,
        Self::Envelope,
        Self::QuasiPeriodic,
    ];

    /// Stable identifier for exported tables.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Op => "op",
            Self::Dc => "dc",
            Self::Ac => "ac",
            Self::Noise => "noise",
            Self::Tf => "tf",
            Self::Sp => "sp",
            Self::Stb => "stb",
            Self::Pz => "pz",
            Self::Sens => "sens",
            Self::Disto => "disto",
            Self::Tran => "tran",
            Self::TranNoise => "trnoise",
            Self::Fourier => "four",
            Self::Fft => "fft",
            Self::Sweep => "sweep",
            Self::Pss => "pss",
            Self::Hb => "hb",
            Self::Pac => "pac",
            Self::Pnoise => "pnoise",
            Self::Pxf => "pxf",
            Self::Pstb => "pstb",
            Self::Envelope => "env",
            Self::QuasiPeriodic => "qp",
        }
    }

    /// The name a refusal's prose gives the analysis.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Op => "operating point",
            Self::Dc => "DC sweep",
            Self::Ac => "AC analysis",
            Self::Noise => "noise analysis",
            Self::Tf => "transfer function",
            Self::Sp => "S-parameter analysis",
            Self::Stb => "STB analysis",
            Self::Pz => "pole-zero analysis",
            Self::Sens => "sensitivity analysis",
            Self::Disto => "distortion analysis",
            Self::Tran => "transient analysis",
            Self::TranNoise => "transient noise",
            Self::Fourier => "Fourier analysis",
            Self::Fft => "FFT analysis",
            Self::Sweep => "parameter sweep",
            Self::Pss => "PSS analysis",
            Self::Hb => "harmonic-balance analysis",
            Self::Pac => "PAC analysis",
            Self::Pnoise => "pnoise analysis",
            Self::Pxf => "PXF analysis",
            Self::Pstb => "PSTB analysis",
            Self::Envelope => "envelope analysis",
            Self::QuasiPeriodic => "quasi-periodic analysis",
        }
    }

    /// The analysis kind a refusal records.
    pub const fn kind(self) -> AnalysisKind {
        match self {
            Self::Op => AnalysisKind::Op,
            Self::Dc => AnalysisKind::Dc,
            Self::Ac => AnalysisKind::Ac,
            Self::Noise => AnalysisKind::Noise,
            Self::Tf => AnalysisKind::TransferFunction,
            Self::Sp => AnalysisKind::Sp,
            Self::Stb => AnalysisKind::Stb,
            Self::Pz => AnalysisKind::PoleZero,
            Self::Sens => AnalysisKind::Sensitivity,
            Self::Disto => AnalysisKind::Distortion,
            Self::Tran | Self::TranNoise => AnalysisKind::Tran,
            Self::Fourier => AnalysisKind::Fourier,
            Self::Fft => AnalysisKind::Fft,
            Self::Sweep => AnalysisKind::MonteCarlo,
            Self::Pss => AnalysisKind::Pss,
            Self::Hb => AnalysisKind::HarmonicBalance,
            Self::Pac => AnalysisKind::Pac,
            Self::Pnoise => AnalysisKind::PNoise,
            Self::Pxf => AnalysisKind::Pxf,
            Self::Pstb => AnalysisKind::Pstb,
            Self::Envelope => AnalysisKind::Envelope,
            Self::QuasiPeriodic => AnalysisKind::Qpss,
        }
    }
}

/// The instance-level condition a [`CellSupport::Restricted`] cell evaluates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceGate {
    /// The analysis's device-contract queries in `periodic_capability`, which
    /// keep their own tokens (`analysis.hb.device`, `analysis.pz.device`, …).
    PeriodicContracts,
    /// A rational `G + sC` descriptor: every Verilog-A device and host
    /// analog half is compatible with the selected pole-zero method.
    RationalDescriptor,
    /// The transient-noise render plan, which refuses its first process it
    /// cannot render.
    TransientNoiseRenderable,
    /// The native device checks every small-signal analysis runs during its
    /// bias preparation (unimplemented charge models, CPL lines, memristors).
    NativeDeviceChecks,
    /// Every Verilog-A module's operator inventory admits a harmonic-balance
    /// residual `F(x) + dQ(x)/dt`.
    HbAdmissibleVerilogA,
    /// The periodic steady state the analysis linearizes around decides: on a
    /// harmonic-balance carrier, every Verilog-A module
    /// [`Self::HbAdmissibleVerilogA`] admits; on a shooting carrier, the
    /// generated models it admits and the runtime modules
    /// [`Self::PssAdmissibleVerilogA`] and [`Self::HbAdmissibleVerilogA`]
    /// both admit, whose charges the period map carries.
    CarrierAdmitsVerilogA,
    /// Every runtime Verilog-A module's state is the charges it contributes,
    /// which shooting's period map integrates from node voltages at the
    /// period start.
    PssAdmissibleVerilogA,
}

impl InstanceGate {
    /// Stable identifier for exported tables.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::PeriodicContracts => "periodic-contracts",
            Self::RationalDescriptor => "rational-descriptor",
            Self::TransientNoiseRenderable => "transient-noise-renderable",
            Self::NativeDeviceChecks => "native-device-checks",
            Self::HbAdmissibleVerilogA => "hb-admissible-veriloga",
            Self::CarrierAdmitsVerilogA => "carrier-admits-veriloga",
            Self::PssAdmissibleVerilogA => "pss-admissible-veriloga",
        }
    }
}

/// One cell of the matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellSupport {
    /// Every instance of the family takes part. `evidence` names the tests,
    /// as `tests/<file>.rs::<fn>`, that demonstrate it.
    Supported { evidence: &'static [&'static str] },
    /// Instances take part when `gate` admits them; `condition` says what it
    /// admits and `token` is the refusal it raises when it does not.
    Restricted {
        gate: InstanceGate,
        token: &'static str,
        condition: &'static str,
        evidence: &'static [&'static str],
    },
    /// No instance of the family takes part. `reason` is what a person reads;
    /// the `token` is how a refusal is tracked.
    Refused {
        token: &'static str,
        reason: &'static str,
    },
}

impl CellSupport {
    /// Stable identifier for exported tables.
    pub const fn status(self) -> &'static str {
        match self {
            Self::Supported { .. } => "supported",
            Self::Restricted { .. } => "restricted",
            Self::Refused { .. } => "refused",
        }
    }
}

/// The test that runs every supported cell on a fixture of its family.
const FIXTURES: &str =
    "tests/veriloga/capability_refusals.rs::every_supported_cell_runs_on_its_family_fixture";
/// The tests that pin a native device refusal kept behind a restricted cell.
const NATIVE_REFUSALS: &str =
    "tests/veriloga/capability_refusals.rs::noise_refuses_a_charge_model_it_does_not_implement";
const PERIODIC_REFUSALS: &str =
    "tests/veriloga/capability_refusals.rs::harmonic_balance_refuses_a_device_it_cannot_stamp";
const PZ_REFUSALS: &str =
    "tests/veriloga/capability_refusals.rs::pole_zero_refuses_transmission_lines";
const PZ_RATIONAL: &str = "tests/veriloga/pole_zero_veriloga_rational.rs::an_rc_with_a_laplace_filter_has_both_closed_form_poles";
const PZ_NON_RATIONAL: &str = "tests/veriloga/pole_zero_veriloga_rational.rs::a_transport_delay_refuses_by_instance_and_module";
const PZ_MIXED: &str = "tests/veriloga/pole_zero_veriloga_rational.rs::a_mixed_host_with_laplace_and_trim_matches_its_twin";
const PZ_HELD_CONVERTERS: &str =
    "tests/veriloga/pole_zero_veriloga_rational.rs::held_converters_take_part_as_their_held_stamps";
const MIXED_HELD: &str = "tests/veriloga/mixed_small_signal_held.rs::the_held_trim_register_matches_its_held_source_twin";
const MIXED_XSPICE_HELD: &str = "tests/veriloga/mixed_small_signal_held.rs::the_xspice_trim_register_matches_its_held_source_twin";
const MIXED_DC: &str =
    "tests/veriloga/mixed_dc_sweep_state.rs::a_sweep_carries_the_comparator_latch_in_sweep_order";
const XSPICE_DC: &str = "tests/veriloga/mixed_dc_sweep_state.rs::the_xspice_latch_twin_reads_its_time_zero_state_at_every_point";
const TRANSIENT_NOISE_VERILOGA: &str =
    "tests/transient_noise_veriloga.rs::mixed_and_runtime_module_noise_reach_the_transient";
const SHAPED_NOISE_VERILOGA: &str =
    "tests/transient_noise_veriloga.rs::a_laplace_shaped_process_renders_its_transfer";

/// The reason periodic analyses refuse a running discrete state, and the
/// route that answers instead: a transient runs the digital half, and
/// transient noise carries the circuit's noise sources through it.
const DISCRETE_STATE_REASON: &str = "this analysis cannot replay or linearize the running digital scheduler, process resumptions and drivers. Run a transient analysis for the coupled waveform";
const DISCRETE_STATE: &str = "analysis.mixed_signal.discrete_state";
const PERIODIC_VERILOGA: &str = "analysis.periodic.veriloga";

/// Every analysis with no family-specific restriction.
const fn supported() -> CellSupport {
    CellSupport::Supported {
        evidence: &[FIXTURES],
    }
}

/// Native devices keep their device-specific small-signal refusals.
const fn native_checks(token: &'static str) -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::NativeDeviceChecks,
        token,
        condition: "every native device model whose charge and small-signal equations this build implements",
        evidence: &[FIXTURES, NATIVE_REFUSALS],
    }
}

const fn periodic_contracts(token: &'static str, condition: &'static str) -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::PeriodicContracts,
        token,
        condition,
        evidence: &[FIXTURES, PERIODIC_REFUSALS],
    }
}

const fn rational_descriptor(evidence: &'static [&'static str]) -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::RationalDescriptor,
        token: "analysis.pz.non_rational_operator",
        condition: "an exact continuous descriptor for ddt, idt, laplace_* and stationary interior idtmod. Separate studies support sampled zi_* and explicitly bounded absdelay approximations",
        evidence,
    }
}

/// The token of [`hb_veriloga_operator_refusal`].
const HB_VERILOGA_OPERATOR: &str = "analysis.hb.veriloga_operator";

/// The token of a shooting refusal of a Verilog-A instance, runtime
/// ([`pss_veriloga_refusal`]) or generated.
const PSS_VERILOGA_OPERATOR: &str = "analysis.pss.veriloga_operator";

const HB_VERILOGA_EVIDENCE: &[&str] = &[
    "tests/veriloga/veriloga_hb.rs::veriloga_twins_of_native_devices_give_the_native_harmonics",
    "tests/veriloga/veriloga_hb.rs::a_veriloga_rc_low_pass_matches_its_transfer_function",
    "tests/veriloga/veriloga_hb.rs::a_veriloga_varactor_draws_its_closed_form_harmonics",
    "tests/veriloga/veriloga_hb.rs::harmonic_balance_refuses_each_operator_family_by_name",
    "tests/veriloga/veriloga_hb.rs::an_idt_with_an_initial_condition_integrates_one_tone",
    "tests/veriloga/veriloga_hb.rs::rational_laplace_filters_match_their_transfer_at_each_harmonic",
    "tests/veriloga/veriloga_hb.rs::an_absdelay_delays_each_harmonic_by_its_phase",
    "tests/veriloga/veriloga_hb.rs::a_veriloga_laplace_low_pass_gives_its_native_rc_twins_harmonics",
];

/// Harmonic balance takes a runtime Verilog-A instance whose residual is
/// memoryless equations plus the derivative of a charge it contributes, and
/// whose other operators with state have an exact transfer at each harmonic.
const fn hb_admissible_veriloga() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: HB_VERILOGA_OPERATOR,
        condition: "every Verilog-A module whose analog body is memoryless equations, `ddt` (of a charge it contributes, or carried as an unknown of its own), `idt` with an initial condition, which fixes its DC output, rational `laplace_*` filters with no pole at the origin, `absdelay` by a fixed delay, and `$abstime` read periodically over the analysis period, with no transition, slew, cross, above, timer, last_crossing, idtmod, zi_* or variable kept between time points",
        evidence: HB_VERILOGA_EVIDENCE,
    }
}

const HB_GENERATED_EVIDENCE: &[&str] = &[
    "tests/generated/generated_hb.rs::a_generated_resistor_gives_its_native_twins_harmonics",
    "tests/generated/generated_hb.rs::generated_models_reach_the_settled_transients_steady_state",
    "tests/generated/generated_hb.rs::harmonic_balance_refuses_a_generated_model_by_its_reason",
];

/// Harmonic balance takes a generated compact model whose generator proved
/// its residual `F(x) + dQ(x)/dt` with nothing kept between evaluations.
const fn hb_admissible_generated() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: HB_VERILOGA_OPERATOR,
        condition: "every generated compact model whose harmonics a settled-transient fixture confirmed and whose generator proved its residual memoryless equations plus `ddt` (of a charge it contributes, or carried as an unknown of its own) and `idt` with an initial condition that fixes its DC output: no idtmod, cross, above, timer, last_crossing or $abstime in its equations, no `ddt` or `idt` a bias-dependent condition switches, and no variable the next evaluation reads back after the body assigned it",
        evidence: HB_GENERATED_EVIDENCE,
    }
}

const fn qpss_admissible_veriloga() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: HB_VERILOGA_OPERATOR,
        condition: "runtime Verilog-A equations accepted by harmonic balance without `$abstime`. The solver samples F and Q on the independent tone phases, applies derivatives, integrals, fixed delays and rational filters at each signed frequency, and rejects a nonzero mean on an integral input",
        evidence: &[
            "tests/veriloga/veriloga_hb/quasi_periodic.rs::runtime_filters_and_charges_follow_the_signed_two_tone_lattice",
            "tests/veriloga/veriloga_hb/quasi_periodic.rs::runtime_quasi_periodic_refuses_clock_reads_and_ramps",
        ],
    }
}

const QPSS_GENERATED_EVIDENCE: &[&str] = &[
    "tests/generated/generated_hb.rs::a_generated_vbic_gives_the_same_quasi_periodic_spectrum_in_both_dialects",
    "tests/generated/generated_hb.rs::a_generated_vbic_on_its_bare_card_gives_the_same_quasi_periodic_spectrum_in_both_dialects",
    "tests/generated/generated_hb.rs::a_generated_vbic_gives_the_same_quasi_periodic_transfers_in_both_dialects",
    "tests/generated/generated_hb.rs::a_generated_mextram_reaches_xyces_quasi_periodic_orbit",
    "tests/generated/generated_hb.rs::quasi_periodic_analysis_of_a_generated_ekv_with_one_tone_is_harmonic_balance",
    "tests/generated/generated_hb.rs::quasi_periodic_analysis_carries_a_generated_models_integrals",
    "tests/generated/generated_hb.rs::a_generated_vbic_gives_the_same_quasi_periodic_noise_in_both_dialects",
    "tests/generated/generated_hb.rs::a_generated_vbic_of_multiplicity_two_is_two_instances_in_quasi_periodic_noise",
    "tests/generated/generated_hb.rs::a_generated_vbic_gives_the_same_quasi_periodic_port_noise_in_both_dialects",
    "tests/generated/generated_hb.rs::quasi_periodic_noise_samples_a_generated_models_noise",
    "tests/generated/generated_hb.rs::quasi_periodic_noise_samples_a_generated_models_noise_beside_its_carried_derivative",
];

/// Quasi-periodic analysis samples the generated compact models harmonic
/// balance takes on its lattice of independent tone phases. Its noise, and
/// QPSP's noise waves, sample their noise processes at each point of the
/// lattice as periodic noise samples them over its orbit, and refuse by the
/// same cyclostationary noise gaps the noise periodic noise refuses.
const fn qpss_admissible_generated() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: HB_VERILOGA_OPERATOR,
        condition: "every generated compact model harmonic balance admits, sampled at each point of the lattice of independent tone phases, each `ddt` and `idt` it carries as unknowns of its own tied at every lattice frequency, and an `idt` whose input has a mean over the orbit refused; quasi-periodic noise and QPSP's noise waves sample its white_noise and flicker_noise processes at each point of the lattice at the orbit's value of every operator it carries as an unknown, for a model whose noise periodic noise admits",
        evidence: QPSS_GENERATED_EVIDENCE,
    }
}

const fn envelope_admissible_veriloga() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: HB_VERILOGA_OPERATOR,
        condition: "runtime Verilog-A memoryless equations, charge derivatives and independently carried ddt and idt. The initial carrier fixes an integral's DC output, then slow-time integration advances it with the signed carrier coefficients",
        evidence: &[
            "tests/veriloga/veriloga_hb/envelope.rs::runtime_envelope_carries_charge_and_derivative_history_in_slow_time",
            "tests/veriloga/veriloga_hb/envelope.rs::runtime_envelope_integrates_slow_bias_after_the_initial_carrier",
            "tests/veriloga/veriloga_hb/envelope.rs::runtime_envelope_refuses_unrepresented_history_by_name",
        ],
    }
}

const ENVELOPE_GENERATED_EVIDENCE: &[&str] = &[
    "tests/generated/generated_envelope.rs::a_generated_vbic_follows_the_same_envelope_in_both_dialects",
    "tests/generated/generated_envelope.rs::a_generated_ekv_follows_its_transient_through_both_envelopes",
    "tests/generated/generated_envelope.rs::multirate_envelope_carries_a_generated_models_derivative",
    "tests/generated/generated_envelope.rs::multirate_envelope_stores_a_carried_derivative_in_slow_time",
    "tests/generated/generated_envelope.rs::multirate_envelope_refuses_a_generated_models_integral",
];

/// Multirate envelope advances in slow time the generated compact models
/// quasi-periodic analysis samples: each charge's slow-time derivative is that
/// of the sampled charge, and each `ddt` carried as an unknown of its own
/// stores its input at its output row.
const fn envelope_admissible_generated() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: HB_VERILOGA_OPERATOR,
        condition: "every generated compact model quasi-periodic analysis admits, unless it carries an `idt` as an unknown of its own: its charges advance in slow time as sampled at each point of the carrier's lattice, and each `ddt` it carries as an unknown of its own advances its input in slow time at its output row",
        evidence: ENVELOPE_GENERATED_EVIDENCE,
    }
}

const PSS_GENERATED_EVIDENCE: &[&str] = &[
    "tests/generated/generated_hb.rs::generated_models_reach_the_settled_transients_steady_state_by_shooting",
    "tests/generated/generated_hb.rs::shooting_and_harmonic_balance_agree_on_a_generated_models_integrals",
    "tests/generated/generated_hb.rs::shooting_carries_a_generated_models_stored_flux",
];

/// Shooting takes the generated compact models harmonic balance takes: the
/// period map integrates their charges from the state the period starts at,
/// whose coordinates fix the nodes their charges are functions of, with the
/// nodes their own source branches tie taken as one, and carries each `idt`
/// and each source branch's stored flux as a coordinate of its own.
const fn pss_admissible_generated() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::HbAdmissibleVerilogA,
        token: PSS_VERILOGA_OPERATOR,
        condition: "every generated compact model harmonic balance admits whose residual is F(x) + dQ(x)/dt with nothing kept between evaluations, unless harmonic balance carries both a `ddt` and an `idt` of it as unknowns of their own; its charges are integrated over the period from the state the period starts at, with the nodes its own voltage contributions tie taken as one, each `idt` from its initial condition as a coordinate of its own, and each voltage contribution that stores flux (an inductance) from its branch current as a coordinate of its own",
        evidence: PSS_GENERATED_EVIDENCE,
    }
}

const PSS_VERILOGA_EVIDENCE: &[&str] = &[
    "tests/veriloga/veriloga_hb.rs::a_charge_form_module_reaches_its_settled_transient_by_shooting",
    "tests/veriloga/veriloga_hb.rs::a_flux_form_module_reaches_its_closed_form_by_shooting",
    "tests/veriloga/veriloga_hb.rs::shooting_refuses_each_operator_with_state_by_name",
];

/// Native shooting takes a runtime Verilog-A module whose state is the
/// charges and fluxes it contributes: the period map integrates the charges
/// from the node voltages the period starts at, and each flux from its
/// branch current, as it does a generated model's. A driven
/// orbit whose modules keep other state goes to event shooting, which reads
/// that state from the transient's own image; the gate here is native
/// shooting's, and event shooting answers its own admission.
const fn pss_admissible_veriloga() -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::PssAdmissibleVerilogA,
        token: PSS_VERILOGA_OPERATOR,
        condition: "by native shooting, every Verilog-A module whose analog body is memoryless equations and `ddt` of the charges and fluxes it contributes, with no voltage contribution that stores no flux, no other `ddt`, no idt, laplace_*, absdelay, idtmod or zi_*, no transition, slew, cross, above, timer or last_crossing, no $abstime and no variable kept between time points, its charges integrated over the period from the node voltages the period starts at and each flux from its branch current; on a driven orbit, by event shooting, every other module without laplace_*, absdelay or zi_* whose events and the values they write come back every period, and whose idtmod has a modulus and offset built from constants and parameters",
        evidence: PSS_VERILOGA_EVIDENCE,
    }
}

/// The native and XSPICE analog devices PSS and the analyses on its orbit
/// take: what their declared periodic contracts admit, and on a driven orbit
/// the voltage- and current-controlled switches native shooting does not
/// carry, which event shooting solves and PAC, PXF, PNOISE and PSTB linearize
/// in the time domain, PSTB with each switch edge moving with the loop.
const fn event_carrier_contracts(analysis: CapabilityAnalysis) -> CellSupport {
    periodic_contracts(
        "analysis.periodic.device",
        match analysis {
            CapabilityAnalysis::Pss => {
                "every instance whose declared periodic contracts admit it, and on a driven orbit voltage- and current-controlled switches, by event shooting"
            }
            CapabilityAnalysis::Pnoise => {
                "every instance whose declared periodic contracts admit it, and on an event shooting orbit voltage- and current-controlled switches whose controls carry no noise where they change, for driven noise from white sources, output-referred or sampled at a phase"
            }
            CapabilityAnalysis::Pstb => {
                "every instance whose declared periodic contracts admit it, and on a driven orbit voltage- and current-controlled switches, by event shooting, each switch edge moving with the loop the probe breaks"
            }
            _ => {
                "every instance whose declared periodic contracts admit it, and on an event shooting orbit voltage- and current-controlled switches whose controls carry no small signal where they change"
            }
        },
    )
}

/// The periodic steady state a periodic small-signal analysis linearizes
/// around.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine) enum PeriodicCarrier {
    /// A harmonic-balance spectrum, solved by the analysis or retained from
    /// `.hb`.
    HarmonicBalance,
    /// A shooting (PSS) orbit.
    Shooting,
}

const PAC_VERILOGA_EVIDENCE: &[&str] = &[
    "tests/veriloga/veriloga_hb.rs::a_veriloga_diode_mixes_its_native_twins_sidebands_on_a_harmonic_balance_carrier",
    "tests/veriloga/veriloga_hb.rs::a_carried_non_quasi_static_charge_gives_its_closed_form_in_periodic_small_signal",
    "tests/veriloga/veriloga_hb.rs::a_veriloga_diode_mixes_its_native_twins_sidebands_on_a_shooting_carrier",
    "tests/veriloga/veriloga_hb.rs::a_veriloga_inductor_gives_its_native_twins_sidebands_on_a_shooting_carrier",
];

const PNOISE_VERILOGA_EVIDENCE: &[&str] = &[
    "tests/veriloga/veriloga_hb.rs::veriloga_noise_folds_as_its_native_twins_on_a_pumped_carrier",
    "tests/veriloga/veriloga_hb.rs::a_carried_non_quasi_static_charge_gives_its_closed_form_in_periodic_small_signal",
];

const PNOISE_GENERATED_EVIDENCE: &[&str] = &[
    "tests/generated/generated_hb.rs::a_generated_resistors_noise_folds_as_its_native_twins",
    "tests/generated/generated_hb.rs::periodic_noise_reads_a_generated_models_carried_integrals_on_either_carrier",
    "tests/generated/generated_hb.rs::every_shipped_model_reaches_its_fixture_or_names_its_refusal",
];

const PAC_GENERATED_EVIDENCE: &[&str] = &[
    "tests/generated/generated_hb.rs::a_generated_resistor_mixes_its_native_twins_sidebands",
    "tests/generated/generated_hb.rs::a_generated_resistor_mixes_its_native_twins_sidebands_on_a_shooting_carrier",
    "tests/generated/generated_hb.rs::periodic_small_signal_on_a_shooting_orbit_reads_a_generated_models_carried_derivative",
    "tests/generated/generated_hb.rs::periodic_small_signal_on_a_shooting_orbit_reads_a_generated_models_stored_flux",
    "tests/generated/generated_hb.rs::periodic_small_signal_reads_a_generated_models_carried_integrals_on_either_carrier",
];

/// Periodic AC and periodic transfer functions linearize harmonic balance's
/// own F/Q samples of the carrier's orbit, solved by harmonic balance or
/// projected from a shooting orbit, so they take what the carrier's analysis
/// takes: on a harmonic-balance carrier what harmonic balance takes; on a
/// shooting carrier the generated models shooting takes, and the runtime
/// modules both shooting and harmonic balance take, whose state is the
/// charges and fluxes the period map carries.
const fn carrier_admits_veriloga(generated: bool) -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::CarrierAdmitsVerilogA,
        token: PERIODIC_VERILOGA,
        condition: if generated {
            "every generated compact model harmonic balance admits, on a harmonic-balance or a shooting (PSS) carrier"
        } else {
            "on a harmonic-balance carrier, every Verilog-A module harmonic balance admits; on a shooting (PSS) carrier, every one both shooting and harmonic balance admit"
        },
        evidence: if generated {
            PAC_GENERATED_EVIDENCE
        } else {
            PAC_VERILOGA_EVIDENCE
        },
    }
}

/// Periodic noise folds through the linearization periodic AC takes on the
/// same carrier, so it takes the Verilog-A periodic AC takes there, with each
/// module's `white_noise` and `flicker_noise` processes sampled over the
/// orbit. The noise a sampler cannot fold is refused by the cyclostationary
/// noise gaps and, per process, by the folding itself.
const fn carrier_admits_veriloga_noise(generated: bool) -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::CarrierAdmitsVerilogA,
        token: PERIODIC_VERILOGA,
        condition: if generated {
            "every generated compact model periodic AC admits on the same carrier, its white_noise and flicker_noise processes sampled over the orbit at the orbit's value of every operator it carries as an unknown, for a model whose noise beside those operators was checked against shooting and its own .noise"
        } else {
            "every Verilog-A module periodic AC admits on the same carrier, its white_noise and flicker_noise processes sampled over the orbit"
        },
        evidence: if generated {
            PNOISE_GENERATED_EVIDENCE
        } else {
            PNOISE_VERILOGA_EVIDENCE
        },
    }
}

const fn renderable(condition: &'static str, evidence: &'static [&'static str]) -> CellSupport {
    CellSupport::Restricted {
        gate: InstanceGate::TransientNoiseRenderable,
        token: "analysis.tran.noise",
        condition,
        evidence,
    }
}

const NATIVE_RENDERABLE: &str = "every native noise mechanism the transient-noise render plan can render: white, flicker and tabulated sources, without burst noise, BSIM4 tnoiMod=2 correlated thermal noise or a noise-only private row";

const VERILOGA_RENDERABLE: &str = "white, flicker and tabulated Verilog-A noise, including ddt, idt, laplace_*, zi_*, fixed absdelay and stationary idtmod paths with bias-independent dynamics and direct drives for shared wraps";

/// The answer of one cell. Exhaustive over both axes, with no catch-all arm,
/// so a new family or analysis does not compile until every cell of it is
/// decided.
pub const fn capability_cell(
    family: CapabilityFamily,
    analysis: CapabilityAnalysis,
) -> CellSupport {
    use CapabilityAnalysis as A;
    use CapabilityFamily as F;
    match analysis {
        A::Op | A::Tran | A::Fourier | A::Fft | A::Sweep => match family {
            F::SpiceNative
            | F::XspiceAnalog
            | F::XspiceEvent
            | F::VerilogARuntime
            | F::VerilogAGenerated
            | F::RealNumber => supported(),
            F::VerilogAmsMixed => CellSupport::Supported {
                evidence: &[FIXTURES, MIXED_HELD],
            },
        },
        A::Dc => match family {
            F::SpiceNative
            | F::XspiceAnalog
            | F::VerilogARuntime
            | F::VerilogAGenerated
            | F::RealNumber => supported(),
            F::XspiceEvent => CellSupport::Supported {
                evidence: &[FIXTURES, XSPICE_DC],
            },
            F::VerilogAmsMixed => CellSupport::Supported {
                evidence: &[FIXTURES, MIXED_DC],
            },
        },
        A::Ac | A::Noise | A::Tf | A::Sp | A::Stb | A::Sens | A::Disto => match family {
            F::SpiceNative => native_checks("analysis.small_signal.device"),
            F::XspiceAnalog | F::VerilogARuntime | F::VerilogAGenerated | F::RealNumber => {
                supported()
            }
            F::XspiceEvent => CellSupport::Supported {
                evidence: &[FIXTURES, MIXED_XSPICE_HELD],
            },
            F::VerilogAmsMixed => CellSupport::Supported {
                evidence: &[FIXTURES, MIXED_HELD],
            },
        },
        A::Pz => match family {
            F::SpiceNative => native_checks("analysis.pz.device"),
            F::XspiceAnalog => CellSupport::Restricted {
                gate: InstanceGate::PeriodicContracts,
                token: "analysis.pz.device",
                condition: "every instance whose dynamic state exports a complete rational G + sC descriptor",
                evidence: &[FIXTURES, PZ_REFUSALS],
            },
            // A held event model with no analog output stamps nothing
            // analog, and every converter and real-number boundary model
            // declares its held stamp as exactly `G + sC` with `C = 0`.
            F::XspiceEvent | F::RealNumber => CellSupport::Supported {
                evidence: &[FIXTURES, PZ_HELD_CONVERTERS],
            },
            F::VerilogARuntime => rational_descriptor(&[FIXTURES, PZ_RATIONAL, PZ_NON_RATIONAL]),
            F::VerilogAGenerated => supported(),
            F::VerilogAmsMixed => rational_descriptor(&[FIXTURES, PZ_MIXED, PZ_NON_RATIONAL]),
        },
        A::TranNoise => match family {
            F::SpiceNative => renderable(NATIVE_RENDERABLE, &[FIXTURES]),
            F::XspiceAnalog | F::XspiceEvent | F::RealNumber => supported(),
            F::VerilogARuntime | F::VerilogAGenerated | F::VerilogAmsMixed => renderable(
                VERILOGA_RENDERABLE,
                &[FIXTURES, TRANSIENT_NOISE_VERILOGA, SHAPED_NOISE_VERILOGA],
            ),
        },
        A::Pss | A::Hb | A::Pac | A::Pnoise | A::Pxf | A::Pstb => match family {
            F::SpiceNative | F::XspiceAnalog
                if matches!(analysis, A::Pss | A::Pac | A::Pxf | A::Pnoise | A::Pstb) =>
            {
                event_carrier_contracts(analysis)
            }
            F::SpiceNative | F::XspiceAnalog => periodic_contracts(
                "analysis.periodic.device",
                "every instance whose declared periodic contracts admit it",
            ),
            F::VerilogAmsMixed if matches!(analysis, A::Hb) => periodic_contracts(
                DISCRETE_STATE,
                "a single driven tone with an independent, exactly repeating HDL schedule and fixed D/A conductances",
            ),
            F::VerilogAmsMixed if matches!(analysis, A::Pss) => periodic_contracts(
                DISCRETE_STATE,
                "driven event shooting with a linked HDL clock, replayable processes and exact discrete boundary closure",
            ),
            F::XspiceEvent | F::RealNumber => CellSupport::Refused {
                token: DISCRETE_STATE,
                reason: DISCRETE_STATE_REASON,
            },
            F::VerilogARuntime if matches!(analysis, A::Hb) => hb_admissible_veriloga(),
            F::VerilogARuntime if matches!(analysis, A::Pss) => pss_admissible_veriloga(),
            F::VerilogARuntime if matches!(analysis, A::Pac | A::Pxf | A::Pstb) => {
                carrier_admits_veriloga(false)
            }
            F::VerilogARuntime if matches!(analysis, A::Pnoise) => {
                carrier_admits_veriloga_noise(false)
            }
            F::VerilogARuntime => CellSupport::Refused {
                token: PERIODIC_VERILOGA,
                reason: periodic_veriloga_reason(analysis, false),
            },
            F::VerilogAGenerated if matches!(analysis, A::Hb) => hb_admissible_generated(),
            F::VerilogAGenerated if matches!(analysis, A::Pss) => pss_admissible_generated(),
            F::VerilogAGenerated if matches!(analysis, A::Pac | A::Pxf | A::Pstb) => {
                carrier_admits_veriloga(true)
            }
            F::VerilogAGenerated if matches!(analysis, A::Pnoise) => {
                carrier_admits_veriloga_noise(true)
            }
            F::VerilogAGenerated => CellSupport::Refused {
                token: PERIODIC_VERILOGA,
                reason: periodic_veriloga_reason(analysis, true),
            },
            F::VerilogAmsMixed => CellSupport::Refused {
                token: DISCRETE_STATE,
                reason: DISCRETE_STATE_REASON,
            },
        },
        A::Envelope | A::QuasiPeriodic => match family {
            F::SpiceNative | F::XspiceAnalog => periodic_contracts(
                "analysis.periodic.device",
                "every instance whose declared envelope and periodic contracts admit it",
            ),
            F::XspiceEvent | F::VerilogAmsMixed | F::RealNumber => CellSupport::Refused {
                token: DISCRETE_STATE,
                reason: DISCRETE_STATE_REASON,
            },
            F::VerilogARuntime if matches!(analysis, A::QuasiPeriodic) => {
                qpss_admissible_veriloga()
            }
            F::VerilogARuntime => envelope_admissible_veriloga(),
            F::VerilogAGenerated if matches!(analysis, A::QuasiPeriodic) => {
                qpss_admissible_generated()
            }
            F::VerilogAGenerated => envelope_admissible_generated(),
        },
    }
}

/// Why a periodic analysis refuses an analog Verilog-A instance, in the words
/// of the device-contract declaration it answers from.
const fn periodic_veriloga_reason(analysis: CapabilityAnalysis, generated: bool) -> &'static str {
    use CapabilityAnalysis as A;
    match (analysis, generated) {
        (A::Hb | A::QuasiPeriodic, false) => {
            "runtime Verilog-A devices without exact HB charge/noise capability metadata"
        }
        (A::Hb | A::QuasiPeriodic, true) => "generated Verilog-A compact-model equations",
        (_, false) => "runtime Verilog-A equations have no periodic small-signal formulation",
        (_, true) => "generated Verilog-A compact-model equations",
    }
}

/// The whole matrix, family-major in [`CapabilityFamily::ALL`] order and then
/// [`CapabilityAnalysis::ALL`] order.
#[cfg(test)]
pub fn capability_matrix()
-> impl Iterator<Item = (CapabilityFamily, CapabilityAnalysis, CellSupport)> {
    CapabilityFamily::ALL.into_iter().flat_map(|family| {
        CapabilityAnalysis::ALL
            .into_iter()
            .map(move |analysis| (family, analysis, capability_cell(family, analysis)))
    })
}

/// The first instance of a family, as `(instance, module)`, in deck order.
fn first_instance(
    circuit: &CircuitData,
    family: CapabilityFamily,
) -> Option<(String, Option<String>)> {
    match family {
        CapabilityFamily::SpiceNative => None,
        CapabilityFamily::XspiceAnalog => circuit
            .xspice_instances
            .iter()
            .find(|instance| xspice_is_analog_only(instance))
            .map(|instance| {
                (
                    instance.name.clone(),
                    Some(instance.model_name().to_owned()),
                )
            }),
        CapabilityFamily::XspiceEvent => circuit
            .xspice_instances
            .iter()
            .find(|instance| !xspice_is_analog_only(instance))
            .map(|instance| {
                (
                    instance.name.clone(),
                    Some(instance.model_name().to_owned()),
                )
            }),
        CapabilityFamily::VerilogARuntime => {
            #[cfg(feature = "veriloga")]
            {
                circuit.veriloga_devices().iter().next().map(|device| {
                    (
                        device.name.to_string(),
                        Some(device.model_name().to_owned()),
                    )
                })
            }
            #[cfg(not(feature = "veriloga"))]
            {
                None
            }
        }
        CapabilityFamily::VerilogAGenerated => {
            #[cfg(feature = "veriloga-builtins-base")]
            {
                circuit
                    .generated_veriloga_devices()
                    .iter()
                    .next()
                    .map(|device| {
                        (
                            device.instance_name.clone(),
                            Some(device.model_name.to_owned()),
                        )
                    })
            }
            #[cfg(not(feature = "veriloga-builtins-base"))]
            {
                None
            }
        }
        CapabilityFamily::VerilogAmsMixed => {
            #[cfg(feature = "veriloga")]
            {
                circuit.mixed_signal_hosts.first().map(|host| {
                    (
                        host.instance_name().to_owned(),
                        Some(host.analog_device().model_name().to_owned()),
                    )
                })
            }
            #[cfg(not(feature = "veriloga"))]
            {
                None
            }
        }
        CapabilityFamily::RealNumber => {
            let node = circuit.net_kinds.discrete_nodes().find(|&node| {
                matches!(
                    circuit.net_kinds.kind(node),
                    crate::circuit::NetKind::Real | crate::circuit::NetKind::DigitalAndReal
                )
            })?;
            let name = circuit
                .node_names_sorted()
                .get(node - 1)
                .cloned()
                .unwrap_or_else(|| format!("node {node}"));
            Some((name, None))
        }
    }
}

/// Whether every port of a code model is analog, answered from the
/// instance's port contract.
fn xspice_is_analog_only(instance: &crate::xspice::XspiceInstance) -> bool {
    instance
        .ports()
        .iter()
        .all(|port| port.default_type.is_analog())
}

/// The fixed-supply, instantaneous converter is entirely determined by
/// the linked driver's resolved value and strength at a quiet boundary.
/// A delayed or ramping bridge also needs its own transition history.
pub(in crate::engine) fn mixed_instant_dac(
    circuit: &CircuitData,
    instance: &crate::xspice::XspiceInstance,
) -> bool {
    #[cfg(feature = "veriloga")]
    {
        circuit.has_mixed_signal_hosts()
            && crate::xspice::is_auto_bridge_name(&instance.name)
            && instance.model_name() == "__rspice_connect_dac"
            && ["trise", "tfall", "tdelay"]
                .iter()
                .all(|name| instance.param(name) == 0.0)
    }
    #[cfg(not(feature = "veriloga"))]
    {
        let _ = (circuit, instance);
        false
    }
}

#[cfg(feature = "veriloga")]
fn linked_hdl_family(circuit: &CircuitData, family: CapabilityFamily) -> bool {
    matches!(
        family,
        CapabilityFamily::RealNumber | CapabilityFamily::XspiceEvent
    ) && circuit.has_mixed_signal_hosts()
        && circuit
            .xspice_instances
            .iter()
            .all(|instance| xspice_is_analog_only(instance) || mixed_instant_dac(circuit, instance))
}

/// The refusal of one restricted cell's gate, evaluated here.
fn rational_descriptor_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
    permits: impl Fn(&str) -> bool,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga")]
    {
        let devices = circuit
            .veriloga_devices()
            .iter()
            .map(|device| (device.name.to_string(), device));
        let hosts = circuit
            .mixed_signal_hosts
            .iter()
            .map(|host| (host.instance_name().to_owned(), host.analog_device()));
        for (instance, device) in devices.chain(hosts) {
            // Circular integration is rational only on a stationary open
            // branch. The measured descriptor checks that after the bias
            // solve, when the integrand and phase are both available.
            let blockers = device.small_signal_descriptor_blockers();
            if let Some(&operator) = blockers.iter().find(|&&op| !permits(op)) {
                let module = device.model_name().to_owned();
                return Some(
                    UnsupportedCapabilityError::new(
                        "analysis.pz.non_rational_operator",
                        format!(
                            "{} does not support Verilog-A instance '{instance}' (module \
                             '{module}'): it uses {operator}, which has no finite rational \
                             G + sC descriptor",
                            analysis.label()
                        ),
                    )
                    .with_suggestion(match operator {
                        "absdelay" => "For a bounded approximation use pz-study --method delay-pade with --max-hz and --max-operator-error, or use AC for the exact frequency response.",
                        "zi_*" => "For a common sample clock use pz-study --method sampled with --max-hz below Nyquist, or run AC.",
                        _ => "Use a fresh operating point with zero integrand and an interior phase, or run a transient analysis.",
                    })
                    .for_analysis_kind(analysis.kind())
                    .for_instance(instance)
                    .for_module(module),
                );
            }
        }
    }
    let _ = (circuit, analysis, permits);
    None
}

/// Why harmonic balance cannot carry an operator, or `None` when it can.
#[cfg(feature = "veriloga")]
fn hb_operator_reason(operator: &str, analysis: CapabilityAnalysis) -> Option<&'static str> {
    Some(match operator {
        // `ddt` becomes jω or an unknown of its own; `idt`, `laplace_*` and
        // `absdelay` become unknowns of their own tied by 1/(jω), H(jω) and
        // e^(-jωτ).
        "absdelay" if matches!(analysis, CapabilityAnalysis::Envelope) => {
            "whose delayed waveform history is not represented by the envelope"
        }
        "ddt" | "idt" | "laplace_*" | "absdelay" => return None,
        // On one period an `idtmod` is an integral that turns a whole number
        // of times; a lattice of independent tone phases has no one period
        // for it to turn in.
        "idtmod"
            if !matches!(
                analysis,
                CapabilityAnalysis::QuasiPeriodic | CapabilityAnalysis::Envelope
            ) =>
        {
            return None;
        }
        "transition" | "slew" | "cross" | "last_crossing" | "above" | "timer" => {
            "which schedules events in time that a harmonic-balance spectrum does not carry; \
             transient analysis runs it"
        }
        "idtmod" => {
            "whose integral wraps at its modulus, which is state outside the waveform's spectrum"
        }
        "zi_*" => "a sampled-data filter whose discrete state the spectrum does not carry",
        // Each sample reads its own instant; the sampler refuses a read that
        // is not periodic over the analysis period before solving.
        "$abstime"
            if matches!(
                analysis,
                CapabilityAnalysis::QuasiPeriodic | CapabilityAnalysis::Envelope
            ) =>
        {
            "whose absolute time is undefined on a lattice of independent tone phases"
        }
        "$abstime" => return None,
        _ => {
            "whose state lies outside the F(x) + dQ(x)/dt residual harmonic balance evaluates \
             at its collocation samples"
        }
    })
}

/// An operator as a refusal names it: what the module wrote and where, when
/// the compiler located it.
#[cfg(feature = "veriloga")]
fn written_origin(origin: &rspice_veriloga::codegen::AnalogOperatorOrigin) -> String {
    match origin.location() {
        Some(location) => format!("`{}` at {location}", origin.operator),
        None => format!("`{}`", origin.operator),
    }
}

/// The first written site of an operator from the inventory, or its
/// inventory name when no site was located.
#[cfg(feature = "veriloga")]
fn written_operator(device: &crate::device::veriloga::VerilogADevice, operator: &str) -> String {
    let family = operator.strip_suffix("_*").unwrap_or(operator);
    device
        .analog_operator_origins()
        .iter()
        .find(|origin| origin.family == family)
        .map_or_else(|| format!("`{operator}`"), written_origin)
}

/// The first `laplace_*` site whose filter has a pole at the origin, as a
/// refusal names it.
#[cfg(feature = "veriloga")]
fn laplace_pole_at_origin(device: &crate::device::veriloga::VerilogADevice) -> Option<String> {
    use rspice_veriloga::vm::PeriodicOperatorKind;
    // Origin poles realized as private ddt equations have no local
    // Laplace filter. HB still excludes these, even when a DC feedback
    // path outside the filter can determine its integration constant.
    if let Some(origin) = device
        .analog_operator_origins()
        .iter()
        .find(|origin| origin.family == "ddt" && origin.operator.starts_with("laplace_"))
    {
        return Some(written_origin(origin));
    }
    let site = device
        .periodic_operator_sites()
        .into_iter()
        .filter(|site| site.kind == PeriodicOperatorKind::Laplace)
        .find(|site| {
            device
                .laplace_filter(site.slot)
                .is_some_and(|filter| filter.transfer_at(0.0).is_err())
        })?;
    Some(
        device
            .analog_operator_origin("laplace", site.slot)
            .map_or_else(|| "`laplace_*`".to_owned(), written_origin),
    )
}

/// Harmonic balance refuses a runtime Verilog-A instance it cannot evaluate
/// as `F(x) + dQ(x)/dt` plus operators with an exact harmonic transfer,
/// naming the first operator in the way and where the module wrote it.
///
/// The residual is sampled through the module's own static and companion
/// stamps, so it needs every `ddt` it does not carry as an unknown of its own
/// to be the derivative of a charge the module contributes — the compiler's
/// proof of the weighted F/Q split — and no other operator with state. A
/// variable kept between time points is history no spectrum carries.
pub(in crate::engine) fn hb_veriloga_operator_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga")]
    for device in circuit.veriloga_devices().iter() {
        let retained = device.retained_variables();
        let inventory = device.analog_operator_inventory();
        let reason = if let Some((last, rest)) = retained.split_last() {
            if rest.is_empty() {
                format!(
                    "`{last}` is read before it is assigned, so it keeps its value from the \
                     last accepted time point, which no harmonic-balance spectrum carries"
                )
            } else {
                let rest = rest
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{rest} and `{last}` are read before they are assigned, so they keep their \
                     values from the last accepted time point, which no harmonic-balance \
                     spectrum carries"
                )
            }
        } else if let Some((operator, why)) = inventory
            .iter()
            .find_map(|&operator| hb_operator_reason(operator, analysis).map(|why| (operator, why)))
        {
            format!("it uses {}, {why}", written_operator(device, operator))
        } else if let Some(written) = laplace_pole_at_origin(device) {
            format!(
                "it uses {written}, whose transfer has a pole at the origin, so its DC output \
                 is undefined"
            )
        } else if inventory.contains(&"idtmod")
            && device
                .idtmod_wraps()
                .iter()
                .any(|(_, wrap)| !wrap.is_some_and(|(modulus, _)| modulus > 0.0))
        {
            format!(
                "it uses {}, whose modulus or offset reads more than constants and parameters, \
                 and harmonic balance carries an idtmod's phase only at a positive modulus and \
                 an offset fixed for the whole analysis",
                written_operator(device, "idtmod")
            )
        } else if matches!(analysis, CapabilityAnalysis::Envelope)
            && let Some(site) = device.periodic_operator_sites().into_iter().find(|site| {
                site.kind == rspice_veriloga::vm::PeriodicOperatorKind::Laplace
                    && device
                        .laplace_filter(site.slot)
                        .and_then(|f| f.realization().ok())
                        .is_none_or(|r| r.a.len() > 1 || (r.a.len() == 1 && r.c[0] == 0.))
            })
        {
            let written = device
                .analog_operator_origin("laplace", site.slot)
                .map_or_else(|| "`laplace_*`".to_owned(), written_origin);
            format!(
                "it uses {written}, which requires an Envelope filter realization with at most one observable state"
            )
        } else if inventory.contains(&"ddt") && device.periodic_derivative_slots().is_none() {
            "it uses `ddt` in a form harmonic balance can neither sample as the derivative \
             of a charge it contributes nor carry as an unknown of its own"
                .to_owned()
        } else {
            continue;
        };
        let instance = device.name.to_string();
        let module = device.model_name().to_owned();
        return Some(
            UnsupportedCapabilityError::new(
                HB_VERILOGA_OPERATOR,
                format!(
                    "{} does not support Verilog-A instance '{instance}' (module '{module}'): \
                     {reason}",
                    analysis.label()
                ),
            )
            .for_analysis_kind(analysis.kind())
            .for_instance(instance)
            .for_module(module),
        );
    }
    let _ = (circuit, analysis);
    None
}

/// Why shooting refuses a runtime Verilog-A operator, or `None` for one its
/// period map carries: a `ddt` of a contributed charge, integrated from the
/// node voltages the period starts at.
#[cfg(feature = "veriloga")]
fn pss_operator_reason(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "ddt" => return None,
        "idt" | "idtmod" | "laplace_*" | "absdelay" | "zi_*" => {
            "whose operator state is not a node voltage the shooting state fixes at the period \
             start"
        }
        "transition" | "slew" | "cross" | "last_crossing" | "above" | "timer" => {
            "which schedules events in time that shooting's fixed period grid does not place; \
             transient analysis runs it"
        }
        "$abstime" => "whose value is the absolute time, which no shooting state carries",
        _ => "whose state lies outside the charges shooting integrates over the period",
    })
}

/// Shooting refuses a runtime Verilog-A instance whose state is not the
/// charges and fluxes it contributes, naming the first operator in the way
/// and where the module wrote it, or its voltage contribution that stores no
/// flux.
fn pss_veriloga_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga")]
    for device in circuit.veriloga_devices().iter() {
        use rspice_veriloga::vm::PeriodicOperatorKind;
        let inventory = device.analog_operator_inventory();
        let reason = if let Some((operator, why)) = inventory
            .iter()
            .find_map(|&operator| pss_operator_reason(operator).map(|why| (operator, why)))
        {
            format!("it uses {}, {why}", written_operator(device, operator))
        } else if inventory.contains(&"ddt")
            && (device.periodic_derivative_slots().is_none()
                || device
                    .periodic_operator_sites()
                    .iter()
                    .any(|site| site.kind == PeriodicOperatorKind::Derivative))
        {
            format!(
                "it uses {} of a quantity it does not contribute as a charge, so its state is \
                 not a node voltage the shooting state fixes at the period start",
                written_operator(device, "ddt")
            )
        } else if device.num_branch_unknowns() > device.flux_branch_ordinals().len() {
            "it has a voltage contribution that stores no flux, whose ties its node \
             coordinates would each fix at the period start"
                .to_owned()
        } else {
            continue;
        };
        let instance = device.name.to_string();
        let module = device.model_name().to_owned();
        return Some(
            UnsupportedCapabilityError::new(
                PSS_VERILOGA_OPERATOR,
                format!(
                    "{} does not support Verilog-A instance '{instance}' (module '{module}'): \
                     {reason}",
                    analysis.label()
                ),
            )
            .for_analysis_kind(analysis.kind())
            .for_instance(instance)
            .for_module(module),
        );
    }
    let _ = (circuit, analysis);
    None
}

/// The first Verilog-A instance of `family` harmonic balance cannot sample,
/// refused by `analysis` with harmonic balance's reason.
fn hb_admission_refusal(
    circuit: &CircuitData,
    family: CapabilityFamily,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    match family {
        CapabilityFamily::VerilogAGenerated => hb_generated_refusal(circuit, analysis),
        _ => hb_veriloga_operator_refusal(circuit, analysis),
    }
}

/// A periodic small-signal analysis asked without a driven carrier (the
/// oscillator phase-noise projection) refuses the first Verilog-A instance of
/// `family`: only a harmonic-balance or shooting carrier linearizes one.
fn carrier_refusal(
    circuit: &CircuitData,
    family: CapabilityFamily,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    let (instance, module) = first_instance(circuit, family)?;
    let module_text = module
        .as_deref()
        .map(|module| format!(" (module '{module}')"))
        .unwrap_or_default();
    let mut refusal = UnsupportedCapabilityError::new(
        PERIODIC_VERILOGA,
        format!(
            "{} '{instance}'{module_text} cannot take part in {}: only a driven \
             harmonic-balance or shooting carrier linearizes a Verilog-A module",
            family.label(),
            analysis.label(),
        ),
    )
    .for_analysis_kind(analysis.kind())
    .for_instance(instance);
    if let Some(module) = module {
        refusal = refusal.for_module(module);
    }
    Some(refusal)
}

/// Generated compact models, named in any case as SPICE names are, whose
/// residual the generator proves but whose harmonics no settled transient has
/// confirmed, with what is missing.
#[cfg(feature = "veriloga-builtins-base")]
const HB_UNVERIFIED_GENERATED_MODELS: &[(&str, &str)] = &[(
    "bsimsoi_va",
    "its harmonics have not been checked against a settled transient: on a common-source \
         stage its floating body's charging slows only as 1/t, so after 384 periods its \
         fundamental still moves by 1.7e-4 of itself each period, and harmonic balance and the \
         transient disagree on the fundamental by a factor of 9; shooting, which needs no \
         settled transient, cannot place the body: its Floquet multiplier is within 1e-8 of \
         one, so the period map's steps, which settle to 1e-11 V, leave it 1e-3 V apart",
)];

/// Why shooting refuses a generated model that carries both a `ddt` and an
/// `idt` as unknowns of their own: a period starts with every carried
/// integral held at its coordinate, and the hold that does so also holds a
/// carried `ddt` at zero, so its charge would not be seeded. No shipped model
/// carries both.
#[cfg(feature = "veriloga-builtins-base")]
const PSS_GENERATED_CARRIED_SITE: &str = "harmonic balance carries both a `ddt` and an `idt` of \
     it as unknowns of their own, and a shooting period starts its integrals from a hold that \
     would not seed the `ddt`'s charge";

/// Why multirate envelope refuses a generated model that carries an `idt` as
/// unknowns of its own: the row that ties them, `y - u/(jω) = 0` at each
/// line, has no constant slow-time storage.
#[cfg(feature = "veriloga-builtins-base")]
const ENVELOPE_GENERATED_CARRIED_INTEGRAL: &str = "it carries an `idt` as an unknown of its \
     own, whose slow-time state the envelope does not advance";

/// Harmonic balance refuses a generated compact model whose generator could
/// not prove its residual `F(x) + dQ(x)/dt`, with the generator's reason, or
/// one whose harmonics have not been checked, with what is missing.
fn hb_generated_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga-builtins-base")]
    for device in circuit.generated_veriloga_devices().iter() {
        let Some(reason) = device
            .harmonic_balance_refusal()
            .or_else(|| {
                HB_UNVERIFIED_GENERATED_MODELS
                    .iter()
                    .find(|(model, _)| model.eq_ignore_ascii_case(device.model_name))
                    .map(|(_, reason)| *reason)
            })
            .or_else(|| {
                (matches!(analysis, CapabilityAnalysis::Pss)
                    && device.periodic_integral_count() > 0
                    && device.periodic_integral_count()
                        < device.harmonic_balance_periodic_sites().len())
                .then_some(PSS_GENERATED_CARRIED_SITE)
            })
            .or_else(|| {
                (matches!(analysis, CapabilityAnalysis::Envelope)
                    && device.periodic_integral_count() > 0)
                    .then_some(ENVELOPE_GENERATED_CARRIED_INTEGRAL)
            })
        else {
            continue;
        };
        let instance = device.instance_name.clone();
        let module = device.model_name.to_owned();
        let token = if matches!(analysis, CapabilityAnalysis::Pss) {
            PSS_VERILOGA_OPERATOR
        } else {
            HB_VERILOGA_OPERATOR
        };
        return Some(
            UnsupportedCapabilityError::new(
                token,
                format!(
                    "{} does not support generated Verilog-A instance '{instance}' (module \
                     '{module}'): {reason}",
                    analysis.label()
                ),
            )
            .for_analysis_kind(analysis.kind())
            .for_instance(instance)
            .for_module(module),
        );
    }
    let _ = (circuit, analysis);
    None
}

/// Whether the analysis solves for a periodic steady state, whose unknowns
/// are the circuit's waveforms over one period and nothing else.
#[cfg(feature = "veriloga")]
const fn solves_a_periodic_steady_state(analysis: CapabilityAnalysis) -> bool {
    use CapabilityAnalysis as A;
    matches!(
        analysis,
        A::Pss | A::Hb | A::Pac | A::Pnoise | A::Pxf | A::Pstb | A::Envelope | A::QuasiPeriodic
    )
}

/// A periodic analysis refuses a runtime Verilog-A instance with a variable
/// it reads before assigning, naming the variables.
///
/// Such a variable keeps its value from the last accepted time point (VAMS-2023
/// sections 4.5.10 and 5.10.2), so the instance's response depends on its
/// whole accepted history. Neither the period map a shooting solver iterates
/// nor a harmonic-balance spectrum carries that history, so no periodic
/// solution can honor it, which is why SpectreRF refuses the same models.
/// This holds whatever the Verilog-A cells of the matrix declare, so it is
/// asked before them.
fn retained_state_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga")]
    {
        // Harmonic balance names them through its operator gate.
        if !solves_a_periodic_steady_state(analysis) || matches!(analysis, CapabilityAnalysis::Hb) {
            return None;
        }
        for device in circuit.veriloga_devices().iter() {
            let names = device.retained_variables();
            let Some((last, rest)) = names.split_last() else {
                continue;
            };
            let listed = if rest.is_empty() {
                format!("`{last}` is read before it is assigned, so it keeps its value")
            } else {
                let rest = rest
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{rest} and `{last}` are read before they are assigned, so they keep \
                     their values"
                )
            };
            let instance = device.name.to_string();
            let module = device.model_name().to_owned();
            return Some(
                UnsupportedCapabilityError::new(
                    PERIODIC_VERILOGA,
                    format!(
                        "{} '{instance}' (module '{module}') cannot take part in {}: {listed} \
                         from the last accepted time point, which no periodic solution carries",
                        CapabilityFamily::VerilogARuntime.label(),
                        analysis.label(),
                    ),
                )
                .for_analysis_kind(analysis.kind())
                .for_instance(instance)
                .for_module(module),
            );
        }
    }
    let _ = (circuit, analysis);
    None
}

/// A periodic analysis refuses a runtime Verilog-A instance with a variable
/// an event block writes, naming the variables.
///
/// A variable an `@(initial_step)` block or a located event sets holds that
/// value between the events that write it (VAMS-2023 section 5.10), and no
/// path need read it before assigning it, so [`retained_state_refusal`] does
/// not see it. Neither the shooting period map nor a harmonic-balance
/// spectrum carries it: both evaluate the instance with the variable at its
/// declared start, and a gain an `@(initial_step)` sets would give a flat
/// orbit. Event shooting carries it, so PSS dispatches such a circuit there.
fn event_written_state_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga")]
    {
        if !solves_a_periodic_steady_state(analysis) {
            return None;
        }
        for device in circuit.veriloga_devices().iter() {
            let mut names: Vec<&str> = Vec::new();
            for (slot, (name, _)) in device.variables().enumerate() {
                // `$discontinuity` is the runtime's flag to the time step
                // control, not a value of the module's.
                if name.starts_with('$') {
                    continue;
                }
                let base = name.split_once('[').map_or(name, |(base, _)| base);
                if device.discrete_state_value(slot).is_some() && !names.contains(&base) {
                    names.push(base);
                }
            }
            let Some((last, rest)) = names.split_last() else {
                continue;
            };
            let listed = if rest.is_empty() {
                format!(
                    "`{last}` is written by an event, so it holds the value that event gave it \
                     until another writes it"
                )
            } else {
                let rest = rest
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{rest} and `{last}` are written by events, so they hold the values those \
                     events gave them until others write them"
                )
            };
            let instance = device.name.to_string();
            let module = device.model_name().to_owned();
            return Some(
                UnsupportedCapabilityError::new(
                    PERIODIC_VERILOGA,
                    format!(
                        "{} '{instance}' (module '{module}') cannot take part in {}: {listed}, \
                         which {} periodic solution does not carry",
                        CapabilityFamily::VerilogARuntime.label(),
                        analysis.label(),
                        if matches!(analysis, CapabilityAnalysis::Pss) {
                            "native shooting's"
                        } else {
                            "this analysis's"
                        },
                    ),
                )
                .for_analysis_kind(analysis.kind())
                .for_instance(instance)
                .for_module(module),
            );
        }
    }
    let _ = (circuit, analysis);
    None
}

/// The token of [`non_rational_transfer_refusal`].
const NON_RATIONAL_LAPLACE: &str = "analysis.laplace.non_rational";

/// An analysis that needs a source's response anywhere but at `s = jω` and
/// `s = 0` refuses a LAPLACE source with a factor that is not rational in
/// `s`, as QSPICE does: the source has no state-space realization, so it has
/// no response in time, no poles and zeros, and no harmonics to mix.
fn non_rational_transfer_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    use CapabilityAnalysis as A;
    if matches!(
        analysis,
        A::Op | A::Dc | A::Ac | A::Noise | A::Tf | A::Sp | A::Stb | A::Sens | A::Sweep
    ) {
        return None;
    }
    circuit.frequency_responses.iter().find_map(|source| {
        let factor = source.response.non_rational_factor()?;
        let sources = &circuit.behavioral_sources;
        let owner = match source.output {
            crate::circuit::BehavioralOutput::Voltage(index) => {
                &sources.voltage_sources[index].name
            }
            crate::circuit::BehavioralOutput::Current(index) => {
                &sources.current_sources[index].name
            }
        };
        Some(
            UnsupportedCapabilityError::new(
                NON_RATIONAL_LAPLACE,
                format!(
                    "LAPLACE source '{owner}' cannot take part in {}: its factor {factor} is not \
                     rational in s, so the source is known only at s = jω, where AC and noise \
                     analyses evaluate it",
                    analysis.label()
                ),
            )
            .for_analysis_kind(analysis.kind())
            .for_instance(owner.clone()),
        )
    })
}

/// The token of [`nport_time_domain_refusal`].
const NPORT_TIME_DOMAIN: &str = "analysis.nport.time_domain";

/// An N-port in an analysis that needs its time-domain model but runs
/// without it. Frequency-domain analyses read its file or its formulas
/// directly: the small-signal ones, harmonic balance and its multi-tone form,
/// and periodic small-signal analyses, which read them at every sideband of a
/// harmonic-balance carrier or of a shooting orbit projected onto one.
/// Around a switch-event orbit those run the realisation the orbit's own
/// circuit carries. The time-domain ones build the realisation of its
/// rational model, except an envelope, whose harmonic balance would need the
/// model inside it.
fn nport_time_domain_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    use CapabilityAnalysis as A;
    let first = circuit.nports.first()?;
    let reads_network = matches!(
        analysis,
        A::Op
            | A::Dc
            | A::Ac
            | A::Noise
            | A::Tf
            | A::Sp
            | A::Stb
            | A::Sens
            | A::Disto
            | A::Sweep
            | A::Hb
            | A::QuasiPeriodic
            | A::Pac
            | A::Pnoise
            | A::Pxf
            | A::Pstb
    );
    if reads_network {
        return None;
    }
    let (port, reason) = if analysis == A::Envelope {
        (
            first,
            "an envelope would need the block's rational model inside harmonic balance, which \
             RSpice does not build",
        )
    } else {
        (
            circuit
                .nports
                .iter()
                .find(|port| port.time_domain.is_none())?,
            "this run built the block without the rational model a time-domain analysis needs",
        )
    };
    Some(
        UnsupportedCapabilityError::new(
            NPORT_TIME_DOMAIN,
            format!(
                "N-port '{}' cannot take part in {}: {reason}",
                port.name,
                analysis.label()
            ),
        )
        .for_analysis_kind(analysis.kind())
        .for_instance(port.name.clone()),
    )
}

/// The token of [`bit_sequence_refusal`].
const PERIODIC_BIT_SEQUENCE: &str = "analysis.periodic.bit_sequence";

/// A periodic analysis refuses an independent source that plays a changing
/// pseudo-random bit sequence, naming it. The sequence has no tone to lock a
/// period to: it repeats only after `2^n - 1` bits, a period no harmonic
/// basis or shooting interval is built to take.
fn bit_sequence_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    use CapabilityAnalysis as A;
    if !matches!(
        analysis,
        A::Pss | A::Hb | A::Pac | A::Pnoise | A::Pxf | A::Pstb | A::QuasiPeriodic
    ) {
        return None;
    }
    let voltage = &circuit.voltage_sources;
    let current = &circuit.current_sources;
    voltage
        .names
        .iter()
        .zip(&voltage.source_specs)
        .chain(current.names.iter().zip(&current.source_specs))
        .find_map(|(name, spec)| {
            let prbs = spec.as_ref()?.prbs()?;
            if prbs.is_constant() {
                return None;
            }
            Some(
                UnsupportedCapabilityError::new(
                    PERIODIC_BIT_SEQUENCE,
                    format!(
                        "Source '{name}' plays a pseudo-random bit sequence, which has no \
                         tone for a {} to lock to; simulate it with a transient analysis \
                         instead",
                        analysis.label()
                    ),
                )
                .for_analysis_kind(analysis.kind())
                .for_instance(name.clone()),
            )
        })
}

/// The token of [`simprobe_refusal`].
#[cfg(feature = "veriloga")]
const PERIODIC_SIMPROBE: &str = "analysis.periodic.simprobe";

/// A periodic or envelope analysis refuses a module that reads another
/// instance with `$simprobe`: the call returns the value of the point before,
/// and a periodic solution holds a whole period at once.
pub(in crate::engine) fn simprobe_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
) -> Option<UnsupportedCapabilityError> {
    #[cfg(feature = "veriloga")]
    if solves_a_periodic_steady_state(analysis)
        && let Some(probe) = circuit.simprobes().first()
    {
        return Some(
            UnsupportedCapabilityError::new(
                PERIODIC_SIMPROBE,
                format!(
                    "{}: {} cannot run a module that reads another instance, because the value \
                     it reads is that of the point before and a periodic solution has no such \
                     point. Run a transient analysis that lasts until the circuit has settled \
                     instead",
                    probe.call,
                    analysis.label()
                ),
            )
            .for_analysis_kind(analysis.kind()),
        );
    }
    let _ = (circuit, analysis);
    None
}

/// The order the gate checks families in: the author's own constructs before
/// what elaboration inserted for them. A mixed module's built-in converters
/// are XSPICE event models the deck never names, so a refusal that reached
/// one of them first would name `__rspice_auto_dac_3` where the author wrote
/// `x1`; the mixed host is checked first, and the native devices last.
const REFUSAL_ORDER: [CapabilityFamily; 7] = [
    CapabilityFamily::VerilogAmsMixed,
    CapabilityFamily::RealNumber,
    CapabilityFamily::VerilogAGenerated,
    CapabilityFamily::VerilogARuntime,
    CapabilityFamily::XspiceEvent,
    CapabilityFamily::XspiceAnalog,
    CapabilityFamily::SpiceNative,
];

impl Engine {
    /// The dispatch gate every analysis asks before solver work.
    ///
    /// A `$simprobe` refuses every periodic analysis first; see
    /// [`simprobe_refusal`]. So does a Verilog-A variable retained between
    /// accepted points; see [`retained_state_refusal`]. A LAPLACE
    /// source known only at `s = jω` refuses every analysis that needs more;
    /// see [`non_rational_transfer_refusal`]. A source playing a changing bit
    /// sequence refuses every periodic analysis; see
    /// [`bit_sequence_refusal`]. Then families
    /// are checked in [`REFUSAL_ORDER`], and the first failing cell decides the
    /// refusal. A refusal always records the analysis kind, and the instance
    /// and module it declined.
    pub(in crate::engine) fn ensure_analysis_capability(
        circuit: &CircuitData,
        analysis: CapabilityAnalysis,
    ) -> Result<(), SimulationError> {
        Self::ensure_capability_on_carrier(circuit, analysis, None, None)
    }

    /// A study authorizes just its named Verilog-A transfer. All unrelated
    /// device, source and mixed-host restrictions remain in force.
    #[cfg(feature = "veriloga")]
    pub(in crate::engine) fn ensure_pz_study_capability(
        circuit: &CircuitData,
        operator: &'static str,
    ) -> Result<(), SimulationError> {
        Self::ensure_capability_on_carrier(circuit, CapabilityAnalysis::Pz, None, Some(operator))
    }

    /// A held-state linearization cannot prove stationarity from an initial
    /// condition. Exact resumed PZ therefore retains its structural exclusions.
    pub(in crate::engine) fn ensure_resumed_pz_capability(
        circuit: &CircuitData,
    ) -> Result<(), SimulationError> {
        if let Some(refusal) =
            rational_descriptor_refusal(circuit, CapabilityAnalysis::Pz, |_| false)
        {
            return Err(refusal.into());
        }
        Ok(())
    }

    /// [`Self::ensure_analysis_capability`] for a periodic small-signal
    /// analysis, which takes what its carrier takes.
    pub(in crate::engine) fn ensure_carrier_analysis_capability(
        circuit: &CircuitData,
        analysis: CapabilityAnalysis,
        carrier: PeriodicCarrier,
    ) -> Result<(), SimulationError> {
        Self::ensure_capability_on_carrier(circuit, analysis, Some(carrier), None)
    }

    /// The gate itself. Without a carrier, a cell that depends on one admits
    /// nothing it restricts. No check evaluates a device, so a query asked
    /// where no model is evaluated (the browser's UI thread among others)
    /// links no model's stamp.
    fn ensure_capability_on_carrier(
        circuit: &CircuitData,
        analysis: CapabilityAnalysis,
        carrier: Option<PeriodicCarrier>,
        study_operator: Option<&'static str>,
    ) -> Result<(), SimulationError> {
        if let Some(refusal) = simprobe_refusal(circuit, analysis)
            .or_else(|| retained_state_refusal(circuit, analysis))
            .or_else(|| non_rational_transfer_refusal(circuit, analysis))
            .or_else(|| nport_time_domain_refusal(circuit, analysis))
            .or_else(|| bit_sequence_refusal(circuit, analysis))
        {
            return Err(refusal.into());
        }
        for family in REFUSAL_ORDER {
            #[cfg(feature = "veriloga")]
            if analysis == CapabilityAnalysis::Hb && linked_hdl_family(circuit, family) {
                continue;
            }
            match capability_cell(family, analysis) {
                CellSupport::Supported { .. } => {}
                CellSupport::Restricted { gate, .. } => match gate {
                    // Answered by the analysis's own device-contract queries and
                    // native checks, which keep their tokens; and by the
                    // transient-noise render plan at install.
                    InstanceGate::PeriodicContracts
                    | InstanceGate::NativeDeviceChecks
                    | InstanceGate::TransientNoiseRenderable => {}
                    InstanceGate::RationalDescriptor => {
                        if let Some(refusal) =
                            rational_descriptor_refusal(circuit, analysis, |operator| {
                                analysis == CapabilityAnalysis::Pz
                                    && (operator == "idtmod" || Some(operator) == study_operator)
                            })
                        {
                            return Err(refusal.into());
                        }
                    }
                    InstanceGate::HbAdmissibleVerilogA => {
                        if let Some(refusal) = hb_admission_refusal(circuit, family, analysis) {
                            return Err(refusal.into());
                        }
                    }
                    InstanceGate::PssAdmissibleVerilogA => {
                        if let Some(refusal) = pss_veriloga_refusal(circuit, analysis) {
                            return Err(refusal.into());
                        }
                    }
                    InstanceGate::CarrierAdmitsVerilogA => {
                        let refusal = match carrier {
                            Some(PeriodicCarrier::HarmonicBalance) => {
                                hb_admission_refusal(circuit, family, analysis)
                            }
                            // A shooting orbit carries the generated models
                            // shooting takes, which are those harmonic
                            // balance takes.
                            Some(PeriodicCarrier::Shooting)
                                if family == CapabilityFamily::VerilogAGenerated =>
                            {
                                hb_admission_refusal(circuit, family, analysis)
                            }
                            // A runtime module rides a shooting orbit when
                            // the period map carried its state and harmonic
                            // balance's samples linearize it.
                            Some(PeriodicCarrier::Shooting) => {
                                pss_veriloga_refusal(circuit, analysis)
                                    .or_else(|| hb_admission_refusal(circuit, family, analysis))
                            }
                            None => carrier_refusal(circuit, family, analysis),
                        };
                        if let Some(refusal) = refusal {
                            return Err(refusal.into());
                        }
                    }
                },
                CellSupport::Refused { token, reason } => {
                    let Some((instance, module)) = first_instance(circuit, family) else {
                        continue;
                    };
                    let module_text = module
                        .as_deref()
                        .map(|module| format!(" (module '{module}')"))
                        .unwrap_or_default();
                    let mut refusal = UnsupportedCapabilityError::new(
                        token,
                        format!(
                            "{} '{instance}'{module_text} cannot take part in {}: {reason}",
                            family.label(),
                            analysis.label(),
                        ),
                    )
                    .for_analysis_kind(analysis.kind())
                    .for_instance(instance);
                    if let Some(module) = module {
                        refusal = refusal.for_module(module);
                    }
                    return Err(refusal.into());
                }
            }
        }
        // Asked after the operator gates, which name the event that writes
        // the variable along with the variables they refuse.
        if let Some(refusal) = event_written_state_refusal(circuit, analysis) {
            return Err(refusal.into());
        }
        Ok(())
    }
}

/// Whether native shooting refuses a runtime Verilog-A module of `circuit`
/// for state its period map does not carry: an event operator, `$abstime`,
/// a variable kept between time points or written by an event, `idt`, a
/// `ddt` it does not contribute as a charge or a flux, or a voltage
/// contribution that stores no flux. Event shooting carries that state
/// through the transient itself.
pub(in crate::engine) fn native_shooting_refuses_runtime_veriloga(circuit: &CircuitData) -> bool {
    pss_veriloga_refusal(circuit, CapabilityAnalysis::Pss).is_some()
        || retained_state_refusal(circuit, CapabilityAnalysis::Pss).is_some()
        || event_written_state_refusal(circuit, CapabilityAnalysis::Pss).is_some()
}

/// The runtime Verilog-A instance native shooting refuses first, for
/// [`native_shooting_refuses_runtime_veriloga`]'s reasons, where its refusal
/// names one.
pub(in crate::engine) fn native_shooting_refused_veriloga(circuit: &CircuitData) -> Option<String> {
    pss_veriloga_refusal(circuit, CapabilityAnalysis::Pss)
        .or_else(|| retained_state_refusal(circuit, CapabilityAnalysis::Pss))
        .or_else(|| event_written_state_refusal(circuit, CapabilityAnalysis::Pss))
        .and_then(|refusal| refusal.instance)
}

/// A periodic solve restores and replays an accepted state in private.
/// Effects visible outside the circuit and absolute time reads cannot be
/// replayed. The linked scheduler runs at the finest participant precision.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn mixed_periodic_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
    period: crate::Value,
) -> Option<UnsupportedCapabilityError> {
    mixed_replay_refusal(circuit, analysis, Some(period))
}

/// Source discovery precedes the PSS configuration. Check the entire
/// scheduler contract then, leaving only the grid check for the bound period.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn mixed_replay_refusal(
    circuit: &CircuitData,
    analysis: CapabilityAnalysis,
    period: Option<crate::Value>,
) -> Option<UnsupportedCapabilityError> {
    let hosts = &circuit.mixed_signal_hosts;
    let finest = hosts
        .iter()
        .min_by_key(|host| host.digital_plan().timing.precision_exponent)?;
    let off_grid = period.is_some_and(|period| {
        !matches!(
            finest
                .time_resolution()
                .coincident_tick(period, 32.0 * f64::EPSILON * period),
            Some(1..)
        )
    });
    let external = !linked_hdl_family(circuit, CapabilityFamily::XspiceEvent);
    for host in hosts {
        let Some(reason) = host
            .periodic_blocker()
            .or_else(|| {
                if analysis == CapabilityAnalysis::Hb {
                    host.hb_blocker()
                } else {
                    None
                }
            })
            .or_else(|| {
                external.then_some("an external process or converter keeps its own event history")
            })
            .or_else(|| {
                off_grid
                    .then_some("the period must be a positive integer number of linked HDL ticks")
            })
        else {
            continue;
        };
        let instance = host.instance_name();
        let module = host.analog_device().model_name();
        return Some(UnsupportedCapabilityError::new(
            DISCRETE_STATE,
            format!("{} cannot replay mixed Verilog-AMS instance '{instance}' (module '{module}') because {reason}. Run a transient analysis instead.", analysis.label()),
        ).for_analysis_kind(analysis.kind()).for_instance(instance).for_module(module));
    }
    None
}

/// Native shooting's refusal of a runtime Verilog-A operator whose history
/// event shooting does not carry either (a `laplace_*` or `zi_*` filter,
/// `absdelay`), naming the operator where the module wrote it.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn event_shooting_operator_refusal(
    circuit: &CircuitData,
) -> Option<UnsupportedCapabilityError> {
    for device in circuit.veriloga_devices().iter().chain(
        circuit
            .mixed_signal_hosts
            .iter()
            .map(|host| host.analog_device()),
    ) {
        let inventory = device.analog_operator_inventory();
        let Some(operator) = ["laplace_*", "zi_*", "absdelay"]
            .into_iter()
            .find(|operator| inventory.contains(operator))
        else {
            continue;
        };
        let analysis = CapabilityAnalysis::Pss;
        let instance = device.name.to_string();
        let module = device.model_name().to_owned();
        return Some(
            UnsupportedCapabilityError::new(
                PSS_VERILOGA_OPERATOR,
                format!(
                    "PSS cannot yet find a steady state with Verilog-A instance '{instance}' \
                     (module '{module}') in the circuit: it uses {}, whose history PSS does not \
                     carry from one period to the next. Run a transient analysis long enough to \
                     settle instead.",
                    written_operator(device, operator)
                ),
            )
            .for_analysis_kind(analysis.kind())
            .for_instance(instance)
            .for_module(module),
        );
    }
    None
}

/// The PSS capability gate as event shooting answers it: every family keeps
/// native shooting's cell and token except the runtime Verilog-A modules,
/// whose state event shooting reads from the transient's own image and
/// whose admission it answers itself.
pub(in crate::engine) fn event_shooting_capability_refusal(
    circuit: &CircuitData,
) -> Option<UnsupportedCapabilityError> {
    let analysis = CapabilityAnalysis::Pss;
    if let Some(refusal) = non_rational_transfer_refusal(circuit, analysis) {
        return Some(refusal);
    }
    for family in REFUSAL_ORDER {
        if family == CapabilityFamily::VerilogARuntime {
            continue;
        }
        // Real nets wholly inside the linked HDL host are checkpointed with
        // all drivers. A separate XSPICE real-valued network is not.
        #[cfg(feature = "veriloga")]
        if linked_hdl_family(circuit, family) {
            continue;
        }
        let refusal = match capability_cell(family, analysis) {
            CellSupport::Supported { .. } => None,
            CellSupport::Restricted { gate, .. } => match gate {
                InstanceGate::RationalDescriptor => {
                    rational_descriptor_refusal(circuit, analysis, |_| false)
                }
                InstanceGate::HbAdmissibleVerilogA | InstanceGate::CarrierAdmitsVerilogA => {
                    hb_admission_refusal(circuit, family, analysis)
                }
                InstanceGate::PssAdmissibleVerilogA => pss_veriloga_refusal(circuit, analysis),
                InstanceGate::PeriodicContracts
                | InstanceGate::NativeDeviceChecks
                | InstanceGate::TransientNoiseRenderable => None,
            },
            CellSupport::Refused { token, reason } => {
                first_instance(circuit, family).map(|(instance, module)| {
                    let module_text = module
                        .as_deref()
                        .map(|module| format!(" (module '{module}')"))
                        .unwrap_or_default();
                    let refusal = UnsupportedCapabilityError::new(
                        token,
                        format!(
                            "{} '{instance}'{module_text} cannot take part in {}: {reason}",
                            family.label(),
                            analysis.label(),
                        ),
                    )
                    .for_analysis_kind(analysis.kind())
                    .for_instance(instance);
                    match module {
                        Some(module) => refusal.for_module(module),
                        None => refusal,
                    }
                })
            }
        };
        if refusal.is_some() {
            return refusal;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether text names a roadmap item (a `P`, a digit, a dot and a digit)
    /// or a lane (an `L` and a digit after a space or a parenthesis), which
    /// user-facing text must never do.
    fn names_a_plan_item(text: &str) -> bool {
        let bytes = text.as_bytes();
        let item = bytes.windows(4).any(|window| {
            window[0] == b'P'
                && window[1].is_ascii_digit()
                && window[2] == b'.'
                && window[3].is_ascii_digit()
        });
        let lane = bytes.windows(3).any(|window| {
            matches!(window[0], b'(' | b' ') && window[1] == b'L' && window[2].is_ascii_digit()
        });
        item || lane || text.contains("planned")
    }

    #[test]
    fn every_cell_is_decided_and_refusals_give_a_reason() {
        let cells = capability_matrix().collect::<Vec<_>>();
        assert_eq!(
            cells.len(),
            CapabilityFamily::ALL.len() * CapabilityAnalysis::ALL.len()
        );
        for (family, analysis, cell) in cells {
            match cell {
                CellSupport::Supported { evidence } => assert!(
                    !evidence.is_empty(),
                    "{family:?} × {analysis:?} claims support without evidence"
                ),
                CellSupport::Restricted {
                    token,
                    condition,
                    evidence,
                    ..
                } => {
                    assert!(token.starts_with("analysis."), "{family:?} × {analysis:?}");
                    assert!(!condition.is_empty(), "{family:?} × {analysis:?}");
                    assert!(!evidence.is_empty(), "{family:?} × {analysis:?}");
                    assert!(
                        !names_a_plan_item(condition),
                        "{family:?} × {analysis:?}: a person reads the condition: {condition}"
                    );
                }
                CellSupport::Refused { token, reason } => {
                    assert!(token.starts_with("analysis."), "{family:?} × {analysis:?}");
                    assert!(!reason.is_empty());
                    assert!(
                        !names_a_plan_item(reason),
                        "{family:?} × {analysis:?}: a person reads the reason: {reason}"
                    );
                }
            }
        }
        for family in CapabilityFamily::ALL {
            assert!(
                matches!(
                    capability_cell(family, CapabilityAnalysis::Op),
                    CellSupport::Supported { .. }
                ),
                "every family has an operating point"
            );
        }
    }

    /// Every evidence path names a test file and a function in it that exists,
    /// so a claim cannot outlive the test it cites.
    #[test]
    fn every_cited_evidence_test_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut cited = std::collections::BTreeSet::new();
        for (_, _, cell) in capability_matrix() {
            let evidence = match cell {
                CellSupport::Supported { evidence } | CellSupport::Restricted { evidence, .. } => {
                    evidence
                }
                CellSupport::Refused { .. } => &[][..],
            };
            cited.extend(evidence.iter().copied());
        }
        for path in cited {
            let (file, function) = path
                .split_once("::")
                .unwrap_or_else(|| panic!("evidence '{path}' is not <file>::<fn>"));
            assert!(
                file.starts_with("tests/") && file.ends_with(".rs"),
                "evidence '{path}' is not an integration test"
            );
            let source = std::fs::read_to_string(root.join(file))
                .unwrap_or_else(|error| panic!("evidence file '{file}' is unreadable: {error}"));
            assert!(
                source.contains(&format!("fn {function}(")),
                "evidence '{path}' names no function in {file}"
            );
        }
    }

    #[test]
    fn kinds_and_tags_are_distinct() {
        let tags = CapabilityAnalysis::ALL
            .iter()
            .map(|analysis| analysis.tag())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(tags.len(), CapabilityAnalysis::ALL.len());
        assert_eq!(CapabilityAnalysis::TranNoise.kind(), AnalysisKind::Tran);
        assert_eq!(CapabilityAnalysis::Sweep.kind(), AnalysisKind::MonteCarlo);
        assert_eq!(CapabilityAnalysis::QuasiPeriodic.kind(), AnalysisKind::Qpss);
        let mut order = REFUSAL_ORDER.map(CapabilityFamily::tag);
        let mut all = CapabilityFamily::ALL.map(CapabilityFamily::tag);
        order.sort_unstable();
        all.sort_unstable();
        assert_eq!(order, all, "the gate checks every family exactly once");
    }
}
