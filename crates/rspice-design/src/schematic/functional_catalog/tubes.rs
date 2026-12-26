//! The vacuum tubes, by Norman Koren's plate-current equations.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::{
    ComponentCategory, FunctionalBlock, FunctionalParameter, FunctionalPartDescriptor,
    FunctionalPin, In, InOut, number, pin,
};

const AMPLIFICATION: &str = "Koren's MU: how many volts of plate voltage, or of screen voltage for a pentode, one volt of grid voltage is worth.";

const EXPONENT: &str = "Koren's EX: the power of the drive that the plate current follows.";

const PLATE_FACTOR: &str =
    "Koren's KG1, which divides the plate current: twice the value gives half the current.";

const CUTOFF_FACTOR: &str =
    "Koren's KP: how sharply the plate current cuts off at a very negative grid voltage.";

const GRID_FACTOR: &str = "Divides the current the control grid draws, which sets in softly about half a volt below zero and follows the 3/2 power of a positive grid voltage.";

const TRIODE_PINS: &[FunctionalPin] = &[pin("P", InOut), pin("G", In), pin("K", InOut)];

const TRIODE_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 60,
    height: 60,
    pins: &[
        (SymbolPinSide::Top, 0, -30),
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Bottom, 0, 30),
    ],
};

const TRIODE_PARAMETERS: &[FunctionalParameter] = &[
    number("MU", "Amplification factor", "", "103.3", AMPLIFICATION),
    number("EX", "Exponent", "", "1.42", EXPONENT),
    number("KG1", "Plate current factor", "", "1665", PLATE_FACTOR),
    number("KP", "Cutoff factor", "", "743", CUTOFF_FACTOR),
    number(
        "KVB",
        "Knee factor",
        "V²",
        "754",
        "Koren's KVB: how the plate current bends at a low plate voltage.",
    ),
    number(
        "VCT",
        "Contact potential",
        "V",
        "0.553",
        "Koren's VCT, added to the grid voltage. Published values without it take 0.",
    ),
    number("KGI", "Grid current factor", "", "4500", GRID_FACTOR),
    number(
        "CGK",
        "Grid to cathode capacitance",
        "F",
        "1.6p",
        "The data sheet's input capacitance.",
    ),
    number(
        "CGP",
        "Grid to plate capacitance",
        "F",
        "1.7p",
        "The data sheet's grid to plate capacitance, which the stage's gain multiplies.",
    ),
    number(
        "CPK",
        "Plate to cathode capacitance",
        "F",
        "0.46p",
        "The data sheet's output capacitance.",
    ),
];

pub(super) const TRIODE: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.triode",
    display_name: "Triode",
    subcircuit: "RSPICE_FN_TRIODE",
    pins: TRIODE_PINS,
    symbol_asset: "functional_triode.svg",
    block: Some(TRIODE_BLOCK),
    keywords: &["vacuum tube", "valve", "koren"],
    category: ComponentCategory::Semiconductors,
    parameters: TRIODE_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const PENTODE_PINS: &[FunctionalPin] = &[
    pin("P", InOut),
    pin("G2", InOut),
    pin("G1", In),
    pin("K", InOut),
];

/// The two grids on the left; the suppressor joins the cathode inside.
const PENTODE_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 60,
    height: 80,
    pins: &[
        (SymbolPinSide::Top, 0, -40),
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Bottom, 0, 40),
    ],
};

const PENTODE_PARAMETERS: &[FunctionalParameter] = &[
    number("MU", "Amplification factor", "", "14.26", AMPLIFICATION),
    number("EX", "Exponent", "", "1.094", EXPONENT),
    number("KG1", "Plate current factor", "", "252.4", PLATE_FACTOR),
    number(
        "KG2",
        "Screen current factor",
        "",
        "910",
        "Koren's KG2, which divides the screen current: twice the value gives half of it. The screen also takes what the plate leaves over below its full current, 1 to 6 % of the plate current at usual voltages.",
    ),
    number("KP", "Cutoff factor", "", "54.22", CUTOFF_FACTOR),
    number(
        "KVB",
        "Knee voltage",
        "V",
        "24.71",
        "Koren's KVB: the plate voltage about which the plate current bends into its flat part.",
    ),
    number(
        "LAMBDA",
        "Plate current slope",
        "1/V",
        "0.426m",
        "Rise of the plate current per volt of plate voltage beyond the knee. Published values without it take 0.",
    ),
    number("KGI", "Grid current factor", "", "2200", GRID_FACTOR),
    number(
        "CGK",
        "Input capacitance",
        "F",
        "15.2p",
        "Capacitance from the control grid to everything but the plate.",
    ),
    number(
        "CGP",
        "Grid to plate capacitance",
        "F",
        "1.1p",
        "Capacitance from the control grid to the plate, which the stage's gain multiplies.",
    ),
    number(
        "CPK",
        "Output capacitance",
        "F",
        "8.4p",
        "Capacitance from the plate to everything but the control grid.",
    ),
];

pub(super) const PENTODE: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.pentode",
    display_name: "Pentode",
    subcircuit: "RSPICE_FN_PENTODE",
    pins: PENTODE_PINS,
    symbol_asset: "functional_pentode.svg",
    block: Some(PENTODE_BLOCK),
    keywords: &[
        "vacuum tube",
        "valve",
        "beam tetrode",
        "power tube",
        "koren",
    ],
    category: ComponentCategory::Semiconductors,
    parameters: PENTODE_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};
