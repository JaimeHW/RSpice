//! The microstrips: a line, a coupled pair and an open end, each run on its
//! microstrip code model. Every default is the code model's own.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::{
    ComponentCategory, FunctionalBlock, FunctionalChoice, FunctionalParameter,
    FunctionalPartDescriptor, FunctionalPin, InOut, choice, number, pin, selector,
};

const LENGTH_DESCRIPTION: &str = "Length of the strip along the line.";

const SUBSTRATE_THICKNESS: FunctionalParameter = number(
    "H",
    "Substrate thickness",
    "m",
    "1m",
    "Thickness of the dielectric between the strip and the ground plane.",
);

const STRIP_THICKNESS: FunctionalParameter = number(
    "T",
    "Strip thickness",
    "m",
    "35u",
    "Thickness of the metal strip.",
);

const LOSS_TANGENT: FunctionalParameter = number(
    "TAND",
    "Loss tangent",
    "",
    "0.2m",
    "The substrate's dielectric loss tangent.",
);

/// A line's: what the loss does to the delay shows only in time.
const LINE_LOSS_TANGENT: FunctionalParameter = number(
    "TAND",
    "Loss tangent",
    "",
    "0.2m",
    "The substrate's dielectric loss tangent. It also makes the line slower at low frequency, which the published formulas leave out: near 0.1 GHz the delay in a transient may be up to about 3 % longer than in AC.",
);

const RESISTIVITY: FunctionalParameter = number(
    "RHO",
    "Metal resistivity",
    "Ω·m",
    "0.022u",
    "Resistivity of the strip's metal, for its conductor loss.",
);

const ROUGHNESS: FunctionalParameter = number(
    "D",
    "Surface roughness",
    "m",
    "0.15u",
    "RMS roughness of the substrate under the strip, which raises the conductor loss.",
);

const PERMITTIVITY: FunctionalParameter = number(
    "ER",
    "Substrate permittivity",
    "",
    "9.8",
    "Relative dielectric constant of the substrate.",
);

const WIDTH: FunctionalParameter =
    number("W", "Strip width", "m", "1m", "Width of the metal strip.");

/// The substrate models the single-strip code models implement.
const LINE_MODELS: &[FunctionalChoice] = &[
    choice("Hammerstad and Jensen", "0"),
    choice("Wheeler", "2"),
    choice("Schneider", "3"),
];

const LINE_MODEL: FunctionalParameter = selector(
    "SUBSTRATE",
    "Substrate model",
    "Hammerstad and Jensen",
    "The formulas that give the line's characteristic impedance and effective permittivity from its width and substrate.",
    LINE_MODELS,
);

/// The dispersion models the single-strip code models implement.
const LINE_DISPERSIONS: &[FunctionalChoice] = &[
    choice("Kirschning and Jansen", "0"),
    choice("Kobayashi", "1"),
    choice("Yamashita", "2"),
    choice("Hammerstad and Jensen", "3"),
    choice("Getsinger", "4"),
    choice("Schneider", "5"),
    choice("Pramanick and Bhartia", "6"),
];

const LINE_DISPERSION: FunctionalParameter = selector(
    "DISP",
    "Dispersion model",
    "Kirschning and Jansen",
    "How the characteristic impedance and effective permittivity change with frequency.",
    LINE_DISPERSIONS,
);

const MICROSTRIP_LINE_PINS: &[FunctionalPin] = &[
    pin("P1", InOut),
    pin("G1", InOut),
    pin("P2", InOut),
    pin("G2", InOut),
];

/// Each port's signal pin above its reference pin, port 1 on the left.
const MICROSTRIP_LINE_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 60,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -30, -10),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Right, 30, -10),
        (SymbolPinSide::Right, 30, 10),
    ],
};

const MICROSTRIP_LINE_PARAMETERS: &[FunctionalParameter] = &[
    number("L", "Length", "m", "10m", LENGTH_DESCRIPTION),
    WIDTH,
    PERMITTIVITY,
    SUBSTRATE_THICKNESS,
    STRIP_THICKNESS,
    LINE_LOSS_TANGENT,
    RESISTIVITY,
    ROUGHNESS,
    LINE_MODEL,
    LINE_DISPERSION,
];

pub(super) const MICROSTRIP_LINE: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.microstrip_line",
    display_name: "Microstrip Line",
    subcircuit: "RSPICE_FN_MLIN",
    pins: MICROSTRIP_LINE_PINS,
    symbol_asset: "functional_microstrip_line.svg",
    block: Some(MICROSTRIP_LINE_BLOCK),
    keywords: &["microstrip", "mlin", "pcb trace", "transmission line", "rf"],
    category: ComponentCategory::LinesRf,
    parameters: MICROSTRIP_LINE_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const COUPLED_MICROSTRIP_PINS: &[FunctionalPin] = &[
    pin("P1", InOut),
    pin("P2", InOut),
    pin("P3", InOut),
    pin("P4", InOut),
    pin("G1", InOut),
    pin("G2", InOut),
    pin("G3", InOut),
    pin("G4", InOut),
];

/// Line 1 from P1 on the left to P2 on the right above line 2 from P4 to
/// P3; each port's reference pin rises from below, under its own end.
const COUPLED_MICROSTRIP_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 60,
    height: 60,
    pins: &[
        (SymbolPinSide::Left, -30, -10),
        (SymbolPinSide::Right, 30, -10),
        (SymbolPinSide::Right, 30, 10),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Bottom, -20, 30),
        (SymbolPinSide::Bottom, 20, 30),
        (SymbolPinSide::Bottom, 10, 30),
        (SymbolPinSide::Bottom, -10, 30),
    ],
};

const COUPLED_MICROSTRIP_PARAMETERS: &[FunctionalParameter] = &[
    number("L", "Length", "m", "1", LENGTH_DESCRIPTION),
    WIDTH,
    number(
        "S",
        "Strip gap",
        "m",
        "1m",
        "Distance between the two strips' facing edges.",
    ),
    PERMITTIVITY,
    SUBSTRATE_THICKNESS,
    STRIP_THICKNESS,
    LINE_LOSS_TANGENT,
    RESISTIVITY,
    ROUGHNESS,
    selector(
        "SUBSTRATE",
        "Substrate model",
        "Hammerstad and Jensen",
        "The formulas that give the even- and odd-mode impedances and permittivities from the strips and substrate.",
        &[
            choice("Hammerstad and Jensen", "0"),
            choice("Kirschning and Jansen", "1"),
        ],
    ),
    selector(
        "DISP",
        "Dispersion model",
        "Kirschning and Jansen",
        "How the even- and odd-mode impedances and permittivities change with frequency.",
        &[
            choice("Kirschning and Jansen", "0"),
            choice("Getsinger", "4"),
        ],
    ),
];

pub(super) const COUPLED_MICROSTRIP: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.coupled_microstrip",
    display_name: "Coupled Microstrip Line",
    subcircuit: "RSPICE_FN_CPMLIN",
    pins: COUPLED_MICROSTRIP_PINS,
    symbol_asset: "functional_coupled_microstrip.svg",
    block: Some(COUPLED_MICROSTRIP_BLOCK),
    keywords: &[
        "coupled microstrip",
        "cpmlin",
        "differential pair",
        "coupled line",
        "crosstalk",
        "rf",
    ],
    category: ComponentCategory::LinesRf,
    parameters: COUPLED_MICROSTRIP_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const MICROSTRIP_OPEN_PINS: &[FunctionalPin] = &[pin("P1", InOut), pin("G1", InOut)];

/// The strip's pin on the left, its reference pin rising from below.
const MICROSTRIP_OPEN_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 40,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -20, 0),
        (SymbolPinSide::Bottom, 0, 20),
    ],
};

const MICROSTRIP_OPEN_PARAMETERS: &[FunctionalParameter] = &[
    WIDTH,
    PERMITTIVITY,
    SUBSTRATE_THICKNESS,
    STRIP_THICKNESS,
    LOSS_TANGENT,
    RESISTIVITY,
    ROUGHNESS,
    LINE_MODEL,
    LINE_DISPERSION,
    selector(
        "OPEN",
        "Open-end model",
        "Kirschning",
        "The formulas that give the fringing capacitance at the strip's open end. In AC the capacitance falls with frequency above about 10 GHz on a 1 mm substrate. In a transient it stays constant.",
        &[
            choice("Kirschning", "0"),
            choice("Hammerstad", "1"),
            choice("Alexopoulos", "2"),
        ],
    ),
];

pub(super) const MICROSTRIP_OPEN: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.microstrip_open",
    display_name: "Microstrip Open",
    subcircuit: "RSPICE_FN_MSOPEN",
    pins: MICROSTRIP_OPEN_PINS,
    symbol_asset: "functional_microstrip_open.svg",
    block: Some(MICROSTRIP_OPEN_BLOCK),
    keywords: &["microstrip open", "msopen", "open stub", "open end", "rf"],
    category: ComponentCategory::LinesRf,
    parameters: MICROSTRIP_OPEN_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};
