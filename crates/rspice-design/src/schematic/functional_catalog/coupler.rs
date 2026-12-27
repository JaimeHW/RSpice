//! The directional coupler, which is also a hybrid and a combiner.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::{
    ComponentCategory, FunctionalBlock, FunctionalParameter, FunctionalPartDescriptor,
    FunctionalPin, InOut, choice, number, pin, selector,
};

const COUPLER_PINS: &[FunctionalPin] = &[
    pin("IN", InOut),
    pin("THRU", InOut),
    pin("CPL", InOut),
    pin("ISO", InOut),
];

/// The two lines through the block: what enters at IN leaves on the right,
/// through THRU and CPL.
const COUPLER_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 100,
    height: 80,
    pins: &[
        (SymbolPinSide::Left, -50, -10),
        (SymbolPinSide::Right, 50, -10),
        (SymbolPinSide::Right, 50, 10),
        (SymbolPinSide::Left, -50, 10),
    ],
};

/// The subcircuit that couples alike at every frequency, in phase or in
/// antiphase.
const FLAT_COUPLER: &str = "RSPICE_FN_COUPLER_FLAT";

const COUPLER_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "COUPLING",
        "Coupling",
        "dB",
        "20",
        "How far CPL lies below IN. 3.01 dB halves the power, for a hybrid or a combiner.",
    ),
    selector(
        "PHASE",
        "Phase",
        "90°",
        "Phase of CPL against THRU. A 90° coupler is a pair of quarter-wave lines and works around its centre frequency; a 0° or 180° one couples alike at every frequency, DC included.",
        &[
            choice("0°", "0").runs(FLAT_COUPLER),
            choice("90°", "90"),
            choice("180°", "180").runs(FLAT_COUPLER),
        ],
    ),
    number(
        "F0",
        "Centre frequency",
        "Hz",
        "1G",
        "Frequency at which a 90° coupler's lines are a quarter wave long.",
    )
    .when("PHASE", &["90°"]),
    number(
        "DIRECTIVITY",
        "Directivity",
        "dB",
        "100",
        "How far ISO lies below CPL. A 90° coupler reaches it at the centre frequency. A finite directivity also makes every port reflect a little: at 20 dB the return loss is 23 dB for a 3 dB coupler and 60 dB for a 20 dB one.",
    ),
    number(
        "LOSS",
        "Insertion loss",
        "dB",
        "0",
        "Loss of every path, beyond the power that the coupling takes from it.",
    ),
    number(
        "ZREF",
        "Port impedance",
        "Ω",
        "50",
        "Impedance that every port is matched to, as far as the directivity allows.",
    ),
];

pub(super) const DIRECTIONAL_COUPLER: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.directional_coupler",
    display_name: "Directional Coupler",
    subcircuit: "RSPICE_FN_COUPLER",
    pins: COUPLER_PINS,
    symbol_asset: "functional_directional_coupler.svg",
    block: Some(COUPLER_BLOCK),
    keywords: &[
        "coupler",
        "hybrid",
        "quadrature",
        "combiner",
        "power splitter",
        "branch line",
        "rat race",
        "rf",
    ],
    category: ComponentCategory::LinesRf,
    parameters: COUPLER_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};
