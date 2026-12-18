//! The voltage-controlled oscillator.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::{
    ComponentCategory, FunctionalBlock, FunctionalParameter, FunctionalPartDescriptor,
    FunctionalPin, In, Out, number, pin,
};

const VCO_PINS: &[FunctionalPin] = &[
    pin("CTRL", In),
    pin("SIN", Out),
    pin("SQR", Out),
    pin("TRI", Out),
];

/// Wide enough that the control input's name and each output's stand clear
/// of one another across the block.
const VCO_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 80,
    height: 60,
    pins: &[
        (SymbolPinSide::Left, -40, 0),
        (SymbolPinSide::Right, 40, -20),
        (SymbolPinSide::Right, 40, 0),
        (SymbolPinSide::Right, 40, 20),
    ],
};

/// A 1 kHz oscillator swinging between -1 V and 1 V, tuned 1 kHz per volt.
const VCO_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "F0",
        "Frequency at 0 V",
        "Hz",
        "1k",
        "Frequency the oscillator runs at with 0 V on CTRL.",
    ),
    number(
        "KV",
        "Tuning gain",
        "Hz/V",
        "1k",
        "How far the frequency rises for each volt on CTRL; the frequency is linear in the control voltage.",
    ),
    number(
        "VHIGH",
        "High level",
        "V",
        "1",
        "Highest voltage each output reaches.",
    ),
    number(
        "VLOW",
        "Low level",
        "V",
        "-1",
        "Lowest voltage each output reaches.",
    ),
    number(
        "DUTY",
        "Square duty cycle",
        "",
        "0.5",
        "Fraction of each cycle the square output is high, centred on the sine's crest.",
    ),
    number(
        "RISE",
        "Triangle rise fraction",
        "",
        "0.5",
        "Fraction of each cycle the triangle output rises; at 0.5 the triangle is symmetric.",
    ),
    number(
        "TRISE",
        "Square rise time",
        "s",
        "1n",
        "Time the square output takes to rise from low to high.",
    ),
    number(
        "TFALL",
        "Square fall time",
        "s",
        "1n",
        "Time the square output takes to fall from high to low.",
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "1",
        "Resistance each output drives through.",
    ),
    number(
        "PHASE",
        "Start phase",
        "°",
        "0",
        "Where in its cycle the oscillator starts, in degrees: at 90 the sine starts at its crest. The square and the triangle start at the same point of their cycles.",
    ),
];

pub(super) const VCO: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.vco",
    display_name: "Voltage-Controlled Oscillator",
    subcircuit: "RSPICE_FN_VCO",
    pins: VCO_PINS,
    symbol_asset: "functional_vco.svg",
    block: Some(VCO_BLOCK),
    keywords: &[
        "vco",
        "oscillator",
        "voltage controlled oscillator",
        "function generator",
        "sine",
        "square wave",
        "triangle wave",
        "fm",
    ],
    category: ComponentCategory::Sources,
    parameters: VCO_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};
