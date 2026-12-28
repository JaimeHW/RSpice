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
//! bridge. Each takes its rails from its DPWR and DGND ports, or, for
//! Xyce's deprecated Y-device form, from the VLO, VHI and VREF of its DIG
//! card where the line names no rail node.
//!
//! - **xyce_d_buffer** / **xyce_d_inverter** - Buffer and inverter
//! - **xyce_d_and** / **xyce_d_nand** - AND/NAND gates
//! - **xyce_d_or** / **xyce_d_nor** - OR/NOR gates
//! - **xyce_d_xor** / **xyce_d_xnor** - XOR/XNOR gates
//! - **xyce_d_add** - Full adder
//! - **xyce_d_dff** / **xyce_d_jkff** / **xyce_d_tff** - Flip-flops
//! - **xyce_d_dlatch** - D latch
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

use crate::Value;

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
/// PSpice's digital/analog interface devices, the N and O lines.
mod pspice_interface;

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
mod microstrip;
mod tlines;

// XSPICE debug/example models
mod debug;

// Digital primitives
mod digital;

/// Interpolate or extrapolate a line through two finite table entries.
/// Only identical controls are a zero-width segment. At a knot use the
/// stored value directly, even when the other endpoint is much larger.
fn interpolate_segment((x0, y0): (Value, Value), (x1, y1): (Value, Value), x: Value) -> Value {
    if x == x0 || x0 == x1 {
        return y0;
    }
    if x == x1 || y0 == y1 {
        return y1;
    }
    let fraction = (x - x0) / (x1 - x0);
    let value = y0 + fraction * (y1 - y0);
    if fraction.is_normal() && fraction != 1.0 && value.is_finite() {
        return value;
    }

    // A difference can overflow, or a fraction underflow or round to
    // one, while the answer is representable. Work from the nearer knot
    // and keep the exponents through the product and division.
    use crate::numerics::scaled_product::ScaledProduct;
    let difference = |a, b: Value| {
        ScaledProduct::ONE
            .multiply(a)
            .add_scaled(ScaledProduct::ONE.multiply(-b))
    };
    let (near, base) = if (x - x0).abs() <= (x - x1).abs() {
        (x0, y0)
    } else {
        (x1, y1)
    };
    difference(x, near)
        .multiply_scaled(difference(y1, y0))
        .divide(difference(x1, x0))
        .plus(base)
}

/// The models whose instances are always built as native elements.
pub(super) fn declarations() -> Vec<super::CodeModelDeclaration> {
    vec![
        analog::gain(),
        analog::summer(),
        analog::mult(),
        analog::divide(),
        analog::divide().under("divider"),
        analog::limit(),
        analog::climit(),
        analog::hyst(),
        analog::int(),
        analog::int().under("integrator"),
        analog::d_dt(),
        analog::d_dt().under("differentiator"),
        lookup::pwl(),
        lookup::pwlts(),
        spice2poly::spice2poly(),
        spice2poly::spice2poly().under("icm_spice2poly"),
        transfer::s_xfer(),
        microstrip::mlin(),
        microstrip::cpmlin(),
        microstrip::msopen(),
        xtradev::potentiometer(),
        xtradev::aswitch(),
        xtradev::pswitch(),
        xtradev::sidiode(),
        xtradev::zener(),
        xtradev::memristor(),
        xtradev::cmeter(),
        xtradev::lmeter(),
        xtradev::lcouple(),
        xtradev::ilimit(),
    ]
}

// Re-export the models the simulator evaluates
pub use analog::{AnalogDelayLine, AnalogOneShot, AnalogStateReturn, SlewRateFollower};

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

pub use digital_output::{XyceDAdd, XyceDGate, XyceDSequential, XyceDTff};
pub(crate) use pspice_interface::{PspiceDInput, PspiceDOutput};

pub use digital::{
    DFlipFlop, DLatch, DigitalAnd, DigitalBuffer, DigitalFrequencyDivider,
    DigitalGenericLookupTable, DigitalInverter, DigitalLookupTable, DigitalNand, DigitalNor,
    DigitalOpenCollector, DigitalOpenEmitter, DigitalOr, DigitalOscillator, DigitalPulldown,
    DigitalPullup, DigitalPwmOscillator, DigitalRam, DigitalSource, DigitalStateMachine,
    DigitalTristate, DigitalXnor, DigitalXor, JkFlipFlop, NumericallyControlledOscillator,
    SrFlipFlop, SrLatch, TFlipFlop,
};

pub(crate) use digital::DigitalVcdSource;
pub(crate) use digital::PspiceDigitalStimulus;
#[doc(hidden)]
pub use digital::{vcd_source_digest, vcd_source_file};

pub(crate) use file_source::file_source_table;
pub use file_source::{FileSource, FileSourceAlias};

pub use table::{Table2D, Table3D};

pub use multi_input::MultiInputPwl;

pub use transfer::Xfer;

pub use waveform::{SineOscillator, SquareOscillator, TriangleOscillator};

pub use tlines::{CoupledTransmissionLine, GenericTransmissionLine};

#[doc(hidden)]
pub use xtradev::{
    CapacitorAlias, CapacitorIc, Core, InductorAlias, InductorIc, SeeGenerator, SeeGeneratorAlias,
};

pub use xtraevt::{DigitalToReal, RealDelay, RealGain, RealToVoltage, RealToVoltageAlias};
pub(crate) use xtraevt::{RealBoundaryToVoltage, VoltageToReal};

pub use debug::PrintParamTypes;
