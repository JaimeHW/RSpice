//! Capturing complete schematic objects and pasting them with remapped identities.

use super::{
    bus::{Bus, BusTap},
    clipboard::ClipboardData,
    component::Component,
    component_references::PreparedCopyReferences,
    design_note::DesignNote,
    document::SchematicDocument,
    documentation_shape::{DocumentationShape, clamped_documentation_shape_translation},
    identity::{FreshIdentities, SchematicIdentity},
    junction_candidates::{collect_junction_candidates, nearest_junction_candidate},
    net_label::{Junction, NetLabel},
    probe::SchematicProbe,
    wire::{Wire, WiresThrough},
};
use crate::fast_hash::FastSet;
use rspice_design_model::Point;
use std::collections::HashSet;

/// Complete object identities requested by a copy operation. Editor handles and
/// gesture state are deliberately absent; junctions are supplied as positions.
pub struct CopySelection<'a> {
    pub components: &'a HashSet<u64>,
    pub wires: &'a HashSet<u64>,
    pub net_labels: &'a HashSet<u64>,
    pub design_notes: &'a HashSet<u64>,
    pub documentation_shapes: &'a HashSet<u64>,
    pub probes: &'a HashSet<u64>,
    pub buses: &'a HashSet<u64>,
    pub bus_taps: &'a HashSet<u64>,
}

/// Copy the requested objects and the conductors, source buses and junctions
/// required by the existing complete-object copy policy, in document order.
///
/// `on_sheet` names the objects on the sheet being copied from. Every sheet
/// of a cell view shares one document and its coordinates, so a wire that
/// joins two selected pins, or a junction on a copied wire, counts only when
/// it is drawn on that sheet.
pub fn capture_complete_selection(
    document: &SchematicDocument,
    selection: CopySelection<'_>,
    junctions: impl Iterator<Item = Point>,
    mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    on_sheet: &dyn Fn(u64) -> bool,
) -> ClipboardData {
    let selected_comps: Vec<Component> = document
        .components
        .iter()
        .filter(|c| selection.components.contains(&c.id))
        .cloned()
        .collect();

    // Get all terminal positions for selected components
    let selected_terminals: FastSet<Point> = selected_comps
        .iter()
        .flat_map(&mut terminal_points_for)
        .collect();

    // Find wires that have both endpoints at selected component terminals
    let mut wires_to_copy: Vec<Wire> = Vec::new();

    for wire in &document.wires {
        // Check if explicitly selected
        if selection.wires.contains(&wire.id) {
            if wire.points.len() >= 2 {
                wires_to_copy.push(wire.clone());
            }
            continue;
        }

        // Check if both endpoints connect to selected components
        if wire.points.len() >= 2 && on_sheet(wire.id) {
            let start = wire.points[0];
            let end = *wire.points.last().unwrap();

            let start_connected = selected_terminals.contains(&start);
            let end_connected = selected_terminals.contains(&end);

            if start_connected && end_connected {
                wires_to_copy.push(wire.clone());
            }
        }
    }

    // Junction dots that sit on a copied wire travel with the selection;
    // a pasted multi-way joint must keep its explicit connection dots.
    let selected_junctions: FastSet<Point> = junctions.collect();
    let copied = WiresThrough::new(&wires_to_copy);
    let mut junctions_to_copy: Vec<Point> = document
        .junctions
        .iter()
        .filter(|junction| on_sheet(junction.id))
        .map(|j| j.pos)
        .filter(|pos| selected_junctions.contains(pos) || !copied.indices(*pos).is_empty())
        .collect();
    junctions_to_copy.sort_by_key(|point| (point.x, point.y));
    junctions_to_copy.dedup();

    let explicitly_selected_bus_ids = selection.buses;
    let mut bus_ids_to_copy = explicitly_selected_bus_ids.clone();
    bus_ids_to_copy.extend(
        document
            .bus_taps
            .iter()
            .filter(|tap| selection.bus_taps.contains(&tap.id))
            .map(|tap| tap.bus_id),
    );
    let buses_to_copy: Vec<Bus> = document
        .buses
        .iter()
        .filter(|bus| bus_ids_to_copy.contains(&bus.id))
        .cloned()
        .collect();
    let bus_taps_to_copy: Vec<BusTap> = document
        .bus_taps
        .iter()
        .filter(|tap| {
            selection.bus_taps.contains(&tap.id)
                || explicitly_selected_bus_ids.contains(&tap.bus_id)
        })
        .cloned()
        .collect();
    let net_labels_to_copy: Vec<NetLabel> = document
        .net_labels
        .iter()
        .filter(|label| selection.net_labels.contains(&label.id))
        .cloned()
        .collect();
    let design_notes_to_copy: Vec<DesignNote> = document
        .design_notes
        .iter()
        .filter(|note| selection.design_notes.contains(&note.id))
        .cloned()
        .collect();
    let documentation_shapes_to_copy: Vec<DocumentationShape> = document
        .documentation_shapes
        .iter()
        .filter(|shape| selection.documentation_shapes.contains(&shape.id))
        .cloned()
        .collect();
    let probes_to_copy: Vec<SchematicProbe> = document
        .probes
        .iter()
        .filter(|probe| selection.probes.contains(&probe.id))
        .cloned()
        .collect();

    let mut clipboard = ClipboardData::from_complete_selection(ClipboardData {
        components: selected_comps,
        wires: wires_to_copy,
        junctions: junctions_to_copy,
        buses: buses_to_copy,
        bus_taps: bus_taps_to_copy,
        net_labels: net_labels_to_copy,
        design_notes: design_notes_to_copy,
        documentation_shapes: documentation_shapes_to_copy,
        probes: probes_to_copy,
        stimuli: Vec::new(),
        copied_in: None,
        origin: Point::origin(),
    });
    // A paste moves everything by the anchor less this origin. The anchor is
    // on the grid, so an origin off it would carry every object off the grid
    // too. A copy of junctions alone keeps its own points: it pastes onto
    // crossings, which need not lie on the grid.
    let junction_only = !clipboard.junctions.is_empty()
        && clipboard.components.is_empty()
        && clipboard.wires.is_empty()
        && clipboard.buses.is_empty()
        && clipboard.bus_taps.is_empty()
        && clipboard.net_labels.is_empty()
        && clipboard.design_notes.is_empty()
        && clipboard.documentation_shapes.is_empty()
        && clipboard.probes.is_empty();
    if !junction_only {
        clipboard.origin = snapped_to_grid(clipboard.origin, document.grid_size);
    }
    clipboard
}

/// `point` moved to the nearest point of a `grid` pitch.
pub(super) fn snapped_to_grid(point: Point, grid: i32) -> Point {
    let grid = grid.max(1);
    let snap = |value: i32| {
        value
            .saturating_add(grid / 2)
            .div_euclid(grid)
            .saturating_mul(grid)
    };
    Point::new(snap(point.x), snap(point.y))
}

/// A validated paste bound to its destination and allocation state. Commit
/// consumes it; neither the source clipboard nor the destination can change
/// while it is prepared.
pub struct ClipboardPaste<'document, 'clipboard> {
    document: &'document mut SchematicDocument,
    identity: &'document mut SchematicIdentity,
    clipboard: &'clipboard ClipboardData,
    references: PreparedCopyReferences,
    paste_pos: Point,
    junction_candidates: Option<Vec<Point>>,
    /// The other sheets' wires and dots. They share the paste's coordinates,
    /// but a pasted dot joins the open sheet's wires and nothing else.
    elsewhere: HashSet<u64>,
}

/// Borrowed objects appended by one paste, for editor selection and notification.
/// These are results, not inputs authorizing another mutation.
pub struct PastedObjects<'a> {
    document: &'a SchematicDocument,
    pub components: &'a [Component],
    pub wires: &'a [Wire],
    pub net_labels: &'a [NetLabel],
    pub design_notes: &'a [DesignNote],
    pub documentation_shapes: &'a [DocumentationShape],
    pub buses: &'a [Bus],
    pub bus_taps: &'a [BusTap],
    pub junctions: &'a [Junction],
    pub topology_changes: u64,
}

impl PastedObjects<'_> {
    pub(super) fn document(&self) -> &SchematicDocument {
        self.document
    }

    pub fn has_content(&self) -> bool {
        !self.components.is_empty()
            || !self.wires.is_empty()
            || !self.net_labels.is_empty()
            || !self.design_notes.is_empty()
            || !self.documentation_shapes.is_empty()
            || !self.buses.is_empty()
            || !self.bus_taps.is_empty()
            || !self.junctions.is_empty()
    }
}

impl<'document, 'clipboard> ClipboardPaste<'document, 'clipboard> {
    /// Prepare a paste at `pos`. `hidden` names the objects of the cell
    /// view's other sheets, which share these coordinates: where a pasted dot
    /// may go is read from the open sheet's wires and dots alone, while fresh
    /// reference names are still drawn against every sheet.
    pub fn prepare(
        document: &'document mut SchematicDocument,
        identity: &'document mut SchematicIdentity,
        clipboard: &'clipboard ClipboardData,
        pos: Point,
        hidden: impl Fn(u64) -> bool,
    ) -> Result<Option<Self>, String> {
        if clipboard.is_empty() {
            return Ok(None);
        }
        let elsewhere = document
            .wires
            .iter()
            .map(|wire| wire.id)
            .chain(document.junctions.iter().map(|junction| junction.id))
            .filter(|id| hidden(*id))
            .collect::<HashSet<_>>();
        let junction_only = clipboard.components.is_empty()
            && clipboard.wires.is_empty()
            && clipboard.buses.is_empty()
            && clipboard.bus_taps.is_empty()
            && clipboard.net_labels.is_empty()
            && clipboard.design_notes.is_empty()
            && clipboard.documentation_shapes.is_empty()
            && clipboard.probes.is_empty();
        let candidates = junction_only.then(|| {
            let here = document
                .wires
                .iter()
                .filter(|wire| !elsewhere.contains(&wire.id))
                .cloned()
                .collect::<Vec<_>>();
            collect_junction_candidates(&here)
        });
        // A junction-only clipboard is a connectivity edit, not decoration.
        // Snap its anchor through the same ambiguous-crossing candidate set as
        // the junction tool, then reject it before opening an undo transaction
        // unless at least one translated marker would create a new connection.
        let paste_pos = if junction_only {
            let Some(candidate) = nearest_junction_candidate(
                candidates.as_deref().unwrap_or_default(),
                pos,
                document.grid_size,
            ) else {
                return Ok(None);
            };
            candidate
        } else {
            pos
        };
        if junction_only {
            let offset_x = paste_pos.x.saturating_sub(clipboard.origin.x);
            let offset_y = paste_pos.y.saturating_sub(clipboard.origin.y);
            let has_valid_target = clipboard.junctions.iter().any(|junction| {
                let target = Point::new(
                    junction.x.saturating_add(offset_x),
                    junction.y.saturating_add(offset_y),
                );
                !document
                    .junctions
                    .iter()
                    .any(|junction| junction.pos == target && !elsewhere.contains(&junction.id))
                    && nearest_junction_candidate(
                        candidates.as_deref().unwrap_or_default(),
                        target,
                        0,
                    ) == Some(target)
            });
            if !has_valid_target {
                return Ok(None);
            }
        }

        let references = PreparedCopyReferences::new(&clipboard.components)?;

        Ok(Some(Self {
            document,
            identity,
            clipboard,
            references,
            paste_pos,
            junction_candidates: candidates,
            elsewhere,
        }))
    }

    pub fn document(&self) -> &SchematicDocument {
        self.document
    }

    pub fn commit(self) -> PastedObjects<'document> {
        let Self {
            document,
            identity,
            clipboard,
            references,
            paste_pos,
            junction_candidates,
            elsewhere,
        } = self;
        let components_start = document.components.len();
        let wires_start = document.wires.len();
        let net_labels_start = document.net_labels.len();
        let design_notes_start = document.design_notes.len();
        let documentation_shapes_start = document.documentation_shapes.len();
        let buses_start = document.buses.len();
        let bus_taps_start = document.bus_taps.len();
        let junctions_start = document.junctions.len();
        let clipboard_components = clipboard.components.clone();
        let clipboard_wires: Vec<Wire> = clipboard
            .wires
            .iter()
            .filter(|wire| wire.points.len() >= 2)
            .cloned()
            .collect();
        let clipboard_junctions = clipboard.junctions.clone();
        let clipboard_net_labels = clipboard.net_labels.clone();
        let clipboard_buses = clipboard.buses.clone();
        let clipboard_bus_taps = clipboard.bus_taps.clone();
        let clipboard_design_notes = clipboard.design_notes.clone();
        let clipboard_documentation_shapes = clipboard.documentation_shapes.clone();
        let origin = clipboard.origin;

        let offset_x = paste_pos.x.saturating_sub(origin.x);
        let offset_y = paste_pos.y.saturating_sub(origin.y);
        let documentation_shape_offset = clamped_documentation_shape_translation(
            clipboard_documentation_shapes
                .iter()
                .filter(|shape| shape.validate().is_ok()),
            Point::new(offset_x, offset_y),
        );

        let mut electrical_committed = false;

        let mut fresh = FreshIdentities::of(identity, document);
        // Allocate every identity before remapping references within the copy.
        let mut copied_components = Vec::with_capacity(clipboard_components.len());
        for comp in clipboard_components {
            electrical_committed = true;
            let new_id = fresh.id(document);
            let mut new_comp = comp;
            new_comp.id = new_id;
            new_comp.pos.x = new_comp.pos.x.saturating_add(offset_x);
            new_comp.pos.y = new_comp.pos.y.saturating_add(offset_y);
            new_comp.name = fresh.name_of_copy(document, &new_comp);
            copied_components.push(new_comp);
        }
        references.apply(&mut copied_components);
        document.components.extend(copied_components);

        // Paste wires with new IDs
        for wire in clipboard_wires {
            electrical_committed = true;
            let new_id = fresh.id(document);
            let new_points: Vec<Point> = wire
                .points
                .iter()
                .map(|p| Point::new(p.x.saturating_add(offset_x), p.y.saturating_add(offset_y)))
                .collect();
            document.wires.push(Wire::new(new_id, new_points));
        }

        // Labels retain their user-facing net names while receiving new
        // document identities and translated attachment anchors.
        for mut label in clipboard_net_labels {
            electrical_committed = true;
            let new_id = fresh.id(document);
            label.id = new_id;
            label.pos = Point::new(
                label.pos.x.saturating_add(offset_x),
                label.pos.y.saturating_add(offset_y),
            );
            document.net_labels.push(label);
        }

        // Documentation objects retain their typed semantics and source
        // text, but receive a fresh stable document/review identity.
        for note in clipboard_design_notes {
            if note.validate().is_err() {
                continue;
            }
            let target = Point::new(
                note.pos.x.saturating_add(offset_x),
                note.pos.y.saturating_add(offset_y),
            );
            let new_id = fresh.id(document);
            let Ok(new_note) = DesignNote::new(new_id, target, note.kind, note.text) else {
                continue;
            };
            document.design_notes.push(new_note);
        }

        for mut shape in clipboard_documentation_shapes {
            if shape.validate().is_err() {
                continue;
            }
            shape.translate(documentation_shape_offset);
            if shape.validate().is_err() {
                continue;
            }
            let new_id = fresh.id(document);
            shape.id = new_id;
            document.documentation_shapes.push(shape);
        }

        // Probe markers are not pasted here. A probe measures the signal
        // under it, which only the editor's live connectivity can name, and a
        // copy keeping the original's expression would measure the original.
        // The editor probes each copied marker's new place itself.

        // Paste buses before taps so every source reference can be
        // remapped to a fresh stable document identity.
        let mut bus_id_map = std::collections::HashMap::new();
        for mut bus in clipboard_buses {
            let old_id = bus.id;
            bus.translate(Point::new(offset_x, offset_y));
            if bus.validate().is_err() {
                continue;
            }
            electrical_committed = true;
            let new_id = fresh.id(document);
            bus.id = new_id;
            document.buses.push(bus);
            bus_id_map.entry(old_id).or_insert(new_id);
        }

        for mut tap in clipboard_bus_taps {
            let Some(&new_bus_id) = bus_id_map.get(&tap.bus_id) else {
                continue;
            };
            tap.bus_id = new_bus_id;
            tap.translate(Point::new(offset_x, offset_y));
            let Some(source) = document.buses.iter().find(|bus| bus.id == new_bus_id) else {
                continue;
            };
            if tap.validate_against_bus(source).is_ok() {
                electrical_committed = true;
                tap.id = fresh.id(document);
                document.bus_taps.push(tap);
            }
        }

        // Re-create junction dots only where at least two distinct wires of
        // the open sheet meet. This makes junction-only copy/paste useful
        // without ever manufacturing an electrically meaningless floating
        // marker; another sheet's wires and dots at the same point are not
        // this sheet's.
        let here = document.junctions.iter();
        let here = here.filter(|junction| !elsewhere.contains(&junction.id));
        let mut marked: FastSet<Point> = here.map(|junction| junction.pos).collect();
        let mut through = None;
        for junction in clipboard_junctions {
            let target = Point::new(
                junction.x.saturating_add(offset_x),
                junction.y.saturating_add(offset_y),
            );
            let valid_target = if let Some(candidates) = &junction_candidates {
                nearest_junction_candidate(candidates, target, 0) == Some(target)
            } else {
                let through = through.get_or_insert_with(|| WiresThrough::new(&document.wires));
                let wires = through.indices(target).into_iter();
                let meeting = wires.filter(|at| !elsewhere.contains(&document.wires[*at].id));
                meeting.count() >= 2
            };
            if valid_target && marked.insert(target) {
                electrical_committed = true;
                let id = fresh.id(document);
                document.junctions.push(Junction::new(id, target));
            }
        }

        // Each inserted explicit junction historically invalidates topology,
        // followed by the paste's one electrical-change notification.
        let topology_changes =
            (document.junctions.len() - junctions_start) as u64 + u64::from(electrical_committed);
        PastedObjects {
            document,
            components: &document.components[components_start..],
            wires: &document.wires[wires_start..],
            net_labels: &document.net_labels[net_labels_start..],
            design_notes: &document.design_notes[design_notes_start..],
            documentation_shapes: &document.documentation_shapes[documentation_shapes_start..],
            buses: &document.buses[buses_start..],
            bus_taps: &document.bus_taps[bus_taps_start..],
            junctions: &document.junctions[junctions_start..],
            topology_changes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        component::LibraryCellInstance, component_type::ComponentType, history::SchematicSnapshot,
    };
    use super::*;

    #[test]
    fn discarded_paste_preserves_document_clipboard_and_allocators() {
        let mut document = SchematicDocument::default();
        let mut source = Component::new(7, ComponentType::Resistor, Point::new(10, 20));
        source.name = "R7".to_owned();
        document.components.push(source.clone());
        let clipboard = ClipboardData::from_selection(vec![source], Vec::new(), Vec::new());
        let before = SchematicSnapshot::capture(&document);
        let clipboard_before = serde_json::to_value(&clipboard).unwrap();
        let mut identity = SchematicIdentity::with_cursor(9);
        identity.record_component_number("R", 7);

        let paste = ClipboardPaste::prepare(
            &mut document,
            &mut identity,
            &clipboard,
            Point::new(100, 200),
            |_| false,
        )
        .unwrap()
        .unwrap();
        drop(paste);

        assert!(before.is_equal_document(&document));
        assert_eq!(serde_json::to_value(&clipboard).unwrap(), clipboard_before);
        assert_eq!(identity.cursor(), 9);
        let mut expected_identity = identity.clone();
        assert_eq!(
            expected_identity.generate_name(&document, ComponentType::Resistor),
            "R8"
        );

        let pasted = ClipboardPaste::prepare(
            &mut document,
            &mut identity,
            &clipboard,
            Point::new(100, 200),
            |_| false,
        )
        .unwrap()
        .unwrap()
        .commit();
        assert_eq!(pasted.components.len(), 1);
        assert_eq!(pasted.components[0].id, 9);
        assert_eq!(pasted.components[0].name, "R8");
        assert_eq!(pasted.components[0].pos, Point::new(100, 200));
        assert_eq!(pasted.topology_changes, 1);
        assert_eq!(identity.cursor(), 10);
        assert_eq!(document.components.len(), 2);
        assert_eq!(serde_json::to_value(&clipboard).unwrap(), clipboard_before);
    }

    /// Each part of a block takes a name nothing in the drawing or the block
    /// has, in any case and past any number written by hand, and each object
    /// an id of its own.
    #[test]
    fn a_pasted_block_takes_names_and_ids_nothing_has() {
        let part = |id: u64, name: &str| {
            let mut part =
                Component::new(id, ComponentType::Resistor, Point::new(0, 40 * id as i32));
            part.name = name.to_owned();
            part
        };
        let mut document = SchematicDocument {
            components: vec![
                part(1, "R1"),
                part(2, "r7"),
                part(3, "R_load1"),
                part(900, "R3"),
            ],
            wires: vec![Wire::new(12, vec![Point::new(0, 0), Point::new(100, 0)])],
            ..SchematicDocument::default()
        };
        let clipboard = ClipboardData {
            components: vec![
                part(1, "R1"),
                part(2, "r7"),
                part(3, "R_load1"),
                part(4, "R2"),
            ],
            wires: vec![Wire::new(5, vec![Point::new(0, 0), Point::new(0, 100)])],
            ..ClipboardData::default()
        };
        let mut identity = SchematicIdentity::with_cursor(12);
        let pasted = ClipboardPaste::prepare(
            &mut document,
            &mut identity,
            &clipboard,
            Point::new(500, 500),
            |_| false,
        )
        .expect("it pastes")
        .expect("something")
        .commit();
        let names: Vec<&str> = (pasted.components.iter())
            .map(|part| part.name.as_str())
            .collect();
        let ids: Vec<u64> = (pasted.components.iter().map(|part| part.id))
            .chain(pasted.wires.iter().map(|wire| wire.id))
            .collect();
        assert_eq!(names, ["R8", "R9", "R10", "R11"]);
        assert_eq!(ids, [13, 14, 15, 16, 17], "past the wire that has 12");
    }

    /// A copy of a placed cell keeps the letters the cell was placed with,
    /// numbered on from the highest on the drawing.
    #[test]
    fn copies_of_placed_cells_keep_the_prefix_of_their_names() {
        let cell = |id, prefix: Option<&str>, name: &str| {
            let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
            binding.reference_prefix = prefix.map(str::to_owned);
            Component::new(
                id,
                ComponentType::CellInstance,
                Point::new(100 * id as i32, 0),
            )
            .with_library_cell(binding)
            .with_name_value(name, "amp")
        };
        let mut document = SchematicDocument {
            components: vec![
                cell(1, Some("U"), "U1"),
                cell(2, Some("U"), "U4"),
                cell(3, None, "IC3"),
                cell(4, None, "X2"),
            ],
            ..Default::default()
        };
        let copied = document.components.clone();
        let clipboard = ClipboardData::from_selection(copied, Vec::new(), Vec::new());
        let mut identity = SchematicIdentity::with_cursor(9);
        let pasted = ClipboardPaste::prepare(
            &mut document,
            &mut identity,
            &clipboard,
            Point::new(0, 400),
            |_| false,
        )
        .unwrap()
        .unwrap()
        .commit();
        let names = pasted.components.iter().map(|part| &*part.name);
        assert_eq!(names.collect::<Vec<_>>(), ["U5", "U6", "IC4", "X3"]);
    }

    /// A copied part keeps its no-connect marks, through the clipboard's
    /// text as well as in memory.
    #[test]
    fn a_pasted_part_keeps_its_no_connect_marks() {
        let mut document = SchematicDocument::default();
        let mut source = Component::new(7, ComponentType::Resistor, Point::new(10, 20));
        source.name = "R7".to_owned();
        source.set_no_connect("-", true);
        document.components.push(source.clone());
        let copied = ClipboardData::from_selection(vec![source], Vec::new(), Vec::new());
        let clipboard: ClipboardData =
            serde_json::from_value(serde_json::to_value(&copied).unwrap()).unwrap();
        let mut identity = SchematicIdentity::with_cursor(9);
        let pasted = ClipboardPaste::prepare(
            &mut document,
            &mut identity,
            &clipboard,
            Point::new(100, 200),
            |_| false,
        )
        .unwrap()
        .unwrap()
        .commit();
        assert!(pasted.components[0].is_no_connect("-"));
        assert!(!pasted.components[0].is_no_connect("+"));
    }
}
