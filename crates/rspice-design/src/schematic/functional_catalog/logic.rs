//! The flip-flop, the latch, the XNOR gate and the tri-state buffer: logic
//! on the native special functions, sharing the gates' levels and timing.

use rspice_design_model::symbol_pin::SymbolPinSide;

use crate::symbol_generation::GENERATED_WIDTH;

use super::{
    FunctionalBlock, FunctionalParameter, FunctionalPartDescriptor, FunctionalPin, In,
    LOGIC_LEVELS, LOGIC_PARAMETERS, LOGIC_TIMING, Out, choice, gate_part, logic_part, pin,
    selector,
};

pub(super) const XNOR: FunctionalPartDescriptor = gate_part(
    "rspice.functional.xnor",
    "XNOR Gate",
    "RSPICE_FN_XNOR",
    "functional_xnor.svg",
    &[
        "xnor",
        "exclusive nor",
        "equivalence",
        "logic gate",
        "74hc266",
    ],
);

const TRISTATE_PINS: &[FunctionalPin] = &[pin("A", In), pin("EN", In), pin("Y", Out)];

/// A buffer triangle, its enable a full pin's length above the upper edge.
const TRISTATE_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Top, -10, -20),
        (SymbolPinSide::Right, 30, 0),
    ],
};

pub(super) const TRISTATE: FunctionalPartDescriptor = FunctionalPartDescriptor {
    block: Some(TRISTATE_BLOCK),
    ..logic_part(
        "rspice.functional.tristate",
        "Tri-State Buffer",
        "RSPICE_FN_TRISTATE",
        TRISTATE_PINS,
        "functional_tristate.svg",
        &[
            "tristate",
            "tri-state",
            "three state",
            "bus driver",
            "output enable",
            "high impedance",
            "74hc125",
        ],
        LOGIC_PARAMETERS,
    )
};

/// The state a flip-flop or latch starts in.
const INITIAL_STATE: FunctionalParameter = selector(
    "IC",
    "Initial state",
    "Low",
    "The state Q starts in and holds through the operating point; the inputs act from the first time step.",
    &[choice("Low", "0"), choice("High", "1")],
);

/// A flip-flop's or latch's sheet: the logic sheet and its initial state.
const SEQUENTIAL_PARAMETERS: &[FunctionalParameter] = &[
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
    INITIAL_STATE,
];

const D_FLIP_FLOP_PINS: &[FunctionalPin] = &[
    pin("D", In),
    pin("CLK", In),
    pin("PRE", In),
    pin("CLR", In),
    pin("Q", Out),
    pin("QB", Out),
];

/// D and the clock left, preset and clear on the upper and lower edges, Q
/// and its complement right.
const D_FLIP_FLOP_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 60,
    pins: &[
        (SymbolPinSide::Left, -30, -10),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Top, 0, -30),
        (SymbolPinSide::Bottom, 0, 30),
        (SymbolPinSide::Right, 30, -10),
        (SymbolPinSide::Right, 30, 10),
    ],
};

pub(super) const D_FLIP_FLOP: FunctionalPartDescriptor = FunctionalPartDescriptor {
    block: Some(D_FLIP_FLOP_BLOCK),
    ..logic_part(
        "rspice.functional.dff",
        "D Flip-Flop",
        "RSPICE_FN_DFF",
        D_FLIP_FLOP_PINS,
        "functional_dff.svg",
        &[
            "d flip flop",
            "flip flop",
            "flop",
            "dff",
            "register",
            "edge triggered",
            "74hc74",
        ],
        SEQUENTIAL_PARAMETERS,
    )
};

const SR_LATCH_PINS: &[FunctionalPin] =
    &[pin("S", In), pin("R", In), pin("Q", Out), pin("QB", Out)];

pub(super) const SR_LATCH: FunctionalPartDescriptor = logic_part(
    "rspice.functional.sr_latch",
    "SR Latch",
    "RSPICE_FN_SRLATCH",
    SR_LATCH_PINS,
    "functional_sr_latch.svg",
    &[
        "sr latch",
        "rs latch",
        "set reset",
        "latch",
        "flip flop",
        "74hc279",
    ],
    SEQUENTIAL_PARAMETERS,
);
