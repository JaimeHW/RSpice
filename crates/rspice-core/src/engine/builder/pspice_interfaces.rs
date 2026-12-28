//! PSpice's interface generation.
//!
//! Where a U-device's digital pin meets an analog node, PSpice moves the pin
//! to a digital node of its own and puts an interface between the two: the
//! AtoD subcircuit (for an input) or the DtoA subcircuit (for an output) that
//! the device's I/O model names for its `IO_LEVEL`, called with the device's
//! power pins and the I/O model's loads and drive resistances. It then calls
//! the power supply subcircuit those I/O models name, once each (PSpice
//! User's Guide, "Interface generation and node names"):
//!
//! ```text
//! X$IN_AtoD1 IN IN$AtoD $G_DPWR $G_DGND AtoD_STD PARAMS: CAPACITANCE=<INLD>
//! X$OUT_DtoA1 OUT$DtoA OUT $G_DPWR $G_DGND DtoA_STD PARAMS: DRVL=<DRVL> DRVH=<DRVH>
//! + CAPACITANCE=<OUTLD>
//! X$DIGIFPWR 0 DIGIFPWR
//! ```
//!
//! RSpice does the same where the deck defines the subcircuit. Where it does
//! not, RSpice's default converters convert the pin at its device's supply,
//! and one note names the devices. Those convert a net once, against ground,
//! with an ideal source driving it, where every device on it shares a
//! supply. Where the devices on a net name supplies that differ, where a
//! device's DGND is held off ground, or where a tri-state output must let go
//! of the net, each of their pins gets converters of its own here, built from
//! PSpice's own interface devices: an O device reading the node against the
//! device's DGND, its threshold half the device's supply, and an N device
//! driving the node between the device's DGND and DPWR, through neither rail
//! at Z.
//!
//! PSpice's default power supply, `DIGIFPWR`, holds `$G_DPWR` 5 V above
//! `$G_DGND`, and `$G_DGND` at 0 V. Where the deck neither defines nor drives
//! them, and an analog element or an interface connects to them, RSpice
//! holds them so.
//!
//! A node is analog where an element other than a code model has a terminal
//! on it, a controlled source or switch reads it, a code model's analog port
//! sits on it, or an expression reads its voltage, as an ABM expression's
//! `V(node)` is one of its device's connections to PSpice.
//!
//! No PSpice primitive RSpice runs has a pin that both reads and drives its
//! net: tri-state outputs only drive it, and the transfer gates are refused
//! as unsupported U types. A U-device with a Xyce `DIG` card drives and reads
//! its analog nodes itself, so it has no interfaces.
//!
//! Once the interfaces stand, each U-device output's delays take PSpice's
//! loading delay or switching time (see [`output_delays`]).

mod output_delays;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::boundary_supply::{BoundarySupplies, DeviceSupply, same_level};
use crate::abort_signal::AbortSignal;
use crate::expr::Expr;
use crate::netlist::{
    Element, ElementKind, ElementProvenance, FlattenerConfig, ModelDef, Netlist, ParametricValue,
    PspiceHdlPort, PspiceUTiming, SourceSpec, XspicePort,
};
use crate::xspice::{CodeModelRegistry, PortDirection};
use crate::{SimulationError, Value};

/// The interface subcircuits an I/O model calls when its card names none.
const DEFAULT_ATOD: &str = "AtoDDefault";
const DEFAULT_DTOA: &str = "DtoADefault";
/// The power supply subcircuit an I/O model calls when its card names none.
const DEFAULT_DIGPOWER: &str = "DIGIFPWR";
/// The nets `DIGIFPWR` drives, and the level between them.
const DEFAULT_DPWR: &str = "$G_DPWR";
const DEFAULT_DGND: &str = "$G_DGND";
const DEFAULT_DIGITAL_SUPPLY: Value = 5.0;
/// An I/O model's drive resistances when its card gives none, in ohms.
const DEFAULT_DRIVE: Value = 50.0;
/// The code model PSpice's tri-state primitives lower to.
const TRISTATE_MODEL: &str = "d_tristate";

/// The card every per-pin DtoA drives through: 1 ohm to the rail its state
/// names and 1 Gohm to the other, switching over 1 ns as RSpice's default
/// `dac_bridge` ramps; X drives both rails through 1 kohm, and Z neither.
const PER_PIN_DTOA_CARD: &str = "$RSPICE_DTOA";
const DRIVE_ON: Value = 1.0;
const DRIVE_OFF: Value = 1.0e9;
const DRIVE_UNKNOWN: Value = 1.0e3;
const DRIVE_SWITCHING: Value = 1.0e-9;

/// What one generation pass leaves for the run to say.
#[derive(Debug, Default)]
pub(super) struct InterfaceGeneration {
    /// The devices whose pins at analog nodes RSpice's default converters
    /// convert.
    defaulted: BTreeSet<String>,
    /// The I/O models, and the interface subcircuits, those devices name that
    /// the deck does not define.
    missing: BTreeSet<String>,
    /// The devices among them that name no I/O model.
    unnamed: BTreeSet<String>,
    /// The outputs that drive the deck's own interfaces.
    deck_outputs: Vec<output_delays::DeckOutput>,
}

impl InterfaceGeneration {
    /// Say, once, which devices RSpice's default converters convert, and
    /// why.
    pub(super) fn report(&self) {
        if self.defaulted.is_empty() {
            return;
        }
        let devices: Vec<String> = self.defaulted.iter().cloned().collect();
        let missing: Vec<String> = self.missing.iter().cloned().collect();
        let mut reasons = Vec::new();
        if !missing.is_empty() {
            reasons.push(format!("the deck does not define {}", list(&missing, "or")));
        }
        if !self.unnamed.is_empty() {
            let unnamed: Vec<String> = self.unnamed.iter().cloned().collect();
            reasons.push(format!(
                "{} {} no I/O model",
                list(&unnamed, "and"),
                if unnamed.len() == 1 { "names" } else { "name" }
            ));
        }
        let unnamed: Vec<String> = self.unnamed.iter().cloned().collect();
        let stated = crate::log_scope::warn_line!(
            "the pins of PSpice U-device{} {} at analog nodes convert through RSpice's default \
             converters, at {} DPWR supply, because {}",
            if devices.len() == 1 { "" } else { "s" },
            list(&devices, "and"),
            if devices.len() == 1 {
                "its"
            } else {
                "each device's"
            },
            reasons.join(", and ")
        );
        crate::notice::default_interfaces(&devices, &missing, &unnamed, stated);
    }
}

fn list(names: &[String], conjunction: &str) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} {conjunction} {last}", first.join(", ")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Direction {
    In,
    Out,
}

impl Direction {
    fn suffix(self) -> &'static str {
        match self {
            Self::In => "AtoD",
            Self::Out => "DtoA",
        }
    }
}

/// The parts of a `UIO` card interface generation reads.
#[derive(Debug, Clone)]
struct IoModel {
    atod: [Option<String>; 4],
    dtoa: [Option<String>; 4],
    digpower: Option<String>,
    inld: Value,
    outld: Value,
    drvl: Value,
    drvh: Value,
    /// TSWLH1 to TSWLH4 and TSWHL1 to TSWHL4: how long the DtoA at each
    /// level takes to reach its switching threshold, rising and falling.
    tswlh: [Value; 4],
    tswhl: [Value; 4],
}

impl IoModel {
    fn read(card: &ModelDef) -> Self {
        let number = |name: &str| {
            card.params
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| *value)
        };
        let text = |name: &str| {
            card.string_params
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.trim().trim_matches(['"', '\'']).to_string())
                .filter(|value| !value.is_empty())
        };
        Self {
            atod: std::array::from_fn(|level| text(&format!("ATOD{}", level + 1))),
            dtoa: std::array::from_fn(|level| text(&format!("DTOA{}", level + 1))),
            digpower: text("DIGPOWER"),
            inld: number("INLD").unwrap_or(0.0),
            outld: number("OUTLD").unwrap_or(0.0),
            drvl: number("DRVL").unwrap_or(DEFAULT_DRIVE),
            drvh: number("DRVH").unwrap_or(DEFAULT_DRIVE),
            tswlh: std::array::from_fn(|level| {
                number(&format!("TSWLH{}", level + 1)).unwrap_or(0.0)
            }),
            tswhl: std::array::from_fn(|level| {
                number(&format!("TSWHL{}", level + 1)).unwrap_or(0.0)
            }),
        }
    }

    /// The level among 1 to 4 that `level` selects.
    fn index(level: u8) -> usize {
        usize::from(level.clamp(1, 4) - 1)
    }

    /// The interface subcircuit this model calls at `level` for a pin of
    /// `direction`.
    fn subcircuit(&self, direction: Direction, level: u8) -> String {
        let (named, default) = match direction {
            Direction::In => (&self.atod, DEFAULT_ATOD),
            Direction::Out => (&self.dtoa, DEFAULT_DTOA),
        };
        named[Self::index(level)]
            .clone()
            .unwrap_or_else(|| default.to_string())
    }

    fn power_supply(&self) -> &str {
        self.digpower.as_deref().unwrap_or(DEFAULT_DIGPOWER)
    }
}

/// One U-device pin at an analog node.
struct Pin {
    element: usize,
    port: usize,
    slot: usize,
    /// The analog node, as the element names it.
    node: String,
    direction: Direction,
    /// An output that can let go of its net, which only converters of its
    /// own let it do.
    releases: bool,
    dpwr: String,
    dgnd: String,
    route: Route,
}

/// How a pin at an analog node is converted.
enum Route {
    /// Through the interface subcircuit the deck defines, at `level`.
    Deck {
        io: Box<IoModel>,
        subcircuit: String,
        level: u8,
    },
    /// By a default converter on the node, with every other such pin there.
    Net,
    /// By a default converter of its own, between `reference` and its DPWR,
    /// `swing` volts apart.
    PerPin { swing: Value, reference: String },
}

/// Generate the interfaces of every U-device pin at an analog node, adding
/// the elements they need to `elements` and their cards to `scoped_models`,
/// then give each U-device output the delay PSpice gives it.
pub(super) fn generate(
    netlist: &Netlist,
    registry: &CodeModelRegistry,
    elements: &mut Vec<Element>,
    scoped_models: &mut Vec<ModelDef>,
    reference: Option<&str>,
    config: FlattenerConfig,
    abort: &dyn AbortSignal,
) -> Result<InterfaceGeneration, SimulationError> {
    let generation = interfaces(
        netlist,
        registry,
        elements,
        scoped_models,
        reference,
        config,
        abort,
    )?;
    output_delays::adjust(
        netlist,
        registry,
        elements,
        scoped_models,
        &generation.deck_outputs,
    );
    Ok(generation)
}

/// The interfaces of [`generate`].
fn interfaces(
    netlist: &Netlist,
    registry: &CodeModelRegistry,
    elements: &mut Vec<Element>,
    scoped_models: &mut Vec<ModelDef>,
    reference: Option<&str>,
    config: FlattenerConfig,
    abort: &dyn AbortSignal,
) -> Result<InterfaceGeneration, SimulationError> {
    let mut generation = InterfaceGeneration::default();
    if !elements
        .iter()
        .any(|element| u_device_timing(element).is_some_and(|timing| timing.power_pins.is_some()))
    {
        return Ok(generation);
    }
    let defined = |name: &str| {
        netlist
            .subcircuits
            .iter()
            .any(|subcircuit| subcircuit.name.eq_ignore_ascii_case(name))
    };
    let default_level = netlist.options.digital_io_level.unwrap_or(1);

    // Every U-device pin at an analog node, with the route the deck's own
    // definitions give it, and the power supplies their I/O models call.
    let mut pins = Vec::new();
    let mut digpowers = BTreeSet::new();
    {
        let scoped: &[ModelDef] = scoped_models;
        let card = |name: &str| find_card(netlist, scoped, name);
        let analog = analog_nodes(elements, registry, &card);
        for (index, element) in elements.iter().enumerate() {
            // The device's digital pins: port, slot, node, direction and
            // whether the pin releases its node.
            let mut device_pins = Vec::new();
            let timing = match (&element.kind, &element.provenance) {
                (_, ElementProvenance::GeneratedPspiceHdl(device)) => {
                    for (port, (node, kind)) in element.nodes.iter().zip(&device.ports).enumerate()
                    {
                        let (direction, releases) = match kind {
                            PspiceHdlPort::Input => (Direction::In, false),
                            PspiceHdlPort::Output => (Direction::Out, false),
                            PspiceHdlPort::TristateOutput => (Direction::Out, true),
                        };
                        device_pins.push((port, 0, node.as_str(), direction, releases));
                    }
                    &device.timing
                }
                (
                    ElementKind::Xspice {
                        model,
                        ports,
                        pspice_u_timing: Some(timing),
                        ..
                    },
                    _,
                ) => {
                    if timing
                        .timing_model
                        .as_deref()
                        .and_then(card)
                        .is_some_and(|card| card.model_type.eq_ignore_ascii_case("DIG"))
                    {
                        continue;
                    }
                    let Some(code_model) =
                        registry.get(card(model).map_or(model, |card| &card.model_type))
                    else {
                        continue;
                    };
                    let tristate = code_model.name().eq_ignore_ascii_case(TRISTATE_MODEL);
                    for (port_index, (port, spec)) in
                        ports.iter().zip(code_model.ports()).enumerate()
                    {
                        let direction = match spec.direction {
                            _ if !port.is_digital() => continue,
                            PortDirection::In => Direction::In,
                            PortDirection::Out => Direction::Out,
                            PortDirection::InOut => continue,
                        };
                        for (slot, node) in port.node_names().into_iter().enumerate() {
                            device_pins.push((
                                port_index,
                                slot,
                                node,
                                direction,
                                tristate && direction == Direction::Out,
                            ));
                        }
                    }
                    timing
                }
                _ => continue,
            };
            let Some((dpwr, dgnd)) = &timing.power_pins else {
                continue;
            };
            let io = timing
                .io_model
                .as_deref()
                .and_then(card)
                .filter(|card| card.model_type.eq_ignore_ascii_case("UIO"))
                .map(IoModel::read);
            let level = timing.io_level.unwrap_or(default_level);
            for (port_index, slot, node, direction, releases) in device_pins {
                if !analog.contains(&node.to_ascii_uppercase()) {
                    continue;
                }
                let route = match &io {
                    Some(io) => {
                        digpowers.insert(io.power_supply().to_ascii_uppercase());
                        let subcircuit = io.subcircuit(direction, level);
                        if defined(&subcircuit) {
                            Route::Deck {
                                io: Box::new(io.clone()),
                                subcircuit,
                                level,
                            }
                        } else {
                            generation.missing.insert(subcircuit);
                            Route::Net
                        }
                    }
                    None => {
                        digpowers.insert(DEFAULT_DIGPOWER.to_string());
                        match &timing.io_model {
                            Some(name) => generation.missing.insert(name.clone()),
                            None => generation.unnamed.insert(element.name.clone()),
                        };
                        Route::Net
                    }
                };
                if matches!(route, Route::Net) {
                    generation.defaulted.insert(element.name.clone());
                }
                pins.push(Pin {
                    element: index,
                    port: port_index,
                    slot,
                    node: node.to_string(),
                    direction,
                    releases,
                    dpwr: dpwr.clone(),
                    dgnd: dgnd.clone(),
                    route,
                });
            }
        }
    }
    if pins.is_empty() {
        return Ok(generation);
    }

    // The deck's own power supplies, called first, so a pin's supply is
    // what they make it.
    let supplies: Vec<String> = digpowers
        .iter()
        .filter(|supply| defined(supply))
        .cloned()
        .collect();
    flatten_calls(
        netlist,
        supplies
            .iter()
            .map(|supply| {
                subcircuit_call(
                    format!("X${supply}"),
                    vec!["0".to_string()],
                    supply.clone(),
                    Vec::new(),
                )
            })
            .collect(),
        elements,
        scoped_models,
        config.clone(),
        abort,
    )?;

    // A node whose default-converted devices name supplies that differ, one
    // where a device's DGND is held off ground, and one a tri-state output
    // drives, gives each of their pins converters of its own; every other
    // default-converted pin shares its node's converter, as before.
    let (power_held, ground_held) = {
        let supplies = BoundarySupplies::new(netlist, elements, reference, &[]);
        let mut by_node: BTreeMap<String, Vec<(usize, DeviceSupply)>> = BTreeMap::new();
        let mut releasing = BTreeSet::new();
        for (index, pin) in pins.iter().enumerate() {
            if matches!(pin.route, Route::Net) {
                by_node
                    .entry(pin.node.to_ascii_uppercase())
                    .or_default()
                    .push((index, supplies.device_supply_of(&pin.dpwr, &pin.dgnd)));
                releasing.extend(pin.releases.then(|| pin.node.to_ascii_uppercase()));
            }
        }
        for (node, on_node) in &by_node {
            let mut levels: Vec<Value> = Vec::new();
            let mut own = releasing.contains(node);
            for (_, supply) in on_node {
                match supply {
                    DeviceSupply::Grounded { level, .. } => {
                        if !levels.iter().any(|kept| same_level(*kept, *level)) {
                            levels.push(*level);
                        }
                    }
                    DeviceSupply::Offset { .. } => own = true,
                    DeviceSupply::Unnamed | DeviceSupply::Refused(_) => {}
                }
            }
            if !own && levels.len() <= 1 {
                continue;
            }
            for (index, supply) in on_node {
                let pin = &mut pins[*index];
                pin.route = match supply {
                    DeviceSupply::Grounded { level, .. } => Route::PerPin {
                        swing: *level,
                        // A DGND no rail reaches is ground, as it is to the
                        // net's converter, unless DIGIFPWR is to hold it.
                        reference: if supplies.is_reached(&pin.dgnd)
                            || pin.dgnd.eq_ignore_ascii_case(DEFAULT_DGND)
                        {
                            pin.dgnd.clone()
                        } else {
                            "0".to_string()
                        },
                    },
                    DeviceSupply::Offset { level, ground } => Route::PerPin {
                        swing: level - ground,
                        reference: pin.dgnd.clone(),
                    },
                    DeviceSupply::Unnamed | DeviceSupply::Refused(_) => continue,
                };
            }
        }
        (
            supplies.is_reached(DEFAULT_DPWR),
            supplies.is_reached(DEFAULT_DGND),
        )
    };

    // Move each pin an interface converts to a digital node of its own,
    // named as PSpice names it, and make the interface.
    let mut calls = Vec::new();
    let mut interfaces = Vec::new();
    let mut cards: Vec<ModelDef> = Vec::new();
    let mut thresholds: Vec<Value> = Vec::new();
    let mut moved: HashMap<(String, Direction), usize> = HashMap::new();
    for pin in &pins {
        if matches!(pin.route, Route::Net) {
            continue;
        }
        let node = pin.node.to_ascii_uppercase();
        let count = {
            let count = moved.entry((node.clone(), pin.direction)).or_default();
            *count += 1;
            *count
        };
        let suffix = pin.direction.suffix().to_ascii_uppercase();
        let digital = match count {
            1 => format!("{node}${suffix}"),
            count => format!("{node}${suffix}{count}"),
        };
        let name = format!("{node}_{suffix}{count}");
        match (&pin.route, pin.direction) {
            (Route::Net, _) => continue,
            (
                Route::Deck {
                    io,
                    subcircuit,
                    level,
                },
                direction,
            ) => {
                // Only a code model's output delay is shortened by its
                // interface's switching time.
                if direction == Direction::Out
                    && matches!(elements[pin.element].kind, ElementKind::Xspice { .. })
                {
                    generation.deck_outputs.push(output_delays::DeckOutput {
                        element: pin.element,
                        port: pin.port,
                        slot: pin.slot,
                        rising: io.tswlh[IoModel::index(*level)],
                        falling: io.tswhl[IoModel::index(*level)],
                    });
                }
                let (nodes, params) = match direction {
                    Direction::In => (
                        [pin.node.clone(), digital.clone()],
                        vec![("CAPACITANCE", io.inld)],
                    ),
                    Direction::Out => (
                        [digital.clone(), pin.node.clone()],
                        vec![
                            ("DRVL", io.drvl),
                            ("DRVH", io.drvh),
                            ("CAPACITANCE", io.outld),
                        ],
                    ),
                };
                calls.push(subcircuit_call(
                    format!("X${name}"),
                    nodes
                        .into_iter()
                        .chain([pin.dpwr.clone(), pin.dgnd.clone()])
                        .collect(),
                    subcircuit.clone(),
                    params,
                ));
            }
            (Route::PerPin { swing, reference }, Direction::In) => {
                let threshold = 0.5 * swing;
                let index = match thresholds
                    .iter()
                    .position(|kept| same_level(*kept, threshold))
                {
                    Some(index) => index,
                    None => {
                        thresholds.push(threshold);
                        cards.push(per_pin_atod_card(thresholds.len() - 1, threshold));
                        thresholds.len() - 1
                    }
                };
                interfaces.push(interface_device(
                    format!("O${name}"),
                    per_pin_atod_card_name(index),
                    vec![
                        XspicePort::Analog(pin.node.clone()),
                        XspicePort::Analog(reference.clone()),
                        XspicePort::Digital(digital.clone()),
                    ],
                ));
            }
            (Route::PerPin { reference, .. }, Direction::Out) => {
                if !cards.iter().any(|card| card.name == PER_PIN_DTOA_CARD) {
                    cards.push(per_pin_dtoa_card());
                }
                interfaces.push(interface_device(
                    format!("N${name}"),
                    PER_PIN_DTOA_CARD.to_string(),
                    vec![
                        XspicePort::Digital(digital.clone()),
                        XspicePort::Analog(pin.node.clone()),
                        XspicePort::Analog(reference.clone()),
                        XspicePort::Analog(pin.dpwr.clone()),
                    ],
                ));
            }
        }
        let element = &mut elements[pin.element];
        match &mut element.kind {
            ElementKind::Xspice { ports, .. } => move_pin(&mut ports[pin.port], pin.slot, digital),
            // A generated module's instance: its port is its node.
            _ => element.nodes[pin.port] = digital,
        }
    }
    flatten_calls(netlist, calls, elements, scoped_models, config, abort)?;
    elements.extend(interfaces);
    scoped_models.extend(cards);

    // PSpice's default supply, where an I/O model at an interface calls it,
    // the deck neither defines nor drives it, and an analog element or an
    // interface connects to its nets.
    if digpowers.contains(DEFAULT_DIGPOWER) && !defined(DEFAULT_DIGPOWER) {
        let scoped: &[ModelDef] = scoped_models;
        let card = |name: &str| find_card(netlist, scoped, name);
        let analog = analog_nodes(elements, registry, &card);
        let hold_power =
            analog.contains(DEFAULT_DPWR) && !power_held && !sourced(elements, DEFAULT_DPWR);
        let hold_ground = (hold_power || analog.contains(DEFAULT_DGND))
            && !ground_held
            && !sourced(elements, DEFAULT_DGND);
        if hold_power {
            elements.push(supply_source(
                "X$DIGIFPWR.VDPWR",
                DEFAULT_DPWR,
                DEFAULT_DGND,
                DEFAULT_DIGITAL_SUPPLY,
            ));
        }
        if hold_ground {
            elements.push(supply_source("X$DIGIFPWR.VDGND", DEFAULT_DGND, "0", 0.0));
        }
    }
    Ok(generation)
}

fn find_card<'a>(
    netlist: &'a Netlist,
    scoped_models: &'a [ModelDef],
    name: &str,
) -> Option<&'a ModelDef> {
    netlist
        .models
        .iter()
        .chain(scoped_models)
        .find(|card| card.name.eq_ignore_ascii_case(name))
}

/// Flatten subcircuit `calls` against the deck's definitions, adding what
/// they make to `elements` and `scoped_models`.
fn flatten_calls(
    netlist: &Netlist,
    calls: Vec<Element>,
    elements: &mut Vec<Element>,
    scoped_models: &mut Vec<ModelDef>,
    config: FlattenerConfig,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    if calls.is_empty() {
        return Ok(());
    }
    let mut generated = netlist.clone();
    generated.elements = calls;
    let flattened =
        crate::netlist::flatten_netlist_with_models_config_with_abort(&generated, config, abort)
            .map_err(|error| super::map_build_parse_error("PSpice interface generation", error))?;
    if !flattened.scoped_initial_conditions.is_empty() || !flattened.scoped_node_sets.is_empty() {
        return Err(SimulationError::Circuit(
            "a PSpice interface or power supply subcircuit sets initial conditions or node \
             sets, which RSpice does not apply to the interfaces it generates"
                .to_string(),
        ));
    }
    elements.extend(flattened.elements);
    scoped_models.extend(flattened.scoped_models);
    Ok(())
}

/// Every node, in upper case, an analog device reads or drives: the
/// terminals of every element but a code model, the pairs controlled sources
/// and switches read, the nodes expressions read, and the analog ports of
/// code models.
fn analog_nodes<'a>(
    elements: &[Element],
    registry: &CodeModelRegistry,
    card: &dyn Fn(&str) -> Option<&'a ModelDef>,
) -> HashSet<String> {
    let mut nodes = HashSet::new();
    let mut add = |node: &str| {
        if node != "0" {
            nodes.insert(node.to_ascii_uppercase());
        }
    };
    for element in elements {
        // A generated module's instance is a digital device: its pins at
        // analog nodes are converted as a code model's are.
        if matches!(element.provenance, ElementProvenance::GeneratedPspiceHdl(_)) {
            continue;
        }
        match &element.kind {
            ElementKind::Xspice { model, ports, .. } => {
                let model = card(model).map_or(model.as_str(), |card| card.model_type.as_str());
                let Some(code_model) = registry.get(model) else {
                    continue;
                };
                for (port, spec) in ports.iter().zip(code_model.ports()) {
                    if !port.is_digital() && spec.default_type.is_analog() {
                        port.node_names().into_iter().for_each(&mut add);
                    }
                }
            }
            kind => {
                element.nodes.iter().for_each(|node| add(node));
                match kind {
                    ElementKind::Vcvs { control_nodes, .. }
                    | ElementKind::Vccs { control_nodes, .. } => {
                        add(&control_nodes.0);
                        add(&control_nodes.1);
                    }
                    ElementKind::VSwitch {
                        control_pos,
                        control_neg,
                        ..
                    } => {
                        add(control_pos);
                        add(control_neg);
                    }
                    ElementKind::BehavioralVoltage { expression, .. }
                    | ElementKind::BehavioralCurrent { expression, .. }
                    | ElementKind::DeferredTransfer {
                        input_expression: expression,
                        ..
                    }
                    | ElementKind::GenericSwitch {
                        control_expression: expression,
                        ..
                    }
                    | ElementKind::Resistor {
                        value_expr: Some(expression),
                        ..
                    }
                    | ElementKind::Capacitor {
                        value_expr: Some(expression),
                        ..
                    }
                    | ElementKind::Inductor {
                        value_expr: Some(expression),
                        ..
                    } => read_voltages(expression, &mut add),
                    _ => {}
                }
            }
        }
    }
    nodes
}

/// Every node `expression` reads the voltage of. An expression that does not
/// parse reads none here; the build that compiles it says why.
fn read_voltages(expression: &str, add: &mut dyn FnMut(&str)) {
    fn walk(expr: &Expr, add: &mut dyn FnMut(&str)) {
        match expr {
            Expr::NodeVoltage(node) => add(node),
            Expr::Binary { left, right, .. } => {
                walk(left, add);
                walk(right, add);
            }
            Expr::Unary { operand, .. } => walk(operand, add),
            Expr::Function { args, .. } => args.iter().for_each(|arg| walk(arg, add)),
            Expr::LookupTable { input, .. } => walk(input, add),
            _ => {}
        }
    }
    let body = expression.trim();
    let body = body
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .unwrap_or(body);
    if let Ok(expr) = crate::expr::parse_expression_strict(body) {
        walk(&expr, add);
    }
}

/// Whether a voltage source of the deck's has `net` for a terminal.
/// The U-device record of a code model lowered from a U line, or of a
/// module RSpice wrote for one.
fn u_device_timing(element: &Element) -> Option<&PspiceUTiming> {
    match (&element.kind, &element.provenance) {
        (_, ElementProvenance::GeneratedPspiceHdl(device)) => Some(&device.timing),
        (
            ElementKind::Xspice {
                pspice_u_timing, ..
            },
            _,
        ) => pspice_u_timing.as_ref(),
        _ => None,
    }
}

fn sourced(elements: &[Element], net: &str) -> bool {
    elements.iter().any(|element| {
        matches!(element.kind, ElementKind::VoltageSource(_))
            && element
                .nodes
                .iter()
                .any(|node| node.eq_ignore_ascii_case(net))
    })
}

fn move_pin(port: &mut XspicePort, slot: usize, node: String) {
    match port {
        XspicePort::Digital(name)
        | XspicePort::ExplicitDigital(name)
        | XspicePort::DigitalInverted(name) => *name = node,
        XspicePort::DigitalVector(names) => names[slot] = node,
        XspicePort::DigitalVectorMixed(names) => names[slot].name = node,
        _ => unreachable!("only digital pins move"),
    }
}

fn subcircuit_call(
    name: String,
    nodes: Vec<String>,
    subcircuit: String,
    params: Vec<(&str, Value)>,
) -> Element {
    Element {
        name,
        kind: ElementKind::Subcircuit {
            subckt_name: subcircuit,
            params: params
                .into_iter()
                .map(|(name, value)| (name.to_string(), ParametricValue::Resolved(value)))
                .collect(),
        },
        nodes,
        provenance: ElementProvenance::Authored,
    }
}

fn interface_device(name: String, card: String, ports: Vec<XspicePort>) -> Element {
    Element {
        name,
        kind: ElementKind::Xspice {
            model: card,
            pspice_u_timing: None,
            ports,
            params: Vec::new(),
            expr_params: Vec::new(),
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: ElementProvenance::Authored,
    }
}

fn supply_source(name: &str, positive: &str, negative: &str, level: Value) -> Element {
    Element {
        name: name.to_string(),
        kind: ElementKind::VoltageSource(SourceSpec::Dc(level)),
        nodes: vec![positive.to_string(), negative.to_string()],
        provenance: ElementProvenance::Authored,
    }
}

fn card_def(
    name: String,
    model_type: &str,
    params: Vec<(String, Value)>,
    states: &[&str],
) -> ModelDef {
    ModelDef {
        name,
        model_type: model_type.to_string(),
        params,
        expr_params: Vec::new(),
        string_params: states
            .iter()
            .enumerate()
            .map(|(index, state)| (format!("s{index}name"), (*state).to_string()))
            .collect(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    }
}

fn per_pin_atod_card_name(index: usize) -> String {
    format!("$RSPICE_ATOD{}", index + 1)
}

/// A per-pin AtoD: 0 below half the device's supply and 1 above, as RSpice's
/// default `adc_bridge` reads.
fn per_pin_atod_card(index: usize, threshold: Value) -> ModelDef {
    card_def(
        per_pin_atod_card_name(index),
        "doutput",
        vec![
            ("s0vlo".to_string(), -Value::MAX),
            ("s0vhi".to_string(), threshold),
            ("s1vlo".to_string(), threshold),
            ("s1vhi".to_string(), Value::MAX),
        ],
        &["0", "1"],
    )
}

fn per_pin_dtoa_card() -> ModelDef {
    let state = |index: usize, rlo: Value, rhi: Value| {
        [
            (format!("s{index}tsw"), DRIVE_SWITCHING),
            (format!("s{index}rlo"), rlo),
            (format!("s{index}rhi"), rhi),
        ]
    };
    card_def(
        PER_PIN_DTOA_CARD.to_string(),
        "dinput",
        [
            state(0, DRIVE_ON, DRIVE_OFF),
            state(1, DRIVE_OFF, DRIVE_ON),
            state(2, DRIVE_UNKNOWN, DRIVE_UNKNOWN),
            state(3, DRIVE_OFF, DRIVE_OFF),
        ]
        .into_iter()
        .flatten()
        .collect(),
        &["0", "1", "X", "Z"],
    )
}
