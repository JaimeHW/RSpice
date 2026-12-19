//! Multi-bit converters: the Analog-to-Digital Converter and the
//! Digital-to-Analog Converter, placed from the Component shelf as library
//! cells whose pins follow their settings.
//!
//! A converter runs the engine's `adc` or `dac` code model. Its Bits and its
//! modes (the input, the reference, the sampling or update clock and a DAC's
//! output) decide which pins it draws, so the placement freezes the shape it
//! was drawn for, and an edit that asks for another shape redraws it
//! ([`conform_converter`]). The pins are named for the part (`IN`, `CLK`,
//! `D7` to `D0`, `REF+`), not for the code model's ports; the netlister maps
//! them onto the ports by name.

use serde::{Deserialize, Serialize};

use super::{
    component::{Component, LibraryCellInstance},
    port::{PinRole, PortDirection, PortSpec},
};
use crate::symbol_generation::{
    GeneratedSymbol, InterfacePin, PinMark, generate_titled_interface_symbol,
};

/// Which converter a part is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConverterKind {
    Adc,
    Dac,
}

/// One converter the shelf offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConverterDescriptor {
    pub stable_id: &'static str,
    pub kind: ConverterKind,
    pub display_name: &'static str,
    /// The code model a placement runs.
    pub model_type: &'static str,
    /// The text the symbol letters in its body.
    pub label: &'static str,
    /// What a reader may type for the part on the Component shelf besides its
    /// display name.
    pub keywords: &'static [&'static str],
}

static CONVERTERS: [ConverterDescriptor; 2] = [
    ConverterDescriptor {
        stable_id: "rspice.converter.adc",
        kind: ConverterKind::Adc,
        display_name: "Analog-to-Digital Converter",
        model_type: "adc",
        label: "ADC",
        keywords: &[
            "adc",
            "a/d",
            "converter",
            "quantizer",
            "sar",
            "flash",
            "adc bridge",
        ],
    },
    ConverterDescriptor {
        stable_id: "rspice.converter.dac",
        kind: ConverterKind::Dac,
        display_name: "Digital-to-Analog Converter",
        model_type: "dac",
        label: "DAC",
        keywords: &["dac", "d/a", "converter", "r-2r", "dac bridge"],
    },
];

pub fn converter_parts() -> &'static [ConverterDescriptor] {
    &CONVERTERS
}

pub fn converter_part(stable_id: &str) -> Option<&'static ConverterDescriptor> {
    CONVERTERS
        .iter()
        .find(|descriptor| descriptor.stable_id == stable_id)
}

/// The widest word the code models take: the word is computed in f64, and
/// 52 bits still resolve one LSB.
pub const CONVERTER_BITS_MAX: usize = 52;

/// The settings of a converter's sheet. Each choice stores its label.
pub mod setting {
    pub const BITS: &str = "bits";
    pub const CODING: &str = "coding";
    pub const QUANTIZE: &str = "quantize";
    pub const INPUT: &str = "input";
    pub const REFERENCE: &str = "reference";
    pub const RANGE_LOW: &str = "vmin";
    pub const RANGE_HIGH: &str = "vmax";
    pub const CURRENT_LOW: &str = "imin";
    pub const CURRENT_HIGH: &str = "imax";
    pub const SAMPLING: &str = "sampling";
    pub const OUTPUT: &str = "output";
    pub const OUTPUT_RESISTANCE: &str = "rout";
    pub const UPDATE: &str = "update";
    pub const EDGE: &str = "edge";
    pub const CONVERSION_TIME: &str = "delay";
    pub const READY_DELAY: &str = "rdy_delay";
    pub const SETTLING_TIME: &str = "settle";
    pub const OFFSET: &str = "offset";
    pub const GAIN_ERROR: &str = "gain_error";
}

/// The labels of the settings that are choices.
pub mod choice {
    pub const STRAIGHT_BINARY: &str = "Straight binary";
    pub const TWOS_COMPLEMENT: &str = "Two's complement";
    pub const HALF_LSB: &str = "At half an LSB";
    pub const WHOLE_LSB: &str = "At whole LSBs";
    pub const SINGLE_ENDED: &str = "Single-ended";
    pub const DIFFERENTIAL: &str = "Differential";
    pub const FIXED_RANGE: &str = "Fixed range";
    pub const REFERENCE_PINS: &str = "REF+ and REF- pins";
    pub const CLOCK_EDGE: &str = "On a clock edge";
    pub const CONTINUOUSLY: &str = "Continuously";
    pub const RISING: &str = "Rising";
    pub const FALLING: &str = "Falling";
    pub const FIXED_VOLTAGE: &str = "Fixed voltage range";
    pub const VOLTAGE_FROM_PINS: &str = "Voltage from REF pins";
    pub const CURRENT: &str = "Current";
    pub const WORD_CHANGES: &str = "When the word changes";
}

/// What a sheet shows a setting as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingForm {
    /// A whole number of bits.
    Bits,
    /// One of these labels, the first the default.
    Choice(&'static [&'static str]),
    /// A value or expression in `unit`, defaulting to `default`; an empty
    /// default reads as `blank`.
    Number {
        unit: &'static str,
        default: &'static str,
        /// A time, which cannot be negative.
        time: bool,
        blank: Option<&'static str>,
    },
}

/// One row of a converter's sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConverterSetting {
    pub name: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub form: SettingForm,
    /// Shown only while this other setting holds this label.
    pub shown_when: Option<(&'static str, &'static str)>,
    /// The setting decides which pins the part draws, so a sweep cannot vary
    /// it.
    pub shapes_pins: bool,
}

const fn row(
    name: &'static str,
    label: &'static str,
    category: &'static str,
    description: &'static str,
    form: SettingForm,
) -> ConverterSetting {
    ConverterSetting {
        name,
        label,
        category,
        description,
        form,
        shown_when: None,
        shapes_pins: false,
    }
}

const fn number(unit: &'static str, default: &'static str) -> SettingForm {
    SettingForm::Number {
        unit,
        default,
        time: false,
        blank: None,
    }
}

const fn time(default: &'static str) -> SettingForm {
    SettingForm::Number {
        unit: "s",
        default,
        time: true,
        blank: None,
    }
}

impl ConverterSetting {
    const fn when(mut self, setting: &'static str, label: &'static str) -> Self {
        self.shown_when = Some((setting, label));
        self
    }

    const fn shaping(mut self) -> Self {
        self.shapes_pins = true;
        self
    }

    /// The value a placement that does not set it reads.
    pub fn default_value(&self) -> &'static str {
        match self.form {
            SettingForm::Bits => "8",
            SettingForm::Choice(labels) => labels[0],
            SettingForm::Number { default, .. } => default,
        }
    }
}

use choice::*;
use setting::*;

const CODINGS: &[&str] = &[STRAIGHT_BINARY, TWOS_COMPLEMENT];
const EDGES: &[&str] = &[RISING, FALLING];

const BITS_ROW: ConverterSetting = row(
    BITS,
    "Bits",
    "Conversion",
    "How many bits the word has, from 1 to 52.",
    SettingForm::Bits,
)
.shaping();

const CODING_ROW: ConverterSetting = row(
    CODING,
    "Coding",
    "Conversion",
    "Straight binary puts code 0 at the low end of the range. Two's complement is the same \
     pattern with the MSB inverted, so code 0 is mid-range.",
    SettingForm::Choice(CODINGS),
);

const ERROR_ROWS: [ConverterSetting; 2] = [
    row(
        OFFSET,
        "Offset error",
        "Errors",
        "An offset added to every reading, in LSB.",
        number("LSB", "0"),
    ),
    row(
        GAIN_ERROR,
        "Gain error",
        "Errors",
        "The error at full scale, in LSB.",
        number("LSB", "0"),
    ),
];

static ADC_SETTINGS: [ConverterSetting; 13] = [
    BITS_ROW,
    CODING_ROW,
    row(
        QUANTIZE,
        "Code transitions",
        "Conversion",
        "At half an LSB rounds the reading to the nearest code, as PSpice does. At whole LSBs \
         truncates it, as Xyce and ngspice do.",
        SettingForm::Choice(&[HALF_LSB, WHOLE_LSB]),
    ),
    row(
        INPUT,
        "Input",
        "Analog input",
        "Single-ended reads IN against ground. Differential reads IN+ against IN-.",
        SettingForm::Choice(&[SINGLE_ENDED, DIFFERENTIAL]),
    )
    .shaping(),
    row(
        REFERENCE,
        "Reference",
        "Analog input",
        "A fixed range, or the range between the voltages on the REF+ and REF- pins.",
        SettingForm::Choice(&[FIXED_RANGE, REFERENCE_PINS]),
    )
    .shaping(),
    row(
        RANGE_LOW,
        "Input range low",
        "Analog input",
        "The input that reads code 0 in straight binary.",
        number("V", "0"),
    )
    .when(REFERENCE, FIXED_RANGE),
    row(
        RANGE_HIGH,
        "Input range high",
        "Analog input",
        "The top of the range, one LSB above the input that reads the top code.",
        number("V", "1"),
    )
    .when(REFERENCE, FIXED_RANGE),
    row(
        SAMPLING,
        "Sampling",
        "Timing",
        "On a clock edge samples the input at each edge on CLK. Continuously follows the input.",
        SettingForm::Choice(&[CLOCK_EDGE, CONTINUOUSLY]),
    )
    .shaping(),
    row(
        EDGE,
        "Clock edge",
        "Timing",
        "The edge on CLK that takes a sample.",
        SettingForm::Choice(EDGES),
    )
    .when(SAMPLING, CLOCK_EDGE),
    row(
        CONVERSION_TIME,
        "Conversion time",
        "Timing",
        "The time from a sample to its word.",
        time("0"),
    ),
    row(
        READY_DELAY,
        "Ready delay",
        "Timing",
        "The time from a new word to RDY rising. RDY falls at the sampling edge.",
        time("0"),
    )
    .when(SAMPLING, CLOCK_EDGE),
    ERROR_ROWS[0],
    ERROR_ROWS[1],
];

static DAC_SETTINGS: [ConverterSetting; 13] = [
    BITS_ROW,
    CODING_ROW,
    row(
        OUTPUT,
        "Output",
        "Range",
        "A voltage over a fixed range, a voltage over the range between REF+ and REF-, or a \
         current flowing out of OUT into the circuit.",
        SettingForm::Choice(&[FIXED_VOLTAGE, VOLTAGE_FROM_PINS, CURRENT]),
    )
    .shaping(),
    row(
        RANGE_LOW,
        "Output range low",
        "Range",
        "The output at code 0 in straight binary.",
        number("V", "0"),
    )
    .when(OUTPUT, FIXED_VOLTAGE),
    row(
        RANGE_HIGH,
        "Output range high",
        "Range",
        "The top of the range, one LSB above the output at the top code.",
        number("V", "1"),
    )
    .when(OUTPUT, FIXED_VOLTAGE),
    row(
        CURRENT_LOW,
        "Output range low",
        "Range",
        "The current at code 0 in straight binary.",
        number("A", "0"),
    )
    .when(OUTPUT, CURRENT),
    row(
        CURRENT_HIGH,
        "Output range high",
        "Range",
        "The top of the range, one LSB above the current at the top code.",
        number("A", "1m"),
    )
    .when(OUTPUT, CURRENT),
    row(
        OUTPUT_RESISTANCE,
        "Output resistance",
        "Range",
        "A resistance in series with a voltage output, or across a current output. Blank is \
         an ideal source.",
        SettingForm::Number {
            unit: "\u{3a9}",
            default: "",
            time: false,
            blank: Some("Ideal"),
        },
    ),
    row(
        UPDATE,
        "Update",
        "Timing",
        "When the word changes follows the word at once. On a clock edge takes the word at each \
         edge on CLK.",
        SettingForm::Choice(&[WORD_CHANGES, CLOCK_EDGE]),
    )
    .shaping(),
    row(
        EDGE,
        "Clock edge",
        "Timing",
        "The edge on CLK that takes the word.",
        SettingForm::Choice(EDGES),
    )
    .when(UPDATE, CLOCK_EDGE),
    row(
        SETTLING_TIME,
        "Settling time",
        "Timing",
        "The time the output takes to ramp to each new level, whatever its size.",
        time("10n"),
    ),
    ERROR_ROWS[0],
    ERROR_ROWS[1],
];

/// The rows of a converter's sheet, in sheet order.
pub fn converter_settings(kind: ConverterKind) -> &'static [ConverterSetting] {
    match kind {
        ConverterKind::Adc => &ADC_SETTINGS,
        ConverterKind::Dac => &DAC_SETTINGS,
    }
}

/// What a converter's pins are drawn for: its Bits and its modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConverterShape {
    pub bits: usize,
    /// An ADC reads IN+ against IN-.
    #[serde(default)]
    pub differential: bool,
    /// The range comes from the REF+ and REF- pins.
    #[serde(default)]
    pub reference_pins: bool,
    /// It samples (ADC) or updates (DAC) on a clock edge.
    #[serde(default)]
    pub clocked: bool,
    /// A DAC's output is a current.
    #[serde(default)]
    pub current: bool,
}

/// A placement's frozen converter identity and the shape its pins were drawn
/// for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuiltinConverterInstance {
    pub stable_id: String,
    pub shape: ConverterShape,
}

/// The value of `name` in a placement's parameters, or its default.
pub fn setting_value(
    kind: ConverterKind,
    params: &std::collections::HashMap<String, String>,
    name: &str,
) -> String {
    params
        .get(name)
        .map(|value| value.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            converter_settings(kind)
                .iter()
                .find(|setting| setting.name == name)
                .map_or("", ConverterSetting::default_value)
                .to_owned()
        })
}

/// The shape a converter's parameters ask for.
pub fn converter_shape(
    kind: ConverterKind,
    params: &std::collections::HashMap<String, String>,
) -> Result<ConverterShape, String> {
    let value = |name: &str| setting_value(kind, params, name);
    let bits = value(BITS);
    let bits = bits
        .parse::<usize>()
        .ok()
        .filter(|bits| (1..=CONVERTER_BITS_MAX).contains(bits))
        .ok_or_else(|| format!("Bits takes a whole number from 1 to {CONVERTER_BITS_MAX}."))?;
    let shape = match kind {
        ConverterKind::Adc => ConverterShape {
            bits,
            differential: value(INPUT) == DIFFERENTIAL,
            reference_pins: value(REFERENCE) == REFERENCE_PINS,
            clocked: value(SAMPLING) == CLOCK_EDGE,
            current: false,
        },
        ConverterKind::Dac => {
            let output = value(OUTPUT);
            ConverterShape {
                bits,
                differential: false,
                reference_pins: output == VOLTAGE_FROM_PINS,
                clocked: value(UPDATE) == CLOCK_EDGE,
                current: output == CURRENT,
            }
        }
    };
    Ok(shape)
}

/// One pin a converter draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConverterPin {
    pub name: String,
    pub direction: PortDirection,
    pub role: PinRole,
    pub mark: PinMark,
}

/// The name of the word's bit `index`.
pub fn bit_pin(index: usize) -> String {
    format!("D{index}")
}

/// The pins a converter of `shape` draws, in interface order: an ADC's
/// inputs, CLK, REF+ and REF-, then its word from the MSB down, OVR and RDY;
/// a DAC's word from the MSB down, CLK, REF+ and REF-, then OUT.
pub fn converter_pins(kind: ConverterKind, shape: ConverterShape) -> Vec<ConverterPin> {
    let pin = |name: &str, role: PinRole, mark: PinMark| ConverterPin {
        name: name.to_owned(),
        direction: match role {
            PinRole::Output => PortDirection::Out,
            _ => PortDirection::In,
        },
        role,
        mark,
    };
    let clock = shape
        .clocked
        .then(|| pin("CLK", PinRole::Input, PinMark::Clock));
    let references = shape.reference_pins.then(|| {
        [
            pin("REF+", PinRole::PositiveSupply, PinMark::Plain),
            pin("REF-", PinRole::NegativeSupply, PinMark::Plain),
        ]
    });
    let word = |role: PinRole| {
        (0..shape.bits)
            .rev()
            .map(move |index| pin(&bit_pin(index), role, PinMark::Plain))
    };
    let mut pins = Vec::new();
    match kind {
        ConverterKind::Adc => {
            if shape.differential {
                pins.push(pin("IN+", PinRole::Input, PinMark::Plain));
                pins.push(pin("IN-", PinRole::Input, PinMark::Plain));
            } else {
                pins.push(pin("IN", PinRole::Input, PinMark::Plain));
            }
            pins.extend(clock.clone());
            pins.extend(references.into_iter().flatten());
            pins.extend(word(PinRole::Output));
            pins.push(pin("OVR", PinRole::Output, PinMark::Plain));
            if shape.clocked {
                pins.push(pin("RDY", PinRole::Output, PinMark::Plain));
            }
        }
        ConverterKind::Dac => {
            pins.extend(word(PinRole::Input));
            pins.extend(clock);
            pins.extend(references.into_iter().flatten());
            let mark = if shape.current {
                PinMark::CurrentOut
            } else {
                PinMark::Plain
            };
            pins.push(pin("OUT", PinRole::Output, mark));
        }
    }
    pins
}

/// The binding of a placement of `descriptor` drawn for `shape`.
pub fn converter_binding(
    descriptor: &ConverterDescriptor,
    shape: ConverterShape,
) -> LibraryCellInstance {
    let pins = converter_pins(descriptor.kind, shape);
    let ports = pins
        .iter()
        .map(|pin| PortSpec {
            name: pin.name.clone(),
            direction: pin.direction,
        })
        .collect::<Vec<_>>();
    let roles = pins.iter().map(|pin| pin.role).collect::<Vec<_>>();
    let mut binding = LibraryCellInstance::new("rspice", descriptor.model_type, "converter");
    binding.module_name = Some(descriptor.model_type.to_owned());
    binding.reference_prefix = Some("A".to_owned());
    binding.parameter_order = converter_settings(descriptor.kind)
        .iter()
        .map(|setting| setting.name.to_owned())
        .collect();
    binding.bind_interface_with_roles(&ports, &roles);
    // REF+ and REF- stand where rails stand, but they are inputs a source
    // drives, as the design rules read them.
    binding.terminal_dirs = ports.iter().map(|port| port.direction).collect();
    binding.builtin_converter = Some(BuiltinConverterInstance {
        stable_id: descriptor.stable_id.to_owned(),
        shape,
    });
    binding
}

/// The binding a new placement of `descriptor` takes: the default shape.
pub fn converter_library_binding(descriptor: &ConverterDescriptor) -> LibraryCellInstance {
    let shape = converter_shape(descriptor.kind, &Default::default())
        .expect("the default settings draw a converter");
    converter_binding(descriptor, shape)
}

/// The converter `binding` places, checked against the pins it binds.
pub fn validate_converter_binding(
    binding: &LibraryCellInstance,
) -> Result<(&'static ConverterDescriptor, ConverterShape), String> {
    let contract = binding
        .builtin_converter
        .as_ref()
        .ok_or_else(|| "the binding is not a converter".to_owned())?;
    let descriptor = converter_part(&contract.stable_id)
        .ok_or_else(|| format!("no converter is called '{}'", contract.stable_id))?;
    let expected = converter_binding(descriptor, contract.shape);
    if binding.terminal_order != expected.terminal_order {
        return Err(format!(
            "this {} has pins that do not match its settings; place a new one",
            descriptor.display_name
        ));
    }
    Ok((descriptor, contract.shape))
}

/// The symbol a converter placement draws: the generated block with its
/// pins where their roles put them, the clock wedge on CLK, a current
/// output's arrow on OUT, and "ADC" or "DAC" in the body.
pub fn converter_block_symbol(binding: &LibraryCellInstance) -> Option<GeneratedSymbol> {
    let (descriptor, shape) = validate_converter_binding(binding).ok()?;
    let pins = converter_pins(descriptor.kind, shape);
    let ports = pins
        .iter()
        .map(|pin| PortSpec {
            name: pin.name.clone(),
            direction: pin.direction,
        })
        .collect::<Vec<_>>();
    let marks = pins
        .iter()
        .map(|pin| InterfacePin {
            role: pin.role,
            mark: pin.mark,
        })
        .collect::<Vec<_>>();
    Some(generate_titled_interface_symbol(
        &ports,
        &marks,
        descriptor.label,
    ))
}

/// Redraw a converter placement for the shape its parameters now ask for.
/// Its pins keep their names, so a caller can carry each wire to the pin of
/// the same name.
pub fn conform_converter(component: &mut Component) -> Result<(), String> {
    let Some(binding) = component
        .library_cell
        .as_ref()
        .filter(|binding| binding.builtin_converter.is_some())
    else {
        return Ok(());
    };
    let (descriptor, shape) = validate_converter_binding(binding)?;
    let params = crate::parameters::parse_params_string(&component.params);
    let wanted = converter_shape(descriptor.kind, &params)?;
    validate_converter_settings(descriptor.kind, &params)?;
    if wanted != shape || component.source_symbol().is_none() {
        component.library_cell = Some(converter_binding(descriptor, wanted));
        draw_converter(component);
    }
    Ok(())
}

/// Refuse settings a converter cannot run: a range whose high end is not
/// above its low end, or a negative time. A setting the sheet hides is not
/// read, and a value written as an expression is left to the run.
pub fn validate_converter_settings(
    kind: ConverterKind,
    params: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let settings = converter_settings(kind);
    let shown = |setting: &&ConverterSetting| {
        setting
            .shown_when
            .is_none_or(|(name, label)| setting_value(kind, params, name) == label)
    };
    let number = |setting: &ConverterSetting| {
        rspice_vocabulary::quantity::engineering::parse_engineering_value(&setting_value(
            kind,
            params,
            setting.name,
        ))
        .ok()
    };
    let row = |name: &str| {
        settings
            .iter()
            .filter(shown)
            .find(|setting| setting.name == name)
    };
    for (low, high) in [(RANGE_LOW, RANGE_HIGH), (CURRENT_LOW, CURRENT_HIGH)] {
        if let (Some(low), Some(high)) = (row(low), row(high))
            && let (Some(bottom), Some(top)) = (number(low), number(high))
            && top <= bottom
        {
            return Err(format!("{} must be above {}.", high.label, low.label));
        }
    }
    for setting in settings.iter().filter(shown) {
        if let SettingForm::Number { time: true, .. } = setting.form
            && number(setting).is_some_and(|value| value < 0.0)
        {
            return Err(format!("{} cannot be negative.", setting.label));
        }
    }
    Ok(())
}

/// Each pin of a converter by name, where it stands.
fn named_pins(component: &Component) -> Vec<(String, rspice_design_model::Point)> {
    let Some(binding) = component
        .library_cell
        .as_ref()
        .filter(|binding| binding.builtin_converter.is_some())
    else {
        return Vec::new();
    };
    binding
        .terminal_order
        .iter()
        .cloned()
        .zip(
            component
                .terminal_positions()
                .into_iter()
                .map(|(_, point)| point),
        )
        .collect()
}

/// Carry the wires on each redrawn converter's pins to where the pins went,
/// squared as a move squares them. `before` holds the parts as they stood.
/// A pin the redraw keeps takes its wires with it; a pin it takes away
/// leaves its wires' ends where they were, for the dangling-wire check to
/// report. Returns whether any wire moved.
pub fn follow_redrawn_pins(
    document: &mut super::document::SchematicDocument,
    before: &[Component],
) -> bool {
    let mut moves: Vec<(rspice_design_model::Point, rspice_design_model::Point)> = Vec::new();
    for after in &document.components {
        let Some(old) = before.iter().find(|old| old.id == after.id) else {
            continue;
        };
        if old.library_cell == after.library_cell {
            continue;
        }
        let new_pins = named_pins(after);
        for (name, from) in named_pins(old) {
            if let Some((_, to)) = new_pins.iter().find(|(pin, _)| *pin == name)
                && *to != from
            {
                moves.push((from, *to));
            }
        }
    }
    if moves.is_empty() {
        return false;
    }
    let carried = |point: &rspice_design_model::Point| {
        moves
            .iter()
            .find(|(from, _)| from == point)
            .map(|(_, to)| *to)
    };
    let mut moved_any = false;
    for index in 0..document.wires.len() {
        let wire = &document.wires[index];
        let (Some(first), Some(last)) = (wire.points.first(), wire.points.last()) else {
            continue;
        };
        if carried(first).is_none() && carried(last).is_none() {
            continue;
        }
        let mut moved = wire.points.clone();
        let end = moved.len() - 1;
        for point in [0, end] {
            if let Some(to) = carried(&moved[point]) {
                moved[point] = to;
            }
        }
        let route = if wire.is_orthogonal() {
            super::movement::orthogonal_route_for_corresponding_points(
                document,
                wire.id,
                &wire.points,
                &moved,
            )
            .map_or(moved, |(route, _)| route)
        } else {
            moved
        };
        document.wires[index].points = route;
        moved_any = true;
    }
    moved_any
}

/// Give a converter placement the symbol its binding draws; leave any other
/// part alone.
pub fn draw_converter(component: &mut Component) {
    if let Some(symbol) = component
        .library_cell
        .as_ref()
        .and_then(converter_block_symbol)
    {
        component.set_source_symbol(crate::symbol::SymbolDocument::from_generated(symbol));
    }
}

/// The discipline of a converter's pin: the word and its clock, flags and
/// bits are logic; the analog input, the references and the output are
/// electrical.
pub fn converter_pin_discipline(pin: &str) -> super::port::PortDiscipline {
    let logic = pin.eq_ignore_ascii_case("CLK")
        || pin.eq_ignore_ascii_case("OVR")
        || pin.eq_ignore_ascii_case("RDY")
        || pin
            .strip_prefix(['D', 'd'])
            .is_some_and(|bit| !bit.is_empty() && bit.bytes().all(|byte| byte.is_ascii_digit()));
    if logic {
        super::port::PortDiscipline::Logic
    } else {
        super::port::PortDiscipline::Electrical
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;

    fn placed(stable_id: &str) -> Component {
        let descriptor = converter_part(stable_id).expect("a converter");
        let mut component = Component::new(1, ComponentType::CellInstance, Default::default())
            .with_library_cell(converter_library_binding(descriptor));
        conform_converter(&mut component).expect("the default settings");
        component
    }

    fn pins(component: &Component) -> Vec<&str> {
        component
            .library_cell
            .as_ref()
            .expect("a binding")
            .terminal_order
            .iter()
            .map(String::as_str)
            .collect()
    }

    #[test]
    fn a_new_adc_samples_on_a_clock_and_a_new_dac_follows_its_word() {
        let adc = placed("rspice.converter.adc");
        assert_eq!(
            pins(&adc),
            [
                "IN", "CLK", "D7", "D6", "D5", "D4", "D3", "D2", "D1", "D0", "OVR", "RDY"
            ]
        );
        assert_eq!(adc.terminal_positions().len(), 12);
        let dac = placed("rspice.converter.dac");
        assert_eq!(
            pins(&dac),
            ["D7", "D6", "D5", "D4", "D3", "D2", "D1", "D0", "OUT"]
        );
    }

    #[test]
    fn an_edit_redraws_the_pins_its_settings_ask_for() {
        let mut adc = placed("rspice.converter.adc");
        adc.params = "bits=2 input=Differential reference=\"REF+ and REF- pins\" \
                      sampling=Continuously"
            .to_owned();
        conform_converter(&mut adc).expect("settings the ADC takes");
        assert_eq!(
            pins(&adc),
            ["IN+", "IN-", "REF+", "REF-", "D1", "D0", "OVR"]
        );
        assert_eq!(adc.terminal_positions().len(), 7);
        let mut dac = placed("rspice.converter.dac");
        dac.params =
            "bits=1 output=\"Voltage from REF pins\" update=\"On a clock edge\"".to_owned();
        conform_converter(&mut dac).expect("settings the DAC takes");
        assert_eq!(pins(&dac), ["D0", "CLK", "REF+", "REF-", "OUT"]);
        dac.params = "bits=53".to_owned();
        assert_eq!(
            conform_converter(&mut dac),
            Err("Bits takes a whole number from 1 to 52.".to_owned())
        );
    }

    #[test]
    fn a_range_upside_down_or_a_negative_time_is_refused_in_the_part_words() {
        let mut adc = placed("rspice.converter.adc");
        adc.params = "vmin=1 vmax=0.5".to_owned();
        assert_eq!(
            conform_converter(&mut adc),
            Err("Input range high must be above Input range low.".to_owned())
        );
        // A range the sheet hides is not read.
        adc.params = "vmin=1 vmax=0.5 reference=\"REF+ and REF- pins\"".to_owned();
        assert_eq!(conform_converter(&mut adc), Ok(()));
        adc.params = "delay=-1n".to_owned();
        assert_eq!(
            conform_converter(&mut adc),
            Err("Conversion time cannot be negative.".to_owned())
        );
        let mut dac = placed("rspice.converter.dac");
        dac.params = "output=Current imin=1m imax=1m".to_owned();
        assert_eq!(
            conform_converter(&mut dac),
            Err("Output range high must be above Output range low.".to_owned())
        );
        dac.params = "settle=-5n".to_owned();
        assert_eq!(
            conform_converter(&mut dac),
            Err("Settling time cannot be negative.".to_owned())
        );
    }

    #[test]
    fn a_redraw_takes_the_wires_on_the_pins_it_keeps_along() {
        use crate::schematic::document::SchematicDocument;
        use crate::schematic::wire::Wire;
        let adc = placed("rspice.converter.adc");
        let pin = |component: &Component, name: &str| {
            named_pins(component)
                .into_iter()
                .find(|(pin, _)| pin == name)
                .map(|(_, point)| point)
                .expect("the pin")
        };
        let ovr = pin(&adc, "OVR");
        let d7 = pin(&adc, "D7");
        let d0 = pin(&adc, "D0");
        let away = |point: rspice_design_model::Point| {
            rspice_design_model::Point::new(point.x + 100, point.y)
        };
        let mut document = SchematicDocument {
            wires: vec![
                Wire::new(1, vec![away(ovr), ovr]),
                Wire::new(2, vec![d7, away(d7)]),
                Wire::new(3, vec![away(d0), d0]),
            ],
            ..SchematicDocument::default()
        };
        let before = vec![adc.clone()];
        let mut redrawn = adc;
        redrawn.params = "bits=4".to_owned();
        conform_converter(&mut redrawn).expect("four bits");
        document.components = vec![redrawn.clone()];
        assert!(follow_redrawn_pins(&mut document, &before));
        // OVR and D0 moved, and their wires still end on them, square; D7
        // went away, so its wire stays where it was.
        let ends = |id: u64| {
            let wire = document.wires.iter().find(|wire| wire.id == id).unwrap();
            (wire.points.clone(), wire.is_orthogonal())
        };
        let (ovr_wire, square) = ends(1);
        assert_eq!(ovr_wire.last(), Some(&pin(&redrawn, "OVR")), "{ovr_wire:?}");
        assert_eq!(ovr_wire.first(), Some(&away(ovr)));
        assert!(square, "{ovr_wire:?}");
        let (d0_wire, square) = ends(3);
        assert_eq!(d0_wire.last(), Some(&pin(&redrawn, "D0")), "{d0_wire:?}");
        assert!(square, "{d0_wire:?}");
        assert_eq!(ends(2).0, vec![d7, away(d7)]);
    }
}
