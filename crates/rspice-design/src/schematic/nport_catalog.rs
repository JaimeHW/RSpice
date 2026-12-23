//! The S-Parameter Block: an N-port run from a Touchstone file, placed from
//! the Component shelf as a library cell whose pins follow its file.
//!
//! The file says how many ports the block has, and the block's Return pins
//! setting says whether they share one return pin or have one each. The
//! placement freezes the shape it was drawn for, and an edit that asks for
//! another redraws it ([`conform_nport`]). The pins are named for the file's
//! ports, `1` to `N` with `Ref`, or `1+` and `1-` to `N+` and `N-`.

use std::collections::HashMap;

use rspice_design_model::Point;
use rspice_design_model::symbol_pin::SymbolPinSide;
use serde::{Deserialize, Serialize};

use super::{
    component::{Component, LibraryCellInstance},
    port::{PinRole, PortDirection, PortSpec},
};
use crate::symbol_generation::{
    GENERATED_LABEL_GUTTER, GENERATED_PIN_LABEL_SIZE, GENERATED_STUB, GeneratedBody, GeneratedPin,
    GeneratedSymbol, GeneratedTitle, PinLabel, PinMark,
};

/// The part's durable identity on the shelf and in a placement.
pub const NPORT_STABLE_ID: &str = "rspice.rf.s-parameter-block";
pub const NPORT_DISPLAY_NAME: &str = "S-Parameter Block";
/// The cell every placement of it binds.
pub const NPORT_CELL: &str = "s-parameter-block";
/// What a reader may type for the part besides its name.
pub const NPORT_KEYWORDS: &[&str] = &[
    "s parameters",
    "s-parameters",
    "sparam",
    "touchstone",
    "snp",
    "s2p",
    "nport",
    "n-port",
    "network",
    "scattering",
];
/// The keyword that heads the card of a block with a return per port, under
/// which the engine files it.
pub const PAIRS_KEYWORD: &str = "YLIN";
/// The name of the return the ports share.
pub const SHARED_RETURN: &str = "Ref";
/// The ports a block draws until it names a file.
const DEFAULT_PORTS: usize = 2;

/// The settings of the block's sheet. Each choice stores its label.
pub mod setting {
    pub const COPIES: &str = "m";
    pub const FILE: &str = "file";
    pub const RETURNS: &str = "returns";
    pub const INTERPOLATION: &str = "interp";
    pub const BELOW: &str = "dcextrap";
    pub const ABOVE: &str = "hfextrap";
    pub const PASSIVITY: &str = "passivity";
    pub const SMALL_SIGNAL: &str = "acmodel";
    /// In percent, as the sheet reads.
    pub const FIT_TOLERANCE: &str = "fit_tolerance";
    pub const MODEL_ORDER: &str = "ratorder";
    pub const ABSOLUTE_TOLERANCE: &str = "abserr";
    pub const TEMPERATURE_RISE: &str = "trise";
    pub const NOISE_MODEL: &str = "noisemodel";
    pub const NOISE: &str = "isnoisy";
    pub const FREQUENCY_SCALE: &str = "scale";
    pub const PASSIVITY_TOLERANCE: &str = "pabstol";
}

/// The labels of the settings that are choices.
pub mod choice {
    pub const ONE_SHARED: &str = "One shared";
    pub const ONE_PER_PORT: &str = "One per port";
    pub const LINEAR: &str = "Linear";
    pub const SPLINE: &str = "Spline";
    pub const CONSTANT: &str = "Constant";
    pub const UNWRAP: &str = "Unwrap";
    pub const CHECK: &str = "Check";
    pub const ENFORCE: &str = "Enforce";
    pub const FILE_DATA: &str = "File data";
    pub const FITTED_MODEL: &str = "Fitted model";
    pub const FILE_NOISE: &str = "File noise data";
    pub const THERMAL: &str = "Thermal";
}

use choice::*;
use setting::*;

/// What the sheet shows a setting as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NPortForm {
    /// The Touchstone file, with a way to find it.
    File,
    /// One of these labels, the first the default, each with the word the
    /// engine takes for it.
    Choice(&'static [(&'static str, &'static str)]),
    /// On or off, on by default.
    Switch,
    /// A value or expression in `unit`, defaulting to `default`; an empty
    /// default reads as `blank`.
    Number {
        unit: &'static str,
        default: &'static str,
        blank: Option<&'static str>,
        limit: NumberLimit,
    },
}

/// The values a number setting takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberLimit {
    Any,
    AboveZero,
    NotNegative,
    /// A whole number, one or more.
    Count,
}

/// One row of the block's sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NPortSetting {
    pub name: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub form: NPortForm,
    /// Shown under Advanced.
    pub advanced: bool,
}

const fn row(
    name: &'static str,
    label: &'static str,
    category: &'static str,
    description: &'static str,
    form: NPortForm,
) -> NPortSetting {
    NPortSetting {
        name,
        label,
        category,
        description,
        form,
        advanced: false,
    }
}

const fn number(unit: &'static str, default: &'static str, limit: NumberLimit) -> NPortForm {
    NPortForm::Number {
        unit,
        default,
        blank: None,
        limit,
    }
}

impl NPortSetting {
    const fn advanced(mut self) -> Self {
        self.advanced = true;
        self
    }

    /// The value a placement that does not set it reads.
    pub fn default_value(&self) -> &'static str {
        match self.form {
            NPortForm::File => "",
            NPortForm::Choice(labels) => labels[0].0,
            NPortForm::Switch => "true",
            NPortForm::Number { default, .. } => default,
        }
    }
}

const INSTANCE: &str = "Instance";
const DATA: &str = "Data";
const FREQUENCY: &str = "Frequency domain";
const TIME: &str = "Time-domain model";
const NOISE_GROUP: &str = "Noise";

static SETTINGS: [NPortSetting; 16] = [
    row(
        COPIES,
        "Parallel copies",
        INSTANCE,
        "How many of the block stand in parallel.",
        number("", "1", NumberLimit::AboveZero),
    ),
    row(
        FILE,
        "Touchstone file",
        DATA,
        "The .s1p to .sNp or .ts file with the network's S, Y or Z parameters. A relative path \
         is read from the schematic's folder.",
        NPortForm::File,
    ),
    row(
        RETURNS,
        "Return pins",
        DATA,
        "One shared gives every port the same return pin, Ref. One per port draws a pair of \
         pins for each port.",
        NPortForm::Choice(&[(ONE_SHARED, ""), (ONE_PER_PORT, "")]),
    ),
    row(
        INTERPOLATION,
        "Interpolation",
        FREQUENCY,
        "How a frequency between two of the file's points is read.",
        NPortForm::Choice(&[(LINEAR, "linear"), (SPLINE, "spline")]),
    ),
    row(
        BELOW,
        "Below the data",
        FREQUENCY,
        "Constant uses the file's lowest values down to DC. Unwrap carries their phase down to \
         DC.",
        NPortForm::Choice(&[(CONSTANT, "constant"), (UNWRAP, "unwrap")]),
    ),
    row(
        ABOVE,
        "Above the data",
        FREQUENCY,
        "Constant uses the file's highest values. Linear carries the last two points on.",
        NPortForm::Choice(&[(CONSTANT, "constant"), (LINEAR, "linear")]),
    ),
    row(
        PASSIVITY,
        "Passivity",
        FREQUENCY,
        "Check reports the points where the file has gain. Enforce brings them down to none.",
        NPortForm::Choice(&[(CHECK, "check"), (ENFORCE, "enforce")]),
    ),
    row(
        SMALL_SIGNAL,
        "Small-signal model",
        FREQUENCY,
        "File data reads the file. Fitted model reads the model a transient runs, so an AC \
         analysis shows what the transient sees.",
        NPortForm::Choice(&[(FILE_DATA, "freqdomain"), (FITTED_MODEL, "timedomain")]),
    ),
    row(
        FIT_TOLERANCE,
        "Fit tolerance",
        TIME,
        "How far the transient's model may be from the file, as a share of each value.",
        number("%", "1", NumberLimit::AboveZero),
    ),
    row(
        MODEL_ORDER,
        "Model order",
        TIME,
        "How many poles the transient's model has. Automatic adds poles until the model meets \
         the fit tolerance.",
        NPortForm::Number {
            unit: "",
            default: "",
            blank: Some("Automatic"),
            limit: NumberLimit::Count,
        },
    ),
    row(
        ABSOLUTE_TOLERANCE,
        "Absolute fit tolerance",
        TIME,
        "How far the transient's model may be from a value too small for the fit tolerance to \
         matter.",
        number("", "100u", NumberLimit::NotNegative),
    )
    .advanced(),
    row(
        TEMPERATURE_RISE,
        "Temperature rise",
        NOISE_GROUP,
        "How much warmer than the circuit the block is.",
        number("K", "0", NumberLimit::Any),
    ),
    row(
        NOISE_MODEL,
        "Noise model",
        NOISE_GROUP,
        "File noise data uses the noise parameters in the file, or thermal noise when it has \
         none. Thermal always uses the thermal noise of a passive network.",
        NPortForm::Choice(&[(FILE_NOISE, "external"), (THERMAL, "internal")]),
    ),
    row(
        NOISE,
        "Noise",
        NOISE_GROUP,
        "Whether the block adds noise.",
        NPortForm::Switch,
    ),
    row(
        FREQUENCY_SCALE,
        "Frequency scale",
        FREQUENCY,
        "Multiplies every frequency in the file.",
        number("", "1", NumberLimit::AboveZero),
    )
    .advanced(),
    row(
        PASSIVITY_TOLERANCE,
        "Passivity tolerance",
        FREQUENCY,
        "How far below no gain a point must be to pass the passivity check. A negative value \
         lets a point over by that much pass.",
        number("", "-1u", NumberLimit::Any),
    )
    .advanced(),
];

/// The rows of the block's sheet, in sheet order.
pub fn nport_settings() -> &'static [NPortSetting] {
    &SETTINGS
}

/// The row of the setting `name`.
pub fn nport_setting(name: &str) -> Option<&'static NPortSetting> {
    SETTINGS
        .iter()
        .find(|setting| setting.name.eq_ignore_ascii_case(name))
}

/// The value of `name` in a placement's parameters, or its default.
pub fn nport_value(params: &HashMap<String, String>, name: &str) -> String {
    params
        .get(name)
        .map(|value| value.trim().trim_matches(['"', '\'']).trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            nport_setting(name)
                .map_or("", NPortSetting::default_value)
                .to_owned()
        })
}

/// What a block's pins are drawn for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NPortShape {
    pub ports: usize,
    /// Each port has a return pin of its own. A block with one port has one
    /// return either way, and is drawn as if it shared it.
    #[serde(default)]
    pub separate_returns: bool,
}

/// A placement's frozen identity and the shape its pins were drawn for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuiltinNPortInstance {
    pub shape: NPortShape,
    /// The project's Touchstone file a placement still to be made is armed
    /// with. The part placed names it in its parameters and holds none here.
    #[serde(skip)]
    pub armed_file: Option<String>,
}

/// The shape a block's parameters ask for: the port count its file's name
/// states, or, for a name that states none, `held`, the count the block is
/// drawn with.
pub fn nport_shape(params: &HashMap<String, String>, held: usize) -> Result<NPortShape, String> {
    let file = nport_value(params, FILE);
    let named = rspice_touchstone::ports_from_file_name(&file)
        .map_err(|error| format!("'{file}' cannot be read: {error}."))?;
    let ports = named.unwrap_or(held);
    let separate_returns = ports > 1 && nport_value(params, RETURNS) == ONE_PER_PORT;
    let most = crate::symbol::MAX_SYMBOL_PINS;
    let pins = if separate_returns {
        ports.checked_mul(2)
    } else {
        ports.checked_add(1)
    };
    if pins.is_none_or(|pins| pins > most) {
        return Err(format!(
            "'{file}' names {ports} ports. A symbol draws at most {most} pins."
        ));
    }
    Ok(NPortShape {
        ports,
        separate_returns,
    })
}

/// The pins a block of `shape` draws, in the order its card names their
/// nodes: every port and then the shared return, or each port's pair.
pub fn nport_pins(shape: NPortShape) -> Vec<String> {
    let ports = 1..=shape.ports;
    if shape.separate_returns {
        ports
            .flat_map(|port| [format!("{port}+"), format!("{port}-")])
            .collect()
    } else {
        ports
            .map(|port| port.to_string())
            .chain([SHARED_RETURN.to_owned()])
            .collect()
    }
}

fn nport_ports(shape: NPortShape) -> Vec<PortSpec> {
    nport_pins(shape)
        .into_iter()
        .map(|name| PortSpec {
            name,
            direction: PortDirection::InOut,
        })
        .collect()
}

/// The binding of a block drawn for `shape`.
pub fn nport_binding(shape: NPortShape) -> LibraryCellInstance {
    let ports = nport_ports(shape);
    let roles = vec![PinRole::Bidirectional; ports.len()];
    let mut binding = LibraryCellInstance::new("rspice", NPORT_CELL, "nport");
    binding.reference_prefix = Some("S".to_owned());
    binding.parameter_order = SETTINGS
        .iter()
        .map(|setting| setting.name.to_owned())
        .collect();
    binding.bind_interface_with_roles(&ports, &roles);
    binding.builtin_nport = Some(BuiltinNPortInstance {
        shape,
        armed_file: None,
    });
    binding
}

/// The binding a placement of the project's Touchstone file `file`, of
/// `ports` ports, takes: the part placed names the file.
pub fn nport_file_binding(file: &str, ports: usize) -> LibraryCellInstance {
    let mut binding = nport_binding(NPortShape {
        ports,
        separate_returns: false,
    });
    if let Some(nport) = &mut binding.builtin_nport {
        nport.armed_file = Some(file.to_owned());
    }
    binding
}

/// Give the part `component` just placed from an armed file that file.
pub(super) fn take_armed_file(component: &mut Component) {
    let Some(nport) = component
        .library_cell
        .as_mut()
        .and_then(|binding| binding.builtin_nport.as_mut())
    else {
        return;
    };
    let Some(file) = nport.armed_file.take() else {
        return;
    };
    let mut params = crate::parameters::parse_params_string(&component.params);
    params.insert(FILE.to_owned(), file);
    component.params = crate::parameters::format_params_string(&params);
}

/// The binding a new placement takes: two ports and a shared return, until
/// it names a file.
pub fn nport_library_binding() -> LibraryCellInstance {
    nport_binding(NPortShape {
        ports: DEFAULT_PORTS,
        separate_returns: false,
    })
}

/// The shape of the block `binding` places, checked against the pins it
/// binds.
pub fn validate_nport_binding(binding: &LibraryCellInstance) -> Result<NPortShape, String> {
    let shape = binding
        .builtin_nport
        .as_ref()
        .ok_or_else(|| "the binding is not an S-parameter block".to_owned())?
        .shape;
    if binding.terminal_order != nport_pins(shape) {
        return Err(
            "this S-parameter block has pins that do not match its file; place a new one"
                .to_owned(),
        );
    }
    Ok(shape)
}

/// The routing grid, which every pin stands on.
const GRID: i32 = 10;

/// The symbol a block draws: ports 1 to half of them down the left and the
/// rest down the right, "S2P" for a 2-port in the body, and the shared
/// return below.
pub fn nport_block_symbol(binding: &LibraryCellInstance) -> Option<GeneratedSymbol> {
    let shape = validate_nport_binding(binding).ok()?;
    let ports = nport_ports(shape);
    let title = format!("S{}P", shape.ports);
    let pins_per_port = if shape.separate_returns { 2 } else { 1 };
    let on_left = shape.ports.div_ceil(2) * pins_per_port;
    let on_right = (shape.ports * pins_per_port) - on_left;
    let pitch = if shape.separate_returns {
        GRID
    } else {
        2 * GRID
    };
    let span = |count: usize| (count.max(1) as i32 - 1) * pitch;
    let rows = on_left.max(on_right);
    // The pins stand on the grid and the body is centred on them: with an
    // even number of them a grid step apart, between two grid lines.
    let top = -((span(rows) / 2 + GRID - 1) / GRID * GRID);
    let centre = top + span(rows) / 2;
    let half_height = if shape.separate_returns {
        (span(rows) / 2 + GRID).max(2 * GRID)
    } else {
        // A band above the pins for the title, and one below for Ref.
        span(rows) / 2 + 2 * GRID
    };
    let advance = |text: &str, size: f32| text.chars().count() as f32 * size * 0.6;
    let widest = ports
        .iter()
        .take(shape.ports * pins_per_port)
        .map(|port| advance(&port.name, GENERATED_PIN_LABEL_SIZE))
        .fold(0.0, f32::max);
    let half_width = GENERATED_LABEL_GUTTER as f32 + widest + 3.0 + advance(&title, 9.0) / 2.0;
    let half_width = ((half_width / GRID as f32).ceil() as i32 * GRID).max(2 * GRID);
    let bottom = centre + half_height;
    let side_pin = |index: usize| {
        let (side, x, row, count) = if index < on_left {
            (
                SymbolPinSide::Left,
                -half_width - GENERATED_STUB,
                index,
                on_left,
            )
        } else {
            (
                SymbolPinSide::Right,
                half_width + GENERATED_STUB,
                index - on_left,
                on_right,
            )
        };
        // A shorter side is centred on the longer one.
        let top = top + (span(rows) - span(count)) / 2;
        (side, Point::new(x, top + row as i32 * pitch))
    };
    let mut labels = vec![PinLabel::Inside; ports.len()];
    let pins: Vec<GeneratedPin> = ports
        .iter()
        .enumerate()
        .map(|(index, port)| {
            let (side, offset) = if port.name == SHARED_RETURN {
                labels[index] = PinLabel::Level;
                (
                    SymbolPinSide::Bottom,
                    Point::new(0, bottom + GENERATED_STUB),
                )
            } else {
                side_pin(index)
            };
            GeneratedPin {
                name: port.name.clone(),
                direction: port.direction,
                side,
                offset,
            }
        })
        .collect();
    let count = pins.len();
    let reach = pins
        .iter()
        .map(|pin| pin.offset.y.abs())
        .chain([(centre - half_height).abs(), bottom.abs()])
        .max()
        .unwrap_or(0);
    Some(GeneratedSymbol {
        pins,
        width: 2 * (half_width + GENERATED_STUB),
        height: 2 * reach,
        body: GeneratedBody::Block,
        body_extent: (
            Point::new(-half_width, centre - half_height),
            Point::new(half_width, bottom),
        ),
        labels,
        marks: vec![PinMark::Plain; count],
        title: Some(GeneratedTitle {
            text: title,
            at: Point::new(
                0,
                if shape.separate_returns {
                    centre
                } else {
                    centre - half_height + GRID
                },
            ),
        }),
    })
}

/// The name of the file a placed block runs from, without its folder, or
/// nothing while it names none. `None` for any other part.
pub fn placed_file_name(component: &Component) -> Option<String> {
    component.library_cell.as_ref()?.builtin_nport.as_ref()?;
    let params = crate::parameters::parse_params_string(&component.params);
    let file = nport_value(&params, setting::FILE);
    Some(file.rsplit(['/', '\\']).next().unwrap_or("").to_owned())
}

/// Where a block's Touchstone file may be when it is not one of the project's
/// model files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFolder {
    /// In the design's folder.
    Saved,
    /// In the folder the project is saved in, once it is saved.
    NotYetSaved,
    /// The browser reads no file by its name.
    Nowhere,
}

/// What is said of a Touchstone file that is not there.
pub fn missing_file(stored: &str, folder: FileFolder) -> String {
    match folder {
        FileFolder::Saved => {
            format!("No file '{stored}' next to the schematic or among the project's model files.")
        }
        FileFolder::NotYetSaved => format!(
            "No file '{stored}' among the project's model files. Save the project to use a file \
             next to it."
        ),
        FileFolder::Nowhere => format!("No file '{stored}' among the project's model files."),
    }
}

/// Redraw a block for the shape its parameters now ask for, and leave any
/// other part alone.
pub fn conform_nport(component: &mut Component) -> Result<(), String> {
    conform_to(component, None)
}

/// Redraw a block whose file's name does not state its port count for the
/// count read from the file, `ports`.
pub fn conform_nport_to(component: &mut Component, ports: usize) -> Result<(), String> {
    conform_to(component, Some(ports))
}

fn conform_to(component: &mut Component, read: Option<usize>) -> Result<(), String> {
    let Some(binding) = component
        .library_cell
        .as_ref()
        .filter(|binding| binding.builtin_nport.is_some())
    else {
        return Ok(());
    };
    let shape = validate_nport_binding(binding)?;
    let params = crate::parameters::parse_params_string(&component.params);
    let wanted = nport_shape(&params, read.unwrap_or(shape.ports))?;
    validate_nport_settings(&params)?;
    if wanted != shape || component.source_symbol().is_none() {
        component.library_cell = Some(nport_binding(wanted));
        super::redrawn_pins::draw(component);
    }
    Ok(())
}

/// Refuse a number the block cannot run with. A value written as an
/// expression is left to the run.
pub fn validate_nport_settings(params: &HashMap<String, String>) -> Result<(), String> {
    for setting in &SETTINGS {
        let NPortForm::Number { limit, .. } = setting.form else {
            continue;
        };
        let text = nport_value(params, setting.name);
        let Ok(value) = rspice_vocabulary::quantity::engineering::parse_engineering_value(&text)
        else {
            continue;
        };
        let label = setting.label;
        match limit {
            NumberLimit::AboveZero if value <= 0.0 => {
                return Err(format!("{label} must be above zero."));
            }
            NumberLimit::NotNegative if value < 0.0 => {
                return Err(format!("{label} cannot be negative."));
            }
            NumberLimit::Count if value < 1.0 || value.fract() != 0.0 => {
                return Err(format!("{label} takes a whole number, one or more."));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;

    fn placed(params: &str) -> Component {
        let mut component = Component::new(1, ComponentType::CellInstance, Default::default())
            .with_library_cell(nport_library_binding());
        component.params = params.to_owned();
        conform_nport(&mut component).expect("settings the block takes");
        component
    }

    fn pins(component: &Component) -> Vec<String> {
        component
            .library_cell
            .as_ref()
            .expect("a binding")
            .terminal_order
            .clone()
    }

    #[test]
    fn the_pins_follow_the_file_and_its_returns() {
        assert_eq!(pins(&placed("")), ["1", "2", "Ref"]);
        assert_eq!(pins(&placed("file=\"parts/load.S1P\"")), ["1", "Ref"]);
        assert_eq!(
            pins(&placed("file=load.s1p returns=\"One per port\"")),
            ["1", "Ref"]
        );
        assert_eq!(
            pins(&placed("file=amp.s2p returns=\"One per port\"")),
            ["1+", "1-", "2+", "2-"]
        );
        // A version 2 file's name states no count; the one read from it does,
        // and the block keeps it.
        let mut line = placed("file=line.ts");
        conform_nport_to(&mut line, 3).expect("a count it draws");
        conform_nport(&mut line).expect("nothing to change");
        assert_eq!(pins(&line), ["1", "2", "3", "Ref"]);
        let mut component = placed("");
        component.params = "file=\"huge.s99999p\"".to_owned();
        assert_eq!(
            conform_nport(&mut component),
            Err("'huge.s99999p' names 99999 ports. A symbol draws at most 16384 pins.".to_owned())
        );
    }

    /// Every pin of every shape stands on the routing grid, on its own point
    /// and outside the body.
    #[test]
    fn every_pin_stands_on_the_grid_outside_the_body() {
        for ports in 1..=17 {
            for separate_returns in [false, true] {
                let shape = NPortShape {
                    ports,
                    separate_returns: separate_returns && ports > 1,
                };
                let symbol = nport_block_symbol(&nport_binding(shape)).expect("a symbol");
                let (min, max) = symbol.body_extent;
                let mut seen = std::collections::HashSet::new();
                for pin in &symbol.pins {
                    let at = pin.offset;
                    assert!(at.x % GRID == 0 && at.y % GRID == 0, "{shape:?} {pin:?}");
                    assert!(seen.insert((at.x, at.y)), "{shape:?} {pin:?}");
                    let beside = at.x == min.x - GENERATED_STUB || at.x == max.x + GENERATED_STUB;
                    let below = at.y == max.y + GENERATED_STUB;
                    assert!(
                        (beside && at.y > min.y && at.y < max.y) || (below && at.x == 0),
                        "{shape:?} {pin:?}"
                    );
                }
                assert_eq!(symbol.pins.len(), nport_pins(shape).len());
            }
        }
    }

    #[test]
    fn a_number_the_block_cannot_run_with_is_refused_in_its_own_words() {
        let refused = |params: &str| {
            let mut component = placed("");
            component.params = params.to_owned();
            conform_nport(&mut component).expect_err(params)
        };
        assert_eq!(refused("m=0"), "Parallel copies must be above zero.");
        assert_eq!(
            refused("ratorder=2.5"),
            "Model order takes a whole number, one or more."
        );
        assert_eq!(
            refused("abserr=-1u"),
            "Absolute fit tolerance cannot be negative."
        );
        // An expression is the run's to read.
        placed("fit_tolerance={tol*100}");
    }
}
