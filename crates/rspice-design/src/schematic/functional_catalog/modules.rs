//! The parts whose circuit is a shipped Verilog-A module rather than a
//! subcircuit. Each parameter is spelled, and defaults to, what the module's
//! source declares.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::{
    ComponentCategory, FunctionalBlock, FunctionalParameter, FunctionalPartDescriptor,
    FunctionalPin, In, InOut, Out, logic_pin, number, pin,
};

/// The four channels and their common terminal pass a signal either way; the
/// address and the enable read a logic level.
const ANALOG_MUX_PINS: &[FunctionalPin] = &[
    pin("S0", InOut),
    pin("S1", InOut),
    pin("S2", InOut),
    pin("S3", InOut),
    logic_pin("A0", In),
    logic_pin("A1", In),
    logic_pin("EN", In),
    pin("D", InOut),
];

/// The channels in address order down the left edge, the common terminal
/// level with their middle, and the controls along the lower edge.
const ANALOG_MUX_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 100,
    height: 120,
    pins: &[
        (SymbolPinSide::Left, -50, -40),
        (SymbolPinSide::Left, -50, -20),
        (SymbolPinSide::Left, -50, 0),
        (SymbolPinSide::Left, -50, 20),
        (SymbolPinSide::Bottom, -20, 60),
        (SymbolPinSide::Bottom, 0, 60),
        (SymbolPinSide::Bottom, 20, 60),
        (SymbolPinSide::Right, 50, -10),
    ],
};

/// A 5 V CMOS multiplexer.
const ANALOG_MUX_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "ron",
        "On resistance",
        "Ω",
        "100",
        "Resistance of a closed switch.",
    ),
    number(
        "roff",
        "Off resistance",
        "Ω",
        "1G",
        "Resistance of an open switch, which must be above the on resistance.",
    ),
    number(
        "vth",
        "Logic threshold",
        "V",
        "2.5",
        "A0, A1 and EN read high above this level.",
    ),
    number(
        "ton",
        "Turn-on delay",
        "s",
        "40n",
        "Time from a change of A0, A1 or EN until a switch starts to close.",
    ),
    number(
        "toff",
        "Turn-off delay",
        "s",
        "20n",
        "Time from a change of A0, A1 or EN until a switch starts to open. While the turn-on delay is longer than this and the switching time together, one channel opens before the next closes.",
    ),
    number(
        "tr",
        "Switching time",
        "s",
        "5n",
        "Time a switch takes to open or close.",
    ),
];

pub(super) const ANALOG_MUX: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.analog_mux",
    display_name: "Analog Multiplexer",
    subcircuit: "RSPICE_FN_ANALOG_MUX",
    pins: ANALOG_MUX_PINS,
    symbol_asset: "behavioral_analog_mux.svg",
    block: Some(ANALOG_MUX_BLOCK),
    keywords: &[
        "analog multiplexer",
        "mux",
        "demultiplexer",
        "demux",
        "analog switch",
        "channel selector",
        "cd4052",
        "adg704",
        "behavioral",
        "verilog-a",
    ],
    category: ComponentCategory::BehavioralMath,
    parameters: ANALOG_MUX_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const PHASE_VCO_PINS: &[FunctionalPin] = &[pin("CTRL", In), pin("PHASE", Out)];

/// Wide enough that both pin names stand clear of the K/s between them.
const PHASE_VCO_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 120,
    height: 40,
    pins: &[(SymbolPinSide::Left, -60, 0), (SymbolPinSide::Right, 60, 0)],
};

/// An oscillator tuned 10 MHz per volt, with the phase noise of a ring or a
/// low-power LC oscillator.
const PHASE_VCO_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "kvco",
        "Tuning gain",
        "Hz/V",
        "10Meg",
        "How far the frequency moves for each volt on CTRL.",
    ),
    number(
        "pn",
        "Phase noise",
        "dBc/Hz",
        "-110",
        "Single-sideband phase noise at the phase noise offset; it must be below 0.",
    ),
    number(
        "fpn",
        "Phase noise offset",
        "Hz",
        "1Meg",
        "Offset from the carrier at which the phase noise is given.",
    ),
    number(
        "fc",
        "Flicker noise corner",
        "Hz",
        "0",
        "Offset below which the phase noise falls 30 dB per decade rather than 20; 0 leaves flicker noise out.",
    ),
];

pub(super) const PHASE_VCO: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.phase_vco",
    display_name: "Phase-Domain VCO",
    subcircuit: "RSPICE_FN_PHASE_VCO",
    pins: PHASE_VCO_PINS,
    symbol_asset: "behavioral_phase_vco.svg",
    block: Some(PHASE_VCO_BLOCK),
    keywords: &[
        "phase domain",
        "voltage controlled oscillator",
        "vco",
        "pll",
        "phase locked loop",
        "phase noise",
        "jitter",
        "behavioral",
        "verilog-a",
    ],
    category: ComponentCategory::BehavioralMath,
    parameters: PHASE_VCO_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const ZFILTER_PINS: &[FunctionalPin] = &[pin("IN", In), pin("OUT", Out)];

/// Wide enough that both pin names stand clear of the H(z) between them.
const ZFILTER_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 100,
    height: 40,
    pins: &[(SymbolPinSide::Left, -50, 0), (SymbolPinSide::Right, 50, 0)],
};

/// A first-order low-pass filter sampled at 1 MHz, with a gain of 1 at zero
/// frequency.
const ZFILTER_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "fs",
        "Sampling frequency",
        "Hz",
        "1Meg",
        "How many times a second the input is sampled.",
    ),
    number(
        "b0",
        "Numerator b0",
        "",
        "0.1",
        "Weight of the present input sample.",
    ),
    number(
        "b1",
        "Numerator b1",
        "",
        "0",
        "Weight of the input sample before it.",
    ),
    number(
        "b2",
        "Numerator b2",
        "",
        "0",
        "Weight of the input sample two before it.",
    ),
    number(
        "a1",
        "Denominator a1",
        "",
        "-0.9",
        "Weight of the output one sample before, in the form 1 + a1/z + a2/z^2 that filter design programs give.",
    ),
    number(
        "a2",
        "Denominator a2",
        "",
        "0",
        "Weight of the output two samples before. The filter is stable while a2 is between -1 and 1 and a1 is smaller in size than 1 + a2.",
    ),
    number(
        "tstart",
        "First sample time",
        "s",
        "0",
        "Time of the first sample; the output of a transient analysis is 0 until then. In a chain of these filters, start each one a little after the filter before it.",
    ),
];

pub(super) const ZFILTER: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.zfilter",
    display_name: "Sampled Filter",
    subcircuit: "RSPICE_FN_ZFILTER",
    pins: ZFILTER_PINS,
    symbol_asset: "behavioral_zfilter.svg",
    block: Some(ZFILTER_BLOCK),
    keywords: &[
        "digital filter",
        "discrete time filter",
        "z domain",
        "z transform",
        "biquad",
        "second order section",
        "iir",
        "sampled data",
        "behavioral",
        "verilog-a",
    ],
    category: ComponentCategory::BehavioralMath,
    parameters: ZFILTER_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};
