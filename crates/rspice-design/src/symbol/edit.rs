//! Committed symbol history, metadata snapshots, and placed-instance edits.

use std::collections::{BTreeMap, HashMap};

use super::{SYMBOL_DOCUMENT_METADATA_KEY, SYMBOL_EDITOR_METADATA_KEY, SymbolDocument};
use crate::library::View;
use crate::schematic::component::Component;
use crate::schematic::document::SchematicDocument;
use crate::schematic::history::{SchematicSnapshot, UndoSequence, next_undo_sequence};
use crate::schematic::movement::orthogonal_route_for_corresponding_points;
use crate::schematic::wire::Wire;
use rspice_design_model::symbol_pin::SymbolPinSide;
use rspice_design_model::{Point, cell_view::CellViewRef, port::PortSpec};

/// What an author meant by a symbol edit, beyond the geometry it produced.
///
/// Comparing two documents can only report what changed, and a pin rename is
/// indistinguishable from a delete plus an add by that measure — the old name
/// is simply gone. Placed instances wire to pins *by name*, so the rename has
/// to be declared by whoever performed it and carried with the commit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolCommitIntent {
    /// Old pin name → new pin name.
    pub renames: std::collections::BTreeMap<String, String>,
}

/// The pin renames each symbol's placed instances have taken since that
/// symbol was last saved: for each renamed pin, what it is called now and
/// what the save called it.
///
/// A rename reaches every placed instance when it is made, because a symbol
/// is project working data and the instances wire to its pins by name. So
/// putting the symbol back to its last save has to put those terminal names
/// back too, and only the renames say which names they were: the saved
/// symbol and the current one differ by a pin gone and a pin added, which is
/// what a delete and an add look like as well.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsavedPinRenames {
    /// By symbol cellview key: the name now, lowercased, to the name saved.
    by_symbol: BTreeMap<String, BTreeMap<String, String>>,
}

impl UnsavedPinRenames {
    /// Note that the instances of the symbol `key` took `renames` (old name
    /// to new name). A pin renamed back to its saved name is no longer
    /// renamed.
    pub fn record(&mut self, key: &str, renames: &BTreeMap<String, String>) {
        if renames.is_empty() {
            return;
        }
        let held = self.by_symbol.entry(key.to_owned()).or_default();
        // Every old name is looked up before any new one is written, so two
        // pins that swap names each keep their own saved name.
        let carried: Vec<(String, String)> = renames
            .iter()
            .map(|(old, new)| {
                let saved = held
                    .remove(&old.to_ascii_lowercase())
                    .unwrap_or_else(|| old.clone());
                (new.clone(), saved)
            })
            .collect();
        for (new, saved) in carried {
            if !new.eq_ignore_ascii_case(&saved) {
                held.insert(new.to_ascii_lowercase(), saved);
            }
        }
        if held.is_empty() {
            self.by_symbol.remove(key);
        }
    }

    /// The renames that take the symbol `key`'s instances back to the names
    /// its last save gave them, name now (lowercased) to name saved, and
    /// forget them.
    pub fn take(&mut self, key: &str) -> BTreeMap<String, String> {
        self.by_symbol.remove(key).unwrap_or_default()
    }

    /// The symbol `key` was saved: its names now are its saved names.
    pub fn forget(&mut self, key: &str) {
        self.by_symbol.remove(key);
    }

    /// Every symbol was saved, or the project they belong to was replaced.
    pub fn clear(&mut self) {
        self.by_symbol.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDocumentSnapshot {
    pub document: SymbolDocument,
    pub symbol_document_metadata: Option<String>,
    pub symbol_editor_metadata: Option<String>,
    pub generated_metadata: Option<String>,
    pub ports_metadata: Option<String>,
    /// Pin renames restoring this snapshot must carry to placed instances.
    ///
    /// Restoring the document alone would leave every instance wired to the
    /// name the edit introduced while the symbol declares the old one again,
    /// which detaches the connection instead of undoing it. The entry is
    /// written when a rename is committed, and inverted each time the edit
    /// crosses between the undo and redo stacks.
    pub renames: std::collections::BTreeMap<String, String>,
    /// What the edit between this snapshot and its neighbour is called, as
    /// Undo and Redo name it: "Move pin IN". It crosses between the undo
    /// and redo stacks with the edit.
    pub step: String,
}

impl SymbolDocumentSnapshot {
    pub fn from_document(document: &SymbolDocument) -> Self {
        Self {
            document: document.clone(),
            symbol_document_metadata: None,
            symbol_editor_metadata: None,
            generated_metadata: None,
            ports_metadata: None,
            renames: std::collections::BTreeMap::new(),
            step: String::new(),
        }
    }

    /// The same edit read in the other direction.
    pub fn inverted_renames(&self) -> std::collections::BTreeMap<String, String> {
        self.renames
            .iter()
            .map(|(from, to)| (to.clone(), from.clone()))
            .collect()
    }
}

/// One open schematic that places the edited cell, held for the length of a
/// symbol edit.
#[derive(Debug, Clone)]
pub struct SymbolParentWiring {
    /// The open schematic buffer's key, or `None` for the active schematic.
    pub buffer: Option<String>,
    /// The schematic before the edit's first change. The edit reaches the
    /// schematic as one undo record taken from here when it ends.
    pub before: SchematicSnapshot,
    pub wiring: SymbolInstanceWiring,
}

/// A symbol edit in progress, and the parent schematics it carries along.
///
/// A pin drag publishes the symbol on every frame, but it is one edit: its
/// wire ownership is resolved at the first frame and each parent records one
/// undo step when it ends.
#[derive(Debug, Clone)]
pub struct SymbolParentEdit {
    /// The symbol before the edit's first change.
    pub base: SymbolDocument,
    pub parents: Vec<SymbolParentWiring>,
}

/// Committed symbol edits, keyed by cellview.
///
/// Whether a symbol has unsaved edits is the project's question, answered by
/// comparing it with the last project save; the history only steps edits.
///
/// Each record carries the global undo sequence drawn when it last crossed
/// onto its stack, as every other history's records do, so Undo can tell a
/// symbol edit made after a project step from one made before it.
#[derive(Debug, Clone, Default)]
pub struct SymbolHistory {
    undo_stacks: HashMap<String, Vec<SymbolHistoryRecord>>,
    redo_stacks: HashMap<String, Vec<SymbolHistoryRecord>>,
    /// The edit whose parent wiring is held open, by the cellview it edits.
    parent_edit: Option<(String, SymbolParentEdit)>,
}

/// One step of a symbol's history, stamped where it stands in the global
/// undo order.
#[derive(Debug, Clone)]
struct SymbolHistoryRecord {
    sequence: UndoSequence,
    snapshot: SymbolDocumentSnapshot,
}

impl SymbolHistoryRecord {
    /// `snapshot`, stamped as it crosses onto a stack now.
    fn stamped(snapshot: SymbolDocumentSnapshot) -> Self {
        Self {
            sequence: next_undo_sequence(),
            snapshot,
        }
    }
}

impl SymbolHistory {
    pub fn begin_parent_edit(&mut self, key: String, edit: SymbolParentEdit) {
        self.parent_edit = Some((key, edit));
    }

    pub fn parent_edit(&self, key: &str) -> Option<&SymbolParentEdit> {
        self.parent_edit
            .as_ref()
            .filter(|(owner, _)| owner == key)
            .map(|(_, edit)| edit)
    }

    /// The held edit, with the key of the symbol it belongs to.
    pub fn take_parent_edit(&mut self) -> Option<(String, SymbolParentEdit)> {
        self.parent_edit.take()
    }

    pub fn undo_depth(&self, key: &str) -> usize {
        self.undo_stacks.get(key).map_or(0, Vec::len)
    }

    pub fn record_edit(&mut self, key: String, snapshot: SymbolDocumentSnapshot, max_len: usize) {
        let undo_stack = self.undo_stacks.entry(key.clone()).or_default();
        undo_stack.push(SymbolHistoryRecord::stamped(snapshot));
        if undo_stack.len() > max_len {
            undo_stack.remove(0);
        }
        self.redo_stacks.remove(&key);
    }

    pub fn record_inverse_renames(&mut self, key: &str, renames: &BTreeMap<String, String>) {
        if let Some(entry) = self
            .undo_stacks
            .get_mut(key)
            .and_then(|stack| stack.last_mut())
        {
            entry.snapshot.renames = renames
                .iter()
                .map(|(from, to)| (to.clone(), from.clone()))
                .collect();
        }
    }

    pub fn can_undo(&self, key: &str) -> bool {
        self.undo_stacks
            .get(key)
            .is_some_and(|stack| !stack.is_empty())
    }

    pub fn can_redo(&self, key: &str) -> bool {
        self.redo_stacks
            .get(key)
            .is_some_and(|stack| !stack.is_empty())
    }

    /// The name of the step Undo would take back, where the edit named it.
    pub fn undo_step(&self, key: &str) -> Option<&str> {
        Self::named_step(self.undo_stacks.get(key))
    }

    /// The name of the step Redo would take again, where the edit named it.
    pub fn redo_step(&self, key: &str) -> Option<&str> {
        Self::named_step(self.redo_stacks.get(key))
    }

    fn named_step(stack: Option<&Vec<SymbolHistoryRecord>>) -> Option<&str> {
        stack
            .and_then(|stack| stack.last())
            .map(|record| record.snapshot.step.as_str())
            .filter(|step| !step.is_empty())
    }

    /// Where the step Undo would take back stands in the global undo order.
    pub fn undo_sequence(&self, key: &str) -> Option<UndoSequence> {
        Self::newest_sequence(self.undo_stacks.get(key))
    }

    /// Where the step Redo would take again stands in the global undo order.
    pub fn redo_sequence(&self, key: &str) -> Option<UndoSequence> {
        Self::newest_sequence(self.redo_stacks.get(key))
    }

    /// The cellviews whose next step that way carries `sequence`: the part a
    /// gesture recorded in a symbol beside a step another history takes.
    pub fn keys_stepping(&self, sequence: UndoSequence, undo: bool) -> Vec<String> {
        let stacks = if undo {
            &self.undo_stacks
        } else {
            &self.redo_stacks
        };
        stacks
            .iter()
            .filter(|(_, stack)| Self::newest_sequence(Some(stack)) == Some(sequence))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Where the newest step of `key` stands in the undo order, when that
    /// step leads back to `document`: the step an edit recorded before it
    /// changed the symbol from `document`.
    pub fn undo_sequence_from(&self, key: &str, document: &SymbolDocument) -> Option<UndoSequence> {
        self.undo_stacks
            .get(key)?
            .last()
            .filter(|record| record.snapshot.document == *document)
            .map(|record| record.sequence)
    }

    fn newest_sequence(stack: Option<&Vec<SymbolHistoryRecord>>) -> Option<UndoSequence> {
        stack
            .and_then(|stack| stack.last())
            .map(|record| record.sequence)
    }

    pub fn pop_undo(&mut self, key: &str) -> Option<SymbolDocumentSnapshot> {
        self.undo_stacks
            .get_mut(key)
            .and_then(Vec::pop)
            .map(|record| record.snapshot)
    }

    pub fn pop_redo(&mut self, key: &str) -> Option<SymbolDocumentSnapshot> {
        self.redo_stacks
            .get_mut(key)
            .and_then(Vec::pop)
            .map(|record| record.snapshot)
    }

    pub fn finish_undo(&mut self, key: String, current: SymbolDocumentSnapshot) {
        self.redo_stacks
            .entry(key)
            .or_default()
            .push(SymbolHistoryRecord::stamped(current));
    }

    pub fn finish_redo(&mut self, key: String, current: SymbolDocumentSnapshot) {
        self.undo_stacks
            .entry(key)
            .or_default()
            .push(SymbolHistoryRecord::stamped(current));
    }

    /// Forget the edits waiting to be redone, for edits the author threw
    /// away rather than undid.
    /// Drop every step held for `key`: the document went back to a state
    /// its history did not lead to, so no step of it applies any more.
    pub fn forget(&mut self, key: &str) {
        self.undo_stacks.remove(key);
        self.redo_stacks.remove(key);
    }
}

/// Where each pin's terminal moved to, keyed by the name it had before.
///
/// This answers one question only — did a terminal move — so that the wire
/// endpoints attached to it move with it. It cannot answer whether a pin was
/// renamed: the old name is simply absent from `after`, which is
/// indistinguishable from a deletion. `renames` supplies that half, declared
/// by whoever performed the rename, so a pin that was renamed *and* moved is
/// still followed to its new position.
pub fn symbol_pin_position_remaps(
    before: &SymbolDocument,
    after: &SymbolDocument,
    renames: &std::collections::BTreeMap<String, String>,
) -> HashMap<String, (Point, Point)> {
    let mut remaps = HashMap::new();
    for before_pin in &before.pins {
        let Some(old_position) = before_pin.position.map(|position| position - before.origin)
        else {
            continue;
        };
        let after_name = renames
            .get(&before_pin.name)
            .map_or(before_pin.name.as_str(), String::as_str);
        let Some(after_pin) = after.pin(after_name) else {
            continue;
        };
        let Some(new_position) = after_pin.position.map(|position| position - after.origin) else {
            continue;
        };
        if old_position != new_position {
            remaps.insert(
                before_pin.name.to_ascii_lowercase(),
                (old_position, new_position),
            );
        }
    }
    remaps
}

/// One wire vertex that a placed instance's terminal holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalWireEnd {
    pub component_id: u64,
    /// The pin's name in the symbol the hold was resolved against, lowercased.
    pub terminal: String,
    pub wire_id: u64,
    pub point_index: usize,
    /// Where the vertex stood when the hold was resolved.
    pub point: Point,
}

/// Which wire vertices the terminals of every placed instance of one cell hold
/// in one schematic.
///
/// A symbol edit moves a pin, and every wire end that pin held has to move
/// with it. Which ends those are is a question about ownership, and it can
/// only be answered by position *before* anything moves: once a dragged pin
/// passes over another pin's point, a vertex at that point no longer says
/// whose it is. So the hold is resolved once, when the edit starts, and the
/// edit then moves vertices by the terminal that holds them, never by where
/// they happen to sit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolInstanceWiring {
    ends: Vec<TerminalWireEnd>,
}

impl SymbolInstanceWiring {
    pub fn ends(&self) -> &[TerminalWireEnd] {
        &self.ends
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
}

/// Whether the schematic places at least one instance of `reference`.
pub fn places_symbol(schematic: &SchematicDocument, reference: &CellViewRef) -> bool {
    schematic
        .components
        .iter()
        .any(|component| is_instance_of(component, reference))
}

/// Resolve which wire vertices each terminal of each instance of `reference`
/// holds, with the terminals where `symbol` puts them.
///
/// A vertex is held when it sits exactly on the terminal and its wire is drawn
/// on the instance's own sheet: `same_sheet(component_id, wire_id)` answers
/// that, since a cell view's sheets share one coordinate space and a wire on
/// another sheet can sit on the same point without touching the instance. A
/// vertex that two terminals both sit on belongs to neither, so a pin edit
/// leaves it where it is rather than guessing.
pub fn resolve_symbol_instance_wiring(
    schematic: &SchematicDocument,
    reference: &CellViewRef,
    symbol: &SymbolDocument,
    same_sheet: impl Fn(u64, u64) -> bool,
) -> SymbolInstanceWiring {
    let mut claims: Vec<TerminalWireEnd> = Vec::new();
    for component in &schematic.components {
        if !is_instance_of(component, reference) {
            continue;
        }
        let terminals = instance_terminal_points(component, symbol);
        if terminals.is_empty() {
            continue;
        }
        for wire in &schematic.wires {
            if !same_sheet(component.id, wire.id) {
                continue;
            }
            for (point_index, point) in wire.points.iter().enumerate() {
                claims.extend(
                    terminals
                        .iter()
                        .filter(|(_, terminal)| terminal == point)
                        .map(|(name, _)| TerminalWireEnd {
                            component_id: component.id,
                            terminal: name.clone(),
                            wire_id: wire.id,
                            point_index,
                            point: *point,
                        }),
                );
            }
        }
    }
    let mut holders: HashMap<(u64, usize), usize> = HashMap::new();
    for claim in &claims {
        *holders
            .entry((claim.wire_id, claim.point_index))
            .or_default() += 1;
    }
    claims.retain(|claim| holders.get(&(claim.wire_id, claim.point_index)) == Some(&1));
    SymbolInstanceWiring { ends: claims }
}

/// Put every held vertex where its terminal now stands.
///
/// `pin_remaps` is [`symbol_pin_position_remaps`] from the symbol the wiring
/// was resolved against to the symbol as it is now. A terminal it does not
/// name has not moved since then, so its vertices go back to where they were
/// resolved; that is what makes the result depend only on the two symbols and
/// not on the path a drag took between them.
pub fn apply_symbol_instance_wiring(
    schematic: &mut SchematicDocument,
    wiring: &SymbolInstanceWiring,
    pin_remaps: &HashMap<String, (Point, Point)>,
) -> bool {
    let mut changed = false;
    for end in &wiring.ends {
        let target = match pin_remaps.get(&end.terminal) {
            Some(&(_, new_offset)) => {
                let Some(component) = schematic
                    .components
                    .iter()
                    .find(|component| component.id == end.component_id)
                else {
                    continue;
                };
                world_terminal_point(component, new_offset)
            }
            None => end.point,
        };
        let Some(vertex) = schematic
            .wires
            .iter_mut()
            .find(|wire| wire.id == end.wire_id)
            .and_then(|wire| wire.points.get_mut(end.point_index))
        else {
            continue;
        };
        if *vertex != target {
            *vertex = target;
            changed = true;
        }
    }
    changed
}

/// [`apply_symbol_instance_wiring`] for a change made at once rather than
/// dragged, each wire a held end moved on then laid square again by
/// [`square_carried_wires`]. Whether anything moved.
pub fn carry_symbol_instance_wiring(
    schematic: &mut SchematicDocument,
    reference: &CellViewRef,
    wiring: &SymbolInstanceWiring,
    pin_remaps: &HashMap<String, (Point, Point)>,
    symbol: &SymbolDocument,
) -> bool {
    let drawn = schematic.wires.clone();
    if !apply_symbol_instance_wiring(schematic, wiring, pin_remaps) {
        return false;
    }
    square_carried_wires(schematic, reference, wiring, &drawn, symbol);
    true
}

/// Lay square again each wire whose held end a symbol change carried, with
/// the rubber band a part drag lays a wire whose end it carried. `drawn` is
/// the sheet's wires as they stood before the carry, and `symbol` the symbol
/// the instances of `reference` draw now. A wire drawn off the square keeps
/// its carried vertex as it is. Squaring never joins a net: a route that
/// would run over a pin of the symbol, or over a pin or wire end the wire
/// did not touch before, turns the other way, along the run it left and down
/// at that run's far end, or else the wire is left as carried. So does a
/// route that would leave a pin back along its own lead, over the body.
/// Whether any wire was laid again.
pub fn square_carried_wires(
    schematic: &mut SchematicDocument,
    reference: &CellViewRef,
    wiring: &SymbolInstanceWiring,
    drawn: &[Wire],
    symbol: &SymbolDocument,
) -> bool {
    let mut held: Vec<u64> = wiring.ends.iter().map(|end| end.wire_id).collect();
    held.sort_unstable();
    held.dedup();
    let pins: Vec<Point> = schematic
        .components
        .iter()
        .filter(|component| is_instance_of(component, reference))
        .flat_map(|component| {
            symbol
                .pins
                .iter()
                .filter_map(|pin| pin.position.map(|at| at - symbol.origin))
                .map(|offset| world_terminal_point(component, offset))
                .collect::<Vec<_>>()
        })
        .collect();
    // Each pin's tip with the way its lead runs from it into the body.
    let leads: Vec<(Point, Point)> = schematic
        .components
        .iter()
        .filter(|component| is_instance_of(component, reference))
        .flat_map(|component| {
            symbol
                .pins
                .iter()
                .filter_map(|pin| {
                    let inward = match pin.side {
                        SymbolPinSide::Left => Point::new(1, 0),
                        SymbolPinSide::Right => Point::new(-1, 0),
                        SymbolPinSide::Top => Point::new(0, 1),
                        SymbolPinSide::Bottom => Point::new(0, -1),
                    };
                    let tip = world_terminal_point(component, pin.position? - symbol.origin);
                    Some((tip, component.transform_point(inward)))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let turns_back = |route: &[Point]| {
        let leaves_inward = |end: Point, next: Point| {
            let step = Point::new((next.x - end.x).signum(), (next.y - end.y).signum());
            leads
                .iter()
                .any(|&(tip, inward)| tip == end && step == inward)
        };
        match route {
            [first, second, ..] => {
                leaves_inward(*first, *second)
                    || leaves_inward(route[route.len() - 1], route[route.len() - 2])
            }
            _ => false,
        }
    };
    let mut changed = false;
    for wire_id in held {
        let Some(original) = drawn.iter().find(|wire| wire.id == wire_id) else {
            continue;
        };
        let Some(moved) = schematic
            .wires
            .iter()
            .find(|wire| wire.id == wire_id)
            .map(|wire| wire.points.clone())
        else {
            continue;
        };
        if moved == original.points || !original.is_orthogonal() {
            continue;
        }
        let others: Vec<Point> = schematic
            .components
            .iter()
            .filter(|component| !is_instance_of(component, reference))
            .flat_map(|component| {
                component
                    .terminal_positions()
                    .into_iter()
                    .map(|(_, point)| point)
            })
            .chain(
                schematic
                    .wires
                    .iter()
                    .filter(|wire| wire.id != wire_id)
                    .flat_map(|wire| wire.points.first().into_iter().chain(wire.points.last()))
                    .copied(),
            )
            .collect();
        let joins = |route: &[Point]| {
            let interior = |point: &Point| {
                route.first() != Some(point)
                    && route.last() != Some(point)
                    && on_polyline(route, *point)
            };
            pins.iter().any(interior)
                || others
                    .iter()
                    .any(|point| interior(point) && !on_polyline(&original.points, *point))
        };
        let sound = |route: &[Point]| {
            route.len() >= 2
                && route
                    .windows(2)
                    .all(|run| run[0] != run[1] && (run[0].x == run[1].x || run[0].y == run[1].y))
        };
        let candidates = [
            orthogonal_route_for_corresponding_points(schematic, wire_id, &original.points, &moved)
                .ok(),
            slid_route(&original.points, &moved),
        ];
        let fits = |route: &[Point]| sound(route) && !joins(route);
        let Some((route, point_indices)) = candidates
            .iter()
            .flatten()
            .find(|(route, _)| fits(route) && !turns_back(route))
            .or_else(|| candidates.iter().flatten().find(|(route, _)| fits(route)))
            .cloned()
        else {
            continue;
        };
        if let Some(wire) = schematic.wires.iter_mut().find(|wire| wire.id == wire_id) {
            wire.points = route;
        }
        for connection in schematic
            .connections
            .iter_mut()
            .filter(|connection| connection.wire_id == wire_id)
        {
            if let Some(&index) = point_indices.get(connection.point_index) {
                connection.point_index = index;
            }
        }
        changed = true;
    }
    changed
}

/// The wire `original` with one end moved to where `moved` has it, laid by
/// sliding the run that end starts along with it and turning down at the
/// run's far end; each old vertex's index in the route beside it. None when
/// both ends or no end moved, or an inner vertex did.
fn slid_route(original: &[Point], moved: &[Point]) -> Option<(Vec<Point>, Vec<usize>)> {
    let last = original.len().checked_sub(1)?;
    if last == 0 || moved.len() != original.len() || original[1..last] != moved[1..last] {
        return None;
    }
    let slide = |points: &[Point], end: Point| {
        let (old, next) = (points[0], points[1]);
        let corner = if old.y == next.y {
            Point::new(next.x, end.y)
        } else {
            Point::new(end.x, next.y)
        };
        let mut route = vec![end];
        if corner != end {
            route.push(corner);
        }
        let mut indices = vec![0; points.len()];
        for (index, point) in points.iter().copied().enumerate().skip(1) {
            if route.last() != Some(&point) {
                route.push(point);
            }
            indices[index] = route.len() - 1;
        }
        (route, indices)
    };
    match (original[0] != moved[0], original[last] != moved[last]) {
        (true, false) => Some(slide(original, moved[0])),
        (false, true) => {
            let reversed = original.iter().rev().copied().collect::<Vec<_>>();
            let (mut route, indices) = slide(&reversed, moved[last]);
            route.reverse();
            let route_last = route.len() - 1;
            let mut point_indices = vec![0; original.len()];
            for (reversed_index, route_index) in indices.into_iter().enumerate() {
                point_indices[last - reversed_index] = route_last - route_index;
            }
            Some((route, point_indices))
        }
        _ => None,
    }
}

/// Whether `point` lies on the polyline through `points`.
fn on_polyline(points: &[Point], point: Point) -> bool {
    points.windows(2).any(|run| {
        let (a, b) = (run[0], run[1]);
        (a.x == b.x && point.x == a.x && point.y >= a.y.min(b.y) && point.y <= a.y.max(b.y))
            || (a.y == b.y && point.y == a.y && point.x >= a.x.min(b.x) && point.x <= a.x.max(b.x))
            || point == a
            || point == b
    })
}

fn is_instance_of(component: &Component, reference: &CellViewRef) -> bool {
    component.library_cell.as_ref().is_some_and(|binding| {
        binding.library.eq_ignore_ascii_case(&reference.library)
            && binding.cell.eq_ignore_ascii_case(&reference.cell)
    })
}

/// The instance's terminals, by lowercased pin name, in schematic space.
fn instance_terminal_points(
    component: &Component,
    symbol: &SymbolDocument,
) -> Vec<(String, Point)> {
    let terminal_order = component
        .library_cell
        .as_ref()
        .map(|binding| binding.terminal_order.as_slice())
        .unwrap_or_default();
    symbol
        .pins
        .iter()
        .filter(|pin| {
            terminal_order.is_empty()
                || terminal_order
                    .iter()
                    .any(|terminal| terminal.eq_ignore_ascii_case(&pin.name))
        })
        .filter_map(|pin| {
            let offset = pin.position? - symbol.origin;
            Some((
                pin.name.to_ascii_lowercase(),
                world_terminal_point(component, offset),
            ))
        })
        .collect()
}

fn world_terminal_point(component: &Component, offset: Point) -> Point {
    let offset = component.transform_point(offset);
    Point::new(
        component.pos.x.saturating_add(offset.x),
        component.pos.y.saturating_add(offset.y),
    )
}

pub fn symbol_snapshot_from_view(
    view: &View,
    fallback: &SymbolDocument,
    preserve_missing_metadata: bool,
) -> SymbolDocumentSnapshot {
    let symbol_document_metadata = match view.metadata.get(SYMBOL_DOCUMENT_METADATA_KEY) {
        Some(encoded) => Some(encoded.clone()),
        None if preserve_missing_metadata => None,
        None => serde_json::to_string(fallback).ok(),
    };
    SymbolDocumentSnapshot {
        document: fallback.clone(),
        symbol_document_metadata,
        symbol_editor_metadata: view.metadata.get(SYMBOL_EDITOR_METADATA_KEY).cloned(),
        generated_metadata: view.metadata.get("generated").cloned(),
        ports_metadata: view.metadata.get("ports").cloned(),
        renames: std::collections::BTreeMap::new(),
        step: String::new(),
    }
}

pub fn symbol_metadata_snapshot_from_view(
    view: &View,
    fallback: &SymbolDocument,
) -> SymbolDocumentSnapshot {
    SymbolDocumentSnapshot {
        document: fallback.clone(),
        symbol_document_metadata: view.metadata.get(SYMBOL_DOCUMENT_METADATA_KEY).cloned(),
        symbol_editor_metadata: view.metadata.get(SYMBOL_EDITOR_METADATA_KEY).cloned(),
        generated_metadata: view.metadata.get("generated").cloned(),
        ports_metadata: view.metadata.get("ports").cloned(),
        renames: std::collections::BTreeMap::new(),
        step: String::new(),
    }
}

pub fn restore_symbol_snapshot_in_view(view: &mut View, snapshot: &SymbolDocumentSnapshot) {
    match &snapshot.symbol_document_metadata {
        Some(encoded) => {
            view.metadata
                .insert(SYMBOL_DOCUMENT_METADATA_KEY.to_owned(), encoded.clone());
        }
        None => {
            view.metadata.remove(SYMBOL_DOCUMENT_METADATA_KEY);
        }
    }
    match &snapshot.symbol_editor_metadata {
        Some(encoded) => {
            view.metadata
                .insert(SYMBOL_EDITOR_METADATA_KEY.to_owned(), encoded.clone());
        }
        None => {
            view.metadata.remove(SYMBOL_EDITOR_METADATA_KEY);
        }
    }
    match &snapshot.generated_metadata {
        Some(encoded) => {
            view.metadata
                .insert("generated".to_owned(), encoded.clone());
        }
        None => {
            view.metadata.remove("generated");
        }
    }
    match &snapshot.ports_metadata {
        Some(encoded) => {
            view.metadata.insert("ports".to_owned(), encoded.clone());
        }
        None => {
            view.metadata.remove("ports");
        }
    }
}

/// Bind every instance of `reference`'s cell in one sheet to the interface
/// its master presents now: `interfaces` states it for each view an instance
/// may bind. An instance draws its master's symbol, so a port the master
/// gained is a pin of every instance at once, unconnected, and a port it lost
/// comes off every instance: a wire that ended on it keeps its end where it
/// was, attached to nothing, for the sheet's checks to report. A pin whose
/// role the instance knew keeps it while every pin still has one. Whether
/// anything changed.
pub fn rebind_instance_interfaces(
    schematic: &mut SchematicDocument,
    reference: &CellViewRef,
    interfaces: &[(String, Vec<PortSpec>)],
) -> bool {
    let mut rebound = Vec::new();
    for component in &mut schematic.components {
        let Some(binding) = component.library_cell.as_mut().filter(|binding| {
            binding.library.eq_ignore_ascii_case(&reference.library)
                && binding.cell.eq_ignore_ascii_case(&reference.cell)
        }) else {
            continue;
        };
        let Some((_, ports)) = interfaces
            .iter()
            .find(|(view, _)| view.eq_ignore_ascii_case(&binding.view))
        else {
            continue;
        };
        if ports.is_empty() || binding.interface().as_ref() == Some(ports) {
            continue;
        }
        let roles = ports
            .iter()
            .map(|port| {
                let index = binding
                    .terminal_order
                    .iter()
                    .position(|terminal| terminal.eq_ignore_ascii_case(&port.name))?;
                binding
                    .interface_roles()
                    .get(index)
                    .copied()
                    .filter(|role| role.direction() == port.direction)
            })
            .collect::<Option<Vec<_>>>();
        binding.bind_interface(ports);
        if let Some(roles) = roles {
            binding.terminal_roles = roles;
        }
        rebound.push((component.id, ports));
    }
    let before = schematic.connections.len();
    schematic.connections.retain(|connection| {
        rebound.iter().all(|(id, ports)| {
            *id != connection.component_id
                || ports
                    .iter()
                    .any(|port| port.name.eq_ignore_ascii_case(&connection.terminal_name))
        })
    });
    !rebound.is_empty() || schematic.connections.len() != before
}

/// Rewrite the terminal names of every instance of `reference` in one sheet.
///
/// `renames` is keyed by lowercased old name; instance bindings and wire
/// connections both match terminals case-insensitively, so both are rewritten
/// from the same table and cannot drift apart.
pub fn rename_instance_terminals(
    schematic: &mut SchematicDocument,
    reference: &CellViewRef,
    renames: &BTreeMap<String, String>,
) -> usize {
    let instances: Vec<u64> = schematic
        .components
        .iter()
        .filter(|component| {
            component.library_cell.as_ref().is_some_and(|binding| {
                binding.library.eq_ignore_ascii_case(&reference.library)
                    && binding.cell.eq_ignore_ascii_case(&reference.cell)
            })
        })
        .map(|component| component.id)
        .collect();
    if instances.is_empty() {
        return 0;
    }

    let mut renamed = 0;
    for component in &mut schematic.components {
        let Some(binding) = component.library_cell.as_mut() else {
            continue;
        };
        if !instances.contains(&component.id) {
            continue;
        }
        for terminal in &mut binding.terminal_order {
            if let Some(new_name) = renames.get(&terminal.to_ascii_lowercase()) {
                *terminal = new_name.clone();
            }
        }
    }
    for connection in &mut schematic.connections {
        if !instances.contains(&connection.component_id) {
            continue;
        }
        if let Some(new_name) = renames.get(&connection.terminal_name.to_ascii_lowercase()) {
            connection.terminal_name = new_name.clone();
            renamed += 1;
        }
    }
    renamed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A symbol step stands in the one undo order every history draws from:
    /// after a step any other history took before it, and afresh each time
    /// it crosses between the undo and redo stacks.
    #[test]
    fn a_symbol_step_stands_in_the_global_undo_order() {
        let key = "work/amp/symbol".to_owned();
        let mut history = SymbolHistory::default();
        assert_eq!(history.undo_sequence(&key), None);

        let earlier = crate::schematic::history::next_undo_sequence();
        let snapshot = SymbolDocumentSnapshot::from_document(&SymbolDocument::default());
        history.record_edit(key.clone(), snapshot, 8);
        let recorded = history.undo_sequence(&key).expect("the edit is stamped");
        assert!(recorded > earlier, "the edit came after the earlier step");

        let undone = history.pop_undo(&key).expect("the edit");
        history.finish_undo(key.clone(), undone);
        assert_eq!(history.undo_sequence(&key), None);
        let redoable = history.redo_sequence(&key).expect("the undo is stamped");
        assert!(redoable > recorded, "undoing moved the step");

        let redone = history.pop_redo(&key).expect("the step");
        history.finish_redo(key.clone(), redone);
        assert!(history.undo_sequence(&key).expect("the redo is stamped") > redoable);
    }

    fn renames(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect()
    }

    /// A chain of renames since the save reads as one, back to the saved
    /// name; a rename back to it, and two pins swapping names, are told apart.
    #[test]
    fn unsaved_pin_renames_lead_back_to_the_saved_names() {
        let mut unsaved = UnsavedPinRenames::default();
        unsaved.record("lib/amp/symbol", &renames(&[("IN", "INP")]));
        unsaved.record("lib/amp/symbol", &renames(&[("INP", "IN_P")]));
        unsaved.record("lib/amp/symbol", &renames(&[("OUT", "Y"), ("VDD", "VCC")]));
        unsaved.record("lib/amp/symbol", &renames(&[("VCC", "VDD")]));
        unsaved.record("lib/other/symbol", &renames(&[("A", "B")]));

        assert_eq!(
            unsaved.take("lib/amp/symbol"),
            renames(&[("in_p", "IN"), ("y", "OUT")])
        );
        assert!(
            unsaved.take("lib/amp/symbol").is_empty(),
            "taken once, they are forgotten"
        );

        unsaved.record("lib/amp/symbol", &renames(&[("A", "B"), ("B", "A")]));
        assert_eq!(
            unsaved.take("lib/amp/symbol"),
            renames(&[("a", "B"), ("b", "A")])
        );

        unsaved.forget("lib/other/symbol");
        assert_eq!(unsaved, UnsavedPinRenames::default());
    }
}
