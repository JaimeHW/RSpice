//! Ideal terminal-current meters, materialized after topology simplification.

use super::*;
use crate::netlist::{ElementProvenance, GeneratedPassiveHelperRole as Role};

/// Flattening may have replaced the authored positive pin by a private
/// series node. A meter must move the entire outside pin, including shunts.
#[derive(Default)]
pub(super) struct PassivePins(HashMap<String, Vec<(usize, Role)>>);

impl PassivePins {
    pub(super) fn new(elements: &[Element]) -> Self {
        let mut pins = Self::default();
        for (index, element) in elements.iter().enumerate() {
            if let ElementProvenance::GeneratedPassiveHelper { owner, role } = &element.provenance {
                pins.0
                    .entry(owner.clone())
                    .or_default()
                    .push((index, *role));
            }
        }
        pins
    }

    pub(super) fn needs_meter(&self, element: &Element) -> bool {
        let Some(helpers) = self.0.get(&element.name) else {
            return false;
        };
        match element.kind {
            ElementKind::Capacitor { .. } => true,
            ElementKind::Inductor { .. } | ElementKind::Resistor { .. } => {
                helpers.iter().any(|(_, role)| {
                    matches!(role, Role::ParallelResistance | Role::ParallelCapacitance)
                })
            }
            _ => false,
        }
    }

    pub(super) fn split(
        &self,
        elements: &mut [Element],
        index: usize,
        pin: usize,
        private: &str,
    ) -> String {
        let mut outer = index;
        let helpers = self.0.get(&elements[index].name);
        if pin == 0
            && let Some(helpers) = helpers
        {
            // Capacitor Lser precedes Rser. An inductor's Rser is outermost.
            for role in [Role::SeriesInductance, Role::SeriesResistance] {
                if let Some(&(i, _)) = helpers.iter().find(|(_, r)| *r == role) {
                    outer = i;
                    break;
                }
            }
        }
        let external = std::mem::replace(&mut elements[outer].nodes[pin], private.to_owned());
        if let Some(helpers) = helpers {
            for &(i, role) in helpers {
                if matches!(role, Role::ParallelResistance | Role::ParallelCapacitance)
                    && elements[i].nodes[pin] == external
                {
                    elements[i].nodes[pin] = private.to_owned();
                }
            }
        }
        external
    }
}

/// The upper-cased names of a build's devices, gathered when something first
/// asks. Most decks never do.
#[derive(Default)]
pub(super) struct KnownDeviceNames(Option<HashSet<String>>);

impl KnownDeviceNames {
    pub(super) fn of(&mut self, elements: &[Element]) -> &mut HashSet<String> {
        self.0.get_or_insert_with(|| {
            elements
                .iter()
                .map(|element| element.name.to_ascii_uppercase())
                .collect()
        })
    }
}

pub(super) fn materialize(
    netlist: &Netlist,
    elements: &mut Vec<Element>,
    known_device_names: &mut KnownDeviceNames,
    max_elements: usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, String)>, SimulationError> {
    let probes = &netlist.ast_overlay().terminal_current_probes;
    if probes.is_empty() {
        return Ok(Vec::new());
    }
    let known_device_names = known_device_names.of(elements);
    ResourceLimitError::ensure(
        ResourceKind::FlattenedElements,
        elements.len().saturating_add(probes.len()),
        max_elements,
    )?;
    let devices = elements
        .iter()
        .enumerate()
        .map(|(index, element)| (element.name.to_ascii_uppercase(), index))
        .collect::<HashMap<_, _>>();
    let mut nodes = elements
        .iter()
        .flat_map(|element| element.nodes.iter())
        .map(|node| node.to_ascii_uppercase())
        .collect::<HashSet<_>>();
    let mut names = known_device_names.clone();
    let mut terminals = HashSet::new();
    let mut targets = Vec::with_capacity(probes.len());
    // Validate the complete overlay before changing any electrical connection.
    for probe in probes {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let fail = |detail: &str| {
            SimulationError::Circuit(format!(
                "Terminal current probe '{}': {detail}",
                probe.source_name
            ))
        };
        let index = *devices
            .get(&probe.device.to_ascii_uppercase())
            .ok_or_else(|| fail("target device is absent after hierarchy/topology expansion"))?;
        if probe.terminal >= elements[index].nodes.len() {
            return Err(fail(
                "target terminal is outside the device's authored node list",
            ));
        }
        if !terminals.insert((index, probe.terminal)) {
            return Err(fail("target terminal already has a current probe"));
        }
        if !probe.source_name.to_ascii_uppercase().starts_with('V')
            || probe.source_name.chars().any(char::is_whitespace)
            || !names.insert(probe.source_name.to_ascii_uppercase())
        {
            return Err(fail("source name must be a unique voltage-source name"));
        }
        if probe.node_name.is_empty()
            || probe.node_name.chars().any(char::is_whitespace)
            || netlist.ground_policy().canonical_node(&probe.node_name) == "0"
            || !nodes.insert(probe.node_name.to_ascii_uppercase())
        {
            return Err(fail("private node must be unique and cannot be ground"));
        }
        targets.push(index);
    }
    let mut connections = Vec::with_capacity(probes.len());
    let pins = PassivePins::new(elements);
    for (probe, index) in probes.iter().zip(targets) {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let external = pins.split(elements, index, probe.terminal, &probe.node_name);
        connections.push((probe.node_name.clone(), external.clone()));
        elements.push(Element {
            name: probe.source_name.clone(),
            kind: ElementKind::VoltageSource(SourceSpec::Dc(0.0)),
            nodes: vec![external, probe.node_name.clone()],
            provenance: Default::default(),
        });
    }
    *known_device_names = names;
    Ok(connections)
}
