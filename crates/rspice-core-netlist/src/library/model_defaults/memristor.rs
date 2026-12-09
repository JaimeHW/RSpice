//! The memristor's parameters: Xyce's TEAM model.

use super::{ModelParameterDefault, p};

pub(super) const TEAM: &[ModelParameterDefault] = &[
    p(
        "ALPHAOFF",
        3.0,
        "",
        "exponent of the state's speed while switching off",
    ),
    p(
        "ALPHAON",
        3.0,
        "",
        "exponent of the state's speed while switching on",
    ),
    p("AOFF", 3e-9, "m", "window function's off bound"),
    p("AON", 0.0, "m", "window function's on bound"),
    p(
        "D",
        1.15e-4,
        "",
        "window function's D, for window types 1 and 2",
    ),
    p("IOFF", 1.15e-4, "A", "threshold current of switching off"),
    p("ION", 8.9e-6, "A", "threshold current of switching on"),
    p("J", 1.15e-4, "", "window function's J, for window type 3"),
    p(
        "KOFF",
        8e-13,
        "m/s",
        "speed of the state while switching off",
    ),
    p(
        "KON",
        -8e-13,
        "m/s",
        "speed of the state while switching on",
    ),
    p(
        "P",
        1.15e-4,
        "",
        "window function's P, for window types 1 to 3",
    ),
    p("RESDELTA", 0.0, "", "size of the resistance noise's steps"),
    p(
        "RESDELTAGRAD",
        0.0,
        "",
        "change of the resistance noise's steps with the state",
    ),
    p(
        "RESEPTD",
        1e-10,
        "s",
        "smallest interval between resistance noise updates",
    ),
    p("RESLAMBDA", 0.0, "", "rate of the resistance noise's steps"),
    p("RESNOISE", 0.0, "", "1 adds random noise to the resistance"),
    p("RESSEED", 0.0, "", "seed of the resistance noise"),
    p(
        "RESTD",
        0.0,
        "s",
        "interval between resistance noise updates",
    ),
    p("ROFF", 1000.0, "Ω", "off resistance"),
    p("RON", 50.0, "Ω", "on resistance"),
    p("WC", 1.07e-12, "m", "window function's width"),
    p("WT", 0.0, "", "window function type, 0 to 4"),
    p("XOFF", 3e-9, "m", "state's off bound"),
    p("XON", 0.0, "m", "state's on bound"),
    p("XSCALING", 1.0, "", "scaling of the state"),
];
