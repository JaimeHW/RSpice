//! Validated bus and tap edits bound to their borrowed document.

use super::{
    bus::{
        Bus, BusDeclaration, BusParseError, BusPropertyImpact, BusSlice, BusTap, BusTapOrientation,
        BusTargetKind,
    },
    component_type::ComponentType,
    document::SchematicDocument,
    identity::SchematicIdentity,
    wire::Wire,
};
use rspice_design_model::Point;
use std::collections::{HashMap, HashSet};

/// Source attachment, destination and orientation for a tap request.
#[derive(Debug, Clone, Copy)]
pub struct BusTapGeometry {
    pub bus_id: u64,
    pub bus_point: Point,
    pub connection_point: Point,
    pub orientation: BusTapOrientation,
}

/// Validated placement. The exclusive borrows remain held until commit or drop.
#[derive(Debug)]
pub struct BusPlacement<'a> {
    document: &'a mut SchematicDocument,
    identity: &'a mut SchematicIdentity,
    candidate: Bus,
}

impl<'a> BusPlacement<'a> {
    pub fn prepare(
        document: &'a mut SchematicDocument,
        identity: &'a mut SchematicIdentity,
        points: Vec<Point>,
        declaration: Option<BusDeclaration>,
    ) -> Result<Self, BusParseError> {
        let candidate = Bus::new(0, points, declaration)?;
        Ok(Self {
            document,
            identity,
            candidate,
        })
    }

    pub fn document(&self) -> &SchematicDocument {
        self.document
    }

    pub fn commit(self) -> u64 {
        let id = self.identity.allocate(self.document);
        self.document.buses.push(Bus {
            id,
            ..self.candidate
        });
        id
    }
}

/// A validated tap and any declaration adopted by its unnamed source bus.
#[derive(Debug)]
pub struct BusTapPlacement<'a> {
    document: &'a mut SchematicDocument,
    identity: &'a mut SchematicIdentity,
    candidate: BusTap,
    declaration: Option<&'a BusDeclaration>,
}

impl<'a> BusTapPlacement<'a> {
    pub fn prepare(
        document: &'a mut SchematicDocument,
        identity: &'a mut SchematicIdentity,
        geometry: BusTapGeometry,
        slice: BusSlice,
    ) -> Result<Self, BusParseError> {
        let bus = document
            .buses
            .iter()
            .find(|bus| bus.id == geometry.bus_id)
            .ok_or(BusParseError::InvalidBusReference)?;
        let candidate = BusTap::new(
            0,
            bus,
            geometry.bus_point,
            geometry.connection_point,
            slice,
            geometry.orientation,
        )?;
        Ok(Self {
            document,
            identity,
            candidate,
            declaration: None,
        })
    }

    pub fn prepare_configured(
        document: &'a mut SchematicDocument,
        identity: &'a mut SchematicIdentity,
        geometry: BusTapGeometry,
        declaration: &'a BusDeclaration,
        slice: &BusSlice,
    ) -> Result<Self, BusParseError> {
        let source = document
            .buses
            .iter()
            .find(|bus| bus.id == geometry.bus_id)
            .ok_or(BusParseError::InvalidBusReference)?;
        if let Some(existing) = &source.declaration
            && existing != declaration
        {
            return Err(BusParseError::DeclarationMismatch);
        }
        let mut typed_source = source.clone();
        typed_source.declaration = Some(declaration.clone());
        let candidate = BusTap::new(
            0,
            &typed_source,
            geometry.bus_point,
            geometry.connection_point,
            slice.clone(),
            geometry.orientation,
        )?;
        Ok(Self {
            document,
            identity,
            candidate,
            declaration: Some(declaration),
        })
    }

    pub fn document(&self) -> &SchematicDocument {
        self.document
    }

    pub fn commit(self) -> u64 {
        if let Some(declaration) = self.declaration
            && let Some(source) = self
                .document
                .buses
                .iter_mut()
                .find(|bus| bus.id == self.candidate.bus_id)
        {
            source
                .declaration
                .get_or_insert_with(|| declaration.clone());
        }
        let id = self.identity.allocate(self.document);
        self.document.bus_taps.push(BusTap {
            id,
            ..self.candidate
        });
        id
    }
}

/// A checked connected-network property edit, bound to its original document.
#[derive(Debug)]
pub struct BusPropertyEdit<'a> {
    document: &'a mut SchematicDocument,
    candidate: BusCandidate,
}

/// What a bus edit makes of the drawing.
#[derive(Debug)]
struct BusCandidate {
    buses: Vec<Bus>,
    taps: Vec<BusTap>,
    /// The new text of each label and interface port that wrote the old name.
    labels: HashMap<u64, String>,
    ports: HashMap<u64, String>,
    impact: BusPropertyImpact,
}

impl<'a> BusPropertyEdit<'a> {
    /// `on_sheet` admits the objects drawn on the edited bus's sheet. A cell
    /// view's sheets share one coordinate space, so another sheet's bus can
    /// pass exactly where a tap here ends without being connected to it.
    ///
    /// Buses of one name are one bus wherever they are drawn, and a label or a
    /// port joins a bit by writing it. A new name goes to all of them, or the
    /// edit would take them off the bus.
    pub fn prepare(
        document: &'a mut SchematicDocument,
        expected: &Bus,
        declaration: Option<&BusDeclaration>,
        on_sheet: &dyn Fn(u64) -> bool,
    ) -> Result<Option<Self>, BusParseError> {
        let candidate = build_bus_property_candidate(document, expected, declaration, on_sheet)?;
        if !candidate.impact.has_changes() {
            return Ok(None);
        }
        Ok(Some(Self {
            document,
            candidate,
        }))
    }

    pub fn document(&self) -> &SchematicDocument {
        self.document
    }

    pub fn commit(self) {
        let mut candidate = self.candidate;
        self.document.buses = candidate.buses;
        self.document.bus_taps = candidate.taps;
        for label in &mut self.document.net_labels {
            if let Some(name) = candidate.labels.remove(&label.id) {
                label.name = name;
            }
        }
        for port in &mut self.document.components {
            if let Some(name) = candidate.ports.remove(&port.id) {
                port.value = name;
            }
        }
    }
}

/// A checked tap edit; its source and destination cannot change before commit.
#[derive(Debug)]
pub struct BusTapPropertyEdit<'a> {
    document: &'a mut SchematicDocument,
    candidate: BusTap,
}

impl<'a> BusTapPropertyEdit<'a> {
    pub fn prepare(
        document: &'a mut SchematicDocument,
        expected: &BusTap,
        geometry: BusTapGeometry,
        slice: BusSlice,
        on_sheet: &dyn Fn(u64) -> bool,
    ) -> Result<Option<Self>, BusParseError> {
        let candidate =
            build_bus_tap_property_candidate(document, expected, geometry, slice, on_sheet)?;
        if &candidate == expected {
            return Ok(None);
        }
        Ok(Some(Self {
            document,
            candidate,
        }))
    }

    pub fn document(&self) -> &SchematicDocument {
        self.document
    }

    pub fn commit(self) {
        let tap_id = self.candidate.id;
        if let Some(tap) = self
            .document
            .bus_taps
            .iter_mut()
            .find(|tap| tap.id == tap_id)
        {
            *tap = self.candidate;
        }
    }
}

/// Validate a bus-network edit without changing the document.
pub fn validate_bus_properties(
    document: &SchematicDocument,
    expected: &Bus,
    declaration: Option<&BusDeclaration>,
    on_sheet: &dyn Fn(u64) -> bool,
) -> Result<BusPropertyImpact, BusParseError> {
    build_bus_property_candidate(document, expected, declaration, on_sheet)
        .map(|candidate| candidate.impact)
}

/// Validate a tap edit, including its expected object and destination contract.
pub fn validate_bus_tap_properties(
    document: &SchematicDocument,
    expected: &BusTap,
    geometry: BusTapGeometry,
    slice: BusSlice,
    on_sheet: &dyn Fn(u64) -> bool,
) -> Result<bool, BusParseError> {
    let candidate =
        build_bus_tap_property_candidate(document, expected, geometry, slice, on_sheet)?;
    Ok(&candidate != expected)
}

/// The bus that `name` writes a bit of, with the number of the bit: a label or
/// a port joins the bit only by the spelling the bus gives it.
pub(crate) fn bus_of_bit<'a>(buses: &'a [Bus], name: &str) -> Option<(&'a BusDeclaration, u32)> {
    let name = name.trim();
    let bit = BusSlice::parse(name).ok().filter(BusSlice::is_scalar)?;
    if !bit.to_string().eq_ignore_ascii_case(name) {
        return None;
    }
    let mut declared = buses.iter().filter_map(|bus| bus.declaration.as_ref());
    declared
        .find(|bus| {
            bus.name.eq_ignore_ascii_case(&bit.name)
                && bus.notation == bit.notation
                && bus.contains_index(bit.msb)
        })
        .map(|bus| (bus, bit.msb))
}

/// What a label or a port that writes `text` writes once the bus `before` is
/// called as `after` is; `None` for one that writes no part of the bus, and
/// for a bit none of the renamed `buses` has.
fn follow_bus(
    document: &SchematicDocument,
    buses: &[Bus],
    before: &BusDeclaration,
    after: &BusDeclaration,
    text: &str,
) -> Option<String> {
    let (bus, bit) = bus_of_bit(&document.buses, text)?;
    if !bus.name.eq_ignore_ascii_case(&before.name) {
        return None;
    }
    let name = BusSlice::new(after.name.clone(), bit, bit, after.notation).ok()?;
    let name = name.to_string();
    bus_of_bit(buses, &name).is_some().then_some(name)
}

fn build_bus_property_candidate(
    document: &SchematicDocument,
    expected: &Bus,
    declaration: Option<&BusDeclaration>,
    on_sheet: &dyn Fn(u64) -> bool,
) -> Result<BusCandidate, BusParseError> {
    let current = document
        .buses
        .iter()
        .find(|bus| bus.id == expected.id)
        .ok_or(BusParseError::InvalidBusReference)?;
    if current != expected {
        return Err(BusParseError::StaleObject);
    }
    let selected_direction_reversed = current
        .declaration
        .as_ref()
        .zip(declaration)
        .is_some_and(|(before, after)| before.direction() != after.direction());
    let mut candidate_buses = document.buses.clone();
    let candidate = candidate_buses
        .iter_mut()
        .find(|bus| bus.id == expected.id)
        .expect("validated bus identity remains present");
    candidate.declaration = declaration.cloned();
    candidate.validate()?;

    let connectivity = bus_connectivity(document, expected.id, on_sheet);
    let connected = &connectivity.connected;
    let mut candidate_taps = document.bus_taps.clone();
    // Buses drawn touching the edited one are the same vector connection, so
    // they take its declaration whole, range included, or lose it with it.
    let touching = &connectivity.touching;
    let Some(selected_declaration) = declaration else {
        let has_dependency = document.bus_taps.iter().any(|tap| {
            touching.contains(&tap.bus_id)
                || (tap.target_kind() == BusTargetKind::Bus
                    && connectivity
                        .targets_by_tap
                        .get(&tap.id)
                        .is_some_and(|targets| targets.iter().any(|id| touching.contains(id))))
        });
        if has_dependency {
            return Err(BusParseError::UndeclaredBus);
        }
        for bus in &mut candidate_buses {
            if touching.contains(&bus.id) {
                bus.declaration = None;
            }
        }
        return Ok(BusCandidate::of(
            document,
            candidate_buses,
            candidate_taps,
            connected.len(),
        ));
    };

    for bus in &mut candidate_buses {
        if bus.id == expected.id || !connected.contains(&bus.id) {
            continue;
        }
        if touching.contains(&bus.id) {
            bus.declaration = Some(selected_declaration.clone());
            continue;
        }
        let declaration = bus
            .declaration
            .as_mut()
            .ok_or(BusParseError::UndeclaredBus)?;
        declaration.name.clone_from(&selected_declaration.name);
        declaration.notation = selected_declaration.notation;
        // Apply the selected bus's direction *delta* to the rest of the
        // network, joined through taps. A pure rename/notation edit must preserve each
        // connected declaration's own orientation; an intentional reversal
        // reverses every connected declaration exactly once.
        if selected_direction_reversed {
            std::mem::swap(&mut declaration.msb, &mut declaration.lsb);
        }
        declaration.validate()?;
    }

    // The same bus drawn elsewhere, on this sheet or another, keeps its bits
    // and takes the new name.
    let renamed = current.declaration.as_ref().filter(|before| {
        before.name != selected_declaration.name || before.notation != selected_declaration.notation
    });
    let mut namesakes = HashSet::new();
    if let Some(before) = renamed {
        let elsewhere = candidate_buses.iter_mut();
        for bus in elsewhere.filter(|bus| !connected.contains(&bus.id)) {
            let Some(declaration) = bus.declaration.as_mut() else {
                continue;
            };
            if declaration.name.eq_ignore_ascii_case(&before.name) {
                declaration.name.clone_from(&selected_declaration.name);
                declaration.notation = selected_declaration.notation;
                namesakes.insert(bus.id);
            }
        }
    }

    let bus_indices: std::collections::HashMap<u64, usize> = candidate_buses
        .iter()
        .enumerate()
        .map(|(index, bus)| (bus.id, index))
        .collect();
    // A tap's destination is judged against what its own sheet draws.
    let sheet_wires: Vec<Wire> = document
        .wires
        .iter()
        .filter(|wire| on_sheet(wire.id))
        .cloned()
        .collect();
    let sheet_buses: Vec<Bus> = candidate_buses
        .iter()
        .filter(|bus| on_sheet(bus.id))
        .cloned()
        .collect();
    for tap in &mut candidate_taps {
        if namesakes.contains(&tap.bus_id) {
            tap.slice.name.clone_from(&selected_declaration.name);
            tap.slice.notation = selected_declaration.notation;
        }
        if !connected.contains(&tap.bus_id) {
            continue;
        }
        let source = bus_indices
            .get(&tap.bus_id)
            .map(|index| &candidate_buses[*index])
            .ok_or(BusParseError::InvalidBusReference)?;
        let source_before = document
            .buses
            .iter()
            .find(|bus| bus.id == tap.bus_id)
            .ok_or(BusParseError::InvalidBusReference)?;
        let source_declaration = source
            .declaration
            .as_ref()
            .ok_or(BusParseError::UndeclaredBus)?;
        if tap.target_kind() == BusTargetKind::Bus {
            let targets = connectivity
                .targets_by_tap
                .get(&tap.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            match targets {
                [] => {
                    let source_direction_reversed = source_before
                        .declaration
                        .as_ref()
                        .is_some_and(|before| before.direction() != source_declaration.direction());
                    tap.slice.name.clone_from(&source_declaration.name);
                    tap.slice.notation = source_declaration.notation;
                    if source_direction_reversed {
                        std::mem::swap(&mut tap.slice.msb, &mut tap.slice.lsb);
                    }
                }
                [target_id] => {
                    let target_declaration = bus_indices
                        .get(target_id)
                        .map(|index| &candidate_buses[*index])
                        .ok_or(BusParseError::InvalidDestination)?
                        .declaration
                        .as_ref()
                        .ok_or(BusParseError::InvalidDestination)?;
                    tap.slice.name.clone_from(&target_declaration.name);
                    tap.slice.msb = target_declaration.msb;
                    tap.slice.lsb = target_declaration.lsb;
                    tap.slice.notation = target_declaration.notation;
                }
                _ => return Err(BusParseError::InvalidDestination),
            }
        } else {
            tap.slice.name.clone_from(&source_declaration.name);
            tap.slice.notation = source_declaration.notation;
        }
        tap.validate_against_bus(source)?;
        validate_tap_destination(sheet_wires.iter(), sheet_buses.iter(), tap)?;
    }
    let mut candidate =
        BusCandidate::of(document, candidate_buses, candidate_taps, connected.len());
    if let Some(before) = renamed {
        candidate.follow(document, before, selected_declaration);
    }
    Ok(candidate)
}

/// The tap as edited. `on_sheet` admits the objects of the tap's sheet:
/// another sheet's bus or wire in the same place is neither its source nor
/// its destination.
fn build_bus_tap_property_candidate(
    document: &SchematicDocument,
    expected: &BusTap,
    geometry: BusTapGeometry,
    slice: BusSlice,
    on_sheet: &dyn Fn(u64) -> bool,
) -> Result<BusTap, BusParseError> {
    let current = document
        .bus_taps
        .iter()
        .find(|tap| tap.id == expected.id)
        .ok_or(BusParseError::InvalidBusReference)?;
    if current != expected {
        return Err(BusParseError::StaleObject);
    }
    let bus = document
        .buses
        .iter()
        .find(|bus| bus.id == geometry.bus_id && on_sheet(bus.id))
        .ok_or(BusParseError::InvalidBusReference)?;
    let candidate = BusTap::new(
        expected.id,
        bus,
        geometry.bus_point,
        geometry.connection_point,
        slice,
        geometry.orientation,
    )?;
    validate_tap_destination(
        document.wires.iter().filter(|wire| on_sheet(wire.id)),
        document.buses.iter().filter(|bus| on_sheet(bus.id)),
        &candidate,
    )?;
    Ok(candidate)
}

pub fn simplify_polyline(points: Vec<Point>) -> Vec<Point> {
    let mut result = Vec::with_capacity(points.len());
    for point in points {
        if result.last() == Some(&point) {
            continue;
        }
        while result.len() >= 2 {
            let a: Point = result[result.len() - 2];
            let b: Point = result[result.len() - 1];
            let collinear = (i128::from(b.x) - i128::from(a.x))
                * (i128::from(point.y) - i128::from(b.y))
                == (i128::from(b.y) - i128::from(a.y)) * (i128::from(point.x) - i128::from(b.x));
            // A vertex the bus folds back at is where it reaches farthest.
            let onward = (i128::from(b.x) - i128::from(a.x))
                * (i128::from(point.x) - i128::from(b.x))
                + (i128::from(b.y) - i128::from(a.y)) * (i128::from(point.y) - i128::from(b.y));
            if !collinear || onward < 0 {
                break;
            }
            result.pop();
        }
        result.push(point);
    }
    result
}

#[derive(Debug, Default)]
struct BusConnectivity {
    connected: std::collections::HashSet<u64>,
    /// The seed and the buses drawn touching it, directly or through one
    /// another: one vector connection, which carries one declaration.
    touching: std::collections::HashSet<u64>,
    targets_by_tap: std::collections::HashMap<u64, Vec<u64>>,
}

/// Whether two buses are drawn as one connection: a vertex of either lies on
/// the other. A shared end, a T or a collinear overlap joins them; an X
/// crossing, interior to interior, does not. This is the rule under which
/// the extractor requires touching buses to carry identical declarations.
fn buses_touch(left: &Bus, right: &Bus) -> bool {
    left.points.iter().any(|point| right.contains_point(*point))
        || right.points.iter().any(|point| left.contains_point(*point))
}

/// The buses joined to `seed` on its sheet, by touch or by a multi-bit tap,
/// and where each multi-bit tap there lands. Another sheet's buses and taps
/// are not part of the network.
fn bus_connectivity(
    document: &SchematicDocument,
    seed: u64,
    on_sheet: &dyn Fn(u64) -> bool,
) -> BusConnectivity {
    let buses: Vec<&Bus> = document
        .buses
        .iter()
        .filter(|bus| on_sheet(bus.id))
        .collect();
    let mut touch_adjacency: std::collections::HashMap<u64, Vec<u64>> =
        std::collections::HashMap::new();
    for (index, left) in buses.iter().enumerate() {
        for right in &buses[index + 1..] {
            if buses_touch(left, right) {
                touch_adjacency.entry(left.id).or_default().push(right.id);
                touch_adjacency.entry(right.id).or_default().push(left.id);
            }
        }
    }
    let mut adjacency = touch_adjacency.clone();
    let mut targets_by_tap = std::collections::HashMap::new();
    for tap in document.bus_taps.iter().filter(|tap| on_sheet(tap.id)) {
        if tap.target_kind() != BusTargetKind::Bus {
            continue;
        }
        let targets: Vec<u64> = buses
            .iter()
            .filter(|bus| bus.id != tap.bus_id && bus.contains_point(tap.connection_point))
            .map(|bus| bus.id)
            .collect();
        for target in &targets {
            adjacency.entry(tap.bus_id).or_default().push(*target);
            adjacency.entry(*target).or_default().push(tap.bus_id);
        }
        targets_by_tap.insert(tap.id, targets);
    }

    BusConnectivity {
        connected: reachable(seed, &adjacency),
        touching: reachable(seed, &touch_adjacency),
        targets_by_tap,
    }
}

fn reachable(
    seed: u64,
    adjacency: &std::collections::HashMap<u64, Vec<u64>>,
) -> std::collections::HashSet<u64> {
    let mut reached = std::collections::HashSet::new();
    let mut pending = std::collections::VecDeque::from([seed]);
    while let Some(bus_id) = pending.pop_front() {
        if !reached.insert(bus_id) {
            continue;
        }
        if let Some(neighbors) = adjacency.get(&bus_id) {
            pending.extend(neighbors.iter().copied());
        }
    }
    reached
}

impl BusCandidate {
    fn of(
        document: &SchematicDocument,
        buses: Vec<Bus>,
        taps: Vec<BusTap>,
        connected_buses: usize,
    ) -> Self {
        let impact = BusPropertyImpact {
            connected_buses,
            buses_changed: document
                .buses
                .iter()
                .zip(&buses)
                .filter(|(stored, candidate)| stored != candidate)
                .count(),
            taps_changed: document
                .bus_taps
                .iter()
                .zip(&taps)
                .filter(|(stored, candidate)| stored != candidate)
                .count(),
            ..BusPropertyImpact::default()
        };
        Self {
            buses,
            taps,
            labels: HashMap::new(),
            ports: HashMap::new(),
            impact,
        }
    }

    /// Take the labels and ports that write `before`, or a bit of it, along to
    /// the name `after` has. A supply symbol writes a global, which is never a
    /// bit of a bus.
    fn follow(
        &mut self,
        document: &SchematicDocument,
        before: &BusDeclaration,
        after: &BusDeclaration,
    ) {
        let bit = |text: &str| follow_bus(document, &self.buses, before, after, text);
        self.labels = (document.net_labels.iter())
            .filter(|label| label.global_declaration().is_none())
            .filter_map(|label| Some((label.id, bit(&label.name)?)))
            .collect();
        self.ports = (document.components.iter())
            .filter(|component| component.kind == ComponentType::Port)
            .filter_map(|port| {
                let Ok(vector) = BusDeclaration::parse(&port.value) else {
                    return Some((port.id, bit(&port.value)?));
                };
                let renamed = BusDeclaration {
                    name: after.name.clone(),
                    notation: after.notation,
                    ..vector.clone()
                };
                (vector.name.eq_ignore_ascii_case(&before.name))
                    .then(|| (port.id, renamed.to_string()))
            })
            .collect();
        self.impact.labels_changed = self.labels.len();
        self.impact.ports_changed = self.ports.len();
    }
}

fn validate_tap_destination<'a>(
    mut wires: impl Iterator<Item = &'a Wire>,
    buses: impl Iterator<Item = &'a Bus>,
    candidate: &BusTap,
) -> Result<(), BusParseError> {
    let touches_wire = wires.any(|wire| wire.contains_point(candidate.connection_point));
    let buses_at_destination: Vec<&Bus> = buses
        .filter(|bus| bus.contains_point(candidate.connection_point))
        .collect();
    let source_collision = buses_at_destination
        .iter()
        .any(|bus| bus.id == candidate.bus_id);
    let destination_buses: Vec<&Bus> = buses_at_destination
        .into_iter()
        .filter(|bus| bus.id != candidate.bus_id)
        .collect();

    if source_collision {
        return Err(BusParseError::InvalidDestination);
    }

    match candidate.target_kind() {
        BusTargetKind::Wire if !touches_wire && destination_buses.is_empty() => Ok(()),
        BusTargetKind::Wire if touches_wire && destination_buses.is_empty() => Ok(()),
        BusTargetKind::Bus if !touches_wire && destination_buses.is_empty() => Ok(()),
        BusTargetKind::Bus
            if !touches_wire
                && destination_buses.len() == 1
                && destination_matches_slice(&destination_buses, &candidate.slice) =>
        {
            Ok(())
        }
        BusTargetKind::Wire | BusTargetKind::Bus => Err(BusParseError::InvalidDestination),
    }
}

fn destination_matches_slice(destination_buses: &[&Bus], slice: &BusSlice) -> bool {
    let Ok(expected) =
        BusDeclaration::new(slice.name.clone(), slice.msb, slice.lsb, slice.notation)
    else {
        return false;
    };
    destination_buses
        .iter()
        .any(|bus| bus.declaration.as_ref() == Some(&expected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectivity::bus::{BusDiagnosticKind, analyze_bus_connectivity};

    /// A bus routed out to (40, 0) and back to (20, 0) still reaches (40, 0).
    #[test]
    fn simplification_keeps_a_folded_back_bus_span() {
        let folded = vec![Point::origin(), Point::new(40, 0), Point::new(20, 0)];
        assert_eq!(simplify_polyline(folded.clone()), folded);
        assert_eq!(
            simplify_polyline(vec![
                Point::origin(),
                Point::new(20, 20),
                Point::new(40, 40)
            ]),
            vec![Point::origin(), Point::new(40, 40)]
        );
    }

    #[test]
    fn discarded_preparations_preserve_document_and_identity() {
        let mut document = SchematicDocument::default();
        let mut identity = SchematicIdentity::with_cursor(41);
        let points = vec![Point::origin(), Point::new(20, 0)];
        drop(BusPlacement::prepare(&mut document, &mut identity, points.clone(), None).unwrap());
        assert!(document.buses.is_empty());
        assert_eq!(identity.cursor(), 41);

        let bus_id = BusPlacement::prepare(&mut document, &mut identity, points, None)
            .unwrap()
            .commit();
        assert_eq!(bus_id, 41);
        let before_buses = document.buses.clone();
        let declaration = BusDeclaration::parse("DATA[7:0]").unwrap();
        let slice = BusSlice::parse("DATA[3]").unwrap();
        let geometry = BusTapGeometry {
            bus_id,
            bus_point: Point::new(10, 0),
            connection_point: Point::new(10, 5),
            orientation: BusTapOrientation::Down,
        };
        drop(
            BusTapPlacement::prepare_configured(
                &mut document,
                &mut identity,
                geometry,
                &declaration,
                &slice,
            )
            .unwrap(),
        );
        assert_eq!(document.buses, before_buses);
        assert!(document.bus_taps.is_empty());
        assert_eq!(identity.cursor(), 42);

        drop(
            BusPropertyEdit::prepare(&mut document, &before_buses[0], Some(&declaration), &|_| {
                true
            })
            .unwrap()
            .unwrap(),
        );
        assert_eq!(document.buses, before_buses);
        assert!(document.bus_taps.is_empty());
        assert_eq!(identity.cursor(), 42);

        let tap_id = BusTapPlacement::prepare_configured(
            &mut document,
            &mut identity,
            geometry,
            &declaration,
            &slice,
        )
        .unwrap()
        .commit();
        assert_eq!(tap_id, 42);
        let before_buses = document.buses.clone();
        let before_taps = document.bus_taps.clone();
        drop(
            BusTapPropertyEdit::prepare(
                &mut document,
                &before_taps[0],
                BusTapGeometry {
                    connection_point: Point::new(10, 6),
                    ..geometry
                },
                slice,
                &|_| true,
            )
            .unwrap()
            .unwrap(),
        );
        assert_eq!(document.buses, before_buses);
        assert_eq!(document.bus_taps, before_taps);
        assert_eq!(identity.cursor(), 43);
    }

    fn declared(text: &str) -> Option<BusDeclaration> {
        Some(BusDeclaration::parse(text).unwrap())
    }

    fn declarations(document: &SchematicDocument) -> Vec<Option<BusDeclaration>> {
        document
            .buses
            .iter()
            .map(|bus| bus.declaration.clone())
            .collect()
    }

    fn has_range_conflict(document: &SchematicDocument) -> bool {
        analyze_bus_connectivity(document)
            .diagnostics
            .iter()
            .any(|diagnostic| matches!(diagnostic.kind, BusDiagnosticKind::RangeConflict))
    }

    /// Bus 1 `DATA[7:0]` from (0, 0) to (200, 0). Bus 2 meets its interior
    /// in a T, bus 3 continues it from its end, and bus 4 crosses it with no
    /// end on it. All are `DATA[7:0]`, and none is joined by a tap.
    fn touching_buses() -> SchematicDocument {
        let mut document = SchematicDocument::default();
        let data = declared("DATA[7:0]");
        document.buses = vec![
            Bus::segment(1, Point::new(0, 0), Point::new(200, 0), data.clone()).unwrap(),
            Bus::segment(2, Point::new(100, 0), Point::new(100, 100), data.clone()).unwrap(),
            Bus::segment(3, Point::new(200, 0), Point::new(300, 0), data.clone()).unwrap(),
            Bus::segment(4, Point::new(150, -50), Point::new(150, 50), data).unwrap(),
        ];
        assert!(!has_range_conflict(&document));
        document
    }

    /// A bus of another sheet lies where the tap ends, and another where it
    /// starts. Neither is the tap's destination nor a source it may take.
    #[test]
    fn a_tap_edit_reads_the_buses_of_its_own_sheet() {
        let data = || declared("DATA[7:0]");
        let bus = Bus::segment(1, Point::new(0, 0), Point::new(100, 0), data()).unwrap();
        let start = Point::new(50, 0);
        let end = Point::new(50, 20);
        let slice = |text: &str| BusSlice::parse(text).unwrap();
        let geometry = |bus_id| BusTapGeometry {
            bus_id,
            bus_point: start,
            connection_point: end,
            orientation: BusTapOrientation::Down,
        };
        let tap = BusTap::new(
            2,
            &bus,
            start,
            end,
            slice("DATA[3]"),
            BusTapOrientation::Down,
        )
        .unwrap();
        let mut document = SchematicDocument {
            buses: vec![
                bus,
                Bus::segment(3, Point::new(0, 20), Point::new(100, 20), data()).unwrap(),
                Bus::segment(4, Point::new(50, -50), Point::new(50, 5), data()).unwrap(),
            ],
            bus_taps: vec![tap.clone()],
            ..SchematicDocument::default()
        };
        let own = |id: u64| id < 3;
        let other_source = geometry(4);
        assert_eq!(
            validate_bus_tap_properties(&document, &tap, other_source, slice("DATA[5]"), &own),
            Err(BusParseError::InvalidBusReference)
        );
        BusTapPropertyEdit::prepare(&mut document, &tap, geometry(1), slice("DATA[5]"), &own)
            .expect("nothing of this sheet is in the way")
            .expect("another bit")
            .commit();
        assert_eq!(document.bus_taps[0].slice, slice("DATA[5]"));
    }

    /// Buses of one name are one bus in the deck, touching or not and on
    /// whichever sheet, so a new name goes to all of them.
    #[test]
    fn a_new_name_goes_to_every_bus_of_the_old_one() {
        let renamed = BusDeclaration::parse("ADDR[7:0]").unwrap();
        for hidden in [None, Some(2)] {
            let mut document = touching_buses();
            let edited = document.buses[0].clone();
            let on_sheet = |id| Some(id) != hidden;
            BusPropertyEdit::prepare(&mut document, &edited, Some(&renamed), &on_sheet)
                .unwrap()
                .unwrap()
                .commit();
            assert_eq!(declarations(&document), vec![declared("ADDR[7:0]"); 4]);
            assert!(!has_range_conflict(&document));
        }
    }

    /// A label and a port join a bit by writing it, so they take the new name
    /// with the bus. What only looks like a bit stays: one the bus does not
    /// have, one written another way, another bus's, and a supply's global.
    #[test]
    fn a_new_name_goes_to_what_writes_a_bit_of_the_bus() {
        use crate::schematic::component::Component;
        use crate::schematic::net_label::{NetLabel, SupplyGlyph};
        let at = |x| Point::new(x, 200);
        let bus = |id, y| {
            let ends = [Point::new(0, y), Point::new(100, y)];
            Bus::segment(id, ends[0], ends[1], declared("DATA[3:0]")).unwrap()
        };
        let buses = vec![bus(1, 0), bus(2, 100)];
        let tap = |id, bus: &Bus, bits: &str| {
            let from = Point::new(50, bus.points[0].y);
            let to = from + Point::new(0, 10);
            let slice = BusSlice::parse(bits).unwrap();
            BusTap::new(id, bus, from, to, slice, BusTapOrientation::Down).unwrap()
        };
        let written = ["DATA[0]", "data[3]", "DATA[7]", "DATA<0>", "ADDR[0]"];
        let mut labels = (10..)
            .zip(written)
            .map(|(id, name)| NetLabel::new(id, at(id as i32), name))
            .collect::<Vec<_>>();
        labels.push(NetLabel::supply(15, at(15), "DATA[0]", SupplyGlyph::Bar));
        let port = |id, name: &str| {
            Component::new(id, ComponentType::Port, at(id as i32)).with_name_value("P1", name)
        };
        let mut document = SchematicDocument {
            bus_taps: vec![tap(3, &buses[0], "DATA[0]"), tap(4, &buses[1], "DATA[1]")],
            buses,
            net_labels: labels,
            components: vec![port(20, "DATA[3:0]"), port(21, "DATA[2]"), port(22, "DATA")],
            ..SchematicDocument::default()
        };
        let first_sheet = |id| id != 2 && id != 4;
        let mut rename = |to: &str| {
            let edited = document.buses[0].clone();
            let to = declared(to);
            let impact =
                validate_bus_properties(&document, &edited, to.as_ref(), &first_sheet).unwrap();
            BusPropertyEdit::prepare(&mut document, &edited, to.as_ref(), &first_sheet)
                .unwrap()
                .unwrap()
                .commit();
            let taps = document.bus_taps.iter().map(|tap| tap.slice.to_string());
            let labels = document.net_labels.iter().map(|label| label.name.clone());
            let ports = document.components.iter().map(|port| port.value.clone());
            let names: Vec<Vec<String>> = vec![taps.collect(), labels.collect(), ports.collect()];
            (impact, names)
        };

        let (impact, names) = rename("BITS[3:0]");
        assert_eq!(names[0], ["BITS[0]", "BITS[1]"]);
        assert_eq!(
            names[1],
            [
                "BITS[0]", "BITS[3]", "DATA[7]", "DATA<0>", "ADDR[0]", "DATA[0]"
            ]
        );
        assert_eq!(names[2], ["BITS[3:0]", "BITS[2]", "DATA"]);
        assert_eq!((impact.buses_changed, impact.taps_changed), (2, 2));
        assert_eq!((impact.labels_changed, impact.ports_changed), (2, 2));

        // Another way to write the bits is another name for them too, and a
        // new range is none.
        let (_, names) = rename("BITS<3:0>");
        assert_eq!(names[1][..2], ["BITS<0>", "BITS<3>"]);
        assert_eq!(names[2][..2], ["BITS<3:0>", "BITS<2>"]);
        let (impact, _) = rename("BITS<7:0>");
        assert_eq!((impact.labels_changed, impact.ports_changed), (0, 0));
    }

    #[test]
    fn a_bus_drawn_touching_takes_the_edited_declaration_whole() {
        let mut document = touching_buses();
        let edited = document.buses[0].clone();
        let widened = declared("DATA[15:0]");
        let elsewhere = |id| id != 2;
        let impact =
            validate_bus_properties(&document, &edited, widened.as_ref(), &elsewhere).unwrap();
        assert_eq!(
            impact.buses_changed, 2,
            "a bus on another sheet is not touching"
        );
        BusPropertyEdit::prepare(&mut document, &edited, widened.as_ref(), &|_| true)
            .unwrap()
            .unwrap()
            .commit();
        assert_eq!(
            declarations(&document),
            vec![
                widened.clone(),
                widened.clone(),
                widened,
                declared("DATA[7:0]")
            ]
        );
        assert!(!has_range_conflict(&document));

        let mut document = touching_buses();
        let edited = document.buses[0].clone();
        BusPropertyEdit::prepare(&mut document, &edited, None, &|_| true)
            .unwrap()
            .unwrap()
            .commit();
        assert_eq!(
            declarations(&document),
            vec![None, None, None, declared("DATA[7:0]")]
        );
        assert!(!has_range_conflict(&document));
    }

    /// The rename's touch rule and the extractor's agree: two buses with
    /// different declarations are a range conflict exactly where the rename
    /// would carry one with the other.
    #[test]
    fn the_rename_touch_rule_matches_the_extractors_range_conflict() {
        let p = Point::new;
        let cases = [
            (
                "T on the interior",
                vec![p(0, 0), p(200, 0)],
                vec![p(100, 0), p(100, 100)],
                true,
            ),
            (
                "shared end",
                vec![p(0, 0), p(200, 0)],
                vec![p(200, 0), p(200, 100)],
                true,
            ),
            (
                "end to end",
                vec![p(0, 0), p(100, 0)],
                vec![p(100, 0), p(200, 0)],
                true,
            ),
            (
                "collinear overlap",
                vec![p(0, 0), p(150, 0)],
                vec![p(100, 0), p(300, 0)],
                true,
            ),
            (
                "one inside the other",
                vec![p(0, 0), p(300, 0)],
                vec![p(100, 0), p(200, 0)],
                true,
            ),
            (
                "corner on the interior",
                vec![p(0, 0), p(200, 0)],
                vec![p(50, 100), p(100, 0), p(150, 100)],
                true,
            ),
            (
                "diagonal T",
                vec![p(0, 0), p(100, 100)],
                vec![p(50, 50), p(100, 0)],
                true,
            ),
            (
                "X crossing",
                vec![p(0, 0), p(200, 0)],
                vec![p(100, -100), p(100, 100)],
                false,
            ),
            (
                "diagonal X off the grid",
                vec![p(0, 0), p(3, 1)],
                vec![p(0, 1), p(3, 0)],
                false,
            ),
            (
                "polyline crossing twice",
                vec![p(0, 0), p(200, 0)],
                vec![p(50, -50), p(100, 50), p(150, -50)],
                false,
            ),
            (
                "collinear apart",
                vec![p(0, 0), p(100, 0)],
                vec![p(110, 0), p(200, 0)],
                false,
            ),
            (
                "parallel",
                vec![p(0, 0), p(100, 0)],
                vec![p(0, 10), p(100, 10)],
                false,
            ),
            (
                "end short of the other",
                vec![p(0, 0), p(200, 0)],
                vec![p(100, 1), p(100, 90)],
                false,
            ),
        ];
        for (case, left, right, touching) in cases {
            let left = Bus::new(1, left, declared("DATA[7:0]")).unwrap();
            let right = Bus::new(2, right, declared("ADDR[7:0]")).unwrap();
            let document = SchematicDocument {
                buses: vec![left.clone(), right.clone()],
                ..SchematicDocument::default()
            };
            assert_eq!(has_range_conflict(&document), touching, "{case}: extractor");
            assert_eq!(buses_touch(&left, &right), touching, "{case}: rename");
            assert_eq!(
                buses_touch(&right, &left),
                touching,
                "{case}: rename, reversed"
            );
        }
    }
}
