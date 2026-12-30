//! Bringing a placed instance up to date with the interface its master
//! presents now.
//!
//! A placement records the interface its master presented when it was
//! dropped. [`rebind`] records the one it presents now and says where each
//! pin went by name; what is wired to the pins follows them as it follows
//! the pins of any redrawn part. What was wired to a pin the master no longer
//! names is left disconnected and reported by name, because a guess at a
//! substitute would silently rewire the design.

use super::component::{Component, LibraryCellInstance};
use super::component_type::ComponentType;
use super::document::SchematicDocument;
use super::generated_veriloga_catalog::{model_update, validate_generated_veriloga_binding};
use super::moved_pins::MovedPins;
use super::owned::moved_to_keep_nets;
use super::redrawn_pins::pins_by_name;
use super::replacement::SchematicReplacementError;
use super::replacement_edit::{OtherPart, other_parts, validate_replacement_geometry};
use rspice_design_model::{Point, port::PortSpec};

/// A placed instance bound to the interface its master presents now.
#[derive(Debug, Clone)]
pub struct ReboundInstance {
    pub placed: Component,
    pub instance: Component,
    /// The pins of `instance`, where they stand.
    pub pins: Vec<(String, Point)>,
    /// Where each pin of `placed` went.
    pub moved: MovedPins,
    /// The wired pins of `placed` the master no longer names.
    pub disconnected: Vec<String>,
    /// The parameters `placed` set that its compact model has no more.
    pub lost_parameters: Vec<String>,
}

/// The instance `component_id` of `document` bound to `master_ports`. `pins`
/// gives the pins an instance draws, by name, where they stand.
pub fn rebind(
    document: &SchematicDocument,
    component_id: u64,
    master_ports: &[PortSpec],
    pins: impl Fn(&Component) -> Vec<(String, Point)>,
) -> Result<ReboundInstance, SchematicReplacementError> {
    let placed = document
        .components
        .iter()
        .find(|component| component.id == component_id)
        .ok_or(SchematicReplacementError::SourceInstanceMissing { component_id })?;
    let model = model_update(placed);
    if placed.kind != ComponentType::CellInstance || (master_ports.is_empty() && model.is_none()) {
        return Err(SchematicReplacementError::SelectExactlyOneInstance);
    }
    let refused = |reason| SchematicReplacementError::InvalidSourceContract { reason };
    let (instance, lost_parameters) = match model {
        Some(update) => {
            let update = update.map_err(refused)?;
            (update.part, update.lost_parameters)
        }
        None => {
            let mut instance = placed.clone();
            let binding = instance.library_cell.as_mut().ok_or_else(|| {
                refused("the selected instance carries no library binding".to_owned())
            })?;
            if !interface_is_stale(binding, master_ports) {
                return Err(SchematicReplacementError::NoChanges);
            }
            binding.bind_interface(master_ports);
            (instance, Vec::new())
        }
    };
    let others = other_parts(document, component_id)?;
    validate_replacement_geometry(&others, placed, &instance)?;

    let (stood, now) = (pins(placed), pins(&instance));
    let went = pins_by_name(&stood, &now, |name| name);
    let disconnected = stood
        .iter()
        .zip(&went)
        .filter(|((_, at), pin)| pin.after.is_none() && is_wired(document, &others, *at))
        .map(|((name, _), _)| name.clone())
        .collect();
    let mut moved = MovedPins::default();
    moved.insert(component_id, went);
    Ok(ReboundInstance {
        placed: placed.clone(),
        instance,
        pins: now,
        moved,
        disconnected,
        lost_parameters,
    })
}

/// Whether anything is connected to the pin that stands at `at`.
fn is_wired(document: &SchematicDocument, others: &[OtherPart<'_>], at: Point) -> bool {
    document.wires.iter().any(|wire| wire.contains_point(at))
        || document.net_labels.iter().any(|label| label.pos == at)
        || document
            .bus_taps
            .iter()
            .any(|tap| tap.connection_point == at)
        || others.iter().any(|other| other.pins.contains(&at))
}

/// What the status line needs to say of one instance brought up to date.
#[derive(Debug, Clone)]
pub struct RepairedInterface {
    instance: String,
    /// The cell's name with its library's, as the reader knows it.
    master: String,
    interface: Vec<String>,
    disconnected: Vec<String>,
    lost_parameters: Vec<String>,
    /// Whether it was set down elsewhere to keep its nets.
    gave_way: bool,
}

impl RepairedInterface {
    pub fn of(rebound: &ReboundInstance, gave_way: bool) -> Self {
        let binding = rebound.instance.library_cell.as_ref();
        Self {
            instance: rebound.placed.name.clone(),
            master: binding.map_or_else(String::new, |binding| {
                (binding.part_name()).map_or_else(
                    || format!("{}/{}", binding.library, binding.cell),
                    str::to_owned,
                )
            }),
            interface: binding.map_or_else(Vec::new, |binding| binding.terminal_order.clone()),
            disconnected: rebound.disconnected.clone(),
            lost_parameters: rebound.lost_parameters.clone(),
            gave_way,
        }
    }

    /// What the repair did, in a sentence or two.
    pub fn summary(&self) -> String {
        let Self {
            instance,
            master,
            interface,
            disconnected,
            lost_parameters,
            gave_way,
        } = self;
        let mut summary = format!(
            "{instance} now presents the current {master} interface ({})",
            interface.join(", ")
        );
        if !disconnected.is_empty() {
            summary.push_str(&format!(
                "; the master no longer names {}, so that wiring was left disconnected",
                disconnected.join(", ")
            ));
        }
        if !lost_parameters.is_empty() {
            summary.push_str(&format!(
                "; the model no longer has {}, so what {instance} set there was taken off",
                lost_parameters.join(", ")
            ));
        }
        if *gave_way {
            summary.push_str(". ");
            summary.extend(moved_to_keep_nets(std::slice::from_ref(instance)));
        }
        summary
    }
}

/// What repairing several instances in one step did: the account of each
/// instance repaired, and each instance whose repair was refused, by name,
/// with why.
#[derive(Debug, Default)]
pub struct InterfaceRepairs {
    pub repaired: Vec<RepairedInterface>,
    pub refused: Vec<(String, String)>,
}

impl InterfaceRepairs {
    /// What the step did, in a sentence or two: how many instances now
    /// present their master's interface and which, any terminal a master
    /// dropped, and any instance left as it was.
    pub fn summary(&self) -> String {
        let names = self
            .repaired
            .iter()
            .map(|repaired| repaired.instance.as_str())
            .collect::<Vec<_>>();
        let mut summary = match names.as_slice() {
            [] => "No instance was updated".to_owned(),
            [one] => format!("Updated {one} to its master's current interface"),
            many => format!(
                "Updated {} instances to their masters' current interfaces: {}",
                many.len(),
                many.join(", ")
            ),
        };
        for repaired in &self.repaired {
            if !repaired.disconnected.is_empty() {
                summary.push_str(&format!(
                    "; {}'s master no longer names {}, so that wiring was left disconnected",
                    repaired.instance,
                    repaired.disconnected.join(", ")
                ));
            }
            if !repaired.lost_parameters.is_empty() {
                summary.push_str(&format!(
                    "; {}'s model no longer has {}, so what it set there was taken off",
                    repaired.instance,
                    repaired.lost_parameters.join(", ")
                ));
            }
        }
        summary.push('.');
        let moved = self.repaired.iter().filter(|repaired| repaired.gave_way);
        let moved = moved.map(|repaired| repaired.instance.clone());
        if let Some(moved) = moved_to_keep_nets(&moved.collect::<Vec<_>>()) {
            summary.push_str(&format!(" {moved}"));
        }
        for (name, error) in &self.refused {
            summary.push_str(&format!(" {name} was left as it was: {error}"));
        }
        summary
    }
}

/// What every refusal of an instance whose pins no longer match its cell
/// says, in the words the canvas uses: what changed in the cell's pins since
/// `instance` was placed, and the command that brings it up to date. The
/// resolver, the deck and the run all refuse such an instance with this.
pub fn stale_instance_refusal<L, R>(
    instance: &str,
    cell: &str,
    placed: &[L],
    current: &[R],
) -> String
where
    L: AsRef<str>,
    R: AsRef<str>,
{
    fn lacking<'a>(names: &[&'a str], from: &[&str]) -> Vec<&'a str> {
        names
            .iter()
            .copied()
            .filter(|name| !from.iter().any(|other| other.eq_ignore_ascii_case(name)))
            .collect()
    }
    let pins = |names: &[&str]| match names {
        [one] => format!("pin {one}"),
        many => format!("pins {}", many.join(", ")),
    };
    let placed = placed.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    let current = current.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    let gained = lacking(&current, &placed);
    let dropped = lacking(&placed, &current);
    let mut changes = Vec::with_capacity(2);
    if !gained.is_empty() {
        changes.push(format!(
            "{cell} now has {} that {instance} does not show",
            pins(&gained)
        ));
    }
    if !dropped.is_empty() {
        changes.push(format!("{cell} no longer has {}", pins(&dropped)));
    }
    if changes.is_empty() {
        changes.push(format!("{cell} now orders its pins {}", current.join(", ")));
    }
    format!(
        "{instance}'s pins no longer match cell {cell}: {}. Select {instance} and run Update \
         instance interface, or run Update all instances.",
        changes.join(", and ")
    )
}

/// Whether `part` has to be brought up to date before it can run: a cell
/// whose pins are no longer `master_ports`, or a compact model that changed.
pub fn part_is_stale(part: &Component, master_ports: &[PortSpec]) -> bool {
    let Some(binding) = &part.library_cell else {
        return false;
    };
    if binding.is_generated_veriloga() {
        validate_generated_veriloga_binding(binding).is_err()
            && matches!(model_update(part), Some(Ok(_)))
    } else {
        interface_is_stale(binding, master_ports)
    }
}

/// The one stale-interface rule, in netlist generation's spelling: a
/// placement that recorded no terminal order predates the interface contract
/// and resolves its order from the master, so it can never be stale.
pub fn interface_is_stale(binding: &LibraryCellInstance, master_ports: &[PortSpec]) -> bool {
    let master_names = master_ports
        .iter()
        .map(|port| port.name.as_str())
        .collect::<Vec<_>>();
    !binding.terminal_order.is_empty()
        && !same_terminal_contract(&binding.terminal_order, &master_names)
}

/// Whether a placed interface still presents the authoritative one.
///
/// This is the shared answer to that question: the resolver asks it when
/// it materializes a binding, and netlist generation asks it again — through
/// its own typed defect — before it emits an instance. Two spellings of the
/// comparison would let a binding pass materialization and fail emission for
/// reasons that disagree.
pub fn same_terminal_contract<L, R>(placed: &[L], authoritative: &[R]) -> bool
where
    L: AsRef<str>,
    R: AsRef<str>,
{
    placed.len() == authoritative.len()
        && placed
            .iter()
            .zip(authoritative)
            .all(|(left, right)| left.as_ref().eq_ignore_ascii_case(right.as_ref()))
}
