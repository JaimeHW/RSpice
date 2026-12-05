//! Wiring acceptance: whole edits driven through the calls the canvas and
//! the commands make, judged against what the netlister reads.
//!
//! The judge is never the canvas. A step's nets come from the extraction of
//! the document design management projects for a run, with every sheet laid
//! apart; its dots are the junctions the canvas paints, read sheet by sheet.

use std::collections::{BTreeMap, BTreeSet};

use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_design::schematic::view::gesture_commits;
use rspice_app_design::schematic::view::schematic_symbol_context;
use rspice_app_design::schematic::view::selection_transform::{
    SelectionTransform, transform_selection_on_active_sheet,
};
use rspice_app_design::schematic::view::sheet_visibility::finish_wire_on_active_sheet;
use rspice_app_design::workbench::app::{
    actions::workspace::copy_active_schematic_selection,
    dialogs::selection::commands::{delete_schematic_selection, paste_schematic_clipboard_at},
};
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::state::{
    BusDeclaration, BusSlice, BusTapOrientation, Cell, CellViewRef, ComponentType, Library,
    MoveSelectionMode, Point, Rotation, Selection, SheetDefinition, SheetId, Tool, View, ViewType,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::projection::ProjectionSource;
use rspice_design::schematic::document::SchematicDocument;
use rspice_schematic_editor::view::pointer_target::PointerTarget;

mod property;
mod regressions;
mod scenario;

/// The library every bench cell lives in.
const LIBRARY: &str = "work";

/// An application with cells `top` and `parts`, `top` open with two sheets
/// and Sheet 1 active, driven one frame at a time.
pub(super) struct Bench {
    pub(super) app: RSpiceApp,
    ctx: egui::Context,
    pub(super) sheets: [SheetId; 2],
}

/// Multi-terminal nets, each the set of `name.pin` terminals the deck joins.
pub(super) type Nets = BTreeSet<BTreeSet<String>>;

/// Junction dots as `(sheet index, x, y)`.
pub(super) type Dots = BTreeSet<(usize, i32, i32)>;

fn cell_view(cell: &str) -> CellViewRef {
    CellViewRef::new(LIBRARY, cell, "schematic")
}

impl Bench {
    /// `top` open and empty but for `parts` placed on Sheet 1, which a
    /// second, empty sheet follows. Nothing is on the undo history.
    pub(super) fn new(parts: &[(&str, ComponentType, Point, Rotation)]) -> Self {
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut library = Library::new(LIBRARY);
        for name in ["top", "parts"] {
            let mut cell = Cell::new(name);
            cell.add_view(View::new("schematic", ViewType::Schematic));
            library.add_cell(cell);
        }
        app.state.model.library_manager.add_library(library);
        app.state.open_workspace_view(cell_view("top"));
        app.state.workbench.activate(Workspace::Design);
        let state = &mut app.state;
        let mut ids = Vec::new();
        for (name, kind, at, rotation) in parts {
            state.model.schematic.session.editor.preview_rotation = *rotation;
            let id = state.model.schematic.add_component(*kind, *at);
            let document = state.model.schematic.document_mut_for_test();
            let part = document
                .components
                .iter_mut()
                .find(|part| part.id == id)
                .expect("placed part");
            part.name = (*name).to_owned();
            ids.push(id);
        }
        state.model.schematic.session.editor.preview_rotation = Rotation::R0;
        state.model.schematic.recalculate_runtime_state();
        let key = cell_view("top").key();
        let first = state
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&key, "Sheet 1", ids)
            .expect("first sheet");
        let catalog = state
            .model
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
        catalog.set_active(first).expect("active sheet");
        state.model.schematic.clear_undo_history();
        state.sync_active_schematic_to_workspace();
        Self {
            app,
            ctx: egui::Context::default(),
            sheets: [first, second],
        }
    }

    pub(super) fn state(&self) -> &AppState {
        &self.app.state
    }

    pub(super) fn state_mut(&mut self) -> &mut AppState {
        &mut self.app.state
    }

    /// What the end of every frame does: the live buffer goes back into the
    /// workspace, and objects authored since take the active sheet.
    fn end_frame(&mut self) {
        self.app.state.sync_active_schematic_to_workspace();
    }

    /// Clicks with the wire tool at each of `points`, the last one ending the
    /// route: the router adds a corner between two points off one line.
    pub(super) fn draw_wire(&mut self, points: &[Point]) {
        let (first, rest) = points.split_first().expect("a route has a start");
        let ctx = self.ctx.clone();
        let state = &mut self.app.state;
        state
            .model
            .schematic
            .arm_tool(rspice_app_state::state::Tool::Wire);
        state.canvas_parts().start_canvas_wire(&ctx, *first);
        for point in rest {
            state.model.schematic.extend_wire(*point);
        }
        let _ = finish_wire_on_active_sheet(&mut state.model);
        state.model.schematic.cancel_tool();
        self.end_frame();
    }

    /// A click with the placement tool, the ghost turned to `rotation`.
    pub(super) fn place(&mut self, kind: ComponentType, at: Point, rotation: Rotation) -> u64 {
        let state = &mut self.app.state;
        let before = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .map(|part| part.id)
            .collect::<BTreeSet<_>>();
        state.model.schematic.session.editor.preview_rotation = rotation;
        gesture_commits::place_component(&mut state.canvas_frame(), kind, at);
        state.model.schematic.session.editor.preview_rotation = Rotation::R0;
        self.end_frame();
        self.app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .map(|part| part.id)
            .find(|id| !before.contains(id))
            .unwrap_or(0)
    }

    /// A click with the junction tool.
    pub(super) fn click_junction(&mut self, at: Point) {
        gesture_commits::click_junction(&mut self.app.state.canvas_frame(), at);
        self.end_frame();
    }

    /// Replace the selection, as a click or a window does.
    pub(super) fn select(&mut self, choose: impl FnOnce(&mut Selection)) {
        let selection = &mut self.app.state.model.schematic.session.editor.selection;
        selection.clear();
        choose(selection);
    }

    /// Move the selection by `delta`: arm Move, nudge the preview there and
    /// press Enter.
    pub(super) fn move_selection(&mut self, delta: Point, mode: MoveSelectionMode) {
        let state = &mut self.app.state;
        state.design.move_selection.mode = mode;
        rspice_app_design::workbench::app::dialogs::selection::move_selection::arm_move_selection_in(
            &mut state.design.move_selection,
            &mut state.design.stretch_selection,
            &mut state.design.array_selection,
            &mut state.model,
        );
        if state.design.move_selection.armed {
            state.design.move_selection.canvas.preview_delta = delta;
            gesture_commits::commit_move(&mut state.canvas_frame());
        }
        self.end_frame();
    }

    /// Stretch the selected segment by `delta`: arm Stretch, carry the
    /// preview there and press Enter.
    pub(super) fn stretch_selection(&mut self, delta: Point) {
        let state = &mut self.app.state;
        rspice_app_design::workbench::app::dialogs::selection::stretch::arm_stretch_selection_in(
            &mut state.design.stretch_selection,
            &mut state.design.move_selection,
            &mut state.design.array_selection,
            state.design.schematic_visibility.wire_routing,
            &mut state.model,
            &mut state.workbench,
        );
        if state.design.stretch_selection.armed {
            state.design.stretch_selection.canvas.gesture.preview_delta = delta;
            gesture_commits::commit_stretch(&mut state.canvas_frame());
        }
        self.end_frame();
    }

    /// Rotate or flip the selection about its middle.
    pub(super) fn turn_selection(&mut self, transform: SelectionTransform) {
        let state = &mut self.app.state;
        let symbols = schematic_symbol_context(state);
        transform_selection_on_active_sheet(
            &mut state.model,
            &mut state.workbench,
            &symbols,
            transform,
        );
        self.end_frame();
    }

    /// Drag the part `id` from where it stands through `steps`, offsets from
    /// there, and release at the last.
    pub(super) fn drag_part(&mut self, id: u64, steps: &[Point]) {
        let Some(from) = self
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.id == id)
            .map(|part| part.pos)
        else {
            return;
        };
        self.drag(PointerTarget::Component(id), from, steps);
    }

    /// Press on `target` at `from`, drag through `steps`, offsets from there,
    /// and release at the last.
    pub(super) fn drag(&mut self, target: PointerTarget, from: Point, steps: &[Point]) {
        let ctx = self.ctx.clone();
        gesture_commits::drag_selection(
            &mut self.app.state.canvas_frame(),
            &ctx,
            target,
            from,
            steps,
        );
        self.end_frame();
    }

    /// Clicks with the bus tool at each of `points`, the last one ending the
    /// bus, declared as `declaration`. The bus's id, or 0 if none was drawn.
    pub(super) fn draw_bus(&mut self, points: &[Point], declaration: &str) -> u64 {
        let (first, rest) = points.split_first().expect("a bus has a start");
        let declaration = BusDeclaration::parse(declaration).expect("a bus declaration");
        let schematic = &mut self.app.state.model.schematic;
        let mut id = 0;
        if schematic.start_bus(*first, Some(declaration)).is_ok() {
            for point in rest {
                schematic.extend_bus(*point);
            }
            id = schematic.finish_bus().ok().flatten().unwrap_or(0);
        }
        self.end_frame();
        id
    }

    /// The tap for `slice` the tap tool commits once it has found its ends:
    /// from `bus` at `bus_point` out to `connection_point`. The tap's id, or
    /// 0 if it was refused.
    pub(super) fn place_tap(
        &mut self,
        bus: u64,
        bus_point: Point,
        connection_point: Point,
        slice: &str,
    ) -> u64 {
        let schematic = &mut self.app.state.model.schematic;
        let id = BusSlice::parse(slice)
            .ok()
            .and_then(|slice| {
                schematic
                    .place_bus_tap(
                        bus,
                        bus_point,
                        connection_point,
                        slice,
                        BusTapOrientation::Automatic,
                    )
                    .ok()
            })
            .unwrap_or(0);
        self.end_frame();
        id
    }

    /// A click with the net-label tool at `at`, naming the net `name`: the
    /// label's entry opened there and committed, so the label reads on the
    /// side the tool gives it. The bench's tool comes back afterwards, with
    /// no next name armed.
    pub(super) fn place_label(&mut self, at: Point, name: &str) -> u64 {
        use rspice_app_design::workbench::app::dialogs::placement::net_label::{
            DraftValidation, open_net_label_placement_in, tests as entry,
        };
        let state = &mut self.app.state;
        let tool = std::mem::replace(&mut state.model.schematic.session.editor.tool, Tool::Label);
        let dialog_modal_open = state.dialog_modal_open();
        assert!(
            open_net_label_placement_in(
                &mut state.design.net_label_placement,
                &mut state.model,
                &mut state.workbench,
                dialog_modal_open,
                at,
            ),
            "the label entry opens at {at:?}"
        );
        state.design.net_label_placement.name = name.to_owned();
        let DraftValidation::Valid(commit) =
            entry::validate_draft(&state.design.net_label_placement, &state.model)
        else {
            panic!("{name} is a net name the entry takes");
        };
        let id = entry::apply_commit(&mut state.model, &mut state.workbench, *commit)
            .unwrap_or_else(|reason| panic!("the label {name} was not placed: {reason}"));
        state.design.net_label_placement.close();
        let editor = &mut state.model.schematic.session.editor;
        editor.pending_net_label_sequence = None;
        editor.tool = tool;
        self.end_frame();
        id
    }

    /// A probe flag dropped at `at`, and selected.
    pub(super) fn place_probe(&mut self, at: Point) -> u64 {
        let schematic = &mut self.app.state.model.schematic;
        let id = schematic
            .place_schematic_probe(
                at,
                rspice_design::schematic::probe::PROBE_FLAG_STEM,
                None,
                None,
                None,
            )
            .unwrap_or(0);
        if id != 0 {
            schematic.session.editor.selection.select_only_probe(id);
        }
        self.end_frame();
        id
    }

    /// Delete the selection.
    pub(super) fn delete_selection(&mut self) {
        delete_schematic_selection(&mut self.app.state.model, &mut self.app.state.workbench);
        self.end_frame();
    }

    /// Forget every step of both histories, as a freshly opened project has
    /// none.
    pub(super) fn forget_history(&mut self) {
        self.app.state.model.schematic.clear_undo_history();
        self.app.state.model.clear_project_design_history();
    }

    /// Copy the selection to the application's clipboard.
    pub(super) fn copy_selection(&mut self) {
        copy_active_schematic_selection(
            &mut self.app.state.design.schematic_clipboard,
            &self.app.state.model,
        );
    }

    /// Paste the clipboard and click it down at `at` without moving the
    /// pointer.
    pub(super) fn paste_at(&mut self, at: Point) {
        let state = &mut self.app.state;
        if matches!(
            paste_schematic_clipboard_at(
                state.design.floating_copy_parts(),
                &mut state.model,
                &mut state.workbench,
                at
            ),
            Ok(true)
        ) {
            rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste(
                &mut state.design.floating_paste,
                &mut state.model,
                &mut state.workbench,
            );
        }
        self.end_frame();
    }

    /// Open another cell of the library on the canvas.
    pub(super) fn open_cell(&mut self, cell: &str) {
        self.end_frame();
        self.app.state.open_workspace_view(cell_view(cell));
        self.app.state.workbench.activate(Workspace::Design);
    }

    /// Make sheet `index` the one being edited, as its tab does.
    pub(super) fn activate_sheet(&mut self, index: usize) {
        let state = &mut self.app.state;
        let _ = rspice_app_sheets::workbench::app::actions::sheets::activate_sheet(
            &mut state.model,
            &mut state.workbench,
            &mut *state.design,
            self.sheets[index],
        );
        self.end_frame();
    }

    pub(super) fn active_sheet(&self) -> usize {
        let active =
            rspice_app_sheets::workbench::app::actions::sheets::active_sheet_id(&self.app.state);
        self.sheets
            .iter()
            .position(|sheet| Some(*sheet) == active)
            .expect("a bench sheet is active")
    }

    /// Edit > Undo.
    pub(super) fn undo(&mut self) {
        self.app.execute_command_key(ids::UNDO);
        self.end_frame();
    }

    /// Run the command `key` as its menu row, the palette or its shortcut
    /// runs it.
    pub(super) fn command(&mut self, key: &'static str) {
        self.app.execute_command_key(CommandKey::new(key));
        self.end_frame();
    }

    /// Edit > Redo.
    pub(super) fn redo(&mut self) {
        self.app.execute_command_key(ids::REDO);
        self.end_frame();
    }

    /// The sheet index an object belongs to; an object no sheet claims is on
    /// the active sheet, as the projection places it.
    pub(super) fn sheet_of(&self, id: u64) -> usize {
        let key = self
            .app
            .state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        let catalog = self
            .app
            .state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&key)
            .expect("sheet catalog");
        let sheet = catalog
            .sheet_for_object(id)
            .or(catalog.active_sheet_id())
            .expect("an owning sheet");
        self.sheets
            .iter()
            .position(|candidate| *candidate == sheet)
            .expect("a bench sheet")
    }

    /// The document a run reads: every sheet materialized apart.
    pub(super) fn projected(&self) -> SchematicDocument {
        let state = &self.app.state;
        let key = state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        state
            .model
            .schematic
            .materialize(&state.model.workspace.content.design_management, &key)
            .expect("the design projects")
            .document()
            .clone()
    }

    /// The nets the deck joins, as `name.pin` terminals.
    pub(super) fn nets(&self) -> Nets {
        nets_of(&self.projected())
    }

    /// The dots the canvas paints, sheet by sheet.
    pub(super) fn dots(&self) -> Dots {
        self.app
            .state
            .model
            .schematic
            .document()
            .junctions
            .iter()
            .map(|junction| (self.sheet_of(junction.id), junction.pos.x, junction.pos.y))
            .collect()
    }

    /// A readable account of the drawing, for a failure message.
    pub(super) fn describe(&self) -> String {
        let document = self.app.state.model.schematic.document();
        let mut out = String::new();
        for part in &document.components {
            out.push_str(&format!(
                "  part {} {} at {:?} {:?} sheet {}\n",
                part.id,
                part.name,
                part.pos,
                part.rotation,
                self.sheet_of(part.id)
            ));
        }
        for wire in &document.wires {
            out.push_str(&format!(
                "  wire {} {:?} sheet {}\n",
                wire.id,
                wire.points,
                self.sheet_of(wire.id)
            ));
        }
        for bus in &document.buses {
            out.push_str(&format!(
                "  bus {} {:?} sheet {}\n",
                bus.id,
                bus.points,
                self.sheet_of(bus.id)
            ));
        }
        for tap in &document.bus_taps {
            out.push_str(&format!(
                "  tap {} {} {:?} -> {:?} sheet {}\n",
                tap.id,
                tap.slice,
                tap.bus_point,
                tap.connection_point,
                self.sheet_of(tap.id)
            ));
        }
        for label in &document.net_labels {
            out.push_str(&format!(
                "  label {} {} at {:?} sheet {}\n",
                label.id,
                label.name,
                label.pos,
                self.sheet_of(label.id)
            ));
        }
        out.push_str(&format!(
            "  nets {:?}\n  dots {:?}\n  prompt {:?}\n",
            self.nets(),
            self.dots(),
            self.app.state.prompt_text()
        ));
        out
    }
}

/// Multi-terminal nets of `document`, grouped by the node name the deck
/// writes for each terminal.
pub(super) fn nets_of(document: &SchematicDocument) -> Nets {
    let extracted = rspice_design::connectivity::extract(document, |_| None, |_| None);
    let names = document
        .components
        .iter()
        .map(|part| (part.id, part.name.as_str()))
        .collect::<BTreeMap<_, _>>();
    let mut nodes = BTreeMap::<&str, BTreeSet<String>>::new();
    for terminal in &extracted.terminals {
        nodes
            .entry(terminal.net_name.as_str())
            .or_default()
            .insert(format!(
                "{}.{}",
                names.get(&terminal.component_id).copied().unwrap_or("?"),
                terminal.pin
            ));
    }
    nodes
        .into_values()
        .filter(|terminals| terminals.len() > 1)
        .collect()
}

/// `nets` written as the test spells them.
pub(super) fn nets(nets: &[&[&str]]) -> Nets {
    nets.iter()
        .map(|net| net.iter().map(|terminal| (*terminal).to_owned()).collect())
        .collect()
}

/// `dots` written as the test spells them.
pub(super) fn dots(dots: &[(usize, i32, i32)]) -> Dots {
    dots.iter().copied().collect()
}
