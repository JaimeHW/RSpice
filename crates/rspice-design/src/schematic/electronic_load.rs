//! The electronic load: an `I` card that sinks by a law, `LOAD=CC|CR|CP|CV`.
//!
//! What its fields are called and what an empty one holds, in one table, so
//! the property sheet, the canvas label and the netlist card read the same
//! defaults.

use std::collections::HashMap;

use super::component::Component;

/// What a load holds constant: the card's `LOAD=` and the sheet's Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMode {
    Current,
    Resistance,
    Power,
    Voltage,
}

impl LoadMode {
    pub const ALL: [Self; 4] = [Self::Current, Self::Resistance, Self::Power, Self::Voltage];

    /// The card's `LOAD=` token, which the sheet stores.
    pub const fn token(self) -> &'static str {
        match self {
            Self::Current => "CC",
            Self::Resistance => "CR",
            Self::Power => "CP",
            Self::Voltage => "CV",
        }
    }

    /// The mode in words: the sheet's choice and the label's first line.
    pub const fn words(self) -> &'static str {
        match self {
            Self::Current => "Constant current",
            Self::Resistance => "Constant resistance",
            Self::Power => "Constant power",
            Self::Voltage => "Constant voltage",
        }
    }

    /// The quantity the setpoint is, as a field's caption names it.
    pub const fn quantity(self) -> &'static str {
        match self {
            Self::Current => "Current",
            Self::Resistance => "Resistance",
            Self::Power => "Power",
            Self::Voltage => "Voltage",
        }
    }

    /// The setpoint's unit.
    pub const fn unit(self) -> &'static str {
        match self {
            Self::Current => "A",
            Self::Resistance => "\u{3a9}",
            Self::Power => "W",
            Self::Voltage => "V",
        }
    }

    /// The field that holds the mode's DC setpoint.
    pub const fn dc_field(self) -> &'static str {
        match self {
            Self::Current => "cc",
            Self::Resistance => "cr",
            Self::Power => "cp",
            Self::Voltage => "cv",
        }
    }

    /// The fields that hold the mode's pulse levels, initial then pulsed.
    pub const fn pulse_fields(self) -> [&'static str; 2] {
        match self {
            Self::Current => ["i1", "i2"],
            Self::Resistance => ["r1", "r2"],
            Self::Power => ["p1", "p2"],
            Self::Voltage => ["v1", "v2"],
        }
    }

    /// The field that holds the mode's knee, where it has one: the voltage
    /// below which a constant current or power gives way.
    pub const fn knee_field(self) -> Option<&'static str> {
        match self {
            Self::Current => Some("vknee"),
            Self::Power => Some("vprx"),
            Self::Resistance | Self::Voltage => None,
        }
    }

    /// The field that holds the mode's current limit, where it takes one.
    pub const fn limit_field(self) -> Option<&'static str> {
        match self {
            Self::Resistance | Self::Power => Some("ilimit"),
            Self::Voltage => Some("cvlimit"),
            Self::Current => None,
        }
    }

    /// Whether the mode has a turn-on voltage: every mode but constant
    /// voltage, which sinks only above its setpoint anyway.
    pub const fn turns_on(self) -> bool {
        !matches!(self, Self::Voltage)
    }

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.token().eq_ignore_ascii_case(token.trim()))
    }
}

/// What drives a load's setpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadFunction {
    Dc,
    Pulse,
    Pwl,
    PwlFile,
}

impl LoadFunction {
    pub const ALL: [Self; 4] = [Self::Dc, Self::Pulse, Self::Pwl, Self::PwlFile];

    /// The token the sheet stores.
    pub const fn token(self) -> &'static str {
        match self {
            Self::Dc => "DC",
            Self::Pulse => "PULSE",
            Self::Pwl => "PWL",
            Self::PwlFile => "FILE",
        }
    }

    /// The function in words, as the sheet's choice names it.
    pub const fn words(self) -> &'static str {
        match self {
            Self::Dc => "DC",
            Self::Pulse => "Pulse",
            Self::Pwl => "PWL",
            Self::PwlFile => "PWL file",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|function| function.token().eq_ignore_ascii_case(token.trim()))
    }
}

/// The Mode field.
pub const MODE: &str = "mode";
/// The Function field.
pub const FUNCTION: &str = "function";
/// The PWL points, a table the form draws after the groups.
pub const PWL_DATA: &str = "pwl_data";
/// The PWL file's path.
pub const FILE: &str = "file";
/// Whether a load that has turned on keeps sinking below its turn-on voltage.
pub const LATCH: &str = "latch";
/// Whether a constant-current load conducts a reverse voltage.
pub const REVERSE: &str = "reverse";

/// What an empty field holds: the value the card writes for it. Empty for a
/// field whose absence the card states by leaving its key off.
pub fn field_default(field: &str) -> &'static str {
    match field {
        MODE => "CC",
        FUNCTION => "DC",
        "cc" | "cp" | "cv" => "1",
        "cr" => "10",
        // A pulse steps to the heavier load: from nothing to the DC default
        // for current and power, to half the resistance or voltage.
        "i1" | "p1" => "0",
        "i2" | "p2" => "1",
        "r1" => "10",
        "r2" => "5",
        "v1" => "1",
        "v2" => "0.5",
        "td" => "0",
        "tr" | "tf" => "1u",
        "pw" => "100u",
        PWL_DATA => "0 0 1m 1",
        LATCH => "1",
        "rslope" => "1m",
        REVERSE => "CONDUCT",
        _ => "",
    }
}

/// What an empty field the card leaves off means, as the sheet hints it.
pub fn field_hint(field: &str) -> Option<&'static str> {
    Some(match field {
        "vknee" => "0.5 V",
        "vprx" => "1 V",
        "von" | "ilimit" | "cvlimit" => "none",
        "per" => "one pulse",
        "np" => "no limit",
        _ => return None,
    })
}

/// A choice field's option in the words the sheet shows it in; `None` for
/// any other field or option.
pub fn option_words(field: &str, token: &str) -> Option<&'static str> {
    match field {
        MODE => LoadMode::from_token(token).map(LoadMode::words),
        FUNCTION => LoadFunction::from_token(token).map(LoadFunction::words),
        LATCH => match token.trim() {
            "1" => Some("Keeps sinking"),
            "0" => Some("Stops sinking"),
            _ => None,
        },
        REVERSE => match token.trim().to_ascii_uppercase().as_str() {
            "CONDUCT" => Some("Conducts"),
            "BLOCK" => Some("Blocks"),
            _ => None,
        },
        _ => None,
    }
}

/// A placed load's fields as its parameters hold them.
#[derive(Debug, Clone, Default)]
pub struct LoadSetting {
    params: HashMap<String, String>,
}

impl LoadSetting {
    pub fn of(component: &Component) -> Self {
        Self::from_params(crate::parameters::parse_params_string(&component.params))
    }

    pub fn from_params(params: HashMap<String, String>) -> Self {
        Self { params }
    }

    /// The field as the load sets it; `None` when it is blank.
    pub fn set(&self, field: &str) -> Option<&str> {
        self.params
            .get(field)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }

    /// The field as the load sets it, else what an empty one holds.
    pub fn value(&self, field: &str) -> &str {
        self.set(field).unwrap_or_else(|| field_default(field))
    }

    /// The load's mode, or the token it holds when that names none.
    pub fn mode(&self) -> Result<LoadMode, &str> {
        let token = self.value(MODE);
        LoadMode::from_token(token).ok_or(token)
    }

    /// The load's function, or the token it holds when that names none.
    pub fn function(&self) -> Result<LoadFunction, &str> {
        let token = self.value(FUNCTION);
        LoadFunction::from_token(token).ok_or(token)
    }

    /// Every field the load stores, those its mode and function do not read
    /// included.
    pub fn params(&self) -> &HashMap<String, String> {
        &self.params
    }
}

/// A run of text a symbol letters inside its body, upright at every turn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SymbolLetters {
    pub text: &'static str,
    /// The anchor, in symbol units from the body's centre, unturned.
    pub at: (f32, f32),
    /// How far down the page, in symbol units, the run stands from its
    /// anchor, at every turn: what centres the glyphs' ink, not their line
    /// box, on the anchor.
    pub ink_drop: f32,
    /// The text's height in symbol units.
    pub size: f32,
    /// The body's title, set heavier and in the symbol's full ink; the
    /// terminal names are set lighter.
    pub title: bool,
}

/// The load's lettering: "Load" in the box's middle and its terminals' names
/// 16 along the pin axis either side. In the mono face, "Load" at 9 has its
/// ink 0.1 above its line box's centre, and "+" and the minus at 8 have
/// theirs 0.56 above. The names stand 4.15 clear of "Load" turned and 10.7
/// clear upright, and 4.1 inside the box's edge either way.
pub const LOAD_LETTERS: [SymbolLetters; 3] = [
    SymbolLetters {
        text: "Load",
        at: (0.0, 0.0),
        ink_drop: -0.1,
        size: 9.0,
        title: true,
    },
    SymbolLetters {
        text: "+",
        at: (0.0, -16.0),
        ink_drop: -0.56,
        size: 8.0,
        title: false,
    },
    SymbolLetters {
        text: "\u{2212}",
        at: (0.0, 16.0),
        ink_drop: -0.56,
        size: 8.0,
        title: false,
    },
];
