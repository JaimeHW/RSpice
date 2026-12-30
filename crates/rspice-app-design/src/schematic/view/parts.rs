//! What the schematic canvas reads and writes while it takes a gesture.
//!
//! The canvas answers a pointer or key over the design feature's state, the
//! model, the session and the runs whose preflight a probe invalidates. It
//! reads the results workspace. What it asks of another feature's workspace
//! (a probe's trace, the operating-point hop, a requirement link, and the
//! menu's Verilog-A device form, model-bound symbol and netlist card) waits
//! in the session's outbox until the shell answers it, once the surface has
//! drawn. What the source feature shows, such as whether New Verilog-A device
//! can make anything, the canvas reads through code's port. Whether a modal
//! dialog was open is lent as it stood when the parts were taken. A dialog
//! the surface asked for counts as open from the moment it asked, though the
//! shell opens it only once the surface has drawn.
//!
//! The parts carry the application's commands, which the canvas's shortcut
//! labels and accessibility summaries read.
//!
//! A page of the design surface draws over a [`CanvasFrame`]: the same
//! parts for the whole pass, with the modal facts lent as it began, from
//! which each step takes its own parts.
//!
//! What only asks or paints, such as which rows the canvas menu offers or
//! the scene, reads [`CanvasFacts`]: the same parts, shared.
//!
//! The symbol canvas, in its own view or in place on a parent sheet, takes
//! its gestures over the same parts.

use crate::state::{
    BusDeclaration, BusParseError, CellViewRef, Point, SymbolDocument, SymbolEditorMetadata,
};
use crate::workbench::{
    app::{
        SymbolInPlace, SymbolInPlaceRefusal, bring_floating_stimuli, deny_on_read_only_drawing,
        deny_read_only_edit, finish_symbol_parent_edit, hierarchy_master_for_component,
        in_place_bounds, in_place_placement, in_place_session, in_place_session_mut,
        land_floating_paste, place_floating_paste, reconcile_conductor_route, record_symbol_edit,
        selected_hierarchy_master, selected_instance_veriloga_source,
        selected_symbol_in_place_target, start_canvas_bus, start_canvas_wire,
        store_symbol_canvas_frame, symbol_editor_request_source, sync_active_schematic,
        veriloga_master_of_component, veriloga_source_for_component,
    },
    app_state::{DragType, Model, model_design_view},
    design::{DesignFeature, own_modal_dialog_open},
    framework::{
        command_registry::Registry,
        feature::{CodePort, Cx},
        ports::ResultsPort,
    },
    slots::{DesignState, RunsState},
    state::WorkbenchSession,
};
use rspice_design::drc::{DrcLocation, DrcSeverity};
use rspice_results_ui::selection::SelectedResultTrace;
use rspice_schematic_editor::symbol_editor::interaction::SymbolRequestSource;
use rspice_schematic_editor::symbol_editor::placement::SymbolPlacement;
use rspice_schematic_editor::view::design_view::DesignView;
use rspice_schematic_editor::view::selection_drag::ActiveSelectionDrag;

use super::requests::{DesignSurfaceRequest, PlotProbedTrace};

/// The design slot, the model, the session and the runs the canvas reads
/// and writes, beside the results workspace and the two modal facts it
/// reads.
pub struct CanvasParts<'a> {
    pub(crate) design: &'a mut DesignState,
    pub(crate) model: &'a mut Model,
    pub(crate) workbench: &'a mut WorkbenchSession,
    pub(crate) runs: &'a mut RunsState,
    pub(crate) results: &'a dyn ResultsPort,
    /// What the source feature shows, which the menu's Verilog-A device row
    /// reads.
    pub(crate) code: &'a dyn CodePort,
    /// The application's commands, which shortcut labels read.
    pub(crate) commands: &'static Registry,
    application_modal: bool,
    dialog_modal: bool,
}

/// The canvas's parts of the design feature's context, with its modal facts
/// as the shell lent them.
pub fn canvas_parts_in<'a>(cx: &'a mut Cx<'_, DesignFeature>) -> CanvasParts<'a> {
    let application_modal_open = cx.application_modal_open();
    let dialog_modal_open = cx.dialog_modal_open();
    canvas_parts_lent(
        &mut *cx.state,
        &mut *cx.model,
        &mut *cx.wb,
        &mut *cx.runs,
        cx.peers.results(),
        cx.peers.code(),
        cx.commands,
        application_modal_open,
        dialog_modal_open,
    )
}

/// The canvas's parts over the design slot, the model, the session, the
/// runs and the results workspace, with the two modal facts lent as
/// `application_modal_open` and `dialog_modal_open`: a modal dialog of the
/// design feature's own, or one the surface asked for that waits, counts as
/// well.
pub fn canvas_parts_lent<'a>(
    state: &'a mut DesignState,
    model: &'a mut Model,
    wb: &'a mut WorkbenchSession,
    runs: &'a mut RunsState,
    results: &'a dyn ResultsPort,
    code: &'a dyn CodePort,
    commands: &'static Registry,
    application_modal_open: bool,
    dialog_modal_open: bool,
) -> CanvasParts<'a> {
    let application_modal =
        application_modal_open || own_modal_dialog_open(state, false) || asked_dialog_waits(wb);
    let dialog_modal =
        dialog_modal_open || own_modal_dialog_open(state, true) || asked_dialog_waits(wb);
    CanvasParts {
        design: &mut *state,
        model: &mut *model,
        workbench: &mut *wb,
        runs: &mut *runs,
        results,
        code,
        commands,
        application_modal,
        dialog_modal,
    }
}

/// Whether the design surface reads a modal dialog as open, in the design
/// feature's context: the fact the shell lent it, a modal dialog of the
/// feature's own that has opened since, or a dialog the surface asked for
/// that waits.
/// The design the canvas shows: `model`'s, with the instance names and
/// values `design`'s display options ask for.
pub(crate) fn canvas_design_view<'m>(model: &'m Model, design: &DesignState) -> DesignView<'m> {
    DesignView {
        parameter_labels: design.schematic_visibility.parameter_labels,
        ..model_design_view(model)
    }
}

pub(crate) fn canvas_application_modal_open_in(cx: &Cx<'_, DesignFeature>) -> bool {
    cx.application_modal_open()
        || own_modal_dialog_open(cx.state, false)
        || asked_dialog_waits(cx.wb)
}

/// What a page of the design surface draws over for one pass: the parts the
/// canvas reads and writes, with the two modal facts as they stood when the
/// pass began.
///
/// Each step of the pass takes its own parts ([`Self::parts`]), whose modal
/// facts are the lent ones, a modal dialog of the design feature's own, or
/// one the surface asked for that waits, read as the step takes them. The
/// surface closes no modal dialog and opens another feature's only by
/// asking, so a step reads what the whole application would tell it.
pub struct CanvasFrame<'a> {
    pub(crate) design: &'a mut DesignState,
    pub(crate) model: &'a mut Model,
    pub(crate) workbench: &'a mut WorkbenchSession,
    pub(crate) runs: &'a mut RunsState,
    pub(crate) results: &'a dyn ResultsPort,
    /// What the source feature shows, which the menu's Verilog-A device row
    /// reads.
    pub(crate) code: &'a dyn CodePort,
    /// The application's commands, which shortcut labels read.
    pub(crate) commands: &'static Registry,
    application_modal: bool,
    dialog_modal: bool,
}

/// The canvas frame over the design feature's context, with its modal facts
/// as the shell lent them.
pub fn canvas_frame_in<'a>(cx: &'a mut Cx<'_, DesignFeature>) -> CanvasFrame<'a> {
    let application_modal_open = cx.application_modal_open();
    let dialog_modal_open = cx.dialog_modal_open();
    canvas_frame_lent(
        &mut *cx.state,
        &mut *cx.model,
        &mut *cx.wb,
        &mut *cx.runs,
        cx.peers.results(),
        cx.peers.code(),
        cx.commands,
        application_modal_open,
        dialog_modal_open,
    )
}

/// The canvas frame over the design slot, the model, the session, the runs
/// and the results workspace, with the two modal facts lent as
/// `application_modal_open` and `dialog_modal_open`.
pub fn canvas_frame_lent<'a>(
    state: &'a mut DesignState,
    model: &'a mut Model,
    wb: &'a mut WorkbenchSession,
    runs: &'a mut RunsState,
    results: &'a dyn ResultsPort,
    code: &'a dyn CodePort,
    commands: &'static Registry,
    application_modal_open: bool,
    dialog_modal_open: bool,
) -> CanvasFrame<'a> {
    let application_modal = application_modal_open;
    let dialog_modal = dialog_modal_open;
    CanvasFrame {
        design: &mut *state,
        model: &mut *model,
        workbench: &mut *wb,
        runs: &mut *runs,
        results,
        code,
        commands,
        application_modal,
        dialog_modal,
    }
}

impl CanvasFrame<'_> {
    /// The parts one step of the pass takes, with the modal facts as the
    /// step begins.
    pub(crate) fn parts(&mut self) -> CanvasParts<'_> {
        let application_modal = self.application_modal_open();
        let dialog_modal = self.dialog_modal_open();
        CanvasParts {
            design: &mut *self.design,
            model: &mut *self.model,
            workbench: &mut *self.workbench,
            runs: &mut *self.runs,
            results: self.results,
            code: self.code,
            commands: self.commands,
            application_modal,
            dialog_modal,
        }
    }

    /// What the canvas's answers and its paint read, from this frame.
    pub(crate) fn facts(&self) -> CanvasFacts<'_> {
        CanvasFacts {
            design: &*self.design,
            model: &*self.model,
            runs: &*self.runs,
            results: self.results,
            code: self.code,
            commands: self.commands,
            probed_trace: probed_trace(&*self.workbench),
        }
    }

    /// Whether anything that holds the application modal is open, as the
    /// surface reads it.
    pub(crate) fn application_modal_open(&self) -> bool {
        self.application_modal
            || own_modal_dialog_open(self.design, false)
            || asked_dialog_waits(self.workbench)
    }

    /// Whether anything the dialog gate counts is open, as the surface
    /// reads it.
    pub(crate) fn dialog_modal_open(&self) -> bool {
        self.dialog_modal
            || own_modal_dialog_open(self.design, true)
            || asked_dialog_waits(self.workbench)
    }

    /// Say that what the gesture asked for was refused, and why: raised as
    /// a warning notice, not put on the status bar.
    pub(crate) fn prompt_warning(&mut self, text: impl Into<String>) {
        self.workbench.prompt_warning(text);
    }
}

/// Whether a dialog the design surface asked for waits in `workbench`'s
/// outbox for the shell to open it.
pub fn asked_dialog_waits(workbench: &WorkbenchSession) -> bool {
    workbench
        .outbox
        .peek::<DesignSurfaceRequest>()
        .is_some_and(DesignSurfaceRequest::opens_dialog)
}

impl AsRef<Model> for CanvasParts<'_> {
    fn as_ref(&self) -> &Model {
        self.model
    }
}

/// What the canvas's answers and its paint read: the design slot, the
/// model, the runs (whose slot facts say which check results are current)
/// and the results workspace (the selected trace and the cursor a transient
/// is annotated at), with the trace a probe selected that waits for it.
#[derive(Clone, Copy)]
pub struct CanvasFacts<'a> {
    pub(crate) design: &'a DesignState,
    pub(crate) model: &'a Model,
    pub(crate) runs: &'a RunsState,
    pub(crate) results: &'a dyn ResultsPort,
    /// What the source feature shows, which the menu's Verilog-A device row
    /// reads.
    pub(crate) code: &'a dyn CodePort,
    /// The application's commands, which shortcut labels read.
    pub(crate) commands: &'static Registry,
    probed_trace: Option<&'a SelectedResultTrace>,
}

/// The canvas's facts from the design feature's context.
pub(crate) fn canvas_facts_in<'a>(cx: &'a Cx<'_, DesignFeature>) -> CanvasFacts<'a> {
    canvas_facts_lent(
        cx.state,
        cx.model,
        cx.wb,
        cx.runs,
        cx.peers.results(),
        cx.peers.code(),
        cx.commands,
    )
}

/// The canvas's facts from the design slot, the model, the session, the
/// runs and the results workspace.
pub fn canvas_facts_lent<'a>(
    state: &'a DesignState,
    model: &'a Model,
    wb: &'a WorkbenchSession,
    runs: &'a RunsState,
    results: &'a dyn ResultsPort,
    code: &'a dyn CodePort,
    commands: &'static Registry,
) -> CanvasFacts<'a> {
    CanvasFacts {
        design: state,
        model,
        runs,
        results,
        code,
        commands,
        probed_trace: probed_trace(wb),
    }
}

/// The trace a probe selected that waits in `workbench`'s outbox for the
/// results workspace to select it.
fn probed_trace(workbench: &WorkbenchSession) -> Option<&SelectedResultTrace> {
    workbench
        .outbox
        .peek::<PlotProbedTrace>()
        .map(|probed| &probed.trace)
}

impl AsRef<Model> for CanvasFacts<'_> {
    fn as_ref(&self) -> &Model {
        self.model
    }
}

impl<'a> CanvasFacts<'a> {
    /// The selected trace, while the model's active run still holds it. A
    /// trace a probe selected that still waits for the results workspace
    /// comes first, as it would once the workspace has selected it.
    pub(crate) fn selected_trace(&self) -> Option<&'a SelectedResultTrace> {
        match self.probed_trace {
            Some(probed) => {
                let run = self.model.simulation.active_run()?;
                probed.resolve(run).map(|_| probed)
            }
            None => self.results.selected_trace(self.model),
        }
    }

    pub(crate) fn schematic_edit_read_only(&self) -> bool {
        self.model.schematic_edit_read_only()
    }

    pub(crate) fn active_view_read_only(&self) -> bool {
        self.model.active_view_read_only()
    }

    /// The in-place session the open symbol belongs to.
    pub(crate) fn symbol_in_place(&self) -> Option<&'a SymbolInPlace> {
        let design = self.design;
        in_place_session(&design.symbol.in_place, self.model)
    }

    /// Whether a selection drag is under way.
    pub(crate) fn schematic_drag_in_progress(&self) -> bool {
        self.design.interaction.drag.in_progress(self.model)
    }

    /// The design the canvas shows: the model's, with the names and values
    /// the design slot asks for.
    pub(crate) fn design_view(&self) -> DesignView<'a> {
        canvas_design_view(self.model, self.design)
    }

    pub(crate) fn veriloga_master_of_component(&self, component_id: u64) -> Option<CellViewRef> {
        veriloga_master_of_component(self.model, component_id)
    }

    pub(crate) fn selected_hierarchy_master(&self) -> Option<(String, CellViewRef)> {
        selected_hierarchy_master(self.model)
    }

    pub(crate) fn selected_veriloga_source(&self) -> Option<CellViewRef> {
        selected_instance_veriloga_source(self.model)
    }

    pub(crate) fn selected_symbol_in_place_target(
        &self,
    ) -> Result<(u64, CellViewRef), SymbolInPlaceRefusal> {
        selected_symbol_in_place_target(self.model)
    }

    /// Why the selected instance cannot be shown in the generated deck, or
    /// `None` when it can.
    pub(crate) fn selected_instance_netlist_block(&self) -> Option<&'static str> {
        self.model.show_in_netlist_block()
    }

    /// The current finding's other objects in `cell_view`, as the runs'
    /// slot facts let the check store answer.
    pub(crate) fn current_finding_related_marks(
        &self,
        cell_view: &CellViewRef,
    ) -> Option<(DrcSeverity, Vec<DrcLocation>)> {
        self.model
            .current_finding_related_marks(cell_view, self.runs.slot_facts())
    }
}

impl CanvasParts<'_> {
    /// What the canvas's answers read, from these parts.
    pub(crate) fn facts(&self) -> CanvasFacts<'_> {
        CanvasFacts {
            design: self.design,
            model: self.model,
            runs: self.runs,
            results: self.results,
            code: self.code,
            commands: self.commands,
            probed_trace: probed_trace(self.workbench),
        }
    }

    /// Whether anything that holds the application modal was open.
    pub fn application_modal_open(&self) -> bool {
        self.application_modal
    }

    /// Whether anything the dialog gate counts was open.
    pub fn dialog_modal_open(&self) -> bool {
        self.dialog_modal
    }

    /// Transient feedback on the status bar.
    pub(crate) fn prompt(&mut self, text: impl Into<String>) {
        self.workbench.prompt(text);
    }

    /// Say that what the gesture asked for was refused, and why: raised as
    /// a warning notice, not put on the status bar.
    pub(crate) fn prompt_warning(&mut self, text: impl Into<String>) {
        self.workbench.prompt_warning(text);
    }

    /// Why a click or a key at the pointer did nothing: said beside the
    /// pointer the next time the canvas draws, or in a notice when the
    /// pointer is not over it.
    pub(crate) fn refuse_at_pointer(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.workbench.prompt_at_pointer(reason.clone());
        self.design.pointer_refusal = Some(reason);
    }

    pub(crate) fn schematic_edit_read_only(&self) -> bool {
        self.model.schematic_edit_read_only()
    }

    pub(crate) fn active_view_read_only(&self) -> bool {
        self.model.active_view_read_only()
    }

    /// [`sync_active_schematic`] over these parts.
    pub(crate) fn sync_active_schematic_to_workspace(&mut self) {
        sync_active_schematic(self.model, self.workbench);
    }

    /// [`deny_read_only_edit`] over these parts.
    pub(crate) fn deny_read_only_edit(&mut self) -> bool {
        deny_read_only_edit(self.model, self.workbench)
    }

    /// [`deny_on_read_only_drawing`] over these parts.
    pub(crate) fn deny_on_read_only_drawing(&mut self) -> bool {
        deny_on_read_only_drawing(self.model, self.workbench)
    }

    /// The design the canvas shows: the model's, with the names and values
    /// the design slot asks for.
    pub(crate) fn design_view(&self) -> DesignView<'_> {
        canvas_design_view(self.model, self.design)
    }

    pub(crate) fn hierarchy_master_for_component(
        &self,
        component_id: u64,
    ) -> Option<(String, CellViewRef)> {
        hierarchy_master_for_component(self.model, component_id)
    }

    pub(crate) fn veriloga_source_for_component(&self, component_id: u64) -> Option<CellViewRef> {
        veriloga_source_for_component(self.model, component_id)
    }

    pub(crate) fn open_selected_instance_master(&mut self) {
        self.design
            .navigation_parts(self.model, self.workbench, self.runs)
            .open_selected_instance_master();
    }

    pub(crate) fn open_subcircuit_text(&mut self, instance: u64) {
        self.design
            .navigation_parts(self.model, self.workbench, self.runs)
            .open_subcircuit_text(instance);
    }

    pub(crate) fn open_veriloga_source_for_component(&mut self, component_id: u64) -> bool {
        self.design
            .navigation_parts(self.model, self.workbench, self.runs)
            .open_veriloga_source_for_component(component_id)
    }

    pub(crate) fn ascend_workspace_level(&mut self) {
        self.design
            .navigation_parts(self.model, self.workbench, self.runs)
            .ascend_workspace_level();
    }

    /// [`symbol_editor_request_source`] over these parts.
    pub(crate) fn symbol_editor_request_source(&self) -> SymbolRequestSource {
        symbol_editor_request_source(self.model, self.workbench)
    }

    /// [`finish_symbol_parent_edit`] over these parts.
    pub(crate) fn finish_symbol_parent_edit(&mut self) {
        finish_symbol_parent_edit(&mut self.design.symbol, self.model);
    }

    /// [`record_symbol_edit`] over these parts.
    pub(crate) fn record_symbol_edit(&mut self, before: &SymbolDocument, step: &str) {
        record_symbol_edit(&mut self.design.symbol, self.model, before, step);
    }

    /// [`store_symbol_canvas_frame`] over these parts.
    pub(crate) fn store_symbol_canvas_frame(
        &mut self,
        document: &SymbolDocument,
        metadata: &SymbolEditorMetadata,
    ) -> Result<(), String> {
        store_symbol_canvas_frame(
            &mut self.design.symbol,
            self.model,
            self.workbench,
            document,
            metadata,
        )
    }

    /// The in-place session the open symbol belongs to.
    pub(crate) fn symbol_in_place(&self) -> Option<&SymbolInPlace> {
        in_place_session(&self.design.symbol.in_place, self.model)
    }

    /// [`CanvasParts::symbol_in_place`], to write to.
    pub(crate) fn symbol_in_place_mut(&mut self) -> Option<&mut SymbolInPlace> {
        in_place_session_mut(&mut self.design.symbol.in_place, self.model)
    }

    /// Where the edited instance puts its symbol on the parent.
    pub(crate) fn symbol_in_place_placement(&self) -> Option<SymbolPlacement> {
        in_place_placement(self.symbol_in_place()?, self.model)
    }

    /// The parent-sheet rectangle the symbol edited in place covers.
    pub(crate) fn symbol_in_place_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        in_place_bounds(self.symbol_in_place()?, self.model)
    }

    /// Land the floating copy where it sits now. The probe markers it
    /// carries are probed again where they land, and the stimuli its
    /// sources bring come in, all in the same undo step.
    pub(crate) fn place_floating_paste(&mut self) -> bool {
        let Some(probes) =
            super::interaction::PastedProbes::of(&self.design.floating_paste, self.model)
        else {
            return place_floating_paste(
                &mut self.design.floating_paste,
                self.model,
                self.workbench,
            );
        };
        let step = self
            .design
            .floating_paste
            .as_ref()
            .map_or("paste", |floating| floating.origin.undo_step());
        crate::state::one_undo_step(|| {
            // The stimuli come in before the drawing's step opens: the
            // project's stimuli do not change while a gesture is open.
            let Some(brought) = bring_floating_stimuli(&mut self.design.floating_paste, self.model)
            else {
                return false;
            };
            self.model.schematic.begin_operation(step);
            let placed =
                land_floating_paste(&mut self.design.floating_paste, self.model, self.workbench);
            let probed = probes.land(self, placed);
            self.model.schematic.end_operation();
            if brought && !placed {
                self.model.withdraw_stimulus_step();
            }
            placed || probed
        })
    }

    pub(crate) fn prepare_schematic_drag(&mut self) {
        self.design.interaction.drag.prepare(self.model);
    }

    pub(crate) fn begin_schematic_drag(
        &mut self,
        position: (i32, i32),
        kind: DragType,
        ctx: &egui::Context,
    ) -> bool {
        self.design
            .interaction
            .drag
            .begin(self.model, self.workbench, position, kind, ctx)
    }

    pub(crate) fn schematic_drag_snapshot(
        &self,
        ctx: &egui::Context,
    ) -> Option<ActiveSelectionDrag> {
        self.design
            .interaction
            .drag
            .snapshot(self.model, self.workbench, ctx)
    }

    pub(crate) fn reconcile_schematic_drag(
        &mut self,
        ctx: &egui::Context,
        after_canvas: bool,
    ) -> bool {
        self.design
            .interaction
            .drag
            .reconcile(self.model, self.workbench, ctx, after_canvas)
    }

    pub(crate) fn reconcile_conductor_route(&mut self, ctx: &egui::Context) -> bool {
        reconcile_conductor_route(self.model, self.workbench, ctx)
    }

    pub fn start_canvas_wire(&mut self, ctx: &egui::Context, position: Point) {
        start_canvas_wire(self.model, self.workbench, ctx, position);
    }

    pub(crate) fn start_canvas_bus(
        &mut self,
        ctx: &egui::Context,
        position: Point,
        declaration: Option<BusDeclaration>,
    ) -> Result<(), BusParseError> {
        start_canvas_bus(self.model, self.workbench, ctx, position, declaration)
    }
}
