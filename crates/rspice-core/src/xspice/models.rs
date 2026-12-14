//! Built-in XSPICE Code Models
//!
//! Provides a comprehensive library of analog and digital code models.
//!
//! The inventory below is grouped for reading. The authoritative list is
//! `crate::codemodels::BUILTIN_MODEL_NAMES`,
//! and each model's own `description()` is what the registry reports; names
//! joined by `/` are aliases for one model.
//!
//! # Analog Models
//!
//! - **gain** - Voltage gain block
//! - **summer** - Analog summer
//! - **mult** - Analog multiplier  
//! - **divider** / **divide** - Analog divider
//! - **pwl** - Piecewise-linear controlled source
//! - **pwlts** - Piecewise-linear time-series source
//! - **filesource** / **file_source** - Analog vector stimulus from file
//! - **table2d** / **table3d** - File-backed multidimensional lookup tables
//! - **multi_input_pwl** - Multi-input piecewise-linear analog gate
//! - **spice2poly** / **icm_spice2poly** - SPICE2-compatible polynomial controlled source
//! - **xfer** - AC table transfer function
//! - **s_xfer** - s-domain transfer function
//! - **sine** - Controlled sine-wave oscillator
//! - **square** - Controlled square-wave oscillator
//! - **triangle** - Controlled triangle-wave oscillator
//! - **limit** - Limiter with clipping
//! - **climit** - Controlled limiter
//! - **hyst** - Hysteresis block
//! - **delay** - Analog delay line
//! - **astate** - Analog state return
//! - **oneshot** - Analog one-shot pulse generator
//! - **integrator** / **int** - Continuous-time integrator
//! - **differentiator** / **d_dt** - Continuous-time differentiator
//! - **slew** - Slew-rate limited follower
//! - **aswitch** - Analog switch
//! - **pswitch** - PSPICE-compatible analog switch
//! - **s_h** - Sample and hold
//! - **capacitor** / **capacitoric** - Capacitor with optional initial condition
//! - **inductor** / **inductoric** - Inductor with optional initial condition
//! - **sidiode** - Simple XSPICE diode
//! - **zener** - XSPICE Zener diode
//! - **memristor** - Threshold memristive device
//! - **core** - Magnetic core
//! - **cmeter** / **lmeter** - Topology-measuring C/L meters
//! - **lcouple** - Inductive winding/core coupling
//! - **ilimit** - Current-limited analog output driver
//! - **seegen** / **seegenerator** - Single-event-effect current generator
//! - **potentiometer** - Three-terminal analog potentiometer
//! - **tline** - Generic transmission line
//! - **cpline** - Coupled transmission line
//! - **mlin** - Microstrip transmission line
//! - **cpmlin** - Coupled microstrip transmission line
//! - **msopen** - Microstrip open-end admittance
//!
//! # A/D and D/A Bridges
//!
//! - **adc_bridge** - Analog to digital converter
//! - **dac_bridge** - Digital to analog converter
//! - **bidi_bridge** - Bidirectional analog/digital node bridge
//! - **adc** - Multi-bit analog-to-digital converter
//! - **dac** - Multi-bit digital-to-analog converter
//!
//! # Digital Models
//!
//! - **d_source** - Digital stimulus from file
//! - **d_inverter** - Inverter gate
//! - **d_buffer** - Buffer gate
//! - **d_and** / **d_nand** - AND/NAND gates
//! - **d_or** / **d_nor** - OR/NOR gates
//! - **d_xor** / **d_xnor** - XOR/XNOR gates
//! - **d_tristate** - Tri-state buffer
//! - **d_open_c** - Open-collector digital buffer
//! - **d_open_e** - Open-emitter digital buffer
//! - **d_pullup** / **d_pulldown** - Pull resistors
//! - **d_lut** / **d_genlut** - Digital lookup tables
//! - **d_fdiv** - Digital frequency divider
//! - **d_osc** / **d_pwm** - Controlled digital oscillators
//! - **nco** - MIDI numerically controlled oscillator
//! - **d_process** - External digital process co-simulation
//! - **d_cosim** - External irreversible digital co-simulation
//! - **d_dff** - D flip-flop
//! - **d_jkff** - JK flip-flop
//! - **d_tff** - T flip-flop
//! - **d_srff** - SR flip-flop
//! - **d_dlatch** - D latch
//! - **d_srlatch** - SR latch
//! - **d_state** - State machine
//! - **d_ram** - Random access memory
//!
//! # Xyce DIG-Compatible Models
//!
//! Xyce's `DIG` primitives drive their outputs through state-dependent
//! rail resistances rather than ideal digital nodes, so these models stamp
//! a finite-impedance analog output directly instead of relying on a DAC
//! bridge. The `xyce_legacy_*` names are the Y-device form, which does not
//! expose power-rail terminals.
//!
//! - **xyce_d_buffer** / **xyce_d_inverter** - Buffer and inverter
//! - **xyce_d_and** / **xyce_d_nand** - AND/NAND gates
//! - **xyce_d_or** / **xyce_d_nor** - OR/NOR gates
//! - **xyce_d_xor** / **xyce_d_xnor** - XOR/XNOR gates
//! - **xyce_d_add** - Full adder
//! - **xyce_d_dff** / **xyce_d_jkff** / **xyce_d_tff** - Flip-flops
//! - **xyce_d_dlatch** - D latch
//! - **xyce_legacy_d_inverter** - Legacy Y-device inverter
//! - **xyce_legacy_d_and** / **xyce_legacy_d_nand** - Legacy Y-device AND/NAND
//! - **xyce_legacy_d_or** / **xyce_legacy_d_nor** - Legacy Y-device OR/NOR
//! - **xyce_legacy_d_xor** / **xyce_legacy_d_xnor** - Legacy Y-device XOR/XNOR
//! - **xyce_legacy_d_dff** - Legacy Y-device D flip-flop
//!
//! # Real Event Models
//!
//! - **d_to_real** - Digital to real-valued event converter
//! - **real_gain** - Real-valued event gain
//! - **real_delay** - Clocked real-valued event delay
//! - **real_to_v** / **r_to_v** - Real-valued event to analog converter
//! - **v_to_real** - Analog input sampled into a real-valued event
//!
//! The last is RSpice's own; ngspice 46 ships the other four and no observer.
//!
//! # Debug/Example Models
//!
//! - **print_param_types** - ngspice example parameter-channel model

// Analog behavioral blocks
mod analog;

// A/D and D/A bridges
mod bridges;

// Multi-bit A/D and D/A converters
mod converters;

// The connect-rule converters: one law for every built-in boundary
#[cfg(feature = "veriloga")]
mod connect_bridges;

// The real-valued connect-rule converters
#[cfg(feature = "veriloga")]
mod connect_real;

// Xyce-compatible analog digital output devices
mod digital_output;

// Lookup-table analog sources
mod lookup;

// File-backed analog vector source
mod file_source;

// File-backed multidimensional lookup tables
mod table;

// Multi-input analog sources
mod multi_input;

// SPICE2-compatible polynomial source
mod spice2poly;

// Frequency-domain transfer functions
mod transfer;

// Controlled waveform oscillators
mod waveform;

// XSPICE xtradev devices
mod xtradev;

// XSPICE xtraevt event models
mod xtraevt;

// XSPICE transmission-line models
mod tlines;

// XSPICE debug/example models
mod debug;

// Digital primitives
mod digital;

// Re-export all models
pub use analog::{
    AnalogDelayLine, AnalogOneShot, AnalogStateReturn, ControlledLimiter, Differentiator,
    DifferentiatorAlias, DivideAlias, Divider, Gain, HysteresisBlock, Integrator, IntegratorAlias,
    Limiter, Multiplier, SampleHold, SlewRateFollower, Summer,
};

#[cfg(feature = "veriloga")]
pub(crate) use bridges::OFFICIAL_BRIDGE_TIMING_MIN;
pub use bridges::{AdcBridge, BidiBridge, DacBridge};
#[doc(hidden)]
pub use bridges::{TrackingAdcBridge, TrackingDacBridge, connect_rule_parameter};
#[cfg(feature = "veriloga")]
#[doc(hidden)]
pub use connect_bridges::{ConnectAdc, ConnectBidi, ConnectDac};
#[cfg(feature = "veriloga")]
#[doc(hidden)]
pub use connect_real::{ConnectE2r, ConnectR2e, ConnectRbidir};
pub use converters::{MultiBitAdc, MultiBitDac};

pub use digital_output::{
    XyceDAdd, XyceDGate, XyceDLegacyDff, XyceDLegacyGate, XyceDSequential, XyceDTff,
};

pub use digital::{
    DFlipFlop, DLatch, DigitalAnd, DigitalBuffer, DigitalCosim, DigitalFrequencyDivider,
    DigitalGenericLookupTable, DigitalInverter, DigitalLookupTable, DigitalNand, DigitalNor,
    DigitalOpenCollector, DigitalOpenEmitter, DigitalOr, DigitalOscillator, DigitalProcess,
    DigitalPulldown, DigitalPullup, DigitalPwmOscillator, DigitalRam, DigitalSource,
    DigitalStateMachine, DigitalTristate, DigitalXnor, DigitalXor, JkFlipFlop,
    NumericallyControlledOscillator, SrFlipFlop, SrLatch, TFlipFlop,
};

pub(crate) use digital::DigitalVcdSource;
pub(crate) use digital::PspiceDigitalStimulus;
#[doc(hidden)]
pub use digital::unhosted_cosim_refusal;
#[doc(hidden)]
pub use digital::{vcd_source_digest, vcd_source_file};

pub use lookup::{PiecewiseLinear, PiecewiseLinearTimeSeries};

pub use file_source::{FileSource, FileSourceAlias};

pub use table::{Table2D, Table3D};

pub use multi_input::MultiInputPwl;

pub use spice2poly::{IcmSpice2Poly, Spice2Poly};

pub use transfer::{SXfer, Xfer};

pub use waveform::{SineOscillator, SquareOscillator, TriangleOscillator};

pub use tlines::{
    CoupledMicrostripLine, CoupledTransmissionLine, GenericTransmissionLine, MicrostripLine,
    MicrostripOpenEnd,
};

#[doc(hidden)]
pub use xtradev::XTRADEV_METER_MEASURED_VALUE_PARAM;
pub use xtradev::{
    AnalogSwitch, CapacitanceMeter, CapacitorAlias, CapacitorIc, Core, Ilimit, InductanceMeter,
    InductorAlias, InductorIc, LcCouple, Memristor, Potentiometer, Pswitch, SeeGenerator,
    SeeGeneratorAlias, Sidiode, Zener,
};

pub use xtraevt::{DigitalToReal, RealDelay, RealGain, RealToVoltage, RealToVoltageAlias};
pub(crate) use xtraevt::{RealBoundaryToVoltage, VoltageToReal};

pub use debug::PrintParamTypes;
