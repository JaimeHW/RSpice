//! Active-sheet visibility authority for the schematic canvas and the docks
//! that read it.
//!
//! Multi-sheet membership is project-owned, while object geometry remains in
//! the canonical schematic buffer. Keeping this predicate in one module makes
//! paint and hit-test code consume the same stable sheet identity.
//!
//! The canvas always paints the active sheet; a dock may list either it or the
//! whole cell view, so [`SheetScope`] and the position the session is holding
//! live here too. One owner is the point: a navigator row, an inspector list
//! and a canvas hit test cannot disagree about which objects are on screen.

use std::borrow::Cow;

use egui::{Context, Id};

use crate::state::{
    ActiveSheetTopology, SchematicSelectionFilter, SchematicState, Selection, SheetCatalog,
};
use crate::workbench::app_state::Model;

use super::{SchematicSymbolContext, SelectionWindow, parts::CanvasParts};

/// How much of a cell view a dock lists.
///
/// Listing the whole cell view is the default: a scope that removes rows is
/// asked for explicitly, and is offered only where there is more than one
/// sheet to choose between.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SheetScope {
    /// Only the objects the active sheet owns.
    ActiveSheet,
    /// Every object of the cell view, whichever sheet owns it.
    #[default]
    AllSheets,
}

impl SheetScope {
    /// The positions a scope control offers, in the order it offers them.
    pub const OPTIONS: [Self; 2] = [Self::AllSheets, Self::ActiveSheet];

    pub const fn label(self) -> &'static str {
        match self {
            Self::AllSheets => "All sheets",
            Self::ActiveSheet => "This sheet",
        }
    }
}

/// Whether one object is listed under `scope`.
pub(crate) fn object_is_in_scope(
    state: &impl AsRef<Model>,
    scope: SheetScope,
    object_id: u64,
) -> bool {
    scope == SheetScope::AllSheets || object_is_on_active_sheet(state, object_id)
}

/// The active cell view's sheet catalog, and only where it holds more than one
/// sheet.
///
/// A single-sheet cell view *is* its sheet. Every surface that scopes to a
/// sheet, names one, or counts them asks this first and says nothing at all
/// when it answers `None`, so none of them can offer a control with one
/// position or a page number with one page.
pub(crate) fn multi_sheet_catalog(state: &impl AsRef<Model>) -> Option<&SheetCatalog> {
    state.as_ref().multi_sheet_catalog()
}

/// The active cell view's sheet catalog, however many sheets it holds.
pub(crate) fn active_sheet_catalog(state: &impl AsRef<Model>) -> Option<&SheetCatalog> {
    let model = state.as_ref();
    let key = model.workspace.content.active_schematic_reference().key();
    model
        .workspace
        .content
        .design_management
        .sheet_catalog(&key)
}

/// The sheet the canvas is showing, as a run's net geometry keys its sheets:
/// `None` for a cell view with no sheet catalog.
pub(crate) fn active_sheet_id(state: &impl AsRef<Model>) -> Option<crate::state::SheetId> {
    active_sheet_catalog(state).and_then(SheetCatalog::active_sheet_id)
}

/// The reading position the docks are holding.
///
/// It is session state and nothing else: a scope is how one reader is looking
/// at a drawing this minute, so it never reaches the project file and never
/// advances a revision.
pub(crate) fn sheet_scope(ctx: &Context) -> SheetScope {
    ctx.data(|data| data.get_temp::<SheetScope>(sheet_scope_id()))
        .unwrap_or_default()
}

pub fn set_sheet_scope(ctx: &Context, scope: SheetScope) {
    ctx.data_mut(|data| data.insert_temp(sheet_scope_id(), scope));
}

fn sheet_scope_id() -> Id {
    Id::new("schematic.sheet_scope")
}

pub(crate) fn object_is_on_active_sheet(state: &impl AsRef<Model>, object_id: u64) -> bool {
    object_is_on_active_sheet_in_workspace(&state.as_ref().workspace, object_id)
}

fn object_is_on_active_sheet_in_workspace(
    workspace: &crate::state::ProjectWorkspace,
    object_id: u64,
) -> bool {
    let key = workspace.content.active_schematic_reference().key();
    rspice_schematic_editor::view::design_view::object_is_on_active_sheet(
        workspace.content.design_management.sheet_catalog(&key),
        object_id,
    )
}

/// Every complete object on the active sheet `filter`, the session's
/// selection filter, admits.
///
/// This is what Select all selects. It is written here, beside the other
/// active-sheet predicates, because "which objects does the reader see" is
/// this module's question and not the edit command's.
pub(crate) fn selectable_objects_on_active_sheet(
    filter: SchematicSelectionFilter,
    model: &Model,
) -> Selection {
    let mut selection = Selection::default();
    if filter.instances {
        for object in &model.schematic.document().components {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_component(object.id);
            }
        }
    }
    if filter.wires {
        for object in &model.schematic.document().wires {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_wire(object.id);
            }
        }
        for object in &model.schematic.document().junctions {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_junction(object.pos);
            }
        }
        for object in &model.schematic.document().buses {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_bus(object.id);
            }
        }
        for object in &model.schematic.document().bus_taps {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_bus_tap(object.id);
            }
        }
    }
    if filter.labels {
        for object in &model.schematic.document().net_labels {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_net_label(object.id);
            }
        }
    }
    if filter.annotations {
        for object in &model.schematic.document().design_notes {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_design_note(object.id);
            }
        }
        for object in &model.schematic.document().documentation_shapes {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_documentation_shape(object.id);
            }
        }
        for object in &model.schematic.document().probes {
            if object_is_on_active_sheet(model, object.id) {
                selection.select_probe(object.id);
            }
        }
    }
    selection
}

/// A kind of object Edit ▸ Select ▸ selects every one of on the active sheet.
///
/// The kind is named outright, so the selection filter, which governs what a
/// click or a drag picks, does not narrow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchematicObjectKind {
    /// Placed parts and cell instances: every component but a pin.
    Instances,
    /// Wires, each whole.
    Wires,
    /// Net labels, off-sheet connectors among them.
    NetLabels,
    /// The pins that make the cell's interface.
    Pins,
    /// Text and notes.
    Text,
    /// Documentation shapes.
    Shapes,
}

impl SchematicObjectKind {
    /// Every kind, in the order Edit ▸ Select ▸ lists them; the tests check
    /// their fixtures cover each one.
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 6] = [
        Self::Instances,
        Self::Wires,
        Self::NetLabels,
        Self::Pins,
        Self::Text,
        Self::Shapes,
    ];

    /// Why selecting this kind does nothing: the sheet has none.
    pub(crate) const fn absent(self) -> &'static str {
        match self {
            Self::Instances => "the sheet has no instances",
            Self::Wires => "the sheet has no wires",
            Self::NetLabels => "the sheet has no net labels",
            Self::Pins => "the sheet has no pins",
            Self::Text => "the sheet has no text",
            Self::Shapes => "the sheet has no shapes",
        }
    }

    /// `count` objects of this kind, as the status bar reports a selection.
    pub(crate) fn counted(self, count: usize) -> String {
        let (one, many) = match self {
            Self::Instances => ("instance", "instances"),
            Self::Wires => ("wire", "wires"),
            Self::NetLabels => ("net label", "net labels"),
            Self::Pins => ("pin", "pins"),
            Self::Text => ("text item", "text items"),
            Self::Shapes => ("shape", "shapes"),
        };
        format!("{count} {}", if count == 1 { one } else { many })
    }
}

/// A kind of object the selection filter lets a click, a box and Select all
/// take, or keeps out: Edit ▸ Selection filter ticks each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionFilterKind {
    /// Parts, cell instances and the cell's pins.
    PartsAndPins,
    /// Wires, buses, bus taps and junctions.
    WiresAndBuses,
    /// Net labels, off-sheet connectors and rails.
    NetLabels,
    /// Notes, shapes and probes.
    NotesShapesAndProbes,
}

impl SelectionFilterKind {
    /// Whether `filter` lets the selection take this kind.
    pub fn taken(self, filter: SchematicSelectionFilter) -> bool {
        match self {
            Self::PartsAndPins => filter.instances,
            Self::WiresAndBuses => filter.wires,
            Self::NetLabels => filter.labels,
            Self::NotesShapesAndProbes => filter.annotations,
        }
    }

    /// Let the selection take this kind if `filter` kept it out, or keep it
    /// out if it was taken.
    pub fn flip(self, filter: &mut SchematicSelectionFilter) {
        let taken = match self {
            Self::PartsAndPins => &mut filter.instances,
            Self::WiresAndBuses => &mut filter.wires,
            Self::NetLabels => &mut filter.labels,
            Self::NotesShapesAndProbes => &mut filter.annotations,
        };
        *taken = !*taken;
    }
}

/// Every object of `kind` on the active sheet, whatever the selection filter
/// admits.
pub(crate) fn objects_of_kind_on_active_sheet(
    model: &Model,
    kind: SchematicObjectKind,
) -> Selection {
    let document = model.schematic.document();
    let on_sheet = |id: u64| object_is_on_active_sheet(model, id);
    let mut selection = Selection::default();
    match kind {
        SchematicObjectKind::Instances | SchematicObjectKind::Pins => {
            let pins = kind == SchematicObjectKind::Pins;
            for object in &document.components {
                if (object.kind == crate::state::ComponentType::Port) == pins && on_sheet(object.id)
                {
                    selection.select_component(object.id);
                }
            }
        }
        SchematicObjectKind::Wires => {
            for object in document.wires.iter().filter(|object| on_sheet(object.id)) {
                selection.select_wire(object.id);
            }
        }
        SchematicObjectKind::NetLabels => {
            for object in document
                .net_labels
                .iter()
                .filter(|object| on_sheet(object.id))
            {
                selection.select_net_label(object.id);
            }
        }
        SchematicObjectKind::Text => {
            for object in document
                .design_notes
                .iter()
                .filter(|object| on_sheet(object.id))
            {
                selection.select_design_note(object.id);
            }
        }
        SchematicObjectKind::Shapes => {
            for object in document
                .documentation_shapes
                .iter()
                .filter(|object| on_sheet(object.id))
            {
                selection.select_documentation_shape(object.id);
            }
        }
    }
    selection
}

pub(super) fn select_in_rect_on_active_sheet(
    state: &mut CanvasParts<'_>,
    symbol_context: &SchematicSymbolContext,
    window: SelectionWindow,
    add_to_selection: bool,
) -> usize {
    if add_to_selection {
        state.model.retain_selection_on_active_sheet();
    }
    let selected_before = if add_to_selection {
        state.model.schematic.session.editor.selection.count()
    } else {
        0
    };
    let (document, editor) = state.model.schematic.document_and_editor();
    symbol_context.select_in_rect(document, &mut editor.selection, window, add_to_selection);
    state.model.retain_selection_on_active_sheet();
    state
        .design
        .schematic_selection_filter
        .retain_matching(&mut state.model.schematic.session.editor.selection);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .count()
        .saturating_sub(selected_before)
}

/// Run a topology operation with hidden-sheet conductors removed from the
/// mutable working set, then restore them unchanged. Operations such as
/// junction dragging and cleanup intentionally scan the entire wire graph;
/// this boundary gives those mature algorithms exactly one sheet to operate
/// on without weakening their single-sheet behavior.
pub(crate) fn with_active_wire_topology<R>(
    model: &mut Model,
    operation: impl FnOnce(&mut SchematicState, &ActiveSheetTopology) -> R,
) -> R {
    model
        .schematic
        .with_active_wire_topology(off_active_sheet(&model.workspace), operation)
}

/// Whether an object belongs to one of the cell view's other sheets.
///
/// The catalog is found once, not once per object: a topology scope asks
/// this of every object in the document, on every frame of a drag, and
/// spelling the cell view's key and looking its catalog up afresh for each
/// of them cost 13 ms of every drag frame at production scale.
///
/// Every caller asks about each object of the document, so the objects
/// assigned to another sheet are listed once, in id order, and each question
/// is a search of that list rather than of the catalog's map: an object is
/// off the active sheet exactly when the catalog assigns it to another one.
pub(crate) fn off_active_sheet(
    workspace: &crate::state::ProjectWorkspace,
) -> impl Fn(u64) -> bool + '_ {
    let key = workspace.content.active_schematic_reference().key();
    let elsewhere = workspace
        .content
        .design_management
        .sheet_catalog(&key)
        .and_then(|catalog| {
            let active = catalog.active_sheet_id()?;
            Some(
                catalog
                    .object_assignments()
                    .iter()
                    .filter(|&(_, &sheet)| sheet != active)
                    .map(|(&id, _)| id)
                    .collect::<Vec<_>>(),
            )
        })
        .unwrap_or_default();
    move |id| elsewhere.binary_search(&id).is_ok()
}

/// The active sheet's own connectivity, where the canvas draws it: its parts,
/// conductors, junctions, labels, buses and taps, under the document's
/// policy.
///
/// Every sheet draws in the document's one coordinate space, so this is the
/// document with the other sheets' objects left out: borrowed when the cell
/// view has one sheet, otherwise a copy of the active sheet's objects alone.
pub(super) fn active_sheet_connectivity(
    model: &Model,
) -> Cow<'_, rspice_design::schematic::document::SchematicDocument> {
    let document = model.schematic.document();
    if model.multi_sheet_catalog().is_none() {
        return Cow::Borrowed(document);
    }
    let off_sheet = off_active_sheet(&model.workspace);
    let on_sheet = |id: u64| !off_sheet(id);
    Cow::Owned(rspice_design::schematic::document::SchematicDocument {
        components: kept(&document.components, |object| on_sheet(object.id)),
        wires: kept(&document.wires, |object| on_sheet(object.id)),
        buses: kept(&document.buses, |object| on_sheet(object.id)),
        bus_taps: kept(&document.bus_taps, |object| on_sheet(object.id)),
        net_labels: kept(&document.net_labels, |object| on_sheet(object.id)),
        junctions: kept(&document.junctions, |object| on_sheet(object.id)),
        grid_size: document.grid_size,
        document_policy: document.document_policy,
        ..Default::default()
    })
}

fn kept<T: Clone>(objects: &[T], keep: impl Fn(&T) -> bool) -> Vec<T> {
    objects
        .iter()
        .filter(|object| keep(object))
        .cloned()
        .collect()
}

/// The same operation on a schematic borrowed apart from its workspace: a
/// preview's copy, or the buffer inside an undo record.
pub(crate) fn with_active_wire_topology_in<R>(
    workspace: &crate::state::ProjectWorkspace,
    schematic: &mut SchematicState,
    operation: impl FnOnce(&mut SchematicState, &ActiveSheetTopology) -> R,
) -> R {
    schematic.with_active_wire_topology(off_active_sheet(workspace), operation)
}

/// Before the open operation closes: turn each net label on the active
/// sheet that the operation carried onto a pin or wire end, or whose pin or
/// wire end it turned, to read away from what it stands on now, so the turn
/// is undone with the edit that caused it. A label whose ground reads as it
/// did keeps its side. Says whether any name moved.
pub(crate) fn follow_net_labels_on_active_sheet(
    model: &mut Model,
    symbols: &SchematicSymbolContext,
) -> bool {
    model
        .schematic
        .follow_net_labels_to_attachment(off_active_sheet(&model.workspace), |part| {
            symbols.resolved_symbol(part)
        })
}

/// The labels a paste of `objects` laid down on `schematic`, which held
/// `before` labels until then, each paired with the copied label it came
/// from: a paste lays its labels down after the ones there, in the copy's
/// order.
pub(crate) fn pasted_labels(
    objects: &rspice_design::schematic::clipboard::ClipboardData,
    schematic: &SchematicState,
    before: usize,
) -> Vec<(u64, u64)> {
    let laid = schematic.document().net_labels.get(before..);
    objects
        .net_labels
        .iter()
        .zip(laid.unwrap_or_default())
        .map(|(copied, laid)| (copied.id, laid.id))
        .collect()
}

/// Stand each label a paste laid down, `pasted` ([`pasted_labels`]), as the
/// copy it came from read, unless its pin or wire end on the active sheet
/// reads another way where it landed: an untouched copy of a label whose
/// side was chosen by hand keeps that side, and one that turned with its
/// part reads away from the turned pin. A name that would stand on
/// something there takes a side that is clear. `copied` is the copy as it was
/// taken, before R or M turned it while it floated. Says whether any name
/// moved.
pub(crate) fn settle_pasted_labels_on_active_sheet(
    workspace: &crate::state::ProjectWorkspace,
    schematic: &mut SchematicState,
    copied: &rspice_design::schematic::clipboard::ClipboardData,
    pasted: &[(u64, u64)],
    symbols: &SchematicSymbolContext,
) -> bool {
    schematic.settle_pasted_label_sides(copied, pasted, off_active_sheet(workspace), |part| {
        symbols.resolved_symbol(part)
    })
}

/// Finish the route being drawn on the active sheet. Conductors on the cell
/// view's other sheets share its coordinates; they are kept out of reach so
/// the route can neither split nor dot them. A label the route ends on
/// turns to read away from it in the same undo step, as it does when a
/// pasted wire lands there.
pub fn finish_wire_on_active_sheet(model: &mut Model) -> Option<u64> {
    if model.schematic.session.read_only {
        return model
            .schematic
            .finish_wire(off_active_sheet(&model.workspace));
    }
    let symbols = model.frame_symbol_context();
    let hidden = off_active_sheet(&model.workspace);
    let mut drawn = None;
    model.schematic.with_undo("draw wire", |schematic| {
        drawn = schematic.finish_wire(&hidden);
        if drawn.is_some() {
            schematic
                .follow_net_labels_to_attachment(&hidden, |part| symbols.resolved_symbol(part));
        }
    });
    if drawn.is_some() {
        model.schematic.session.editor.selection.clear();
    }
    drawn
}

/// Whether the drawing holds anything at all, on any of its sheets. The
/// first-use hint is for an empty drawing: a design's blank next sheet shows
/// only its paper.
pub(super) fn drawing_has_objects(model: &Model) -> bool {
    let document = model.schematic.document();
    !(document.components.is_empty()
        && document.wires.is_empty()
        && document.buses.is_empty()
        && document.bus_taps.is_empty()
        && document.junctions.is_empty()
        && document.net_labels.is_empty()
        && document.design_notes.is_empty()
        && document.documentation_shapes.is_empty()
        && document.probes.is_empty())
}

/// A cell view with two sheets ([`seed_two_sheets`]) on a new design test
/// host. Shared by the canvas modules' tests.
#[cfg(any(test, feature = "test-support"))]
pub fn two_sheet_host(
    active_ids: &[u64],
    hidden_ids: &[u64],
) -> crate::workbench::design::test_host::DesignTestHost {
    let mut state = crate::workbench::design::test_host::DesignTestHost::default();
    seed_two_sheets(&mut state.model, active_ids, hidden_ids);
    state
}

/// Give the model's active cell view two sheets: `active_ids` stay on the
/// active Sheet 1 and `hidden_ids` belong to Sheet 2. What the model holds
/// is all a sheet is, so the design test host and the whole application are
/// seeded alike.
#[cfg(any(test, feature = "test-support"))]
pub fn seed_two_sheets(model: &mut Model, active_ids: &[u64], hidden_ids: &[u64]) {
    use crate::state::SheetDefinition;

    let key = model.workspace.content.active_schematic_reference().key();
    let all_ids = active_ids
        .iter()
        .chain(hidden_ids)
        .copied()
        .collect::<Vec<_>>();
    let first = model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Sheet 1", all_ids)
        .expect("first sheet");
    let catalog = model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .expect("second sheet");
    if !hidden_ids.is_empty() {
        catalog
            .assign_objects(catalog.revision(), second, hidden_ids.iter().copied())
            .expect("hidden assignments");
    }
    catalog.set_active(first).expect("active sheet");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Component, ComponentType, Point};
    use crate::state::{Junction, Wire};
    use crate::workbench::app::delete_schematic_selection;
    use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};

    /// The scope is a reading position over the one membership authority: it
    /// narrows what a dock lists and decides nothing else, so `AllSheets` must
    /// admit an object the active sheet does not own.
    #[test]
    fn a_scope_narrows_the_cell_view_to_the_active_sheet_and_defaults_to_neither() {
        let state = two_sheet_host(&[10], &[20]);

        assert_eq!(SheetScope::default(), SheetScope::AllSheets);
        assert!(object_is_in_scope(&state, SheetScope::AllSheets, 10));
        assert!(object_is_in_scope(&state, SheetScope::AllSheets, 20));
        assert!(object_is_in_scope(&state, SheetScope::ActiveSheet, 10));
        assert!(!object_is_in_scope(&state, SheetScope::ActiveSheet, 20));
    }

    /// A cell view with one sheet has nothing to scope, name or count, and a
    /// cell view with no catalog at all has less than that.
    #[test]
    fn only_a_cell_view_above_one_sheet_offers_a_catalog_to_scope_by() {
        let mut single = DesignTestHost::default();
        assert!(multi_sheet_catalog(&single).is_none());

        let key = single
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        single
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&key, "Sheet 1", [10])
            .expect("the fixture cell view takes a sheet catalog");
        assert!(multi_sheet_catalog(&single).is_none());

        assert!(multi_sheet_catalog(&two_sheet_host(&[10], &[20])).is_some());
    }

    #[test]
    fn overlapping_hidden_object_is_removed_before_marquee_selection() {
        let mut state = two_sheet_host(&[10], &[20]);
        state.model.schematic.document_mut_for_test().components = vec![
            Component::new(20, ComponentType::Capacitor, Point::new(10, 10)),
            Component::new(10, ComponentType::Resistor, Point::new(10, 10)),
        ];

        select_in_rect_on_active_sheet(
            &mut canvas_parts(&mut state),
            &SchematicSymbolContext::default(),
            SelectionWindow::new(0, 0, 20, 20, false),
            false,
        );

        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(10)
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(20)
        );
    }

    #[test]
    fn select_all_and_sheet_switch_selection_are_membership_aware() {
        let mut state = two_sheet_host(&[10], &[20]);
        state.model.schematic.document_mut_for_test().components = vec![
            Component::new(10, ComponentType::Resistor, Point::origin()),
            Component::new(20, ComponentType::Capacitor, Point::origin()),
        ];
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(20);

        state.model.retain_selection_on_active_sheet();
        assert!(state.model.schematic.session.editor.selection.is_empty());

        state.model.schematic.session.editor.selection = selectable_objects_on_active_sheet(
            state.design.schematic_selection_filter,
            &state.model,
        );
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(10)
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(20)
        );
    }

    #[test]
    fn select_all_honors_the_persisted_schematic_selection_filter() {
        let mut state = two_sheet_host(&[10, 11], &[]);
        state.model.schematic.document_mut_for_test().components =
            vec![Component::new(10, ComponentType::Resistor, Point::origin())];
        state.model.schematic.document_mut_for_test().wires =
            vec![Wire::segment(11, Point::origin(), Point::new(20, 0))];
        state.design.schematic_selection_filter.instances = false;

        state.model.schematic.session.editor.selection = selectable_objects_on_active_sheet(
            state.design.schematic_selection_filter,
            &state.model,
        );

        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(10)
        );
        assert!(state.model.schematic.session.editor.selection.has_wire(11));
    }

    #[test]
    fn topology_operation_restores_hidden_conductors_unchanged() {
        let mut state = two_sheet_host(&[10, 11], &[20, 21]);
        let origin = Point::new(10, 10);
        let destination = Point::new(15, 15);
        state.model.schematic.document_mut_for_test().wires = vec![
            Wire::segment(20, origin, Point::new(30, 10)),
            Wire::segment(10, origin, Point::new(10, 30)),
        ];
        state.model.schematic.document_mut_for_test().junctions =
            vec![Junction::new(21, origin), Junction::new(11, origin)];
        let hidden_wire = state.model.schematic.document().wires[0].clone();
        let hidden_junction = state.model.schematic.document().junctions[0];

        assert!(with_active_wire_topology(
            &mut state.model,
            |schematic, scope| { schematic.move_all_vertices_at(origin, destination, scope) }
        ));

        assert_eq!(
            state
                .model
                .schematic
                .document()
                .wires
                .iter()
                .find(|wire| wire.id == 20),
            Some(&hidden_wire)
        );
        assert_eq!(
            state
                .model
                .schematic
                .document()
                .junctions
                .iter()
                .find(|junction| junction.id == 21),
            Some(&hidden_junction)
        );
        assert!(
            state
                .model
                .schematic
                .document()
                .wires
                .iter()
                .find(|wire| wire.id == 10)
                .is_some_and(|wire| wire.points.contains(&destination))
        );
        assert!(
            state
                .model
                .schematic
                .document()
                .junctions
                .iter()
                .find(|junction| junction.id == 11)
                .is_some_and(|junction| junction.pos == destination)
        );
    }

    /// Sheet 2's wire runs through the point where a route drawn on Sheet 1
    /// ends. The two sheets share coordinates, not conductors: the hidden wire
    /// keeps its id and points, gets no dot, and undo needs nothing from it.
    #[test]
    fn a_route_drawn_on_one_sheet_leaves_another_sheets_wire_whole() {
        let mut state = two_sheet_host(&[], &[20]);
        let hidden = Wire::segment(20, Point::new(0, 100), Point::new(200, 100));
        state.model.schematic.document_mut_for_test().wires = vec![hidden.clone()];
        state.model.schematic.init_undo_history();

        state.model.schematic.start_wire(Point::new(100, 0));
        state.model.schematic.extend_wire(Point::new(100, 100));
        let drawn = finish_wire_on_active_sheet(&mut state.model).expect("the route is drawn");

        let wires = &state.model.schematic.document().wires;
        assert_eq!(wires.iter().find(|wire| wire.id == 20), Some(&hidden));
        assert_eq!(wires.len(), 2, "the hidden wire was not split");
        assert!(object_is_on_active_sheet(&state, drawn));
        assert!(state.model.schematic.document().junctions.is_empty());

        assert!(state.model.schematic.undo());
        assert_eq!(state.model.schematic.document().wires, vec![hidden]);
    }

    /// Joining collinear wires reaches only the active sheet. Sheet 2's wire
    /// carries on from Sheet 1's on the same line, but it is on another
    /// page: Sheet 1's two wires become one and Sheet 2's stays as drawn.
    #[test]
    fn joining_collinear_wires_leaves_another_sheets_wire_whole() {
        let mut state = two_sheet_host(&[1, 2], &[3]);
        let hidden = Wire::segment(3, Point::new(100, 0), Point::new(160, 0));
        state.model.schematic.document_mut_for_test().wires = vec![
            Wire::segment(1, Point::new(0, 0), Point::new(40, 0)),
            Wire::segment(2, Point::new(40, 0), Point::new(100, 0)),
            hidden.clone(),
        ];

        assert!(with_active_wire_topology(
            &mut state.model,
            |schematic, scope| { schematic.join_collinear_wires(scope) }
        ));

        let wires = &state.model.schematic.document().wires;
        assert_eq!(wires.len(), 2, "{wires:?}");
        assert_eq!(wires.iter().find(|wire| wire.id == 3), Some(&hidden));
        assert_eq!(
            wires
                .iter()
                .find(|wire| wire.id == 1)
                .map(|wire| &wire.points),
            Some(&vec![Point::new(0, 0), Point::new(100, 0)])
        );
    }

    /// Two wires meeting at a pin get a dot, but only a pin on the same
    /// sheet: Sheet 2's resistor under Sheet 1's route corner joins nothing.
    #[test]
    fn another_sheets_pin_under_a_route_corner_adds_no_dot() {
        let mut state = two_sheet_host(&[], &[20]);
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(
                20,
                ComponentType::Resistor,
                Point::new(20, 0),
            ));
        let pin = state.model.schematic.document().components[0].terminal_positions()[0].1;
        state.model.schematic.init_undo_history();

        state
            .model
            .schematic
            .start_wire(Point::new(pin.x - 40, pin.y));
        state.model.schematic.extend_wire(pin);
        state
            .model
            .schematic
            .extend_wire(Point::new(pin.x, pin.y + 40));
        finish_wire_on_active_sheet(&mut state.model).expect("the route is drawn");

        assert!(state.model.schematic.document().junctions.is_empty());
        assert_eq!(state.model.schematic.document().components.len(), 1);
    }

    /// A deletion on Sheet 1 leaves Sheet 2's objects alone, even a dot
    /// that marks nothing on Sheet 1's wires, and its undo step holds both
    /// sheets.
    #[test]
    fn a_deletion_keeps_another_sheets_objects_and_undo_restores_both_sheets() {
        let mut state = two_sheet_host(&[10], &[21]);
        state.model.schematic.document_mut_for_test().wires =
            vec![Wire::segment(10, Point::origin(), Point::new(20, 0))];
        state.model.schematic.document_mut_for_test().junctions =
            vec![Junction::new(21, Point::new(200, 200))];
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_wire(10);
        state.model.schematic.init_undo_history();

        assert!(delete_schematic_selection(
            &mut state.model,
            &mut state.workbench
        ));
        assert!(state.model.schematic.document().wires.is_empty());
        assert_eq!(
            state.model.schematic.document().junctions,
            vec![Junction::new(21, Point::new(200, 200))]
        );

        assert!(state.model.schematic.undo());
        assert!(
            state
                .model
                .schematic
                .document()
                .wires
                .iter()
                .any(|wire| wire.id == 10)
        );
        assert_eq!(
            state.model.schematic.document().junctions,
            vec![Junction::new(21, Point::new(200, 200))]
        );
    }
}
