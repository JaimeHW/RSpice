//! The flip-flops, the latch, the XNOR gate, the tri-state buffer and the
//! one-shot: logic sharing the gates' levels and timing, the one-shot on the
//! oneshot code model and the rest on the native special functions.

use rspice_design_model::symbol_pin::SymbolPinSide;

use crate::symbol_generation::GENERATED_WIDTH;

use super::{
    FunctionalBlock, FunctionalParameter, FunctionalPartDescriptor, FunctionalPin, INPUT_THRESHOLD,
    In, LOGIC_LEVELS, LOGIC_TIMING, Out, choice, gate_part, logic_part, logic_pin, number, pin,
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

/// Y is no logic output: a bus shares it with the other drivers it waits
/// for.
const TRISTATE_PINS: &[FunctionalPin] = &[logic_pin("A", In), logic_pin("EN", In), pin("Y", Out)];

/// Which level of EN enables the output.
const ENABLE_LEVEL: FunctionalParameter = selector(
    "ENLEVEL",
    "Enable active",
    "High",
    "The level of EN that lets the output drive. High enables while EN is high; Low enables while EN is low, as an active-low output enable does.",
    &[choice("High", "1"), choice("Low", "0")],
);

/// The logic sheet and the enable's active level.
const TRISTATE_PARAMETERS: &[FunctionalParameter] = &[
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    INPUT_THRESHOLD,
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
    ENABLE_LEVEL,
];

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
        TRISTATE_PARAMETERS,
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
    INPUT_THRESHOLD,
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
    INITIAL_STATE,
];

/// A flip-flop's sheet: the sequential sheet and the level its preset and
/// clear act on.
const D_FLIP_FLOP_PARAMETERS: &[FunctionalParameter] = &[
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    INPUT_THRESHOLD,
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
    INITIAL_STATE,
    selector(
        "PCLEVEL",
        "Preset and clear active",
        "High",
        "The level of PRE and CLR that sets or clears Q. High acts while the pin is high; Low acts while it is low, as a 74HC74's active-low preset and clear do.",
        &[choice("High", "1"), choice("Low", "0")],
    ),
];

const D_FLIP_FLOP_PINS: &[FunctionalPin] = &[
    logic_pin("D", In),
    logic_pin("CLK", In),
    logic_pin("PRE", In),
    logic_pin("CLR", In),
    logic_pin("Q", Out),
    logic_pin("QB", Out),
];

/// D and the clock left, preset and clear on the upper and lower edges, Q
/// and its complement right, the block tall enough that PRE and CLR stand a
/// letter height clear of the side names.
const D_FLIP_FLOP_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 80,
    pins: &[
        (SymbolPinSide::Left, -30, -10),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Top, 0, -40),
        (SymbolPinSide::Bottom, 0, 40),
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
        D_FLIP_FLOP_PARAMETERS,
    )
};

const JK_FLIP_FLOP_PINS: &[FunctionalPin] = &[
    logic_pin("J", In),
    logic_pin("CLK", In),
    logic_pin("K", In),
    logic_pin("PRE", In),
    logic_pin("CLR", In),
    logic_pin("Q", Out),
    logic_pin("QB", Out),
];

/// J, the clock and K left, preset and clear on the upper and lower edges,
/// Q beside J and its complement beside K.
const JK_FLIP_FLOP_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 100,
    pins: &[
        (SymbolPinSide::Left, -30, -20),
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Left, -30, 20),
        (SymbolPinSide::Top, 0, -50),
        (SymbolPinSide::Bottom, 0, 50),
        (SymbolPinSide::Right, 30, -20),
        (SymbolPinSide::Right, 30, 20),
    ],
};

pub(super) const JK_FLIP_FLOP: FunctionalPartDescriptor = FunctionalPartDescriptor {
    block: Some(JK_FLIP_FLOP_BLOCK),
    ..logic_part(
        "rspice.functional.jkff",
        "JK Flip-Flop",
        "RSPICE_FN_JKFF",
        JK_FLIP_FLOP_PINS,
        "functional_jkff.svg",
        &[
            "jk flip flop",
            "j-k flip flop",
            "flip flop",
            "flop",
            "jkff",
            "edge triggered",
            "74hc109",
        ],
        D_FLIP_FLOP_PARAMETERS,
    )
};

const T_FLIP_FLOP_PINS: &[FunctionalPin] = &[
    logic_pin("T", In),
    logic_pin("CLK", In),
    logic_pin("PRE", In),
    logic_pin("CLR", In),
    logic_pin("Q", Out),
    logic_pin("QB", Out),
];

pub(super) const T_FLIP_FLOP: FunctionalPartDescriptor = FunctionalPartDescriptor {
    block: Some(D_FLIP_FLOP_BLOCK),
    ..logic_part(
        "rspice.functional.tff",
        "T Flip-Flop",
        "RSPICE_FN_TFF",
        T_FLIP_FLOP_PINS,
        "functional_tff.svg",
        &[
            "t flip flop",
            "toggle flip flop",
            "flip flop",
            "flop",
            "tff",
            "toggle",
            "divide by two",
            "edge triggered",
        ],
        D_FLIP_FLOP_PARAMETERS,
    )
};

const SR_LATCH_PINS: &[FunctionalPin] = &[
    logic_pin("S", In),
    logic_pin("R", In),
    logic_pin("Q", Out),
    logic_pin("QB", Out),
];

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

const ONE_SHOT_PINS: &[FunctionalPin] = &[
    logic_pin("TRIG", In),
    logic_pin("CLR", In),
    logic_pin("Q", Out),
    logic_pin("QB", Out),
];

/// The one-shot's sheet: its pulse and trigger, the logic levels and
/// timing, and the level its clear acts on.
const ONE_SHOT_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "PW",
        "Pulse width",
        "s",
        "1u",
        "How long Q stays high after a trigger, from the middle of its rising edge to the middle of its falling one.",
    ),
    selector(
        "EDGE",
        "Trigger edge",
        "Rising",
        "Rising starts a pulse as TRIG rises through the input threshold; Falling starts one as it falls through it.",
        &[choice("Rising", "1"), choice("Falling", "0")],
    ),
    selector(
        "RETRIG",
        "Retriggerable",
        "No",
        "No ignores a trigger during a pulse. Yes restarts the pulse, so it ends a pulse width after the last trigger.",
        &[choice("No", "0"), choice("Yes", "1")],
    ),
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    INPUT_THRESHOLD,
    number(
        "TD",
        "Delay",
        "s",
        "10n",
        "Time from a trigger to the output's rising edge starting.",
    ),
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
    selector(
        "CLRLEVEL",
        "Clear active",
        "High",
        "The level of CLR that ends a pulse and holds Q low. High acts while CLR is high; Low acts while it is low, as a 74HC123's active-low clear does.",
        &[choice("High", "1"), choice("Low", "0")],
    ),
];

/// Wide enough that the pulse at the centre of the body stands further from
/// every pin name than that name is wide.
const ONE_SHOT_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 100,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -50, -10),
        (SymbolPinSide::Left, -50, 10),
        (SymbolPinSide::Right, 50, -10),
        (SymbolPinSide::Right, 50, 10),
    ],
};

pub(super) const ONE_SHOT: FunctionalPartDescriptor = FunctionalPartDescriptor {
    block: Some(ONE_SHOT_BLOCK),
    ..logic_part(
        "rspice.functional.one_shot",
        "One-Shot",
        "RSPICE_FN_ONESHOT",
        ONE_SHOT_PINS,
        "functional_one_shot.svg",
        &[
            "one shot",
            "oneshot",
            "monostable",
            "monostable multivibrator",
            "pulse stretcher",
            "pulse generator",
            "retriggerable",
            "74hc123",
            "74hc221",
        ],
        ONE_SHOT_PARAMETERS,
    )
};
