//! Persisted schematic content, independent of editor and session state.

use serde::{Deserialize, Serialize};

use super::automatic_nets::AutomaticNets;
use super::bus::{Bus, BusTap};
use super::component::Component;
use super::design_note::DesignNote;
use super::document_policy::SchematicDocumentPolicy;
use super::documentation_shape::DocumentationShape;
use super::net_label::{Junction, NetLabel};
use super::port::PortSpec;
use super::probe::SchematicProbe;
use super::wire::{Wire, WireConnection};
use crate::drc::DrcWaivers;
use rspice_design_model::Point;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename = "SchematicState")]
pub struct SchematicDocument {
    /// All placed components
    pub components: Vec<Component>,

    /// All wires
    pub wires: Vec<Wire>,

    /// Durable multi-conductor bus polylines.
    #[serde(default)]
    pub buses: Vec<Bus>,

    /// Typed scalar and slice taps attached to declared buses.
    #[serde(default)]
    pub bus_taps: Vec<BusTap>,

    /// Durable non-electrical schematic documentation objects.
    #[serde(default)]
    pub design_notes: Vec<DesignNote>,

    /// Durable non-electrical lines, boundaries, arcs, and polygons.
    #[serde(default)]
    pub documentation_shapes: Vec<DocumentationShape>,

    /// Durable crosshair flags created by the schematic Probe tool.
    #[serde(default)]
    pub probes: Vec<SchematicProbe>,

    /// Grid size in pixels
    pub grid_size: i32,

    /// Project-portable editor semantics resolved when this document was
    /// created. Legacy schematics receive the reviewed default policy.
    #[serde(default)]
    pub document_policy: SchematicDocumentPolicy,

    /// Net labels for naming nodes
    #[serde(default)]
    pub net_labels: Vec<NetLabel>,

    /// Explicit wire junctions for connecting crossing wires
    /// Only wires sharing an endpoint OR joined by an explicit junction are connected
    pub junctions: Vec<Junction>,

    /// Wire-to-terminal connections (for rubber-banding)
    pub connections: Vec<WireConnection>,

    /// The design-rule findings this cellview's team has accepted as they
    /// stand, stored with the cellview so they travel with its library.
    ///
    /// Not written while empty, so a schematic nobody waived anything in is
    /// written exactly as a build that predates waivers wrote it, and such a
    /// build can still open it.
    #[serde(default, skip_serializing_if = "DrcWaivers::is_empty")]
    pub waivers: DrcWaivers,

    /// What each net nobody named is called. It follows the nets of the
    /// drawing and is no edit of its own.
    #[serde(default, skip_serializing_if = "AutomaticNets::is_empty")]
    pub automatic_nets: AutomaticNets,
}

impl Default for SchematicDocument {
    fn default() -> Self {
        let document_policy = SchematicDocumentPolicy::default();
        let grid_size = document_policy.grid_pitch.canvas_grid_size();
        Self {
            components: Vec::new(),
            wires: Vec::new(),
            buses: Vec::new(),
            bus_taps: Vec::new(),
            design_notes: Vec::new(),
            documentation_shapes: Vec::new(),
            probes: Vec::new(),
            grid_size,
            document_policy,
            net_labels: Vec::new(),
            junctions: Vec::new(),
            connections: Vec::new(),
            waivers: DrcWaivers::default(),
            automatic_nets: AutomaticNets::default(),
        }
    }
}

impl SchematicDocument {
    /// The cell's interface: named ports in document order.
    ///
    /// Document order is the contract — it defines `.SUBCKT` port order and
    /// the node order of every instance, so reordering components reorders
    /// the interface. Duplicate names collapse to their first occurrence
    /// (several port flags may pin the same net on different sheets/edges).
    pub fn interface_ports(&self) -> Vec<PortSpec> {
        let mut seen = std::collections::HashSet::new();
        let mut ports = self
            .components
            .iter()
            .enumerate()
            .filter_map(|(document_index, component)| {
                let spec = component.port_spec()?;
                let order = component
                    .port_contract()
                    .and_then(|contract| contract.netlist_order)
                    .unwrap_or(document_index + 1);
                Some((order, document_index, spec))
            })
            .filter(|(_, _, spec)| seen.insert(spec.name.to_ascii_lowercase()))
            .collect::<Vec<_>>();
        ports.sort_by_key(|(order, document_index, _)| (*order, *document_index));
        ports.into_iter().map(|(_, _, spec)| spec).collect()
    }

    /// What a refusal calls object `id`, as the user knows it: a part by its
    /// name, a wire by a net label on it, a label, tap or bus by its name.
    /// `None` when no object here has that id, such as a copy that has not
    /// been made yet.
    pub fn object_name(&self, id: u64) -> Option<String> {
        let named = |kind: &str, name: &str| {
            let name = name.trim();
            if name.is_empty() {
                format!("an unnamed {kind}")
            } else {
                format!("{kind} {name}")
            }
        };
        if let Some(part) = self.components.iter().find(|part| part.id == id) {
            let name = part.name.trim();
            return Some(if name.is_empty() {
                "an unnamed part".to_owned()
            } else {
                name.to_owned()
            });
        }
        if let Some(wire) = self.wires.iter().find(|wire| wire.id == id) {
            return Some(
                self.net_labels
                    .iter()
                    .find(|label| wire.contains_point(label.pos) && !label.name.trim().is_empty())
                    .map_or_else(
                        || "a wire".to_owned(),
                        |label| format!("the wire of net {}", label.name.trim()),
                    ),
            );
        }
        if let Some(label) = self.net_labels.iter().find(|label| label.id == id) {
            return Some(named("net label", &label.name));
        }
        if let Some(bus) = self.buses.iter().find(|bus| bus.id == id) {
            return Some(bus.declaration.as_ref().map_or_else(
                || "an unnamed bus".to_owned(),
                |declaration| format!("bus {declaration}"),
            ));
        }
        if let Some(tap) = self.bus_taps.iter().find(|tap| tap.id == id) {
            return Some(format!("the tap of {}", tap.slice));
        }
        if let Some(probe) = self.probes.iter().find(|probe| probe.id == id) {
            return Some(named("probe", &probe.reference));
        }
        if self.junctions.iter().any(|junction| junction.id == id) {
            return Some("a junction".to_owned());
        }
        if self.design_notes.iter().any(|note| note.id == id) {
            return Some("a note".to_owned());
        }
        if self.documentation_shapes.iter().any(|shape| shape.id == id) {
            return Some("a shape".to_owned());
        }
        None
    }

    /// Whether anything is drawn: a part, a wire, a note, any object at all.
    pub fn holds_objects(&self) -> bool {
        !self.components.is_empty()
            || !self.wires.is_empty()
            || !self.buses.is_empty()
            || !self.bus_taps.is_empty()
            || !self.design_notes.is_empty()
            || !self.documentation_shapes.is_empty()
            || !self.probes.is_empty()
            || !self.net_labels.is_empty()
            || !self.junctions.is_empty()
            || !self.connections.is_empty()
    }

    /// `true` when the schematic declares at least one interface port —
    /// i.e. it is a reusable cell rather than a top-level testbench.
    pub fn has_interface(&self) -> bool {
        self.components
            .iter()
            .any(|component| component.port_spec().is_some())
    }

    /// Moves every object by `delta`. Connections name objects, not places,
    /// so they hold as they are.
    pub fn translate(&mut self, delta: Point) {
        let shift = |point: &mut Point| {
            point.x = point.x.saturating_add(delta.x);
            point.y = point.y.saturating_add(delta.y);
        };
        for component in &mut self.components {
            shift(&mut component.pos);
        }
        for wire in &mut self.wires {
            wire.translate(delta.x, delta.y);
        }
        for bus in &mut self.buses {
            bus.translate(delta);
        }
        for tap in &mut self.bus_taps {
            tap.translate(delta);
        }
        for note in &mut self.design_notes {
            note.translate(delta);
        }
        for shape in &mut self.documentation_shapes {
            shape.translate(delta);
        }
        for probe in &mut self.probes {
            shift(&mut probe.position);
        }
        for label in &mut self.net_labels {
            shift(&mut label.pos);
        }
        for junction in &mut self.junctions {
            shift(&mut junction.pos);
        }
    }
}

/// `text` with its first letter upper case, to open a sentence with a name.
pub(crate) fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

impl AsRef<SchematicDocument> for SchematicDocument {
    fn as_ref(&self) -> &SchematicDocument {
        self
    }
}
