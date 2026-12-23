//! What PSpice adds to, or takes from, the propagation delay of a U-device
//! output (PSpice User Guide, "Propagation delay calculation"; Reference
//! Guide, "Input/output model").
//!
//! An output that drives a digital net is slower by its loading delay,
//! `RDRIVE * CTOTAL * ln 2`. RDRIVE is the I/O model's DRVH for a rising
//! transition and its DRVL for a falling one. CTOTAL sums the OUTLD of every
//! output and the INLD of every input on the net, each by its own device's
//! I/O model. A delay of zero takes none.
//!
//! An output that drives an interface the deck defines is faster by the I/O
//! model's switching time at its DtoA level, TSWLHn rising and TSWHLn
//! falling, so that the DtoA reaches its switching threshold at the time of
//! the digital transition. A switching time longer than the delay leaves
//! zero. An output that RSpice's default converters convert keeps its delay:
//! they switch in their own nanosecond, not in the time the I/O model
//! measured for the deck's DtoA.
//!
//! The lowered code models take this through their delay parameters:
//! - `rise_delay` and `fall_delay`, which a gate, buffer, delay line,
//!   flip-flop or latch adds to the delay of an output that rises or falls.
//!   A flip-flop or latch adds them to its clock, data, set or reset delay,
//!   so a switching time past zero is not taken from those.
//! - `delay`, the one delay of a tri-state output. Its lowering took the
//!   shorter of the rising and falling delays, so it takes the smaller
//!   change.
//!
//! A device whose outputs need different changes runs as one copy per
//! change. Each copy reads the same inputs and drives the outputs that need
//! its change; its other outputs are left on nets of their own.
//!
//! The nets inside a LOGICEXP's lowering are not PSpice nets and take no
//! load.

use super::*;
use crate::netlist::PspiceUTiming;
use crate::xspice::RegisteredModel;

/// An output that drives an interface the deck defines, with its I/O
/// model's switching times at its DtoA level.
#[derive(Debug, Clone, Copy)]
pub(super) struct DeckOutput {
    pub(super) element: usize,
    pub(super) port: usize,
    pub(super) slot: usize,
    pub(super) rising: Value,
    pub(super) falling: Value,
}

/// The infix of the nets a LOGICEXP's lowering makes inside the device.
const LOGICEXP_NET: &str = "__LOGIC_";

/// A change to an output's rising and falling delays.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Change {
    rising: Value,
    falling: Value,
}

impl Change {
    fn is_none(self) -> bool {
        self.rising == 0.0 && self.falling == 0.0
    }
}

/// One output of a device, and the change it needs.
struct Output {
    port: usize,
    slot: usize,
    change: Change,
}

/// Change the delays of every U-device output in `elements` as PSpice
/// would; `deck_outputs` are the outputs that drive the deck's own
/// interfaces.
pub(super) fn adjust(
    netlist: &Netlist,
    registry: &CodeModelRegistry,
    elements: &mut Vec<Element>,
    scoped_models: &[ModelDef],
    deck_outputs: &[DeckOutput],
) {
    let card = |name: &str| find_card(netlist, scoped_models, name);
    let io_model = |timing: &PspiceUTiming| {
        timing
            .io_model
            .as_deref()
            .and_then(card)
            .filter(|card| card.model_type.eq_ignore_ascii_case("UIO"))
            .map(IoModel::read)
    };
    let loaded = |element: &Element| match &element.kind {
        ElementKind::Xspice {
            pspice_u_timing: Some(timing),
            ..
        } => io_model(timing).is_some_and(|io| io.inld != 0.0 || io.outld != 0.0),
        _ => false,
    };
    if deck_outputs.is_empty() && !elements.iter().any(loaded) {
        return;
    }
    let analog = analog_nodes(elements, registry, &card);
    let deck: HashMap<(usize, usize, usize), Change> = deck_outputs
        .iter()
        .map(|output| {
            (
                (output.element, output.port, output.slot),
                Change {
                    rising: -output.rising,
                    falling: -output.falling,
                },
            )
        })
        .collect();
    let digital = |node: &str| {
        let node = node.to_ascii_uppercase();
        (!analog.contains(&node) && !node.contains(LOGICEXP_NET)).then_some(node)
    };

    // Each digital net's total load.
    let mut loads: HashMap<String, Value> = HashMap::new();
    let mut devices = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let ElementKind::Xspice {
            model,
            ports,
            pspice_u_timing,
            ..
        } = &element.kind
        else {
            continue;
        };
        let Some(timing) = pspice_u_timing else {
            continue;
        };
        let Some(io) = io_model(timing) else {
            continue;
        };
        let Some(code_model) = registry.get(card(model).map_or(model, |card| &card.model_type))
        else {
            continue;
        };
        for (port_index, (port, spec)) in ports.iter().zip(code_model.ports()).enumerate() {
            let load = match spec.direction {
                _ if !port.is_digital() => continue,
                PortDirection::In => io.inld,
                PortDirection::Out => io.outld,
                PortDirection::InOut => continue,
            };
            for (slot, node) in port.node_names().into_iter().enumerate() {
                if deck.contains_key(&(index, port_index, slot)) {
                    continue;
                }
                if let Some(node) = digital(node) {
                    *loads.entry(node).or_default() += load;
                }
            }
        }
        // A device that reads no digital input, such as a stimulus, has no
        // propagation delay to load.
        if ports
            .iter()
            .zip(code_model.ports())
            .any(|(port, spec)| port.is_digital() && spec.direction == PortDirection::In)
        {
            devices.push((index, io));
        }
    }

    // Each device's outputs and the changes they need.
    let mut copies = Vec::new();
    for (index, io) in devices {
        let ElementKind::Xspice { model, ports, .. } = &elements[index].kind else {
            continue;
        };
        let Some(code_model) = registry.get(card(model).map_or(model, |card| &card.model_type))
        else {
            continue;
        };
        let mut outputs = Vec::new();
        for (port_index, (port, spec)) in ports.iter().zip(code_model.ports()).enumerate() {
            if !port.is_digital() || spec.direction != PortDirection::Out {
                continue;
            }
            for (slot, node) in port.node_names().into_iter().enumerate() {
                let change = match deck.get(&(index, port_index, slot)) {
                    Some(change) => *change,
                    None => match digital(node) {
                        Some(node) => {
                            let load = loads.get(&node).copied().unwrap_or(0.0);
                            Change {
                                rising: io.drvh * load * std::f64::consts::LN_2,
                                falling: io.drvl * load * std::f64::consts::LN_2,
                            }
                        }
                        None => continue,
                    },
                };
                outputs.push(Output {
                    port: port_index,
                    slot,
                    change,
                });
            }
        }
        let mut changes: Vec<Change> = Vec::new();
        for output in &outputs {
            if !changes.contains(&output.change) {
                changes.push(output.change);
            }
        }
        if changes.iter().all(|change| change.is_none()) {
            continue;
        }
        let model_card = card(model).cloned();
        for (copy, change) in changes.iter().enumerate().skip(1) {
            let mut element = elements[index].clone();
            element.name = format!("{}$COPY{copy}", element.name);
            drive_only(&mut element, &outputs, *change);
            change_delays(&mut element, &code_model, model_card.as_ref(), *change);
            copies.push(element);
        }
        let element = &mut elements[index];
        if changes.len() > 1 {
            drive_only(element, &outputs, changes[0]);
        }
        change_delays(element, &code_model, model_card.as_ref(), changes[0]);
    }
    elements.extend(copies);
}

/// Leave every output of `element` that does not need `change` on a net of
/// its own.
fn drive_only(element: &mut Element, outputs: &[Output], change: Change) {
    let name = element.name.clone();
    let ElementKind::Xspice { ports, .. } = &mut element.kind else {
        return;
    };
    for output in outputs {
        if output.change != change {
            move_pin(
                &mut ports[output.port],
                output.slot,
                format!("{name}$OPEN{}_{}", output.port, output.slot),
            );
        }
    }
}

/// Change the delay parameters of `element`, of `code_model`, by `change`.
fn change_delays(
    element: &mut Element,
    code_model: &RegisteredModel,
    card: Option<&ModelDef>,
    change: Change,
) {
    let has = |name: &str| {
        code_model
            .parameters()
            .iter()
            .any(|spec| spec.name.eq_ignore_ascii_case(name))
    };
    if has("rise_delay") && has("fall_delay") {
        change_delay(element, code_model, card, "rise_delay", change.rising);
        change_delay(element, code_model, card, "fall_delay", change.falling);
    } else if has("delay") {
        change_delay(
            element,
            code_model,
            card,
            "delay",
            change.rising.min(change.falling),
        );
    }
}

/// Change the delay parameter `name` of `element` by `by`, unless it is zero
/// or an expression the builder has not evaluated yet; a delay stays
/// nonnegative.
fn change_delay(
    element: &mut Element,
    code_model: &RegisteredModel,
    card: Option<&ModelDef>,
    name: &str,
    by: Value,
) {
    let ElementKind::Xspice { params, .. } = &mut element.kind else {
        return;
    };
    let named = |(key, _): &&(String, Value)| key.eq_ignore_ascii_case(name);
    let current = match params.iter().find(named) {
        Some((_, value)) => *value,
        None => match card {
            Some(card)
                if card
                    .expr_params
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case(name)) =>
            {
                return;
            }
            Some(card) => match card.params.iter().find(named) {
                Some((_, value)) => *value,
                None => default_of(code_model, name),
            },
            None => default_of(code_model, name),
        },
    };
    if current == 0.0 {
        return;
    }
    let changed = (current + by).max(0.0);
    match params
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
    {
        Some((_, value)) => *value = changed,
        None => params.push((name.to_string(), changed)),
    }
}

fn default_of(code_model: &RegisteredModel, name: &str) -> Value {
    code_model
        .parameters()
        .iter()
        .find(|spec| spec.name.eq_ignore_ascii_case(name))
        .map_or(0.0, |spec| spec.default)
}
