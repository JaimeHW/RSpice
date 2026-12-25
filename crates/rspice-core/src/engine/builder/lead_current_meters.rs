//! LTspice reads the current of a diode, a current source, a voltage-
//! controlled current source or a switch, `I(D1)`, in behavioral,
//! switch-control and state-machine expressions. None of these has a branch
//! current of its own, so a zero-volt meter goes in series with its first
//! terminal and the device's name reads the meter's branch. LTspice reports a
//! voltage-controlled switch's current from its second terminal to its first,
//! the other way round from every other device, and that meter is turned to
//! match. Xyce has no such lead current, and its dialect keeps refusing it.

use super::*;

/// Puts a meter in series with each branchless device an expression reads
/// the current of, and returns each `(device, meter)` name pair.
pub(super) fn materialize(
    elements: &mut Vec<Element>,
    known_device_names: &mut terminal_probes::KnownDeviceNames,
    max_elements: usize,
) -> Result<Vec<(String, String)>, SimulationError> {
    let operands = resistor_currents::current_reads(elements);
    if operands.is_empty() {
        return Ok(Vec::new());
    }
    let known_device_names = known_device_names.of(elements);
    let mut nodes = elements
        .iter()
        .flat_map(|element| element.nodes.iter())
        .map(|node| node.to_ascii_uppercase())
        .collect::<HashSet<_>>();
    let mut meters = Vec::new();
    let mut pairs = Vec::new();
    for element in elements.iter_mut() {
        if element.nodes.len() != 2 || !operands.contains(&element.name.to_ascii_uppercase()) {
            continue;
        }
        let reversed = match &element.kind {
            ElementKind::Diode { .. }
            | ElementKind::BehavioralCurrent { .. }
            | ElementKind::CurrentSource(_)
            | ElementKind::Vccs { .. }
            | ElementKind::ISwitch { .. } => false,
            ElementKind::VSwitch { .. } => true,
            _ => continue,
        };
        let private = unused_name(&format!("{}.__LEAD", element.name), &mut nodes);
        let meter = unused_name(&format!("{}.__LEAD", element.name), known_device_names);
        let external = std::mem::replace(&mut element.nodes[0], private.clone());
        meters.push(Element {
            name: meter.clone(),
            kind: ElementKind::VoltageSource(SourceSpec::Dc(0.0)),
            nodes: if reversed {
                vec![private, external]
            } else {
                vec![external, private]
            },
            provenance: Default::default(),
        });
        pairs.push((element.name.clone(), meter));
    }
    ResourceLimitError::ensure(
        ResourceKind::FlattenedElements,
        elements.len().saturating_add(meters.len()),
        max_elements,
    )?;
    elements.extend(meters);
    Ok(pairs)
}

/// The meter in series with an electronic load's positive terminal.
pub(super) struct LoadMeter {
    pub(super) load: String,
    pub(super) meter: String,
    /// A shunted resistor keeps its own current separate from the meter.
    pub(super) shunted_resistor: bool,
    /// The node between the meter and the load.
    pub(super) private: String,
    /// The deck's node the meter carries the load's terminal to.
    pub(super) external: String,
}

/// Electronic loads and native resistors with a bypass need an external
/// current independent of the internal current. For L and C an ordinary
/// output projection suffices unless a control reads the current.
pub(super) fn meter_loads_and_passives(
    elements: &mut Vec<Element>,
    known_device_names: &mut terminal_probes::KnownDeviceNames,
    max_elements: usize,
    has_passive_helpers: bool,
    native_resistor_leads: bool,
    terminal_current: Option<&str>,
) -> Result<Vec<LoadMeter>, SimulationError> {
    let mut reads = HashSet::new();
    if has_passive_helpers {
        reads = resistor_currents::current_reads(elements);
        // A transfer probe needs an equation both to read its response
        // and to drive a unit excitation for the output impedance.
        if let Some(name) = terminal_current {
            reads.insert(name.to_ascii_uppercase());
        }
        for element in elements.iter() {
            if let ElementKind::Cccs {
                control_element, ..
            }
            | ElementKind::Ccvs {
                control_element, ..
            }
            | ElementKind::ISwitch {
                control_element, ..
            } = &element.kind
            {
                reads.insert(control_element.to_ascii_uppercase());
            }
        }
    }
    let pins = if has_passive_helpers && (native_resistor_leads || !reads.is_empty()) {
        terminal_probes::PassivePins::new(elements)
    } else {
        terminal_probes::PassivePins::default()
    };
    let shunted_resistor = |element: &Element| {
        native_resistor_leads
            && matches!(element.kind, ElementKind::Resistor { .. })
            && pins.needs_meter(element)
    };
    if reads.is_empty()
        && !elements.iter().any(|element| {
            matches!(element.kind, ElementKind::ElectronicLoad { .. }) || shunted_resistor(element)
        })
    {
        return Ok(Vec::new());
    }
    let known_device_names = known_device_names.of(elements);
    let mut nodes = elements
        .iter()
        .flat_map(|element| element.nodes.iter())
        .map(|node| node.to_ascii_uppercase())
        .collect::<HashSet<_>>();
    let mut meters = Vec::new();
    let mut pairs = Vec::new();
    for index in 0..elements.len() {
        let element = &elements[index];
        let shunted_resistor = shunted_resistor(element);
        if !(matches!(element.kind, ElementKind::ElectronicLoad { .. })
            || shunted_resistor
            || (!matches!(element.kind, ElementKind::Resistor { .. })
                && pins.needs_meter(element)
                && reads.contains(&element.name.to_ascii_uppercase())))
        {
            continue;
        }
        let private = unused_name(&format!("{}.__LEAD", element.name), &mut nodes);
        let meter = unused_name(&format!("{}.__LEAD", element.name), known_device_names);
        let load = element.name.clone();
        let external = pins.split(elements, index, 0, &private);
        meters.push(Element {
            name: meter.clone(),
            kind: ElementKind::VoltageSource(SourceSpec::Dc(0.0)),
            nodes: vec![external.clone(), private.clone()],
            provenance: Default::default(),
        });
        pairs.push(LoadMeter {
            shunted_resistor,
            load,
            meter,
            private,
            external,
        });
    }
    ResourceLimitError::ensure(
        ResourceKind::FlattenedElements,
        elements.len().saturating_add(meters.len()),
        max_elements,
    )?;
    elements.extend(meters);
    Ok(pairs)
}

/// `base`, or `base` with the first numeric suffix `taken` lacks, recorded
/// in `taken` by its upper-case spelling.
pub(super) fn unused_name(base: &str, taken: &mut HashSet<String>) -> String {
    let mut name = base.to_owned();
    let mut suffix = 1usize;
    while !taken.insert(name.to_ascii_uppercase()) {
        suffix += 1;
        name = format!("{base}{suffix}");
    }
    name
}
